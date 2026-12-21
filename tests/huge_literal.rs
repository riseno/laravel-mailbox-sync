//! A server that claims a huge literal fails the run before async-imap allocates it. It's a test
//! binary of its own, so the peak memory it measures is its own.

#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use laravel_mailbox_sync::SyncError;
use support::hostile::{Hostile, Reply, greeting};

#[laravel::test(app = support::app)]
async fn a_huge_literal_is_refused_before_async_imap_allocates_it() {
    // async-imap refuses a literal over its 512 MiB cap itself, but below that it grows its
    // buffer to what the literal claims, and zeroes it. The server sends the bytes too, as fast
    // as it can, so a guard that waited for them would fill up with them.
    for size in [4_000_000_000_u64, 500_000_000] {
        let server = Hostile::start(greeting(), move |_, _| {
            let head = format!("* 1 FETCH (UID 1 BODY[] {{{size}}}\r\n");
            Reply::Endless(head, "x".repeat(64 * 1024))
        })
        .await;
        let account = server.account("localhost");

        let error = support::imap(&account).start().await.unwrap_err();

        assert!(
            matches!(error, SyncError::Misbehaved(ref text) if text.contains("size limit")),
            "{size}: {error:?}"
        );
    }

    let peak = support::peak_memory();
    assert!(
        peak < 64 * support::MIB,
        "the peak memory was {} MiB",
        peak / support::MIB
    );
}
