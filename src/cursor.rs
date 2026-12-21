use std::collections::BTreeSet;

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
    /// Nothing received earlier is fetched. It's when the mailbox was connected, and moves to a
    /// day before the last run that finished when the folder is rebuilt.
    pub since: Timestamp,
    /// When a run last finished, with no candidates left.
    pub checked_at: Timestamp,
    /// Where the next run's search starts. A search index may lag behind delivery, so each run
    /// searches the last finished run's new mail again.
    pub(crate) recheck_from: u32,
    /// The UIDs from `recheck_from` on that a run already looked at, so searching them again
    /// doesn't hand them over twice.
    pub(crate) seen: BTreeSet<u32>,
    /// The message whose hand-over failed, and in how many runs in a row.
    pub(crate) failing: Option<(u32, u32)>,
    /// The message the handler deferred, and in how many runs in a row. 0.1.0's cursors have
    /// none, which serde reads as `None`.
    pub(crate) deferring: Option<(u32, u32)>,
}

impl Cursor {
    /// Hands over the messages from `uid` on again in the next run, such as one skipped as
    /// [`HandlerFailed`](crate::SkipReason::HandlerFailed) once its handler is fixed. The ones
    /// after it come again too, so the handler's `Message-ID` dedupe drops those.
    pub fn rewind(&mut self, uid: u32) {
        self.next_uid = self.next_uid.min(uid);
        self.recheck_from = self.recheck_from.min(uid);
        self.seen.retain(|&seen| seen < uid);
        self.failing = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_saved_by_0_1_0_still_loads() {
        let cursor = Cursor {
            folder: "INBOX".into(),
            uid_validity: 1,
            next_uid: 3,
            since: "2026-12-01T00:00:00Z".parse().unwrap(),
            checked_at: "2026-12-10T12:00:00Z".parse().unwrap(),
            recheck_from: 3,
            seen: BTreeSet::from([4]),
            failing: Some((3, 2)),
            deferring: None,
        };
        let mut saved = serde_json::to_value(&cursor).unwrap();
        saved.as_object_mut().unwrap().remove("deferring").unwrap();

        assert_eq!(serde_json::from_value::<Cursor>(saved).unwrap(), cursor);
    }
}
