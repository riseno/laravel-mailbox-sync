//! What a hostile server can do to a connection, from the scripted server in `support::hostile`.

mod support;

use std::time::Duration;

use laravel_mailbox_sync::{Imap, SyncError};
use support::hostile::{GREETING, Hostile, Reply, greeting, logged_in};

#[laravel::test(app = support::app)]
async fn endless_ok_lines_hit_the_run_byte_limit() {
    let server = Hostile::start(greeting(), |_, _| {
        Reply::Endless(String::new(), "* OK Still here\r\n".into())
    })
    .await;
    let account = server.account("localhost");

    // A run's limit is `max_bytes` plus 1 MiB for the protocol.
    let error = support::imap(&account)
        .max_bytes(0)
        .timeout(Duration::from_secs(10))
        .start()
        .await
        .unwrap_err();

    assert!(
        matches!(error, SyncError::Misbehaved(ref text) if text.contains("byte limit")),
        "{error:?}"
    );
}

#[laravel::test(app = support::app)]
async fn a_byte_every_29_seconds_hits_the_run_timeout() {
    // Each byte comes just inside the 30 s read timeout.
    let drip = Reply::Drip(GREETING.into(), Duration::from_secs(29));
    let server = Hostile::start(drip, logged_in).await;
    let account = server.account("localhost");

    let imap = support::imap(&account).timeout(Duration::from_secs(3));
    let result = tokio::time::timeout(Duration::from_secs(20), imap.start())
        .await
        .expect("the run's timeout ends it");

    assert!(
        matches!(result, Err(SyncError::Unreachable(ref text)) if text.contains("timeout")),
        "{result:?}"
    );
}

#[laravel::test(app = support::app)]
async fn a_deeply_nested_bodystructure_is_refused_without_overflowing_the_stack() {
    // imap-proto parses a `BODYSTRUCTURE` by recursing into each `(`. A thousand of them
    // overflowed a 2 MiB stack, which aborts the whole process, before any login.
    let deep = format!("* 1 FETCH (BODYSTRUCTURE {}\r\n", "(".repeat(100_000));
    let server = Hostile::start(Reply::Send(deep), logged_in).await;
    let account = server.account("localhost");

    let error = support::imap(&account).start().await.unwrap_err();

    assert!(matches!(error, SyncError::Misbehaved(_)), "{error:?}");
    assert!(server.commands().is_empty());
}

#[laravel::test(app = support::app)]
async fn an_smtp_server_on_the_port_is_misbehaved_and_a_422() {
    // SMTPS on 465 also speaks TLS from the first byte, so only its greeting tells it apart.
    let smtp = Reply::Send("220 smtp.example.com ESMTP ready\r\n".into());
    let server = Hostile::start(smtp, logged_in).await;
    let account = server.account("localhost");

    let error = support::imap(&account).start().await.unwrap_err();

    assert!(matches!(error, SyncError::Misbehaved(_)), "{error:?}");
    assert_eq!(error.code(), "misbehaved");
    assert!(
        error
            .to_string()
            .starts_with("The server isn't an IMAP server, or it answered unexpectedly"),
        "{error}"
    );
    assert_eq!(laravel::Error::from(error).status(), 422);
    assert!(server.commands().is_empty());
}

#[laravel::test(app = support::app)]
async fn a_certificate_for_another_name_is_tls() {
    let server = Hostile::start(greeting(), logged_in).await;
    // The certificate names `localhost`, not 127.0.0.1.
    let account = server.account("127.0.0.1");

    let error = support::imap(&account).start().await.unwrap_err();

    assert!(matches!(error, SyncError::Tls(_)), "{error:?}");
    assert!(error.is_permanent());
    assert!(server.commands().is_empty());
}

#[laravel::test(app = support::app)]
async fn a_host_on_loopback_is_refused_unless_private_networks_are_allowed() {
    let server = Hostile::start(greeting(), logged_in).await;

    for host in ["localhost", "127.0.0.1", "::1"] {
        let account = server.account(host);
        let error = Imap::new(&account)
            .trust(support::CA)
            .start()
            .await
            .unwrap_err();

        assert!(matches!(error, SyncError::Refused(_)), "{host}: {error:?}");
        assert!(error.is_permanent());
        // An app may show the error to the user who typed the host, so it doesn't say where an
        // internal name points.
        if host == "localhost" {
            assert!(!error.to_string().contains("127.0.0.1"), "{error}");
            assert!(!error.to_string().contains("::1"), "{error}");
        }
    }
    assert_eq!(server.connections(), 0);
}

#[laravel::test(app = support::app)]
async fn a_no_with_limit_is_rate_limited() {
    let server = Hostile::start(greeting(), |tag, _| {
        Reply::Send(format!("{tag} NO [LIMIT] Too many connections\r\n"))
    })
    .await;
    let account = server.account("localhost");

    let error = support::imap(&account).start().await.unwrap_err();

    assert!(matches!(error, SyncError::RateLimited(_)), "{error:?}");
    assert!(!error.is_permanent());
    assert_eq!(server.commands().len(), 1);
}
