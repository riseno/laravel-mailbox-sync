//! Helpers for your app's tests against a real IMAP server, such as Dovecot in Docker: make a
//! folder, put mail in it as if it had arrived at a time, and read the flags afterwards. They log
//! in as the builder's account, to the builder's folder, with its `.trust` roots and
//! `.allow_private_network()`. Behind the `testing` feature.

use async_imap::error::Error;
use async_imap::imap_proto::AttributeValue;
use laravel::time::Timestamp;

use crate::{Imap, SyncError, connection, sync};

/// Creates the builder's folder, so a test can have one of its own, or leaves it as it is when
/// an earlier run made it.
pub async fn create_folder(imap: &Imap<'_>) -> Result<(), SyncError> {
    imap.within_timeout(async {
        let mut session = connection::open(imap).await?;
        let created = session.create(&imap.folder).await;
        let _ = session.logout().await;
        match created {
            Err(Error::No(text)) if text.to_ascii_uppercase().contains("[ALREADYEXISTS]") => Ok(()),
            created => created.map_err(|error| SyncError::imap(error, imap.account)),
        }
    })
    .await
}

/// Puts `message`, a whole MIME message with CRLF line ends, in the builder's folder with
/// `received` as its `INTERNALDATE`, as if it had arrived then. Mail from before
/// [`start`](Imap::start) moved in from another folder looks like this too: a new UID, and its old
/// date.
pub async fn append(
    imap: &Imap<'_>,
    message: impl AsRef<[u8]>,
    received: Timestamp,
) -> Result<(), SyncError> {
    let date = received.strftime("\"%d-%b-%Y %H:%M:%S +0000\"").to_string();
    imap.within_timeout(async {
        let mut session = connection::open(imap).await?;
        let appended = session
            .append(&imap.folder, None, Some(&date), message)
            .await;
        let _ = session.logout().await;
        appended.map_err(|error| SyncError::imap(error, imap.account))
    })
    .await
}

/// Each message's UID and flags in the builder's folder, in UID order, such as
/// `(1, ["\\Recent"])`. A sync never adds `\Seen`.
pub async fn flags(imap: &Imap<'_>) -> Result<Vec<(u32, Vec<String>)>, SyncError> {
    imap.within_timeout(async {
        let mut session = connection::open(imap).await?;
        connection::examine(&mut session, &imap.folder, imap.account).await?;
        let mut flags = Vec::new();
        sync::command(
            &mut session,
            "UID FETCH 1:* (UID FLAGS)",
            imap.account,
            |response| {
                if let Some((uid, attributes)) = sync::fetched(response) {
                    for attribute in attributes {
                        if let AttributeValue::Flags(list) = attribute {
                            flags.push((uid, list.iter().map(ToString::to_string).collect()));
                        }
                    }
                }
            },
        )
        .await?;
        let _ = session.logout().await;
        flags.sort();
        Ok(flags)
    })
    .await
}
