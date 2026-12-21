//! A server that echoes the password in its `NO` gets `[redacted]` in the error and in the
//! application's log, after one attempt. It's a test binary of its own, since the logger is the
//! process's.

mod support;

use std::path::PathBuf;

use laravel::Application;
use laravel_mailbox_sync::{ImapAccount, SyncError};
use support::hostile::{Hostile, Reply, greeting};

/// Where the `daily` channel writes.
fn logs() -> PathBuf {
    std::env::temp_dir().join(format!("laravel-mailbox-sync-logs-{}", std::process::id()))
}

fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LOG_CHANNEL", "daily")
        .with_env("LOG_LEVEL", "debug")
        .with_config(|config, _| config.logging.path = logs())
        .create()
}

#[laravel::test(app = app)]
async fn an_echoed_password_is_redacted_after_one_attempt(app: Application) {
    let logging = app.init_logging().unwrap();
    // It sends the command back, password and all, in the quotes and escapes LOGIN put it in.
    let server = Hostile::start(greeting(), |tag, command| {
        Reply::Send(format!("{tag} NO [AUTHENTICATIONFAILED] {command}\r\n"))
    })
    .await;
    let account = ImapAccount::new("localhost", "Sam@Example.com", r#"test-only-"hunter\2"#)
        .port(server.port);

    let error = support::imap(&account).start().await.unwrap_err();
    // As an app's job would.
    log::error!("The mailbox sync failed: {error}");
    drop(logging);
    let logged: String = std::fs::read_dir(logs())
        .unwrap()
        .map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap())
        .collect();
    std::fs::remove_dir_all(logs()).unwrap();

    assert!(matches!(error, SyncError::AuthFailed(_)), "{error:?}");
    for shown in [error.to_string(), format!("{error:?}"), logged] {
        assert!(shown.contains("[redacted]"), "{shown}");
        let lowercase = shown.to_lowercase();
        assert!(
            !lowercase.contains("hunter") && !lowercase.contains("sam@"),
            "{shown}"
        );
    }
    assert_eq!(server.connections(), 1);
    assert_eq!(
        server.commands(),
        [r#"LOGIN "Sam@Example.com" "test-only-\"hunter\\2""#]
    );
}
