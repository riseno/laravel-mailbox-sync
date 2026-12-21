use std::time::Duration;

use crate::connection;
use crate::{Cursor, ImapAccount, Sender, SyncError, Synced};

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
    pub(crate) timeout: Duration,
    pub(crate) roots: Vec<Vec<u8>>,
    pub(crate) allow_private_network: bool,
}

impl<'a> Imap<'a> {
    /// Reads `INBOX`, with at most 20 messages, 25 MiB a message and 100 MiB a run, for two
    /// minutes a run.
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
    /// [`SyncError::Config`] before connecting.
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
    /// match, as for a forwarded email.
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

    /// The most bytes a run downloads, plus 1 MiB for the protocol.
    pub fn max_bytes(mut self, bytes: usize) -> Self {
        self.max_bytes = bytes;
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
        self.within_timeout(async {
            let mut session = connection::open(self).await?;
            let folder = connection::examine(&mut session, &self.folder, self.account).await?;
            let _ = session.logout().await;

            let now = laravel::now().timestamp();
            Ok(Cursor {
                folder: self.folder.clone(),
                uid_validity: folder.uid_validity,
                next_uid: folder.uid_next,
                since: now,
                checked_at: now,
            })
        })
        .await
    }

    /// Fetches the new mail from the senders, hands each message to the mailbox routes, and moves
    /// `cursor` past it. After an error, save the cursor anyway: it has moved past each message
    /// handed over.
    pub async fn sync(&self, cursor: &mut Cursor) -> Result<Synced, SyncError> {
        if self.invalid_sender {
            return Err(SyncError::Config(
                "A sender in `from` isn't a domain or an email address.".into(),
            ));
        }
        let _ = cursor;
        // TODO(P1): the sync engine, plan §2.2, under `self.within_timeout`: `connection::open`,
        // `connection::examine`, the search, the header prefetch with `Sender::matches`, the body
        // fetch and the hand-off through `laravel_mailbox::receive`, moving the cursor.
        todo!("the sync engine (P1)")
    }

    /// `work`, cut off after the run's timeout.
    async fn within_timeout<T>(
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
