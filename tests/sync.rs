//! The sync engine against the Dovecot that `compose.yaml` starts, through a real mailbox route,
//! and against the hostile server for the fetch replies it didn't ask for.

mod support;

use std::collections::HashSet;
use std::sync::Mutex;

use laravel::Application;
use laravel::container::Inject;
use laravel::time::{SignedDuration, Timestamp};
use laravel_mailbox::{InboundEmail, Mailbox, MailboxServiceProvider, Params};
use laravel_mailbox_sync::{Imap, ImapAccount, SkipReason, SyncError};
use support::hostile::{Hostile, Reply, greeting};
use tokio::sync::{Semaphore, SemaphorePermit};

/// What the family's route got: each email with the slug it matched, and the `Message-ID`s
/// whose first hand-over failed.
#[derive(Default)]
struct Inbox(Mutex<Handled>);

#[derive(Default)]
struct Handled {
    emails: Vec<(String, InboundEmail)>,
    failed: HashSet<String>,
}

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

/// The family's handler. An email whose ID starts with `fails-once` fails the first time.
async fn family(
    email: InboundEmail,
    Params(slug): Params<String>,
    inbox: Inject<Inbox>,
) -> laravel::Result<()> {
    let mut inbox = inbox.0.lock().unwrap();
    let id = email.message_id.clone().unwrap_or_default();
    if id.starts_with("fails-once") && inbox.failed.insert(id) {
        return Err(laravel::Error::msg("The handler failed once."));
    }
    inbox.emails.push((slug, email));
    Ok(())
}

/// The IDs of the emails handed over, in order, from `support::message`'s `<{id}@test>`.
async fn handed_over(app: &Application) -> Vec<String> {
    let inbox = app.resolve::<Inbox>().await;
    let inbox = inbox.0.lock().unwrap();
    inbox
        .emails
        .iter()
        .map(|(_, email)| {
            email
                .message_id
                .as_deref()
                .unwrap_or_default()
                .replace("@test", "")
        })
        .collect()
}

/// Dovecot allows a user 10 connections from one address, and each test holds two: its own
/// session and the crate's.
async fn turn() -> SemaphorePermit<'static> {
    static DOVECOT: Semaphore = Semaphore::const_new(5);
    DOVECOT.acquire().await.unwrap()
}

/// The time frozen at a whole second, as `INTERNALDATE` has.
fn now(app: &Application) -> Timestamp {
    app.freeze_second();
    laravel::now().timestamp()
}

fn hours(hours: i64) -> SignedDuration {
    SignedDuration::from_hours(hours)
}

const SENDERS: [&str; 2] = ["westfield.sch.uk", "coach@club.org"];

/// `folder` of `account`, from the senders, delivered to the Smiths.
fn imap<'a>(account: &'a ImapAccount, folder: &str) -> Imap<'a> {
    support::imap(account)
        .folder(folder)
        .from(SENDERS)
        .deliver_to("smith@family.test")
}

#[laravel::test(app = create)]
async fn hands_new_mail_over_once_and_old_mail_never_without_changing_flags(app: Application) {
    require_dovecot!();
    let _turn = turn().await;
    let now = now(&app);
    let mut session = support::session().await;
    let folder = support::folder(&mut session).await;
    let old = support::message("head@westfield.sch.uk", "before-connecting");
    support::append(&mut session, &folder, old, now - hours(48)).await;
    let account = support::sam();

    let mut cursor = imap(&account, &folder).start().await.unwrap();
    let synced = imap(&account, &folder).sync(&mut cursor).await.unwrap();
    assert_eq!(synced.delivered, 0);

    for (from, id) in [
        ("Head <head@westfield.sch.uk>", "new"),
        ("someone@else.example", "not-a-sender"),
    ] {
        support::append(&mut session, &folder, support::message(from, id), now).await;
    }
    let synced = imap(&account, &folder).sync(&mut cursor).await.unwrap();
    let again = imap(&account, &folder).sync(&mut cursor).await.unwrap();

    assert_eq!((synced.delivered, again.delivered), (1, 0));
    assert_eq!(cursor.next_uid, 4);
    session.select(&folder).await.unwrap();
    assert_eq!(session.search("ALL").await.unwrap().len(), 3);
    assert!(session.search("SEEN").await.unwrap().is_empty());

    assert_eq!(handed_over(&app).await, ["new"]);
    let inbox = app.resolve::<Inbox>().await;
    let (slug, email) = &inbox.0.lock().unwrap().emails[0];
    assert_eq!(slug, "smith");
    assert_eq!(email.recipients, ["smith@family.test"]);
    assert_eq!(email.fetched_from(), Some(support::USER));
}

#[laravel::test(app = create)]
async fn look_alikes_and_display_names_arent_senders(app: Application) {
    require_dovecot!();
    let _turn = turn().await;
    let now = now(&app);
    let mut session = support::session().await;
    let folder = support::folder(&mut session).await;
    let account = support::sam();
    let mut cursor = imap(&account, &folder).start().await.unwrap();

    for (from, id) in [
        ("evil@evil-westfield.sch.uk.example", "look-alike"),
        ("\"westfield.sch.uk\" <evil@evil.example>", "display-name"),
        ("Office <office@mail.westfield.sch.uk>", "subdomain"),
        ("coach@club.org.example", "address-look-alike"),
        // Parsers disagree about which `From` counts, so neither does.
        ("evil@evil.example\r\nFrom: coach@club.org", "two-froms"),
        ("coach@club.org, evil@evil.example", "two-addresses"),
        ("Coach@Club.org", "coach"),
    ] {
        support::append(&mut session, &folder, support::message(from, id), now).await;
    }
    let synced = imap(&account, &folder).sync(&mut cursor).await.unwrap();

    assert_eq!(synced.delivered, 2);
    assert_eq!(handed_over(&app).await, ["subdomain", "coach"]);
    assert_eq!(cursor.next_uid, 8);
}

#[laravel::test(app = create)]
async fn mail_in_the_second_of_connecting_is_handed_over_and_the_second_before_isnt(
    app: Application,
) {
    require_dovecot!();
    let _turn = turn().await;
    // `since` has a fraction of a second, which `INTERNALDATE` doesn't.
    let second = now(&app);
    app.travel_to(second + SignedDuration::from_millis(600));
    let mut session = support::session().await;
    let folder = support::folder(&mut session).await;
    let account = support::sam();
    let mut cursor = imap(&account, &folder).start().await.unwrap();

    // Both arrive after connecting. The one dated the second before is old mail moved in.
    let before = second - SignedDuration::from_secs(1);
    for (received, id) in [(second, "same-second"), (before, "second-before")] {
        let message = support::message("coach@club.org", id);
        support::append(&mut session, &folder, message, received).await;
    }
    let synced = imap(&account, &folder).sync(&mut cursor).await.unwrap();

    assert_eq!(synced.delivered, 1);
    assert_eq!(handed_over(&app).await, ["same-second"]);
}

#[laravel::test(app = create)]
async fn old_mail_moved_into_the_folder_isnt_handed_over(app: Application) {
    require_dovecot!();
    let _turn = turn().await;
    let now = now(&app);
    let mut session = support::session().await;
    let archive = support::folder(&mut session).await;
    let folder = support::folder(&mut session).await;
    // Within the day `SINCE` starts early by, so only the `INTERNALDATE` check keeps it out.
    let old = support::message("head@westfield.sch.uk", "moved");
    support::append(&mut session, &archive, old, now - hours(2)).await;
    let account = support::sam();
    let mut cursor = imap(&account, &folder).start().await.unwrap();

    session.select(&archive).await.unwrap();
    session.copy("1", &folder).await.unwrap();
    let synced = imap(&account, &folder).sync(&mut cursor).await.unwrap();

    assert_eq!(synced.delivered, 0);
    assert!(handed_over(&app).await.is_empty());
    assert_eq!(cursor.next_uid, 2);
}

#[laravel::test(app = create)]
async fn the_rest_past_max_messages_comes_in_the_next_run(app: Application) {
    require_dovecot!();
    let _turn = turn().await;
    let now = now(&app);
    let mut session = support::session().await;
    let folder = support::folder(&mut session).await;
    let account = support::sam();
    let mut cursor = imap(&account, &folder).start().await.unwrap();
    for id in ["first", "second", "third"] {
        let message = support::message("coach@club.org", id);
        support::append(&mut session, &folder, message, now).await;
    }

    let first = imap(&account, &folder)
        .max_messages(2)
        .sync(&mut cursor)
        .await
        .unwrap();
    let second = imap(&account, &folder)
        .max_messages(2)
        .sync(&mut cursor)
        .await
        .unwrap();

    assert_eq!((first.delivered, first.more), (2, true));
    assert_eq!((second.delivered, second.more), (1, false));
    assert_eq!(handed_over(&app).await, ["first", "second", "third"]);
}

#[laravel::test(app = create)]
async fn a_message_over_max_message_size_is_skipped_without_downloading_it(app: Application) {
    require_dovecot!();
    let _turn = turn().await;
    let now = now(&app);
    let mut session = support::session().await;
    let folder = support::folder(&mut session).await;
    let account = support::sam();
    let mut cursor = imap(&account, &folder).start().await.unwrap();
    let mut large = support::message("coach@club.org", "large");
    large.push_str(&format!("{}\r\n", "x".repeat(78)).repeat(40_000));
    support::append(&mut session, &folder, large, now).await;
    let small = support::message("coach@club.org", "small");
    support::append(&mut session, &folder, small, now).await;

    // With no bytes to spare for messages, the run has 1 MiB for the protocol: downloading even
    // the partial 2 MiB of the large one would fail it as `Misbehaved`.
    let synced = imap(&account, &folder)
        .max_message_size(2 * 1024 * 1024)
        .max_bytes(0)
        .sync(&mut cursor)
        .await
        .unwrap();

    assert_eq!(synced.skipped.len(), 1);
    assert_eq!(synced.skipped[0].uid, 1);
    assert_eq!(synced.skipped[0].reason, SkipReason::TooLarge);
    assert_eq!(handed_over(&app).await, ["small"]);
}

#[laravel::test(app = create)]
async fn a_rebuilt_folder_loses_nothing(app: Application) {
    require_dovecot!();
    let _turn = turn().await;
    let now = now(&app);
    let mut session = support::session().await;
    let folder = support::folder(&mut session).await;
    let account = support::sam();
    let mut cursor = imap(&account, &folder).start().await.unwrap();
    for id in ["a", "b"] {
        let message = support::message("coach@club.org", id);
        support::append(&mut session, &folder, message, now).await;
    }
    imap(&account, &folder).sync(&mut cursor).await.unwrap();
    let before = cursor.uid_validity;

    // Dovecot gives the folder a new `UIDVALIDITY`, and the mail new UIDs from 1.
    session.delete(&folder).await.unwrap();
    session.create(&folder).await.unwrap();
    for id in ["a", "b", "c"] {
        let message = support::message("coach@club.org", id);
        support::append(&mut session, &folder, message, now).await;
    }
    let synced = imap(&account, &folder).sync(&mut cursor).await.unwrap();

    assert_ne!(cursor.uid_validity, before);
    assert_eq!(cursor.next_uid, 4);
    // `a` and `b` again, which the handler dedupes by `Message-ID`, and `c`.
    assert_eq!(synced.delivered, 3);
    assert_eq!(handed_over(&app).await, ["a", "b", "a", "b", "c"]);
}

#[laravel::test(app = create)]
async fn a_handler_error_hands_the_message_over_again_in_the_next_run(app: Application) {
    require_dovecot!();
    let _turn = turn().await;
    let now = now(&app);
    let mut session = support::session().await;
    let folder = support::folder(&mut session).await;
    let account = support::sam();
    let mut cursor = imap(&account, &folder).start().await.unwrap();
    for id in ["first", "fails-once", "third"] {
        let message = support::message("coach@club.org", id);
        support::append(&mut session, &folder, message, now).await;
    }

    let error = imap(&account, &folder).sync(&mut cursor).await.unwrap_err();
    assert!(matches!(error, SyncError::Handler(_)), "{error:?}");
    assert_eq!(handed_over(&app).await, ["first"]);
    assert_eq!(cursor.next_uid, 2);

    let synced = imap(&account, &folder).sync(&mut cursor).await.unwrap();

    assert_eq!(synced.delivered, 2);
    assert_eq!(handed_over(&app).await, ["first", "fails-once", "third"]);
    assert_eq!(cursor.next_uid, 4);
}

/// A hostile server's reply to each command of a sync, with fetch replies for UIDs the crate
/// didn't ask for: 2 is below the cursor, and 99 is past `UIDNEXT`.
fn unasked(tag: &str, command: &str) -> Reply {
    let fetch = |uid: u32, items: &str| {
        let from = "From: coach@club.org\r\n";
        let body = format!("{from}Message-ID: <{uid}@test>\r\nSubject: Hi\r\n\r\nHi\r\n");
        let (data, item) = if items.contains("HEADER.FIELDS") {
            (format!("{from}\r\n"), "BODY[HEADER.FIELDS (FROM)]")
        } else {
            (body, "BODY[]<0>")
        };
        format!(
            "* {uid} FETCH (UID {uid} RFC822.SIZE 60 INTERNALDATE \"01-Jan-2100 00:00:00 +0000\" \
             {item} {{{}}}\r\n{data})\r\n",
            data.len()
        )
    };
    let untagged = if command.starts_with("EXAMINE") {
        "* 3 EXISTS\r\n* OK [UIDVALIDITY 7] Ok\r\n* OK [UIDNEXT 4] Ok\r\n".into()
    } else if command.starts_with("UID SEARCH") {
        "* SEARCH 2 3 99\r\n".into()
    } else if let Some(items) = command.strip_prefix("UID FETCH 3 ") {
        [2, 3, 99].map(|uid| fetch(uid, items)).concat()
    } else {
        String::new()
    };
    Reply::Send(format!("{untagged}{tag} OK Done\r\n"))
}

#[laravel::test(app = create)]
async fn fetch_replies_for_uids_it_didnt_ask_for_are_ignored(app: Application) {
    let server = Hostile::start(greeting(), unasked).await;
    let account = server.account("localhost");
    let imap = support::imap(&account)
        .from(SENDERS)
        .deliver_to("smith@family.test");
    let mut cursor = imap.start().await.unwrap();
    cursor.next_uid = 3;

    let synced = imap.sync(&mut cursor).await.unwrap();

    assert_eq!(synced.delivered, 1);
    assert_eq!(handed_over(&app).await, ["3"]);
    assert_eq!(cursor.next_uid, 4);
    let commands = server.commands();
    assert!(
        commands.contains(&"UID FETCH 3 BODY.PEEK[]<0.26214401>".to_owned()),
        "{commands:?}"
    );
    assert!(!commands.iter().any(|command| command.contains("FETCH 2")));
}

#[cfg(feature = "testing")]
#[laravel::test(app = create)]
async fn the_testing_helpers_put_mail_in_and_read_its_flags(app: Application) {
    use laravel_mailbox_sync::testing;

    require_dovecot!();
    let _turn = turn().await;
    let now = now(&app);
    let account = support::sam();
    let folder = format!("testing-{}", Timestamp::now().as_nanosecond());
    let imap = imap(&account, &folder);
    testing::create_folder(&imap).await.unwrap();
    // A second time, as a rerun against the same Dovecot would.
    testing::create_folder(&imap).await.unwrap();
    let old = support::message("coach@club.org", "before-connecting");
    testing::append(&imap, old, now - hours(48)).await.unwrap();
    let mut cursor = imap.start().await.unwrap();

    testing::append(&imap, support::message("coach@club.org", "new"), now)
        .await
        .unwrap();
    let synced = imap.sync(&mut cursor).await.unwrap();

    assert_eq!(synced.delivered, 1);
    assert_eq!(handed_over(&app).await, ["new"]);
    let flags = testing::flags(&imap).await.unwrap();
    assert_eq!(
        flags.iter().map(|(uid, _)| *uid).collect::<Vec<_>>(),
        [1, 2]
    );
    assert!(
        flags
            .iter()
            .all(|(_, flags)| !flags.iter().any(|flag| flag == "\\Seen"))
    );
}
