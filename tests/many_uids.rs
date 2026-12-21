//! A server that answers the search with millions of UIDs doesn't make the run keep them. It's a
//! test binary of its own, so the peak memory it measures is its own.

#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::sync::Arc;

use support::hostile::{Hostile, Reply, greeting};

/// Lines of 1,000 UIDs, each line its own: 6 million UIDs, in about 50 MiB.
const LINES: usize = 6_000;

fn script(tag: &str, command: &str) -> Reply {
    let tag = tag.to_owned();
    if command.starts_with("UID SEARCH") {
        return Reply::Lines(Arc::new(move |i| match i {
            ..LINES => {
                let uids = (i * 1000 + 1..=(i + 1) * 1000).map(|uid| format!(" {uid}"));
                Some(format!("* SEARCH{}\r\n", uids.collect::<String>()))
            }
            LINES => Some(format!("{tag} OK Done\r\n")),
            _ => None,
        }));
    }
    let untagged = if command.starts_with("EXAMINE") {
        "* OK [UIDVALIDITY 7] Ok\r\n* OK [UIDNEXT 4000000000] Ok\r\n"
    } else {
        ""
    };
    Reply::Send(format!("{untagged}{tag} OK Done\r\n"))
}

#[laravel::test(app = support::app)]
async fn a_search_with_millions_of_uids_keeps_only_the_ones_it_fetches() {
    let server = Hostile::start(greeting(), script).await;
    let account = server.account("localhost");
    let imap = support::imap(&account)
        .from(["coach@club.org"])
        .deliver_to("smith@family.test");
    let mut cursor = imap.start().await.unwrap();
    cursor.next_uid = 1;

    let synced = imap.sync(&mut cursor).await.unwrap();

    // The lowest 20 had no headers, so the cursor moved past them, and the rest wait.
    assert!(synced.more);
    assert_eq!(cursor.next_uid, 21);
    let peak = support::peak_memory();
    assert!(
        peak < 64 * support::MIB,
        "the peak memory was {} MiB",
        peak / support::MIB
    );
}
