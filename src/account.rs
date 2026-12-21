use std::fmt;

/// Where to log in: an IMAP server on port 993, with implicit TLS, and its username and
/// password, which is usually an app password.
///
/// Its `Debug` hides the password, and it has no `Serialize`, so it can't end up in a JSON
/// response or a job's payload by accident. Store the host, the username and the encrypted
/// password in your own model, and build the account in the job.
#[derive(Clone)]
pub struct ImapAccount {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) username: String,
    pub(crate) password: String,
}

impl ImapAccount {
    /// The account on `host`, such as `imap.mail.me.com`, on port 993.
    pub fn new(
        host: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            host: host.into(),
            port: 993,
            username: username.into(),
            password: password.into(),
        }
    }

    /// Another port, still with implicit TLS: STARTTLS isn't supported.
    #[must_use]
    pub fn port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// The host it logs in to.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The username it logs in with.
    pub fn username(&self) -> &str {
        &self.username
    }
}

impl fmt::Debug for ImapAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImapAccount")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &"[redacted]")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::ImapAccount;

    #[test]
    fn debug_hides_the_password() {
        let account = ImapAccount::new("imap.mail.me.com", "sam", "hunter2-app").port(1993);

        let debug = format!("{account:?}");

        assert!(debug.contains("imap.mail.me.com") && debug.contains("1993"));
        assert!(!debug.contains("hunter2"));
    }
}
