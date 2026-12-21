# laravel-mailbox-sync reference

Every public item is at the crate root, as `laravel_mailbox_sync::Name`. The [README](../README.md) shows how to use them, and [docs.rs](https://docs.rs/laravel-mailbox-sync) has the full documentation.

- [Account](#account)
- [The builder](#the-builder)
- [Cursor](#cursor)
- [Senders](#senders)
- [Results](#results)
- [Errors](#errors)
- [Defaults and limits](#defaults-and-limits)
- [Application context](#application-context)
- [Logging](#logging)

## Account

`ImapAccount` is `Clone`. Its `Debug` shows `[redacted]` for the password, and it has no `Serialize`.

| Item | What it does |
| --- | --- |
| `ImapAccount::new(host, username, password)` | Where to log in, on port 993 with implicit TLS. Each argument is `impl Into<String>` |
| `.port(port: u16)` | Another port, still with implicit TLS. STARTTLS isn't supported |
| `.host() -> &str` | The host |
| `.username() -> &str` | The username, which is also each message's `fetched_from` |

## The builder

`Imap<'a>` is `#[must_use]`. Each method but `start` and `sync` takes and returns the builder.

| Item | What it does |
| --- | --- |
| `Imap::new(&account)` | Reads `INBOX`, with the defaults below |
| `.folder(folder)` | Reads another folder, and only that one |
| `.from(senders)` | The senders whose mail is fetched: anything `IntoIterator` of items that are `ToString`, such as `&str`s or `Sender`s. Each is re-parsed with `Sender::parse`, and one that fails makes `sync` return `Config` |
| `.deliver_to(address)` | The envelope recipient each message is handed over with, which your `Mailbox::to` routes match. Required by `sync` |
| `.max_messages(n: usize)` | The most messages a run hands over |
| `.max_message_size(bytes: usize)` | The largest message downloaded. A larger one is `Skipped` as `TooLarge` |
| `.max_bytes(bytes: usize)` | The most message bytes a run downloads |
| `.timeout(duration: Duration)` | How long a whole run may take |
| `.trust(pem)` | Trusts a root certificate in PEM as well as the platform's. A bad PEM is `Config` when connecting. It never turns checks off |
| `.allow_private_network()` | Lets the host resolve to a loopback, private or reserved address. For tests and self-hosted servers, never for a host a user typed |
| `async .start() -> Result<Cursor, SyncError>` | Logs in, `EXAMINE`s the folder and logs out. The cursor starts at the folder's `UIDNEXT`, with `since` and `checked_at` set to now |
| `async .sync(&mut Cursor) -> Result<Synced, SyncError>` | Fetches, hands each message to `laravel_mailbox::receive` in UID order, and moves the cursor past each. Checks `from`, `deliver_to` and the cursor's folder before connecting |

`sync` returns `SyncError::Config` before connecting when a `from` string isn't a `Sender`, when `deliver_to` isn't set, or when `cursor.folder` isn't the builder's folder. `start` and `sync` each run inside the run's timeout.

## Cursor

`Cursor` is `Clone`, `Debug`, `PartialEq`, `Eq`, `Serialize` and `Deserialize`, and `#[non_exhaustive]`, so your app gets one from `start` and can't build one by hand.

| Field | Holds |
| --- | --- |
| `folder: String` | The folder, such as `INBOX` |
| `uid_validity: u32` | The folder's `UIDVALIDITY`. When it changes, the folder was rebuilt, and the next run searches again from the day before `checked_at` |
| `next_uid: u32` | The UID of the next message to look at. It moves past each message handed over, skipped, or not from a sender |
| `since: laravel::time::Timestamp` | When the mailbox was connected. Nothing received earlier is fetched |
| `checked_at: laravel::time::Timestamp` | When a run last finished with no matches left |

After a run that returns `more`, `checked_at` stays where it was. After `SyncError::Handler`, `next_uid` is still at or before the failed message, so the next run hands it over again.

## Senders

`Sender` is `Clone`, `Debug`, `PartialEq`, `Eq` and `Hash`, and `Display` gives its string back.

| Item | What it does |
| --- | --- |
| `Sender::Domain(String)` | `westfield.sch.uk`: mail from the domain and its subdomains |
| `Sender::Address(String)` | `coach@club.org`: mail from this address only |
| `Sender::parse(input: &str) -> Option<Sender>` | Trims and lowercases. Accepts `[a-z0-9._+-]` and one `@`, at most 254 characters. A domain needs at least two labels of `[a-z0-9-]`, with internationalized domains as punycode. `None` for a display name, a one-label domain or any other character |
| `.matches(address: &str) -> bool` | Whether mail from the bare address, such as `head@westfield.sch.uk`, is from this sender, whatever its case. `evil-westfield.sch.uk` and `westfield.sch.uk.example` don't match a `Domain`. It needs the address alone, not `Name <address>` |

Public suffixes such as `co.uk` parse, since there's no public suffix list.

## Results

`Synced`, `Skipped` and `SkipReason` are `#[non_exhaustive]`, and `Clone` and `Debug`. `Synced` also has `Default`.

| Item | Holds |
| --- | --- |
| `Synced.delivered: usize` | Messages handed to the mailbox routes |
| `Synced.skipped: Vec<Skipped>` | Messages from your senders that weren't handed over |
| `Synced.more: bool` | Matches were left for the next run, past `max_messages` or `max_bytes` |
| `Skipped.uid: u32` | The UID in the cursor's folder |
| `Skipped.reason: SkipReason` | `TooLarge`: over `max_message_size`, so its body was never downloaded. `NotMime`: its body doesn't parse as a message |

## Errors

`SyncError` is `Debug`, `Display` and `std::error::Error`, and `#[non_exhaustive]`. `.is_permanent() -> bool` is true for `AuthFailed`, `Tls`, `Refused`, `FolderMissing` and `Config`: they stay until the user changes something.

| Variant | When | Permanent |
| --- | --- | --- |
| `AuthFailed(String)` | `NO` to `LOGIN` or `AUTHENTICATE`, with or without a code, or `AUTHENTICATIONFAILED`, `AUTHORIZATIONFAILED`, `EXPIRED`, `CONTACTADMIN` or `PRIVACYREQUIRED` | Yes |
| `Tls(String)` | A certificate that doesn't verify, is for another name, or a failed or timed-out handshake | Yes |
| `Refused(String)` | No address the host resolves to is allowed | Yes |
| `FolderMissing(String)` | `NONEXISTENT`, or a `NO` with no code to `EXAMINE` | Yes |
| `Config(String)` | A bad `from` string, no `deliver_to`, another folder's cursor, a bad PEM or an unusable line break in the username, password or folder; the server has `LOGINDISABLED` without `AUTH=PLAIN`; or trace logging is on | Yes |
| `Unreachable(String)` | DNS, connect or read timed out or failed, the connection dropped or closed with `BYE`, or the run took longer than its `timeout` | No |
| `RateLimited(String)` | `LIMIT`, `UNAVAILABLE` or `INUSE` (RFC 5530), or a `BYE` carrying one | No |
| `Misbehaved(String)` | `BAD`, a `NO` with no code to anything but `LOGIN`, a response over `max_message_size` plus 64 KiB, more than `max_bytes` plus 1 MiB in a run, a response sent in so many pieces that parsing it again and again would pass that too, a response that doesn't parse, or a `PREAUTH` greeting | No |
| `Handler(laravel::Error)` | The route's handler returned an error | No |

The text in the string variants is the server's, with the password and then the username replaced by `[redacted]` as they are, as `LOGIN` quotes them, and `Debug`-escaped, whatever the case, control characters turned into spaces, and the result cut to 200 characters. Other encodings a hostile server could echo, such as the base64 of an `AUTHENTICATE PLAIN` line, aren't caught.

## Defaults and limits

| Setting | Default |
| --- | --- |
| Port | 993, implicit TLS |
| Folder | `INBOX` |
| `max_messages` | 20 |
| `max_message_size` | 25 MiB |
| `max_bytes` | 100 MiB, plus 1 MiB for the protocol |
| `timeout` | 2 minutes |
| Per response | `max_message_size` plus 64 KiB |
| DNS, each connect, the TLS handshake | 10 seconds each |
| A silent read | 30 seconds |
| Senders in one `UID SEARCH` | 20 |
| TLS | 1.2 and 1.3, platform verifier plus `.trust` roots, no ALPN |

A `UID SEARCH` reply is one response, so with a very small `max_message_size` a reply of about 6,000 UIDs or more trips the per-response limit. At the default it can't.

## Application context

`start` calls `laravel::now()`, and `sync` calls `receive` and `laravel::now()`. Both need the application, so call them from a route, a job or a command, or inside `laravel::testing`. Outside it, `now()` panics.

## Logging

The crate logs nothing itself in 0.1.0. Any logging it gains will carry the host, counts and UIDs only, never usernames, addresses or subjects.

async-imap logs every command it sends at `log::trace!`, `LOGIN user password` included. Before connecting, the crate checks `log::log_enabled!(target: "async_imap::imap_stream", Trace)`, and when it's on returns `SyncError::Config`, with nothing sent. laravel-rust's log bridge checks the level only, so any channel at `trace` triggers it, even with `async_imap=off`. Set `LOG_LEVEL` to `debug` or lower.
