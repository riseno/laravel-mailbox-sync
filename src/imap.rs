use std::collections::BTreeSet;
use std::time::Duration;

use crate::connection::Folder;
use crate::{Cursor, ImapAccount, Sender, SyncError, Synced, connection, sync};

/// Reads one folder of an [`ImapAccount`]: [`start`](Self::start) when the user connects it, then
/// [`sync`](Self::sync) on a schedule.
///
/// ```no_run
/// # use laravel_mailbox_sync::{Imap, ImapAccount};
/// # async fn example(mut cursor: laravel_mailbox_sync::Cursor) -> Result<(), laravel_mailbox_sync::SyncError> {
/// let account = ImapAccount::new("imap.mail.me.com", "sam", "app-password");
/// let synced = Imap::new(&account)
///     .from(["westfield.sch.uk", "coach@westfieldswimclub.co.uk"])
///     .deliver_to("smith@housebell.app")
///     .sync(&mut cursor)
///     .await?;
/// # Ok(())
/// # }
/// ```
#[must_use]
pub struct Imap<'a> {
    pub(crate) account: &'a ImapAccount,
    pub(crate) folder: String,
    pub(crate) senders: Vec<Sender>,
    pub(crate) invalid_sender: bool,
    pub(crate) deliver_to: Option<String>,
    pub(crate) max_messages: usize,
    pub(crate) max_message_size: usize,
    pub(crate) max_bytes: usize,
    pub(crate) tries: u32,
    pub(crate) timeout: Duration,
    pub(crate) roots: Vec<Vec<u8>>,
    pub(crate) allow_private_network: bool,
}

impl<'a> Imap<'a> {
    /// Reads `INBOX`, with at most 20 messages, 25 MiB a message and 100 MiB a run, for two
    /// minutes a run, and 5 tries for each message.
    pub fn new(account: &'a ImapAccount) -> Self {
        Self {
            account,
            folder: "INBOX".into(),
            senders: Vec::new(),
            invalid_sender: false,
            deliver_to: None,
            max_messages: 20,
            max_message_size: 25 * 1024 * 1024,
            max_bytes: 100 * 1024 * 1024,
            tries: 5,
            timeout: Duration::from_secs(120),
            roots: Vec::new(),
            allow_private_network: false,
        }
    }

    /// Reads another folder. Only the one folder is read, never Junk or Spam.
    pub fn folder(mut self, folder: impl Into<String>) -> Self {
        self.folder = folder.into();
        self
    }

    /// The senders whose mail is fetched: [`Sender`]s, or strings that parse as one, such as
    /// `westfield.sch.uk` or `coach@club.org`. A string that doesn't makes `sync` return
    /// [`SyncError::Invalid`] before connecting.
    pub fn from<I>(mut self, senders: I) -> Self
    where
        I: IntoIterator,
        I::Item: ToString,
    {
        for sender in senders {
            match Sender::parse(&sender.to_string()) {
                Some(sender) => self.senders.push(sender),
                None => self.invalid_sender = true,
            }
        }
        self
    }

    /// The envelope recipient each message is handed over with, which your mailbox's `to` routes
    /// match, as for a forwarded email. Without it, `sync` returns [`SyncError::Config`] before
    /// connecting.
    pub fn deliver_to(mut self, address: impl Into<String>) -> Self {
        self.deliver_to = Some(address.into());
        self
    }

    /// The most messages a run hands over. The rest wait for the next run.
    pub fn max_messages(mut self, max: usize) -> Self {
        self.max_messages = max;
        self
    }

    /// The largest message, in bytes, that is downloaded. A larger one is skipped.
    pub fn max_message_size(mut self, bytes: usize) -> Self {
        self.max_message_size = bytes;
        self
    }

    /// The most bytes of messages a run downloads. The messages past it wait for the next run,
    /// and a server that sends more than this, plus 1 MiB for the protocol, fails the run as
    /// [`SyncError::Misbehaved`].
    pub fn max_bytes(mut self, bytes: usize) -> Self {
        self.max_bytes = bytes;
        self
    }

    /// How many runs try to hand a message over, 5 by default, as a job's `tries`. Each run whose
    /// handler fails on it returns [`SyncError::Handler`], with the cursor still before it, and
    /// the last one skips it as [`SkipReason::HandlerFailed`](crate::SkipReason::HandlerFailed)
    /// and carries on, so one message the handler can't take doesn't hold up the rest.
    /// [`Cursor::rewind`] hands it over again. A handler that returns [`Defer`](crate::Defer)
    /// doesn't use a try.
    pub fn tries(mut self, tries: u32) -> Self {
        self.tries = tries.max(1);
        self
    }

    /// How long a whole run may take.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Trusts a root certificate, in PEM, as well as the platform's, for a server with a private
    /// CA and for tests. Certificates are always checked.
    pub fn trust(mut self, pem: impl AsRef<[u8]>) -> Self {
        self.roots.push(pem.as_ref().to_vec());
        self
    }

    /// Lets the host resolve to a loopback, private or reserved address, for tests and
    /// self-hosted servers. Never use it with a host a user typed.
    pub fn allow_private_network(mut self) -> Self {
        self.allow_private_network = true;
        self
    }

    /// Logs in, `EXAMINE`s the folder and logs out, and returns a cursor at its next message, so
    /// only mail received from now on is fetched. Use it to test the account when the user
    /// connects it.
    pub async fn start(&self) -> Result<Cursor, SyncError> {
        let folder = self.examine().await?;
        let now = laravel::now().timestamp();
        Ok(Cursor {
            folder: self.folder.clone(),
            uid_validity: folder.uid_validity,
            next_uid: folder.uid_next,
            since: now,
            checked_at: now,
            recheck_from: folder.uid_next,
            seen: BTreeSet::new(),
            failing: None,
            deferring: None,
        })
    }

    /// Logs in, `EXAMINE`s the folder and logs out, as [`start`](Self::start) does, without a
    /// cursor. Use it to test a new app password for a paused mailbox, and keep its old cursor,
    /// so the mail that came meanwhile is still fetched.
    pub async fn check(&self) -> Result<(), SyncError> {
        self.examine().await.map(drop)
    }

    async fn examine(&self) -> Result<Folder, SyncError> {
        self.within_timeout(async {
            let mut session = connection::open(self).await?;
            let folder = connection::examine(&mut session, &self.folder, self.account).await?;
            let _ = session.logout().await;
            Ok(folder)
        })
        .await
    }

    /// Fetches the new mail from the senders, hands each message to the mailbox routes, with
    /// [`deliver_to`](Self::deliver_to) as its envelope recipient and the username as its
    /// `fetched_from`, and moves `cursor` past it. After an error, save the cursor anyway: it has
    /// moved past each message handed over, and stays before one whose handler failed.
    ///
    /// The folder is `EXAMINE`d and every fetch is `BODY.PEEK`, so no flag changes. Only the
    /// `From` headers of the search's matches, and the bodies of exact matches, are downloaded.
    /// It needs the application context, as `receive` does.
    pub async fn sync(&self, cursor: &mut Cursor) -> Result<Synced, SyncError> {
        if self.invalid_sender {
            return Err(SyncError::Invalid(
                "A sender in `from` isn't a domain or an email address.".into(),
            ));
        }
        let Some(deliver_to) = &self.deliver_to else {
            return Err(SyncError::Config(
                "Set `deliver_to`, the address the mailbox routes match.".into(),
            ));
        };
        if cursor.folder != self.folder {
            return Err(SyncError::Config(
                "The cursor is for another folder. Make one for this folder with `start`.".into(),
            ));
        }

        self.within_timeout(async {
            let mut session = connection::open(self).await?;
            let folder = connection::examine(&mut session, &self.folder, self.account).await?;
            let synced = sync::run(self, &mut session, &folder, deliver_to, cursor).await?;
            let _ = session.logout().await;
            Ok(synced)
        })
        .await
    }

    /// `work`, cut off after the run's timeout.
    pub(crate) async fn within_timeout<T>(
        &self,
        work: impl Future<Output = Result<T, SyncError>>,
    ) -> Result<T, SyncError> {
        tokio::time::timeout(self.timeout, work)
            .await
            .unwrap_or_else(|_| {
                Err(SyncError::Unreachable(
                    "The run took longer than its timeout.".into(),
                ))
            })
    }
}
