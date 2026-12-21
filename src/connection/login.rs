use async_imap::imap_proto::{Capability, Response, ResponseCode, Status};
use async_imap::types::UnsolicitedResponse;
use async_imap::{Authenticator, Client, Session};
use tokio::io::{AsyncRead, AsyncWrite};

use super::guard::Guarded;
use crate::error::server_text;
use crate::{ImapAccount, SyncError};

/// async-imap 0.12 logs every command it sends at trace level, `LOGIN user password` included,
/// and laravel-rust forwards `log` into its log channels. So the crate doesn't connect while
/// that trace is on.
///
/// laravel-rust's bridge answers `log_enabled!` by level alone, so with it, any channel at
/// `trace` refuses, whatever the target. The check never misses the trace that would log the
/// password, and the target is where async-imap logs it.
pub(super) fn refuse_when_traced() -> Result<(), SyncError> {
    if log::log_enabled!(target: "async_imap::imap_stream", log::Level::Trace) {
        return Err(SyncError::Config(
            "Trace logging is on, and async-imap would log the password. Set LOG_LEVEL to debug \
             or lower to sync mailboxes."
                .into(),
        ));
    }
    Ok(())
}

/// Reads the greeting and logs in: with `LOGIN`, or with `AUTHENTICATE PLAIN` when the server
/// advertises `LOGINDISABLED`.
pub(super) async fn login<S>(
    stream: Guarded<S>,
    account: &ImapAccount,
) -> Result<Session<Guarded<S>>, SyncError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut client = Client::new(stream);
    let capabilities = match greeting(&mut client, account).await? {
        Some(capabilities) => capabilities,
        None => capability(&mut client, account).await?,
    };
    let has = |name: &str| capabilities.iter().any(|capability| capability == name);

    let session = if !has("LOGINDISABLED") {
        client.login(&account.username, &account.password).await
    } else if has("AUTH=PLAIN") {
        client.authenticate("PLAIN", Plain(account)).await
    } else {
        return Err(SyncError::Invalid(
            "The IMAP server allows neither LOGIN nor AUTHENTICATE PLAIN.".into(),
        ));
    };

    session.map_err(|(error, _)| SyncError::imap_with(error, account, SyncError::AuthFailed))
}

/// The capabilities in the greeting's `[CAPABILITY ..]`, if it has them.
async fn greeting<S: AsyncRead + AsyncWrite + Unpin + Send>(
    client: &mut Client<Guarded<S>>,
    account: &ImapAccount,
) -> Result<Option<Vec<String>>, SyncError> {
    let greeting = client
        .read_response()
        .await
        .map_err(|error| SyncError::io(error, account))?
        .ok_or_else(|| {
            SyncError::Unreachable("The server closed the connection before its greeting.".into())
        })?;

    match greeting.parsed() {
        Response::Data {
            status: Status::Ok,
            outcome,
        } => Ok(match &outcome.code {
            Some(ResponseCode::Capabilities(capabilities)) => Some(names(capabilities)),
            _ => None,
        }),
        Response::Data {
            status: Status::Bye,
            outcome,
        } => Err(SyncError::bye(server_text(
            outcome.information.as_deref().unwrap_or_default(),
            account,
        ))),
        _ => Err(SyncError::Misbehaved(
            "The server's greeting isn't `* OK`.".into(),
        )),
    }
}

/// The server's answer to `CAPABILITY`.
async fn capability<S: AsyncRead + AsyncWrite + Unpin + Send>(
    client: &mut Client<Guarded<S>>,
    account: &ImapAccount,
) -> Result<Vec<String>, SyncError> {
    let (sender, receiver) = async_channel::bounded(16);
    client
        .run_command_and_check_ok("CAPABILITY", Some(sender))
        .await
        .map_err(|error| SyncError::imap(error, account))?;

    let mut capabilities = Vec::new();
    while let Ok(response) = receiver.try_recv() {
        if let UnsolicitedResponse::Other(response) = response
            && let Response::Capabilities(list) = response.parsed()
        {
            capabilities.extend(names(list));
        }
    }
    Ok(capabilities)
}

/// Capabilities as uppercase names, such as `AUTH=PLAIN`.
fn names(capabilities: &[Capability<'_>]) -> Vec<String> {
    capabilities
        .iter()
        .map(|capability| match capability {
            Capability::Imap4rev1 => "IMAP4REV1".into(),
            Capability::Auth(mechanism) => format!("AUTH={}", mechanism.to_ascii_uppercase()),
            Capability::Atom(name) => name.to_ascii_uppercase(),
        })
        .collect()
}

/// SASL PLAIN (RFC 4616): no authorization identity, then the username and the password.
struct Plain<'a>(&'a ImapAccount);

impl Authenticator for Plain<'_> {
    type Response = String;

    fn process(&mut self, _challenge: &[u8]) -> String {
        format!("\0{}\0{}", self.0.username, self.0.password)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};

    use super::login;
    use crate::connection::guard::{Guarded, Limits};
    use crate::{ImapAccount, SyncError};

    /// Logs in as `sam` to a server that greets with `greeting` and answers each command with
    /// `reply(tag, command)`, and returns the commands it got.
    async fn log_in(
        greeting: &'static str,
        reply: fn(&str, &str) -> String,
    ) -> (Result<(), SyncError>, Vec<String>) {
        let (client, server) = duplex(4096);
        let server = tokio::spawn(serve(server, greeting, reply));
        let limits = Limits {
            response: 64 * 1024,
            total: 1024 * 1024,
        };
        let stream = Guarded::new(client, limits, Duration::from_secs(5));

        let account = ImapAccount::new("imap.example.com", "sam", "hunter2");
        let result = login(stream, &account).await.map(drop);
        (result, server.await.unwrap())
    }

    async fn serve(
        server: DuplexStream,
        greeting: &str,
        reply: fn(&str, &str) -> String,
    ) -> Vec<String> {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        write.write_all(greeting.as_bytes()).await.unwrap();

        let mut commands = Vec::new();
        let mut tag = String::new();
        while let Ok(Some(line)) = lines.next_line().await {
            // A SASL response has no tag: it answers the last command.
            let command = match line.split_once(' ') {
                Some((first, command)) => {
                    tag = first.to_owned();
                    command.to_owned()
                }
                None => line,
            };
            let _ = write.write_all(reply(&tag, &command).as_bytes()).await;
            commands.push(command);
        }
        commands
    }

    #[tokio::test]
    async fn logs_in_with_login() {
        let (result, commands) = log_in("* OK [CAPABILITY IMAP4rev1] Hi\r\n", |tag, _| {
            format!("{tag} OK Logged in\r\n")
        })
        .await;

        assert!(result.is_ok(), "{result:?}");
        assert_eq!(commands, [r#"LOGIN "sam" "hunter2""#]);
    }

    #[tokio::test]
    async fn authenticates_with_plain_under_logindisabled() {
        let (result, commands) = log_in("* OK Hi\r\n", |tag, command| match command {
            "CAPABILITY" => {
                format!("* CAPABILITY IMAP4rev1 LOGINDISABLED AUTH=PLAIN\r\n{tag} OK Done\r\n")
            }
            "AUTHENTICATE PLAIN" => "+ \r\n".into(),
            _ => format!("{tag} OK Logged in\r\n"),
        })
        .await;

        assert!(result.is_ok(), "{result:?}");
        // The test's `\0sam\0hunter2`, in base64.
        let plain = "AHNhbQBodW50ZXIy"; // gitleaks:allow
        assert_eq!(commands, ["CAPABILITY", "AUTHENTICATE PLAIN", plain]);
    }

    #[tokio::test]
    async fn a_refused_login_is_auth_failed_and_redacted() {
        let (result, commands) = log_in("* OK [CAPABILITY IMAP4rev1] Hi\r\n", |tag, _| {
            format!("{tag} NO [AUTHENTICATIONFAILED] hunter2 is wrong for sam\r\n")
        })
        .await;

        let error = result.unwrap_err();
        assert!(matches!(error, SyncError::AuthFailed(_)), "{error:?}");
        assert!(!format!("{error} {error:?}").contains("hunter2"), "{error}");
        assert_eq!(commands.len(), 1);
    }

    #[tokio::test]
    async fn a_bye_greeting_with_unavailable_is_rate_limited() {
        let (result, commands) = log_in("* BYE [UNAVAILABLE] Busy\r\n", |_, _| String::new()).await;

        assert!(
            matches!(result, Err(SyncError::RateLimited(_))),
            "{result:?}"
        );
        assert!(commands.is_empty());
    }
}
