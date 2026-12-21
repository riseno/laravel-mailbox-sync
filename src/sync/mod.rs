//! The sync engine: search the folder for the senders' new mail, check each candidate's `From`,
//! `INTERNALDATE` and size from its headers, then download the ones that pass one at a time,
//! hand each to the mailbox routes and move the cursor past it.

mod search;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use async_imap::Session;
use async_imap::error::Error;
use async_imap::imap_proto::{
    AttributeValue, MailboxDatum, MessageSection, Response, SectionPath, Status,
};
use laravel::time::fmt::strtime;
use laravel::time::{RoundMode, Timestamp, TimestampRound, Unit};
use laravel_mailbox::InboundEmail;
use mail_parser::{HeaderName, MessageParser};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::connection::Folder;
use crate::{
    Cursor, Defer, Deferred, Imap, ImapAccount, Sender, SkipReason, Skipped, SyncError, Synced,
};

/// Syncs `folder`, which `session` has `EXAMINE`d, handing each message to the routes with
/// `deliver_to` as its envelope recipient.
pub(crate) async fn run<S>(
    imap: &Imap<'_>,
    session: &mut Session<S>,
    folder: &Folder,
    deliver_to: &str,
    cursor: &mut Cursor,
) -> Result<Synced, SyncError>
where
    S: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    // A new `UIDVALIDITY` means the folder was rebuilt, and its old UIDs mean nothing. So look
    // again from UID 1, at mail from a day before the last run that finished, which the handler
    // dedupes by `Message-ID`. `since` keeps that day, so a rebuild that stops early carries on
    // from it.
    if folder.uid_validity != cursor.uid_validity {
        cursor.since = cursor.since.max(search::day_before(cursor.checked_at));
        cursor.uid_validity = folder.uid_validity;
        cursor.next_uid = 1;
        cursor.recheck_from = 1;
        cursor.seen.clear();
        cursor.failing = None;
        cursor.deferring = None;
    }
    // `INTERNALDATE` has whole seconds, so mail in the second of `since` counts as after it.
    let second = TimestampRound::new()
        .smallest(Unit::Second)
        .mode(RoundMode::Floor);
    let floor = cursor.since.round(second).unwrap_or(cursor.since);
    // This run's new mail starts at `next_uid`. The last finished run's is searched again too,
    // since a search index may not have had a message that had just arrived.
    let start = cursor.next_uid;
    let from = cursor.recheck_from.min(start);

    // Only the lowest `max_messages` are fetched, and one more says there are more, so a server
    // that answers with millions of UIDs can't make the run keep them.
    let keep = imap.max_messages.saturating_add(1);
    let mut found = BTreeSet::new();
    for search in search::searches(&imap.senders, from, floor) {
        command(session, &search, imap.account, |response| {
            if let Response::MailboxData(MailboxDatum::Search(uids)) = response {
                // `n:*` always includes the folder's last message, even when it's below `n`.
                // Mail from `UIDNEXT` on arrived after `EXAMINE`, and waits for the next run, so
                // the cursor never passes the `UIDNEXT` it ends at.
                let wanted = from..folder.uid_next;
                let new = |uid: &&u32| wanted.contains(*uid) && !cursor.seen.contains(*uid);
                for &uid in uids.iter().filter(new) {
                    found.insert(uid);
                    if found.len() > keep {
                        found.pop_last();
                    }
                }
            }
        })
        .await?;
    }
    let mut synced = Synced {
        more: found.len() > imap.max_messages,
        ..Synced::default()
    };
    let candidates: BTreeSet<u32> = found.into_iter().take(imap.max_messages).collect();

    let headers = prefetch(session, &candidates, imap.account).await?;
    let mut downloaded = 0usize;
    for uid in candidates {
        // No reply: it was expunged since the search.
        if let Some(header) = headers.get(&uid) {
            // A reply the parser reads differently would otherwise read as not from a sender,
            // and the cursor would pass the message for good.
            let Some(received) = header.received.filter(|_| header.has_header) else {
                return Err(SyncError::Misbehaved(format!(
                    "The reply to the header fetch has no INTERNALDATE or no header for UID {uid}."
                )));
            };
            // Received at the floor or later, which keeps out old mail moved into the folder,
            // since it gets a new UID but keeps its `INTERNALDATE`.
            let wanted = received >= floor && from_a_sender(&imap.senders, header.from.as_deref());
            let size = header.size.map_or(0, |size| size as usize);
            if !wanted {
                // Not from a sender, or old: passed over.
            } else if size > imap.max_message_size {
                synced.skipped.push(Skipped {
                    uid,
                    reason: SkipReason::TooLarge,
                });
            } else if downloaded > 0 && downloaded.saturating_add(size) > imap.max_bytes {
                // The run's bytes are spent, so the rest waits for the next run.
                synced.more = true;
                break;
            } else {
                match hand_over(imap, session, uid, deliver_to, &mut synced).await {
                    Ok(bytes) => downloaded += bytes,
                    // The rest wait too, so nothing is handed over before it.
                    Err(SyncError::Handler(error)) if error.is::<Defer>() => {
                        let runs = again(&mut cursor.deferring, uid);
                        synced.deferred = Some(Deferred { uid, runs });
                        synced.more = false;
                        break;
                    }
                    Err(SyncError::Handler(error)) => {
                        failed(imap, cursor, uid, error)?;
                        synced.skipped.push(Skipped {
                            uid,
                            reason: SkipReason::HandlerFailed,
                        });
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        // Handed over, skipped or not from a sender: either way, no run looks at it again.
        cursor.next_uid = cursor.next_uid.max(uid.saturating_add(1));
        cursor.seen.insert(uid);
        for counted in [&mut cursor.failing, &mut cursor.deferring] {
            if counted.is_some_and(|(last, _)| last == uid) {
                *counted = None;
            }
        }
    }

    if !synced.more && synced.deferred.is_none() {
        cursor.next_uid = cursor.next_uid.max(folder.uid_next);
        cursor.recheck_from = start;
        cursor.seen.retain(|&uid| uid >= start);
        cursor.checked_at = laravel::now().timestamp();
    }
    Ok(synced)
}

/// Counts a run whose handler failed on `uid`, and returns its error with the cursor still before
/// it, or `Ok` on the last of `tries`, to skip it, so one message can't hold up the rest.
fn failed(
    imap: &Imap<'_>,
    cursor: &mut Cursor,
    uid: u32,
    error: laravel::Error,
) -> Result<(), SyncError> {
    if again(&mut cursor.failing, uid) < imap.tries {
        return Err(SyncError::Handler(error));
    }
    Ok(())
}

/// Counts one more run in a row on `uid`, and returns how many.
fn again(counted: &mut Option<(u32, u32)>, uid: u32) -> u32 {
    let runs = match *counted {
        Some((last, runs)) if last == uid => runs + 1,
        _ => 1,
    };
    *counted = Some((uid, runs));
    runs
}

/// What the header prefetch says about a candidate.
#[derive(Default)]
struct Header {
    size: Option<u32>,
    received: Option<Timestamp>,
    /// The address in `From`, as [`sender`] reads it.
    from: Option<String>,
    /// Whether the reply had the header section, with or without a `From`.
    has_header: bool,
}

impl Header {
    /// Adds what a `FETCH` reply says. A server may report another client's flag change on its
    /// own, as Dovecot does after the command's reply, or split one reply in two, so a reply
    /// without these attributes leaves the earlier ones.
    fn add(&mut self, attributes: &[AttributeValue<'_>]) {
        for attribute in attributes {
            match attribute {
                AttributeValue::Rfc822Size(size) => self.size = Some(*size),
                AttributeValue::InternalDate(date) => self.received = internal_date(date),
                AttributeValue::BodySection {
                    section: Some(SectionPath::Full(MessageSection::Header)),
                    data: Some(fields),
                    ..
                } => {
                    self.from = sender(fields);
                    self.has_header = true;
                }
                _ => {}
            }
        }
    }
}

/// IMAP's `FROM` is a substring match, which `westfield.sch.uk` also passes for
/// `evil-westfield.sch.uk.example` and for a display name, so the address is checked exactly.
fn from_a_sender(senders: &[Sender], from: Option<&str>) -> bool {
    from.is_some_and(|from| senders.iter().any(|sender| sender.matches(from)))
}

/// The address of the one mailbox in the one `From` field of `message`, a whole message or its
/// headers. Parsers disagree about a message with two `From` fields, or two addresses in one:
/// mail-parser, and so the handler's `InboundEmail::from`, reads the last field and the first
/// address, while a provider's DMARC check may read another, which the sender's own domain
/// passes. So such a message isn't from anyone here, and nor is a group.
fn sender(message: &[u8]) -> Option<String> {
    let message = MessageParser::new().parse_headers(message)?;
    if message.headers().all(HeaderName::From).count() != 1 {
        return None;
    }
    let from = message.from()?;
    let mut mailboxes = from.mailboxes();
    match (mailboxes.next(), mailboxes.next()) {
        (Some(mailbox), None) if !from.has_groups() => mailbox.address().map(str::to_owned),
        _ => None,
    }
}

/// `17-Jul-1996 02:44:25 -0700`, or ` 7-Jul-1996 ..` with a space before a one-digit day.
fn internal_date(date: &str) -> Option<Timestamp> {
    strtime::parse("%d-%b-%Y %H:%M:%S %z", date.trim())
        .ok()?
        .to_timestamp()
        .ok()
}

/// Each candidate's size, `INTERNALDATE` and `From`, without its body. A reply for a UID we
/// didn't ask for is ignored.
async fn prefetch<S>(
    session: &mut Session<S>,
    candidates: &BTreeSet<u32>,
    account: &ImapAccount,
) -> Result<BTreeMap<u32, Header>, SyncError>
where
    S: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let mut headers = BTreeMap::new();
    if candidates.is_empty() {
        return Ok(headers);
    }
    let uids: Vec<String> = candidates.iter().map(u32::to_string).collect();
    let fetch = format!(
        "UID FETCH {} (UID RFC822.SIZE INTERNALDATE BODY.PEEK[HEADER.FIELDS (FROM)])",
        uids.join(",")
    );
    command(session, &fetch, account, |response| {
        if let Some((uid, attributes)) = fetched(response)
            && candidates.contains(&uid)
        {
            headers.entry(uid).or_default().add(attributes);
        }
    })
    .await?;
    Ok(headers)
}

/// Downloads message `uid`, at most a byte over `max_message_size`, and hands it to the routes.
/// Returns the bytes downloaded.
async fn hand_over<S>(
    imap: &Imap<'_>,
    session: &mut Session<S>,
    uid: u32,
    deliver_to: &str,
    synced: &mut Synced,
) -> Result<usize, SyncError>
where
    S: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    // The partial fetch is a second size check, after `RFC822.SIZE`.
    let partial = imap
        .max_message_size
        .saturating_add(1)
        .min(u32::MAX as usize);
    let (mut replied, mut body) = (false, None);
    command(
        session,
        &format!("UID FETCH {uid} BODY.PEEK[]<0.{partial}>"),
        imap.account,
        |response| {
            if let Some((fetched, attributes)) = fetched(response)
                && fetched == uid
            {
                replied = true;
                if let Some(data) = attributes.iter().find_map(|attribute| match attribute {
                    AttributeValue::BodySection {
                        section: None,
                        data: Some(data),
                        ..
                    } => Some(data),
                    _ => None,
                }) {
                    body = Some(data.to_vec());
                }
            }
        },
    )
    .await?;

    // With no reply, it was expunged since the search. A reply without the body is one the
    // parser reads differently, which mustn't pass as nothing.
    let Some(body) = body else {
        if replied {
            return Err(SyncError::Misbehaved(format!(
                "The reply to the body fetch has no body for UID {uid}."
            )));
        }
        return Ok(0);
    };
    let bytes = body.len();
    let skip = |reason| Skipped { uid, reason };
    if bytes > imap.max_message_size {
        synced.skipped.push(skip(SkipReason::TooLarge));
        return Ok(bytes);
    }
    // The routes see this `From`, so it must be a sender's too, whatever the server said in the
    // header prefetch.
    let from = sender(&body);
    let Some(mut email) = InboundEmail::from_mime(body) else {
        synced.skipped.push(skip(SkipReason::NotMime));
        return Ok(bytes);
    };
    if !from_a_sender(&imap.senders, from.as_deref()) {
        return Ok(bytes);
    }

    email.recipients = vec![deliver_to.to_owned()];
    laravel_mailbox::receive(email.with_fetched_from(&imap.account.username))
        .await
        .map_err(SyncError::Handler)?;
    synced.delivered += 1;
    Ok(bytes)
}

/// A `FETCH` response's UID and attributes. One without a UID, such as a flag change the server
/// reports on its own, gives `None`.
pub(crate) fn fetched<'a>(response: &'a Response<'_>) -> Option<(u32, &'a [AttributeValue<'a>])> {
    let Response::Fetch(_, attributes) = response else {
        return None;
    };
    attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::Uid(uid) => Some((*uid, attributes.as_slice())),
        _ => None,
    })
}

/// Sends `command`, hands each untagged response to `each`, and fails unless the tagged reply
/// is `OK`. async-imap's `uid_search` and `uid_fetch` drop that reply, so a `NO [LIMIT]` would
/// read as no messages, and the cursor would move past mail.
pub(crate) async fn command<S>(
    session: &mut Session<S>,
    command: &str,
    account: &ImapAccount,
    mut each: impl FnMut(&Response<'_>),
) -> Result<(), SyncError>
where
    S: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let tag = session
        .run_command(command)
        .await
        .map_err(|error| SyncError::imap(error, account))?;
    loop {
        let response = session
            .read_response()
            .await
            .map_err(|error| SyncError::io(error, account))?
            .ok_or_else(|| SyncError::imap(Error::ConnectionLost, account))?;
        match response.parsed() {
            Response::Done {
                tag: done,
                status,
                outcome,
            } if *done == tag => {
                // async-imap's own format, which `SyncError::imap` reads the RFC 5530 code from.
                let text = format!("code: {:?}, info: {:?}", outcome.code, outcome.information);
                return match status {
                    Status::Ok => Ok(()),
                    Status::No => Err(SyncError::imap(Error::No(text), account)),
                    _ => Err(SyncError::imap(Error::Bad(text), account)),
                };
            }
            response => each(response),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Mutex;

    use laravel::container::Inject;
    use laravel::testing::prelude::*;
    use laravel::time::Timestamp;
    use laravel_mailbox::{InboundEmail, Mailbox, MailboxServiceProvider, Params};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};

    use super::{internal_date, run};
    use crate::connection::Folder;
    use crate::{
        Cursor, Defer, Deferred, Imap, ImapAccount, SkipReason, Skipped, SyncError, Synced,
    };

    /// What the family's handler got: the slug its route matched, and the email.
    #[derive(Default)]
    struct Inbox(Mutex<Vec<(String, InboundEmail)>>);

    fn create() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(|providers| {
                providers.add(MailboxServiceProvider::new(mailboxes));
            })
            .with_services(|app| {
                app.instance(Inbox::default());
            })
            .create()
    }

    fn mailboxes(mailbox: &mut Mailbox) {
        mailbox.to("{slug}@family.test", family);
    }

    async fn family(
        email: InboundEmail,
        Params(slug): Params<String>,
        inbox: Inject<Inbox>,
    ) -> laravel::Result<()> {
        match email.subject.as_deref() {
            Some("Fails") => return Err(laravel::Error::msg("The handler failed.")),
            Some("Defer") => return Err(Defer.into()),
            _ => {}
        }
        inbox.0.lock().unwrap().push((slug, email));
        Ok(())
    }

    /// The subjects the handler got, in order.
    async fn delivered(app: &Application) -> Vec<String> {
        let inbox = app.resolve::<Inbox>().await;
        let inbox = inbox.0.lock().unwrap();
        inbox
            .iter()
            .map(|(_, email)| email.subject.clone().unwrap_or_default())
            .collect()
    }

    /// A message in the fake server's folder.
    struct Message {
        uid: u32,
        from: &'static str,
        /// Its `INTERNALDATE`.
        received: &'static str,
        subject: &'static str,
        /// Extra bytes of body.
        padding: usize,
        /// The `RFC822.SIZE` the server reports, when it lies.
        reported_size: Option<usize>,
    }

    fn message(uid: u32, from: &'static str, received: &'static str) -> Message {
        Message {
            uid,
            from,
            received,
            subject: "",
            padding: 0,
            reported_size: None,
        }
    }

    impl Message {
        fn subject(self, subject: &'static str) -> Self {
            Self { subject, ..self }
        }

        fn padding(self, padding: usize) -> Self {
            Self { padding, ..self }
        }

        fn raw(&self) -> String {
            format!(
                "From: {}\r\nTo: sam@icloud.example\r\nSubject: {}\r\nMessage-ID: <{}@test>\r\n\r\nHello{}\r\n",
                self.from,
                self.subject,
                self.uid,
                "x".repeat(self.padding)
            )
        }

        /// Its reply to a `UID FETCH` of `items`.
        fn fetch(&self, items: &str) -> String {
            let raw = self.raw();
            match items.strip_prefix("BODY.PEEK[]<0.") {
                Some(partial) => {
                    let partial: usize = partial.trim_end_matches('>').parse().unwrap();
                    let body = &raw[..raw.len().min(partial)];
                    let n = body.len();
                    format!(
                        "* {0} FETCH (UID {0} BODY[]<0> {{{n}}}\r\n{body})\r\n",
                        self.uid
                    )
                }
                None => {
                    let header = format!("From: {}\r\n\r\n", self.from);
                    format!(
                        "* {0} FETCH (UID {0} RFC822.SIZE {1} INTERNALDATE \"{2}\" \
                         BODY[HEADER.FIELDS (FROM)] {{{3}}}\r\n{header})\r\n",
                        self.uid,
                        self.reported_size.unwrap_or(raw.len()),
                        self.received,
                        header.len()
                    )
                }
            }
        }
    }

    /// The untagged replies of a server with `messages` to `command`. It searches `FROM` by
    /// substring, as IMAP does, ignores `SINCE`, and `UID n:*` always includes the last message.
    fn untagged(messages: &[Message], command: &str) -> String {
        if let Some(search) = command.strip_prefix("UID SEARCH UID ") {
            let from: u32 = search.split(':').next().unwrap().parse().unwrap();
            let senders: Vec<&str> = search.split('"').skip(1).step_by(2).collect();
            let last = messages.last().map(|message| message.uid);
            let found: Vec<String> = messages
                .iter()
                .filter(|message| message.uid >= from || Some(message.uid) == last)
                .filter(|message| {
                    let header = message.from.to_ascii_lowercase();
                    senders.iter().any(|sender| header.contains(sender))
                })
                .map(|message| message.uid.to_string())
                .collect();
            return format!("* SEARCH {}\r\n", found.join(" "));
        }
        if let Some(fetch) = command.strip_prefix("UID FETCH ") {
            let (set, items) = fetch.split_once(' ').unwrap();
            let uids: Vec<u32> = set.split(',').map(|uid| uid.parse().unwrap()).collect();
            return messages
                .iter()
                .filter(|message| uids.contains(&message.uid))
                .map(|message| message.fetch(items))
                .collect();
        }
        String::new()
    }

    async fn serve(
        stream: DuplexStream,
        messages: Vec<Message>,
        tamper: fn(&str, &str, String) -> String,
    ) -> Vec<String> {
        let (read, mut write) = tokio::io::split(stream);
        let mut lines = BufReader::new(read).lines();
        let mut commands = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let (tag, command) = line.split_once(' ').unwrap();
            let reply = format!("{}{tag} OK Done\r\n", untagged(&messages, command));
            let _ = write
                .write_all(tamper(tag, command, reply).as_bytes())
                .await;
            commands.push(command.to_owned());
        }
        commands
    }

    fn honest(_: &str, _: &str, reply: String) -> String {
        reply
    }

    /// Runs `imap`'s sync on a server with `messages` in `folder`, delivering to
    /// `smith@family.test`. Returns the result and the commands after `LOGIN`.
    async fn sync(
        imap: &Imap<'_>,
        cursor: &mut Cursor,
        folder: Folder,
        messages: Vec<Message>,
        tamper: fn(&str, &str, String) -> String,
    ) -> (Result<Synced, SyncError>, Vec<String>) {
        let (client, server) = duplex(64 * 1024);
        let server = tokio::spawn(serve(server, messages, tamper));
        let mut session = async_imap::Client::new(client)
            .login("sam", "app-password")
            .await
            .map_err(|(error, _)| error)
            .unwrap();

        let result = run(imap, &mut session, &folder, "smith@family.test", cursor).await;
        drop(session);
        let mut commands = server.await.unwrap();
        commands.remove(0);
        (result, commands)
    }

    fn time(time: &str) -> Timestamp {
        time.parse().unwrap()
    }

    fn account() -> ImapAccount {
        ImapAccount::new("imap.example.com", "sam", "app-password")
    }

    /// Connected on 1 December, last checked on the 10th, at UID 3.
    fn cursor() -> Cursor {
        Cursor {
            folder: "INBOX".into(),
            uid_validity: 1,
            next_uid: 3,
            since: time("2026-12-01T00:00:00Z"),
            checked_at: time("2026-12-10T12:00:00Z"),
            recheck_from: 3,
            seen: BTreeSet::new(),
            failing: None,
            deferring: None,
        }
    }

    fn folder(uid_next: u32) -> Folder {
        Folder {
            uid_validity: 1,
            uid_next,
        }
    }

    const NEW: &str = "11-Dec-2026 09:00:00 +0000";

    #[laravel::test(app = create)]
    async fn hands_over_new_mail_from_the_senders_only(app: Application) {
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk", "coach@club.org"]);
        let mut cursor = cursor();
        let messages = vec![
            message(2, "head@westfield.sch.uk", NEW).subject("before the cursor"),
            message(3, "Head <head@westfield.sch.uk>", NEW).subject("head"),
            message(4, "evil@evil-westfield.sch.uk.example", NEW),
            message(5, "\"westfield.sch.uk\" <evil@evil.example>", NEW),
            message(6, "office@mail.westfield.sch.uk", NEW).subject("office"),
            message(7, "head@westfield.sch.uk", "20-Nov-2026 09:00:00 +0000"),
            message(8, "Coach@Club.org", NEW).subject("coach"),
            message(9, "other@unrelated.example", NEW),
        ];

        let (result, commands) = sync(&imap, &mut cursor, folder(10), messages, honest).await;

        let synced = result.unwrap();
        assert_eq!((synced.delivered, synced.more), (3, false));
        assert!(synced.skipped.is_empty());
        assert_eq!(delivered(&app).await, ["head", "office", "coach"]);
        let inbox = app.resolve::<Inbox>().await;
        for (slug, email) in inbox.0.lock().unwrap().iter() {
            assert_eq!(slug, "smith");
            assert_eq!(email.recipients, ["smith@family.test"]);
            assert_eq!(email.fetched_from(), Some("sam"));
        }
        assert_eq!(
            commands,
            [
                r#"UID SEARCH UID 3:* SINCE 30-Nov-2026 OR FROM "westfield.sch.uk" FROM "coach@club.org""#,
                "UID FETCH 3,4,5,6,7,8 (UID RFC822.SIZE INTERNALDATE BODY.PEEK[HEADER.FIELDS (FROM)])",
                "UID FETCH 3 BODY.PEEK[]<0.26214401>",
                "UID FETCH 6 BODY.PEEK[]<0.26214401>",
                "UID FETCH 8 BODY.PEEK[]<0.26214401>",
            ]
        );
        assert_eq!((cursor.uid_validity, cursor.next_uid), (1, 10));
        assert!(cursor.checked_at > time("2026-12-10T12:00:00Z"));
    }

    #[laravel::test(app = create)]
    async fn the_last_message_that_n_star_matches_isnt_new(app: Application) {
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk"]);
        let mut cursor = Cursor {
            next_uid: 5,
            recheck_from: 5,
            ..cursor()
        };
        let messages = vec![message(4, "head@westfield.sch.uk", NEW)];

        let (result, commands) = sync(&imap, &mut cursor, folder(5), messages, honest).await;

        assert_eq!(result.unwrap().delivered, 0);
        assert_eq!(commands.len(), 1, "{commands:?}");
        assert!(delivered(&app).await.is_empty());
        assert_eq!(cursor.next_uid, 5);
    }

    #[laravel::test(app = create)]
    async fn leaves_the_rest_past_max_messages_for_the_next_run(app: Application) {
        let account = account();
        let imap = Imap::new(&account)
            .from(["westfield.sch.uk"])
            .max_messages(2);
        let mut cursor = cursor();
        let messages = || {
            vec![
                message(3, "head@westfield.sch.uk", NEW).subject("3"),
                message(4, "head@westfield.sch.uk", NEW).subject("4"),
                message(5, "head@westfield.sch.uk", NEW).subject("5"),
            ]
        };

        let (result, _) = sync(&imap, &mut cursor, folder(6), messages(), honest).await;

        let synced = result.unwrap();
        assert_eq!((synced.delivered, synced.more), (2, true));
        assert_eq!(cursor.next_uid, 5);
        assert_eq!(cursor.checked_at, time("2026-12-10T12:00:00Z"));

        let (result, commands) = sync(&imap, &mut cursor, folder(6), messages(), honest).await;

        let synced = result.unwrap();
        assert_eq!((synced.delivered, synced.more), (1, false));
        // The first run didn't finish, so the next one searches its mail again, and skips what it
        // already looked at.
        assert!(
            commands[0].starts_with("UID SEARCH UID 3:*"),
            "{commands:?}"
        );
        assert_eq!(delivered(&app).await, ["3", "4", "5"]);
        assert_eq!(cursor.next_uid, 6);
    }

    #[laravel::test(app = create)]
    async fn skips_a_message_over_max_message_size_without_downloading_it(app: Application) {
        let account = account();
        let imap = Imap::new(&account)
            .from(["westfield.sch.uk"])
            .max_message_size(300);
        let mut cursor = cursor();
        let messages = vec![
            message(3, "head@westfield.sch.uk", NEW).padding(1000),
            Message {
                reported_size: Some(100),
                ..message(4, "head@westfield.sch.uk", NEW).padding(1000)
            },
            message(5, "head@westfield.sch.uk", NEW).subject("small"),
        ];

        let (result, commands) = sync(&imap, &mut cursor, folder(6), messages, honest).await;

        let synced = result.unwrap();
        let too_large = |uid| Skipped {
            uid,
            reason: SkipReason::TooLarge,
        };
        assert_eq!(synced.skipped, [too_large(3), too_large(4)]);
        assert_eq!(delivered(&app).await, ["small"]);
        // The body of 3 is never asked for. 4 lied about its size, and the partial fetch stopped
        // a byte past the limit.
        assert_eq!(
            &commands[2..],
            [
                "UID FETCH 4 BODY.PEEK[]<0.301>",
                "UID FETCH 5 BODY.PEEK[]<0.301>"
            ]
        );
        assert_eq!(cursor.next_uid, 6);
    }

    #[laravel::test(app = create)]
    async fn stops_at_max_bytes_and_leaves_the_rest(app: Application) {
        let account = account();
        let imap = Imap::new(&account)
            .from(["westfield.sch.uk"])
            .max_bytes(500);
        let mut cursor = cursor();
        let messages = vec![
            message(3, "head@westfield.sch.uk", NEW)
                .padding(300)
                .subject("3"),
            message(4, "head@westfield.sch.uk", NEW)
                .padding(300)
                .subject("4"),
        ];

        let (result, _) = sync(&imap, &mut cursor, folder(5), messages, honest).await;

        let synced = result.unwrap();
        assert_eq!((synced.delivered, synced.more), (1, true));
        assert_eq!(delivered(&app).await, ["3"]);
        assert_eq!(cursor.next_uid, 4);
    }

    #[laravel::test(app = create)]
    async fn a_body_that_isnt_mime_is_skipped(app: Application) {
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk"]);
        let mut cursor = cursor();
        let messages = vec![message(3, "head@westfield.sch.uk", NEW)];

        let (result, _) = sync(
            &imap,
            &mut cursor,
            folder(4),
            messages,
            |tag, command, reply| {
                if command.contains("BODY.PEEK[]") {
                    format!(
                        "* 3 FETCH (UID 3 BODY[]<0> {{13}}\r\nnot a message)\r\n{tag} OK Done\r\n"
                    )
                } else {
                    reply
                }
            },
        )
        .await;

        let synced = result.unwrap();
        let not_mime = Skipped {
            uid: 3,
            reason: SkipReason::NotMime,
        };
        assert_eq!(synced.skipped, [not_mime]);
        assert!(delivered(&app).await.is_empty());
        assert_eq!(cursor.next_uid, 4);
    }

    #[laravel::test(app = create)]
    async fn a_handler_error_leaves_the_cursor_before_that_message(app: Application) {
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk"]);
        let mut cursor = cursor();
        let messages = || {
            vec![
                message(3, "head@westfield.sch.uk", NEW).subject("first"),
                message(4, "head@westfield.sch.uk", NEW).subject("Fails"),
                message(5, "head@westfield.sch.uk", NEW).subject("third"),
            ]
        };

        let (result, _) = sync(&imap, &mut cursor, folder(6), messages(), honest).await;

        assert!(matches!(result, Err(SyncError::Handler(_))), "{result:?}");
        assert_eq!(delivered(&app).await, ["first"]);
        assert_eq!(cursor.next_uid, 4);

        let (result, commands) = sync(&imap, &mut cursor, folder(6), messages(), honest).await;

        assert!(matches!(result, Err(SyncError::Handler(_))), "{result:?}");
        assert_eq!(
            commands[1],
            "UID FETCH 4,5 (UID RFC822.SIZE INTERNALDATE BODY.PEEK[HEADER.FIELDS (FROM)])"
        );
        assert_eq!(
            commands.last().unwrap(),
            "UID FETCH 4 BODY.PEEK[]<0.26214401>"
        );
        assert_eq!(cursor.next_uid, 4);
    }

    #[laravel::test(app = create)]
    async fn a_no_to_the_search_fails_the_run_and_keeps_the_cursor(app: Application) {
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk"]);
        let mut cursor = cursor();
        let messages = vec![message(3, "head@westfield.sch.uk", NEW)];

        let (result, commands) = sync(
            &imap,
            &mut cursor,
            folder(4),
            messages,
            |tag, command, reply| {
                if command.starts_with("UID SEARCH") {
                    format!("{tag} NO [LIMIT] Too many searches\r\n")
                } else {
                    reply
                }
            },
        )
        .await;

        assert!(
            matches!(result, Err(SyncError::RateLimited(_))),
            "{result:?}"
        );
        assert_eq!(commands.len(), 1);
        assert!(delivered(&app).await.is_empty());
        assert_eq!(cursor, self::cursor());
    }

    #[laravel::test(app = create)]
    async fn a_rebuilt_folder_is_searched_again_from_a_day_before_the_last_run(app: Application) {
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk"]);
        let mut cursor = Cursor {
            next_uid: 5000,
            ..cursor()
        };
        let rebuilt = Folder {
            uid_validity: 2,
            uid_next: 4,
        };
        let messages = vec![
            message(1, "head@westfield.sch.uk", "05-Dec-2026 09:00:00 +0000").subject("old"),
            message(2, "head@westfield.sch.uk", "09-Dec-2026 13:00:00 +0000").subject("overlap"),
            message(3, "head@westfield.sch.uk", NEW).subject("new"),
        ];

        let (result, commands) = sync(&imap, &mut cursor, rebuilt, messages, honest).await;

        assert_eq!(result.unwrap().delivered, 2);
        assert_eq!(delivered(&app).await, ["overlap", "new"]);
        // A day before `checked_at` is 9 December, and `SINCE` starts a day earlier still.
        assert_eq!(
            commands[0],
            r#"UID SEARCH UID 1:* SINCE 8-Dec-2026 FROM "westfield.sch.uk""#
        );
        assert_eq!((cursor.uid_validity, cursor.next_uid), (2, 4));
    }

    #[laravel::test(app = create)]
    async fn ignores_uids_it_didnt_ask_for(app: Application) {
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk"]);
        let mut cursor = cursor();
        let messages = vec![message(3, "head@westfield.sch.uk", NEW).subject("asked")];

        let (result, commands) = sync(
            &imap,
            &mut cursor,
            folder(4),
            messages,
            |_, command, reply| {
                let extra = message(9, "head@westfield.sch.uk", NEW).subject("not asked");
                if command.starts_with("UID SEARCH") {
                    // Below the cursor, and past `UIDNEXT`.
                    reply.replace("* SEARCH 3", "* SEARCH 1 3 99")
                } else if command.contains("HEADER.FIELDS") {
                    format!("{}{reply}", extra.fetch("(UID RFC822.SIZE"))
                } else if command.contains("BODY.PEEK[]") {
                    format!("{}{reply}", extra.fetch("BODY.PEEK[]<0.1000>"))
                } else {
                    reply
                }
            },
        )
        .await;

        assert_eq!(result.unwrap().delivered, 1);
        assert_eq!(delivered(&app).await, ["asked"]);
        assert_eq!(
            commands[1],
            "UID FETCH 3 (UID RFC822.SIZE INTERNALDATE BODY.PEEK[HEADER.FIELDS (FROM)])"
        );
        assert_eq!(cursor.next_uid, 4);
    }

    #[laravel::test(app = create)]
    async fn a_flag_change_after_the_header_prefetch_keeps_the_message(app: Application) {
        // Another client read the message meanwhile. Dovecot reports that after the command's own
        // reply, and a server may include the UID, as it must in a UID command's own replies.
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk"]);
        let mut cursor = cursor();
        let messages = vec![message(3, "head@westfield.sch.uk", NEW).subject("read")];

        let (result, _) = sync(
            &imap,
            &mut cursor,
            folder(4),
            messages,
            |tag, command, reply| {
                if command.contains("HEADER.FIELDS") {
                    let done = format!("{tag} OK Done\r\n");
                    let seen = "* 3 FETCH (UID 3 FLAGS (\\Seen))\r\n";
                    reply.replace(&done, &format!("{seen}{done}"))
                } else {
                    reply
                }
            },
        )
        .await;

        assert_eq!(result.unwrap().delivered, 1);
        assert_eq!(delivered(&app).await, ["read"]);
    }

    #[laravel::test(app = create)]
    async fn a_body_from_another_sender_than_its_header_isnt_handed_over(app: Application) {
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk"]);
        let mut cursor = cursor();
        let messages = vec![message(3, "head@westfield.sch.uk", NEW)];

        let (result, _) = sync(
            &imap,
            &mut cursor,
            folder(4),
            messages,
            |tag, command, reply| {
                if command.contains("BODY.PEEK[]") {
                    let body = "From: evil@evil.example\r\nSubject: Hi\r\n\r\nHi\r\n";
                    let n = body.len();
                    format!("* 3 FETCH (UID 3 BODY[]<0> {{{n}}}\r\n{body})\r\n{tag} OK Done\r\n")
                } else {
                    reply
                }
            },
        )
        .await;

        assert_eq!(result.unwrap().delivered, 0);
        assert!(delivered(&app).await.is_empty());
        assert_eq!(cursor.next_uid, 4);
    }

    #[laravel::test(app = create)]
    async fn a_from_that_parsers_could_read_two_ways_isnt_a_sender(app: Application) {
        // mail-parser reads the last of two `From` fields, and a provider's DMARC check may read
        // the first, which the sender's own domain passes. Two addresses in one are the same.
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk"]);
        let mut cursor = cursor();
        let messages = vec![
            message(3, "evil@evil.example\r\nFrom: head@westfield.sch.uk", NEW),
            message(4, "head@westfield.sch.uk, evil@evil.example", NEW),
            message(5, "school: head@westfield.sch.uk;", NEW),
            message(6, "head@westfield.sch.uk", NEW).subject("one"),
        ];

        let (result, commands) = sync(&imap, &mut cursor, folder(7), messages, honest).await;

        assert_eq!(result.unwrap().delivered, 1);
        assert_eq!(delivered(&app).await, ["one"]);
        assert_eq!(commands.len(), 3, "{commands:?}");
        assert_eq!(cursor.next_uid, 7);
    }

    #[laravel::test(app = create)]
    async fn a_message_the_handler_keeps_failing_is_skipped_after_five_tries(app: Application) {
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk"]);
        let mut cursor = cursor();
        let messages = || {
            vec![
                message(3, "head@westfield.sch.uk", NEW).subject("Fails"),
                message(4, "head@westfield.sch.uk", NEW).subject("next"),
            ]
        };

        for _ in 1..5 {
            let (result, _) = sync(&imap, &mut cursor, folder(5), messages(), honest).await;
            assert!(matches!(result, Err(SyncError::Handler(_))), "{result:?}");
            assert_eq!(cursor.next_uid, 3);
        }
        let (result, _) = sync(&imap, &mut cursor, folder(5), messages(), honest).await;

        let synced = result.unwrap();
        let handler_failed = Skipped {
            uid: 3,
            reason: SkipReason::HandlerFailed,
        };
        assert_eq!(synced.skipped, [handler_failed]);
        assert_eq!(synced.delivered, 1);
        assert_eq!(delivered(&app).await, ["next"]);
        assert_eq!(cursor.next_uid, 5);

        // Once the handler is fixed, the app rewinds the cursor to the skipped message.
        cursor.rewind(3);
        let fixed = vec![
            message(3, "head@westfield.sch.uk", NEW).subject("fixed"),
            message(4, "head@westfield.sch.uk", NEW).subject("next"),
        ];
        let (result, _) = sync(&imap, &mut cursor, folder(5), fixed, honest).await;

        assert_eq!(result.unwrap().delivered, 2);
        assert_eq!(delivered(&app).await, ["next", "fixed", "next"]);
    }

    #[laravel::test(app = create)]
    async fn with_one_try_a_failing_message_is_skipped_at_once(app: Application) {
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk"]).tries(1);
        let mut cursor = cursor();
        let messages = vec![
            message(3, "head@westfield.sch.uk", NEW).subject("Fails"),
            message(4, "head@westfield.sch.uk", NEW).subject("next"),
        ];

        let (result, _) = sync(&imap, &mut cursor, folder(5), messages, honest).await;

        assert_eq!(result.unwrap().skipped[0].reason, SkipReason::HandlerFailed);
        assert_eq!(delivered(&app).await, ["next"]);
    }

    #[laravel::test(app = create)]
    async fn a_deferred_message_stops_the_run_without_counting_a_try(app: Application) {
        // With one try, a deferral counted as a try would skip the message at once. With two
        // messages a run, `more` would be set, and an app that runs again at once would spin.
        let account = account();
        let imap = Imap::new(&account)
            .from(["westfield.sch.uk"])
            .tries(1)
            .max_messages(2);
        let mut cursor = cursor();
        let messages = |second| {
            vec![
                message(3, "head@westfield.sch.uk", NEW).subject("first"),
                message(4, "head@westfield.sch.uk", NEW).subject(second),
                message(5, "head@westfield.sch.uk", NEW).subject("third"),
            ]
        };

        for runs in 1..=3 {
            let (result, commands) =
                sync(&imap, &mut cursor, folder(6), messages("Defer"), honest).await;

            let synced = result.unwrap();
            assert_eq!(synced.deferred, Some(Deferred { uid: 4, runs }));
            assert!(synced.skipped.is_empty());
            assert!(!synced.more);
            assert_eq!(
                commands.last().unwrap(),
                "UID FETCH 4 BODY.PEEK[]<0.26214401>"
            );
            assert_eq!(cursor.next_uid, 4);
            assert_eq!(cursor.checked_at, time("2026-12-10T12:00:00Z"));
        }
        assert_eq!(delivered(&app).await, ["first"]);

        let (result, _) = sync(&imap, &mut cursor, folder(6), messages("second"), honest).await;

        let synced = result.unwrap();
        assert_eq!((synced.delivered, synced.deferred), (2, None));
        assert_eq!(delivered(&app).await, ["first", "second", "third"]);
        assert_eq!((cursor.next_uid, cursor.deferring), (6, None));
    }

    #[laravel::test(app = create)]
    async fn a_message_the_search_missed_is_found_by_the_next_run_and_none_twice(app: Application) {
        // A server's search index may lag behind delivery, so the first search misses 3.
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk"]);
        let mut cursor = cursor();
        let messages = || {
            vec![
                message(3, "head@westfield.sch.uk", NEW).subject("late"),
                message(4, "head@westfield.sch.uk", NEW).subject("found"),
            ]
        };

        let (result, _) = sync(
            &imap,
            &mut cursor,
            folder(5),
            messages(),
            |_, command, reply| {
                if command.starts_with("UID SEARCH") {
                    reply.replace("* SEARCH 3 4", "* SEARCH 4")
                } else {
                    reply
                }
            },
        )
        .await;
        assert_eq!(result.unwrap().delivered, 1);
        let (result, _) = sync(&imap, &mut cursor, folder(5), messages(), honest).await;
        assert_eq!(result.unwrap().delivered, 1);
        let (result, commands) = sync(&imap, &mut cursor, folder(5), messages(), honest).await;

        assert_eq!(result.unwrap().delivered, 0);
        assert_eq!(delivered(&app).await, ["found", "late"]);
        assert!(
            commands[0].starts_with("UID SEARCH UID 5:*"),
            "{commands:?}"
        );
        assert_eq!(cursor.next_uid, 5);
    }

    #[laravel::test(app = create)]
    async fn a_reply_without_its_date_header_or_body_fails_the_run(app: Application) {
        // A reply the parser reads differently would otherwise read as "not from a sender", and
        // the cursor would pass the message for good.
        let account = account();
        let imap = Imap::new(&account).from(["westfield.sch.uk"]);
        let tampers: [fn(&str, &str, String) -> String; 3] = [
            |tag, command, reply| {
                if command.contains("HEADER.FIELDS") {
                    format!(
                        "* 3 FETCH (UID 3 RFC822.SIZE 60 BODY[HEADER.FIELDS (FROM)] {{2}}\r\n\r\n)\r\n{tag} OK Done\r\n"
                    )
                } else {
                    reply
                }
            },
            |tag, command, reply| {
                if command.contains("HEADER.FIELDS") {
                    format!(
                        "* 3 FETCH (UID 3 RFC822.SIZE 60 INTERNALDATE \"11-Dec-2026 09:00:00 +0000\")\r\n{tag} OK Done\r\n"
                    )
                } else {
                    reply
                }
            },
            |tag, command, reply| {
                if command.contains("BODY.PEEK[]") {
                    format!("* 3 FETCH (UID 3 BODY[]<0> NIL)\r\n{tag} OK Done\r\n")
                } else {
                    reply
                }
            },
        ];
        for tampered in tampers {
            let mut cursor = cursor();
            let messages = vec![message(3, "head@westfield.sch.uk", NEW)];

            let (result, _) = sync(&imap, &mut cursor, folder(4), messages, tampered).await;

            assert!(
                matches!(result, Err(SyncError::Misbehaved(_))),
                "{result:?}"
            );
            assert_eq!(cursor.next_uid, 3);
        }
        assert!(delivered(&app).await.is_empty());
    }

    #[tokio::test]
    async fn refuses_before_connecting_without_deliver_to_or_with_another_folders_cursor() {
        let account = account();
        let mut cursor = cursor();

        let missing = Imap::new(&account).from(["westfield.sch.uk"]);
        let other_folder = Imap::new(&account)
            .from(["westfield.sch.uk"])
            .deliver_to("smith@family.test")
            .folder("Archive");
        let bad_sender = Imap::new(&account)
            .from(["\"Head\" <head@westfield.sch.uk>"])
            .deliver_to("smith@family.test");

        for imap in [missing, other_folder] {
            let result = imap.sync(&mut cursor).await;
            assert!(matches!(result, Err(SyncError::Config(_))), "{result:?}");
        }
        let result = bad_sender.sync(&mut cursor).await;
        assert!(matches!(result, Err(SyncError::Invalid(_))), "{result:?}");
        assert_eq!(cursor, self::cursor());
    }

    #[test]
    fn reads_internal_dates() {
        assert_eq!(
            internal_date("17-Jul-1996 02:44:25 -0700"),
            Some(time("1996-07-17T09:44:25Z"))
        );
        assert_eq!(
            internal_date(" 7-Jul-1996 02:44:25 +0000"),
            Some(time("1996-07-07T02:44:25Z"))
        );
        assert_eq!(internal_date("yesterday"), None);
    }
}
