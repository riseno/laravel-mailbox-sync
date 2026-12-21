//! Fetches mail from IMAP mailboxes in Laravel Rust, and hands each message to laravel-mailbox's
//! routes, as a webhook would.
//!
//! An [`ImapAccount`] says where to log in, on port 993 with implicit TLS. [`Imap::start`] tests
//! it and returns the first [`Cursor`], at the folder's next message, so nothing received before
//! connecting is ever fetched. Each [`Imap::sync`] then fetches the new mail from the
//! [`Sender`]s you chose, hands it over, and moves the cursor past each message. Store the cursor
//! and the account in your own model, with the password encrypted. A [`SyncError`] says whether
//! to pause the mailbox or try again later.
//!
//! The crate treats the server as hostile: it refuses hosts on private networks, verifies
//! certificates, caps every response and the bytes per run, and keeps the password out of its
//! errors and logs.

mod account;
mod connection;
mod cursor;
mod error;
mod imap;
mod sender;
mod sync;
mod synced;

pub use account::ImapAccount;
pub use cursor::Cursor;
pub use error::SyncError;
pub use imap::Imap;
pub use sender::Sender;
pub use synced::{SkipReason, Skipped, Synced};
