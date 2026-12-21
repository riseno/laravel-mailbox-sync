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
    /// The message the handler [deferred](Defer), which stopped the run before it. `more` isn't
    /// set with it, so the next scheduled run tries it again.
    pub deferred: Option<Deferred>,
}

/// A message from one of your senders that wasn't handed over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Skipped {
    /// Its UID in the cursor's folder.
    pub uid: u32,
    pub reason: SkipReason,
}

/// A message the handler deferred.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Deferred {
    /// Its UID in the cursor's folder.
    pub uid: u32,
    /// How many runs in a row deferred it, this one included. A deferral that never ends shows
    /// as a count that keeps growing, so alert on it.
    pub runs: u32,
}

/// Return it from a mailbox route's handler, as `Err(Defer.into())`, to leave the message for a
/// later run without counting a try, such as when an hourly intake limit is spent.
///
/// The run stops there, with the cursor before the message, and returns
/// [`Synced::deferred`]. The messages after it wait too, so none is handed over before it. A
/// queued route has already taken the message, so only a route that runs at once can defer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Defer;

impl std::fmt::Display for Defer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The handler deferred the message.")
    }
}

impl std::error::Error for Defer {}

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
