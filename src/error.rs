use std::{fmt, io};

use crate::ImapAccount;

/// Why a run stopped. [`is_permanent`](Self::is_permanent) says whether to pause the mailbox
/// until the user changes something, or to try again later.
///
/// Server text in an error is cut to 200 characters, with the username and password replaced by
/// `[redacted]`: a hostile server knows the password, since it was sent to it, and could echo it
/// back.
#[derive(Debug)]
#[non_exhaustive]
pub enum SyncError {
    /// The server refused the login. Pause the mailbox without retrying, since repeated bad
    /// logins can lock the account, and ask for a new app password.
    AuthFailed(String),
    /// The server's certificate doesn't verify, or the TLS handshake failed.
    Tls(String),
    /// The host resolves to a loopback, private or reserved address.
    Refused(String),
    /// The folder doesn't exist.
    FolderMissing(String),
    /// DNS, the connection or a read timed out or failed, or the server closed the connection.
    /// Back off.
    Unreachable(String),
    /// The server is limiting the account (RFC 5530's `LIMIT`, `UNAVAILABLE` or `INUSE`). Back
    /// off for longer.
    RateLimited(String),
    /// The server sent more than the limits allow, or a response that doesn't parse. Back off.
    Misbehaved(String),
    /// The mailbox handler returned an error. The cursor stays before that message, and the next
    /// run hands it over again.
    Handler(laravel::Error),
    /// The input can't work, such as a string in `from` that isn't a [`Sender`](crate::Sender),
    /// or trace logging that would log the password. Nothing was sent.
    Config(String),
}

impl SyncError {
    /// Whether the error stays until the user changes something: `AuthFailed`, `Tls`, `Refused`,
    /// `FolderMissing` and `Config`.
    pub fn is_permanent(&self) -> bool {
        matches!(
            self,
            Self::AuthFailed(_)
                | Self::Tls(_)
                | Self::Refused(_)
                | Self::FolderMissing(_)
                | Self::Config(_)
        )
    }

    /// async-imap's error, with the server's text redacted. A `NO` is mapped by its RFC 5530
    /// code, and is `Misbehaved` without one.
    pub(crate) fn imap(error: async_imap::error::Error, account: &ImapAccount) -> Self {
        Self::imap_with(error, account, Self::Misbehaved)
    }

    /// As [`imap`](Self::imap), with a `NO` that has no code as `uncoded`, such as a failed
    /// login for a `NO` to `LOGIN`.
    pub(crate) fn imap_with(
        error: async_imap::error::Error,
        account: &ImapAccount,
        uncoded: fn(String) -> Self,
    ) -> Self {
        use async_imap::error::Error;

        match error {
            Error::Io(error) => Self::io(error, account),
            Error::No(text) => {
                let text = server_text(&text, account);
                match code(&text) {
                    Some(Code::RateLimit) => Self::RateLimited(text),
                    Some(Code::Nonexistent) => Self::FolderMissing(text),
                    Some(Code::Auth) => Self::AuthFailed(text),
                    None => uncoded(text),
                }
            }
            Error::ConnectionLost => Self::Unreachable("The server closed the connection.".into()),
            Error::Validate(_) => Self::Config(
                "The username, the password or the folder has a line break, which IMAP can't send."
                    .into(),
            ),
            other => Self::Misbehaved(server_text(&other.to_string(), account)),
        }
    }

    /// An error from the stream. The guard reports what the server sent as `InvalidData`, a read
    /// timeout as `TimedOut`, and a connection the server closed after a `BYE` as
    /// `ConnectionAborted`, with the `BYE`'s text.
    pub(crate) fn io(error: io::Error, account: &ImapAccount) -> Self {
        let text = server_text(&error.to_string(), account);
        match error.kind() {
            // async-imap reports a response it can't parse as `Other`.
            io::ErrorKind::InvalidData | io::ErrorKind::Other => Self::Misbehaved(text),
            io::ErrorKind::ConnectionAborted => Self::bye(text),
            _ => Self::Unreachable(text),
        }
    }

    /// The server said `BYE`, with `text` already redacted.
    pub(crate) fn bye(text: String) -> Self {
        match code(&text) {
            Some(Code::RateLimit) => Self::RateLimited(text),
            _ => Self::Unreachable(text),
        }
    }
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AuthFailed(text) => write!(f, "The IMAP server refused the login: {text}"),
            Self::Tls(text) => write!(f, "The IMAP server's TLS failed: {text}"),
            Self::Refused(text) | Self::Config(text) => f.write_str(text),
            Self::FolderMissing(text) => write!(f, "The folder doesn't exist: {text}"),
            Self::Unreachable(text) => write!(f, "The IMAP server can't be reached: {text}"),
            Self::RateLimited(text) => {
                write!(f, "The IMAP server is limiting the account: {text}")
            }
            Self::Misbehaved(text) => write!(f, "The IMAP server misbehaved: {text}"),
            Self::Handler(error) => write!(f, "The mailbox handler failed: {error}"),
        }
    }
}

impl std::error::Error for SyncError {}

/// The RFC 5530 response codes that decide an error.
enum Code {
    RateLimit,
    Nonexistent,
    Auth,
}

/// imap-proto doesn't parse RFC 5530's codes, so they stay at the start of the text, as in
/// `[LIMIT] Too many connections`.
fn code(text: &str) -> Option<Code> {
    let text = text.to_ascii_uppercase();
    let has = |codes: &[&str]| codes.iter().any(|code| text.contains(code));

    if has(&["[LIMIT]", "[UNAVAILABLE]", "[INUSE]"]) {
        Some(Code::RateLimit)
    } else if has(&["[NONEXISTENT]"]) {
        Some(Code::Nonexistent)
    } else if has(&[
        "[AUTHENTICATIONFAILED]",
        "[AUTHORIZATIONFAILED]",
        "[EXPIRED]",
        "[CONTACTADMIN]",
        "[PRIVACYREQUIRED]",
    ]) {
        Some(Code::Auth)
    } else {
        None
    }
}

/// The server's `text`, safe to show and log: the password and the username replaced, also as
/// `LOGIN` quotes them, with a `\` before each `\` and `"`, which a server that echoes the command
/// sends back, and as `Debug` escapes each of those (async-imap formats a `NO`'s text with
/// `Debug`). Then control characters dropped, and cut to 200 characters. The password goes first,
/// so a username that contains it can't leave part of it.
pub(crate) fn server_text(text: &str, account: &ImapAccount) -> String {
    let mut text = text.to_owned();
    for secret in [&account.password, &account.username] {
        let quoted = secret.replace('\\', r"\\").replace('"', r#"\""#);
        let mut forms = Vec::new();
        for form in [secret.clone(), quoted] {
            let debug = format!("{form:?}");
            forms.push(debug[1..debug.len() - 1].to_owned());
            forms.push(form);
        }
        // The longest first, so a shorter form can't cut a longer one and leave part of it.
        forms.sort_by_key(|form| std::cmp::Reverse(form.len()));
        for form in &forms {
            text = redact(&text, form);
        }
    }
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(200)
        .collect()
}

/// `text` with each `secret` in it, whatever its ASCII case, replaced by `[redacted]`.
fn redact(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_owned();
    }
    // ASCII lowercasing keeps every byte offset.
    let lowercase = text.to_ascii_lowercase();
    let mut redacted = String::with_capacity(text.len());
    let mut rest = 0;
    for (start, _) in lowercase.match_indices(&secret.to_ascii_lowercase()) {
        redacted.push_str(&text[rest..start]);
        redacted.push_str("[redacted]");
        rest = start + secret.len();
    }
    redacted.push_str(&text[rest..]);
    redacted
}

#[cfg(test)]
mod tests {
    use std::io;

    use async_imap::error::Error;

    use super::{SyncError, server_text};
    use crate::ImapAccount;

    fn account() -> ImapAccount {
        ImapAccount::new("imap.example.com", "Sam@Example.com", "pa\"ss-word")
    }

    #[test]
    fn server_text_redacts_an_echoed_password_and_username() {
        let echoed = r#"code: None, info: Some("[AUTHENTICATIONFAILED] bad pa\"ss-word for sam@example.com")"#;

        let text = server_text(echoed, &account());

        assert!(!text.contains("ss-word") && !text.to_lowercase().contains("sam@"));
        assert!(text.contains("[AUTHENTICATIONFAILED] bad [redacted] for [redacted]"));
        assert_eq!(server_text(&"x".repeat(500), &account()).len(), 200);
        assert_eq!(server_text("a\r\nb", &account()), "a  b");
    }

    #[test]
    fn a_no_is_mapped_by_its_rfc_5530_code() {
        let no = |text: &str| SyncError::imap(Error::No(text.into()), &account());

        assert!(matches!(no("[LIMIT] Too many"), SyncError::RateLimited(_)));
        assert!(matches!(
            no("[UNAVAILABLE] Later"),
            SyncError::RateLimited(_)
        ));
        assert!(matches!(no("[INUSE] Busy"), SyncError::RateLimited(_)));
        assert!(matches!(
            no("[NONEXISTENT] No folder"),
            SyncError::FolderMissing(_)
        ));
        assert!(matches!(
            no("[AUTHENTICATIONFAILED] No"),
            SyncError::AuthFailed(_)
        ));
        assert!(matches!(no("Something else"), SyncError::Misbehaved(_)));

        let login = |error| SyncError::imap_with(error, &account(), SyncError::AuthFailed);
        assert!(matches!(
            login(Error::No("Invalid credentials".into())),
            SyncError::AuthFailed(_)
        ));
        assert!(matches!(
            login(Error::No("[UNAVAILABLE] Later".into())),
            SyncError::RateLimited(_)
        ));
        let guarded = io::Error::new(io::ErrorKind::InvalidData, "over the limit");
        assert!(matches!(
            login(Error::Io(guarded)),
            SyncError::Misbehaved(_)
        ));
    }

    #[test]
    fn display_and_debug_never_show_the_password() {
        let error = SyncError::imap_with(
            Error::No("pa\"ss-word is wrong".into()),
            &account(),
            SyncError::AuthFailed,
        );

        for shown in [error.to_string(), format!("{error:?}")] {
            assert!(!shown.contains("ss-word"), "{shown}");
        }
        assert!(error.is_permanent());
    }
}
