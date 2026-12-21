/// What an [`Imap::sync`](crate::Imap::sync) run did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Synced {
    /// How many messages were handed to the mailbox routes.
    pub delivered: usize,
    /// The messages from your senders that weren't handed over, and why.
    pub skipped: Vec<Skipped>,
    /// Whether messages were left for the next run, past `max_messages` or `max_bytes`.
    pub more: bool,
}

/// A message from one of your senders that wasn't handed over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Skipped {
    /// Its UID in the cursor's folder.
    pub uid: u32,
    pub reason: SkipReason,
}

/// Why a message wasn't handed over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SkipReason {
    /// It's over `max_message_size`, so its body was never downloaded.
    TooLarge,
    /// Its body doesn't parse as a MIME message.
    NotMime,
    /// The handler failed on it in [`tries`](crate::Imap::tries) runs. The earlier ones returned
    /// [`SyncError::Handler`](crate::SyncError::Handler) with its error.
    HandlerFailed,
}
