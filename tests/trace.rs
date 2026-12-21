//! With trace logging on, async-imap would log `LOGIN user password`, so the crate doesn't
//! connect. It's a test binary of its own, since the logger is the process's.

mod support;

use laravel::Application;
use laravel_mailbox_sync::SyncError;
use support::hostile::{Hostile, greeting, logged_in};

fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LOG_LEVEL", "async_imap=trace")
        .create()
}

#[laravel::test(app = app)]
async fn trace_logging_refuses_to_log_in(app: Application) {
    let _logging = app.init_logging().unwrap();
    let server = Hostile::start(greeting(), logged_in).await;
    let account = server.account("localhost");

    let error = support::imap(&account).start().await.unwrap_err();

    assert!(
        matches!(error, SyncError::Config(ref text) if text.contains("Trace logging")),
        "{error:?}"
    );
    // The deploy's mistake, not the user's: it mustn't pause every mailbox.
    assert!(!error.is_permanent());
    assert_eq!(server.connections(), 0);
}
