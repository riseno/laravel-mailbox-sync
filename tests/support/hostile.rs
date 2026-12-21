//! A hostile IMAP server: TLS on 127.0.0.1 with the `localhost` certificate, which greets each
//! connection and then answers each command from a script.

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel_mailbox_sync::ImapAccount;
use rustls::ServerConfig;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

const CERTIFICATE: &str = include_str!("../fixtures/test-only-localhost.pem");
const KEY: &str = include_str!("../fixtures/test-only-localhost.key");

/// A greeting with only `IMAP4rev1` in its capabilities, so the client logs in with `LOGIN`.
pub const GREETING: &str = "* OK [CAPABILITY IMAP4rev1] Hostile ready\r\n";

/// What the server sends, as a greeting or as the answer to a command.
#[derive(Clone)]
pub enum Reply {
    /// These bytes.
    Send(String),
    /// The first bytes, then the second ones again and again until the client hangs up.
    Endless(String, String),
    /// These bytes one at a time, this far apart.
    Drip(String, Duration),
    /// `line(0)`, `line(1)` and so on until it gives `None`, each made as it's sent, for a reply
    /// too big to keep.
    Lines(Arc<dyn Fn(usize) -> Option<String> + Send + Sync>),
}

pub fn greeting() -> Reply {
    Reply::Send(GREETING.into())
}

/// A script that says `OK` to every command.
pub fn logged_in(tag: &str, _: &str) -> Reply {
    Reply::Send(format!("{tag} OK Logged in\r\n"))
}

/// Answers a command, given its tag and the command without it.
type Script = Arc<dyn Fn(&str, &str) -> Reply + Send + Sync>;

pub struct Hostile {
    pub port: u16,
    connections: Arc<AtomicUsize>,
    commands: Arc<Mutex<Vec<String>>>,
}

impl Hostile {
    /// Listens on a free port, greets each connection with `greeting`, and answers each command
    /// with `script(tag, command)`.
    pub async fn start(
        greeting: Reply,
        script: impl Fn(&str, &str) -> Reply + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hostile = Self {
            port: listener.local_addr().unwrap().port(),
            connections: Arc::default(),
            commands: Arc::default(),
        };

        let acceptor = TlsAcceptor::from(config());
        let script: Script = Arc::new(script);
        let connections = hostile.connections.clone();
        let commands = hostile.commands.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                connections.fetch_add(1, Ordering::SeqCst);
                let (acceptor, greeting) = (acceptor.clone(), greeting.clone());
                tokio::spawn(serve(
                    tcp,
                    acceptor,
                    greeting,
                    script.clone(),
                    commands.clone(),
                ));
            }
        });
        hostile
    }

    /// An account on this server, reached as `host`.
    pub fn account(&self, host: &str) -> ImapAccount {
        ImapAccount::new(host, "sam", "test-only-password").port(self.port)
    }

    /// How many connections the server accepted.
    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// The commands it got, without their tags, such as `LOGIN "sam" "password"`.
    pub fn commands(&self) -> Vec<String> {
        self.commands.lock().unwrap().clone()
    }
}

fn config() -> Arc<ServerConfig> {
    let certificates = CertificateDer::pem_slice_iter(CERTIFICATE.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_slice(KEY.as_bytes()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .unwrap();
    Arc::new(config)
}

/// One connection, until the client hangs up or a write fails.
async fn serve(
    tcp: TcpStream,
    acceptor: TlsAcceptor,
    greeting: Reply,
    script: Script,
    commands: Arc<Mutex<Vec<String>>>,
) {
    // A client that rejects the certificate hangs up here.
    let Ok(tls) = acceptor.accept(tcp).await else {
        return;
    };
    let (read, mut write) = tokio::io::split(tls);
    if send(&mut write, greeting).await.is_err() {
        return;
    }

    let mut lines = BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let (tag, command) = line.split_once(' ').unwrap_or(("", &line));
        commands.lock().unwrap().push(command.to_owned());
        if send(&mut write, script(tag, command)).await.is_err() {
            return;
        }
    }
}

async fn send(write: &mut (impl AsyncWrite + Unpin), reply: Reply) -> io::Result<()> {
    match reply {
        Reply::Send(bytes) => write.write_all(bytes.as_bytes()).await?,
        Reply::Endless(first, again) => {
            write.write_all(first.as_bytes()).await?;
            loop {
                write.write_all(again.as_bytes()).await?;
            }
        }
        Reply::Lines(line) => {
            for line in (0..).map_while(|i| line(i)) {
                write.write_all(line.as_bytes()).await?;
            }
        }
        Reply::Drip(bytes, gap) => {
            for byte in bytes.as_bytes() {
                write.write_all(&[*byte]).await?;
                write.flush().await?;
                tokio::time::sleep(gap).await;
            }
        }
    }
    write.flush().await
}
