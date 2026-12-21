use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

/// How far a mailbox has been read. Store it in your model, as a `db::Json<Cursor>` column, and
/// hand it to each [`Imap::sync`](crate::Imap::sync).
///
/// [`Imap::start`](crate::Imap::start) makes the first one, at the folder's next message, so
/// nothing received before connecting is ever fetched.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Cursor {
    /// The folder, such as `INBOX`.
    pub folder: String,
    /// The folder's `UIDVALIDITY`. When it changes, the folder was rebuilt and the old UIDs mean
    /// nothing.
    pub uid_validity: u32,
    /// The UID of the next message to look at.
    pub next_uid: u32,
    /// When the mailbox was connected. Nothing received earlier is fetched.
    pub since: Timestamp,
    /// When a run last finished, with no candidates left.
    pub checked_at: Timestamp,
}
