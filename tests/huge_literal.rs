//! A server that claims a huge literal fails the run before async-imap allocates it. It's a test
//! binary of its own, so the peak memory it measures is its own.

mod support;

use laravel_mailbox_sync::SyncError;
use support::hostile::{Hostile, Reply, greeting};

const MIB: usize = 1024 * 1024;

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

    let peak = peak_memory();
    assert!(peak < 64 * MIB, "the peak memory was {} MiB", peak / MIB);
}

/// The process's peak resident memory, in bytes.
fn peak_memory() -> usize {
    // SAFETY: getrusage only writes the struct it's given.
    let usage = unsafe {
        let mut usage = std::mem::zeroed::<libc::rusage>();
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, &mut usage), 0);
        usage
    };
    let peak = usize::try_from(usage.ru_maxrss).unwrap();
    // macOS counts bytes, and Linux kibibytes.
    if cfg!(target_os = "macos") {
        peak
    } else {
        peak * 1024
    }
}
