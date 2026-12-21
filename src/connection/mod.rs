//! The connection: the host checked against private networks, TLS with the platform's
//! verifier, the guarded stream, and the login.

mod guard;
mod login;
mod resolve;
mod tls;

use std::net::SocketAddr;
use std::time::Duration;

use rustls_pki_types::ServerName;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::client::TlsStream;

use self::guard::{Guarded, Limits};
use crate::{Imap, ImapAccount, SyncError};

/// A logged-in session, over the guarded TLS stream.
pub(crate) type Session = async_imap::Session<Guarded<TlsStream<TcpStream>>>;

/// For the DNS lookup, and then for each address the host resolves to.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the server may stay silent while a response is due.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Room for the protocol around a message of `max_message_size`, and around a run's `max_bytes`.
const RESPONSE_OVERHEAD: usize = 64 * 1024;
const RUN_OVERHEAD: usize = 1024 * 1024;

/// Connects to the account's host on an address that isn't private, unless the builder allows
/// it, and logs in.
pub(crate) async fn open(imap: &Imap<'_>) -> Result<Session, SyncError> {
    login::refuse_when_traced()?;
    let account = imap.account;
    let config = tls::config(&imap.roots)?;
    let name = ServerName::try_from(account.host.clone())
        .map_err(|_| SyncError::Invalid(format!("`{}` isn't a host name.", account.host)))?;

    let addresses =
        resolve::resolve(&account.host, account.port, imap.allow_private_network).await?;
    let tcp = connect(&addresses).await?;
    let stream = tls::handshake(config, name, tcp).await?;
    let limits = Limits {
        response: imap.max_message_size.saturating_add(RESPONSE_OVERHEAD),
        total: imap.max_bytes.saturating_add(RUN_OVERHEAD),
    };

    login::login(Guarded::new(stream, limits, READ_TIMEOUT), account).await
}

/// The first address that accepts the connection.
async fn connect(addresses: &[SocketAddr]) -> Result<TcpStream, SyncError> {
    let mut failure = String::from("The host has no addresses.");
    for address in addresses {
        match timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(error)) => failure = format!("Connecting to {address} failed: {error}"),
            Err(_) => failure = format!("Connecting to {address} timed out."),
        }
    }
    Err(SyncError::Unreachable(failure))
}

/// A folder's `UIDVALIDITY` and `UIDNEXT`.
pub(crate) struct Folder {
    pub uid_validity: u32,
    pub uid_next: u32,
}

/// `EXAMINE`s `folder`, read-only, with `STATUS` for a server whose `EXAMINE` gives no
/// `UIDNEXT`.
pub(crate) async fn examine(
    session: &mut Session,
    folder: &str,
    account: &ImapAccount,
) -> Result<Folder, SyncError> {
    // A `NO` without a code too: older servers say only "Mailbox doesn't exist".
    let mailbox = session
        .examine(folder)
        .await
        .map_err(|error| SyncError::imap_with(error, account, SyncError::FolderMissing))?;
    let uid_next = match mailbox.uid_next {
        Some(uid_next) => Some(uid_next),
        None => {
            session
                .status(folder, "(UIDNEXT)")
                .await
                .map_err(|error| SyncError::imap(error, account))?
                .uid_next
        }
    };

    match (mailbox.uid_validity, uid_next) {
        (Some(uid_validity), Some(uid_next)) => Ok(Folder {
            uid_validity,
            uid_next,
        }),
        _ => Err(SyncError::Misbehaved(
            "The folder has no UIDVALIDITY or UIDNEXT.".into(),
        )),
    }
}
