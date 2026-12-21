//! The test application, the Dovecot at `DOVECOT_TEST_PORT` with helpers to put mail in it, and
//! the hostile server.

#![allow(dead_code, reason = "each test file uses some of these")]

pub mod hostile;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_imap::Session;
use laravel::Application;
use laravel::time::Timestamp;
use laravel_mailbox_sync::{Imap, ImapAccount};
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, ServerName};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// The test CA, which signs the `localhost` certificate that Dovecot and the hostile server
/// present. `tests/fixtures/make-test-certificates.sh` makes both.
pub const CA: &str = include_str!("../fixtures/test-only-ca.pem");

/// The user in `tests/dovecot/users`.
pub const USER: &str = "sam";
pub const PASSWORD: &str = "test-only-password";

/// An application to run `start` and `sync` in, since they read `laravel::now()`.
pub fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .create()
}

/// Returns from the test unless `DOVECOT_TEST_PORT` names a Dovecot to run it against.
#[macro_export]
macro_rules! require_dovecot {
    () => {
        if support::dovecot_port().is_none() {
            eprintln!("skipped: run `docker compose up` and set DOVECOT_TEST_PORT");
            return;
        }
    };
}

/// The IMAPS port of the Dovecot that `compose.yaml` starts, or `None` to skip the tests that need
/// it. CI must name one.
pub fn dovecot_port() -> Option<u16> {
    let port = std::env::var("DOVECOT_TEST_PORT").ok();
    assert!(
        port.is_some() || std::env::var_os("CI").is_none(),
        "CI runs the Dovecot tests, so it must set DOVECOT_TEST_PORT"
    );

    port.map(|port| port.parse().expect("DOVECOT_TEST_PORT is a port"))
}

/// `user` on the test Dovecot, with `password`.
pub fn dovecot(user: &str, password: &str) -> ImapAccount {
    let port = dovecot_port().expect("DOVECOT_TEST_PORT is set");
    ImapAccount::new("localhost", user, password).port(port)
}

/// The user in `tests/dovecot/users`, with the right password.
pub fn sam() -> ImapAccount {
    dovecot(USER, PASSWORD)
}

/// The builder for a test server: on loopback, with the test CA.
pub fn imap(account: &ImapAccount) -> Imap<'_> {
    Imap::new(account).trust(CA).allow_private_network()
}

/// A session of [`sam`]'s own on Dovecot, apart from the crate, to set up mail with: `append`,
/// `create`, `delete`, or `fetch` to look at flags.
pub async fn session() -> Session<TlsStream<TcpStream>> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(CertificateDer::pem_slice_iter(CA.as_bytes()).flatten());
    let config = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();

    let tcp = TcpStream::connect(("localhost", dovecot_port().unwrap()))
        .await
        .unwrap();
    let name = ServerName::try_from("localhost").unwrap();
    let tls = TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .unwrap();

    let mut client = async_imap::Client::new(tls);
    client.read_response().await.unwrap().expect("a greeting");
    client
        .login(USER, PASSWORD)
        .await
        .map_err(|(error, _)| error)
        .unwrap()
}

/// Creates a folder no other test uses, and returns its name.
pub async fn folder(session: &mut Session<TlsStream<TcpStream>>) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!(
        "test-{}-{}",
        Timestamp::now().as_nanosecond(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    session.create(&name).await.unwrap();
    name
}

/// Puts `message`, a whole MIME message with CRLF line ends, in `folder` with `received` as its
/// `INTERNALDATE`, as if it had arrived then. A message moved in from another folder keeps its
/// old date too.
pub async fn append(
    session: &mut Session<TlsStream<TcpStream>>,
    folder: &str,
    message: impl AsRef<[u8]>,
    received: Timestamp,
) {
    let date = received.strftime("\"%d-%b-%Y %H:%M:%S +0000\"").to_string();
    session
        .append(folder, None, Some(&date), message)
        .await
        .unwrap();
}

/// A message from `from`, such as `Coach <coach@club.org>`, with `<{id}@test>` as its
/// `Message-ID`.
pub fn message(from: &str, id: &str) -> String {
    format!(
        "From: {from}\r\nTo: sam@example.com\r\nSubject: Message {id}\r\n\
         Message-ID: <{id}@test>\r\nDate: Mon, 21 Dec 2026 09:00:00 +0000\r\n\
         Content-Type: text/plain\r\n\r\nHello from {id}.\r\n"
    )
}

pub const MIB: usize = 1024 * 1024;

/// The process's peak resident memory, in bytes.
#[cfg(target_os = "linux")]
pub fn peak_memory() -> usize {
    // Not getrusage: Linux keeps `ru_maxrss` across exec, so it would start at cargo's own peak.
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let kib = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.trim().strip_suffix(" kB"))
        .expect("/proc/self/status has VmHWM");
    kib.parse::<usize>().unwrap() * 1024
}

/// The process's peak resident memory, in bytes.
#[cfg(target_os = "macos")]
pub fn peak_memory() -> usize {
    // SAFETY: getrusage only writes the struct it's given.
    let usage = unsafe {
        let mut usage = std::mem::zeroed::<libc::rusage>();
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, &mut usage), 0);
        usage
    };
    // In bytes, on macOS.
    usize::try_from(usage.ru_maxrss).unwrap()
}
