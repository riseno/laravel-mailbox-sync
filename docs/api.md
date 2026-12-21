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
- [Testing](#testing)
- [Features](#features)

## Account

`ImapAccount` is `Clone`. Its `Debug` shows `[redacted]` for the password, and it has no `Serialize`.

| Item | What it does |
| --- | --- |
| `ImapAccount::new(host, username, password)` | Where to log in, on port 993 with implicit TLS. Each argument is `impl Into<String>` |
| `.port(port: u16)` | Another port, still with implicit TLS. STARTTLS isn't supported |
| `.host() -> &str` | The host |
| `.username() -> &str` | The username, which is also each message's `fetched_from` |

## The builder

`Imap<'a>` is `#[must_use]`. Each method but `start`, `check` and `sync` takes and returns the builder.

| Item | What it does |
| --- | --- |
| `Imap::new(&account)` | Reads `INBOX`, with the defaults below |
| `.folder(folder)` | Reads another folder, and only that one |
| `.from(senders)` | The senders whose mail is fetched: anything `IntoIterator` of items that are `ToString`, such as `&str`s or `Sender`s. Each is re-parsed with `Sender::parse`, and one that fails makes `sync` return `Invalid` |
| `.deliver_to(address)` | The envelope recipient each message is handed over with, which your `Mailbox::to` routes match. Required by `sync` |
| `.max_messages(n: usize)` | The most messages a run hands over |
| `.max_message_size(bytes: usize)` | The largest message downloaded. A larger one is `Skipped` as `TooLarge` |
| `.max_bytes(bytes: usize)` | The most message bytes a run downloads |
| `.tries(tries: u32)` | How many runs try to hand a message over before it's `Skipped` as `HandlerFailed`. At least 1 |
| `.timeout(duration: Duration)` | How long a whole run may take |
| `.trust(pem)` | Trusts a root certificate in PEM as well as the platform's. A bad PEM is `Config` when connecting. It never turns checks off |
| `.allow_private_network()` | Lets the host resolve to a loopback, private or reserved address. For tests and self-hosted servers, never for a host a user typed |
| `async .start() -> Result<Cursor, SyncError>` | Logs in, `EXAMINE`s the folder and logs out. The cursor starts at the folder's `UIDNEXT`, with `since` and `checked_at` set to now |
| `async .check() -> Result<(), SyncError>` | Logs in, `EXAMINE`s the folder and logs out, with no cursor, such as for a paused mailbox's new app password. Needs no application context |
| `async .sync(&mut Cursor) -> Result<Synced, SyncError>` | Fetches, hands each message to `laravel_mailbox::receive` in UID order, and moves the cursor past each. Checks `from`, `deliver_to` and the cursor's folder before connecting |

`sync` returns `SyncError::Invalid` before connecting when a `from` string isn't a `Sender`, and `SyncError::Config` when `deliver_to` isn't set or `cursor.folder` isn't the builder's folder. `start`, `check` and `sync` each run inside the run's timeout.

## Cursor

`Cursor` is `Clone`, `Debug`, `PartialEq`, `Eq`, `Serialize` and `Deserialize`, and `#[non_exhaustive]`, so your app gets one from `start` and can't build one by hand.

| Field | Holds |
| --- | --- |
| `folder: String` | The folder, such as `INBOX` |
| `uid_validity: u32` | The folder's `UIDVALIDITY`. When it changes, the folder was rebuilt, and the next run searches again from the day before `checked_at` |
| `next_uid: u32` | The UID of the next message to look at. It moves past each message handed over, skipped, or not from a sender |
| `since: laravel::time::Timestamp` | Nothing received earlier is fetched, to the second, as `INTERNALDATE` has. It's when the mailbox was connected, and moves to a day before `checked_at` when the folder is rebuilt |
| `checked_at: laravel::time::Timestamp` | When a run last finished with no matches left |

| Method | What it does |
| --- | --- |
| `.rewind(uid: u32)` | Hands over the messages from `uid` on again in the next run, such as one skipped as `HandlerFailed` once the handler is fixed. The ones after it come again too |

It also keeps, in private fields that it serializes too, where the next search starts, the UIDs from there on already looked at, the UID whose hand-over failed with how many runs it failed in, and the UID the handler deferred with how many runs in a row deferred it. A cursor saved by 0.1.0 has no deferral and loads as it is. Each run searches the last finished run's new mail again, in case the server's search index didn't have a message yet, and skips the UIDs already looked at.

After a run that returns `more` or `deferred`, `checked_at` stays where it was. After `SyncError::Handler`, `next_uid` is still at or before the failed message, so the next run hands it over again, until `tries` runs have failed on it. After a deferral, `next_uid` is the deferred message's UID, and no try is counted.

## Senders

`Sender` is `Clone`, `Debug`, `PartialEq`, `Eq` and `Hash`, and `Display` gives its string back. It's `Serialize` and `Deserialize` as that string, and deserializing parses it with `Sender::parse` again.

| Item | What it does |
| --- | --- |
| `Sender::Domain(String)` | `westfield.sch.uk`: mail from the domain and its subdomains |
| `Sender::Address(String)` | `coach@club.org`: mail from this address only |
| `Sender::parse(input: &str) -> Option<Sender>` | Trims and lowercases. Accepts `[a-z0-9._+-]` and one `@`, at most 254 characters. A domain needs at least two labels of `[a-z0-9-]`, with internationalized domains as punycode. `None` for a display name, a one-label domain or any other character |
| `Sender::parse_strict(input: &str) -> Option<Sender>` | As `parse`, and also `None` for a domain that is a public suffix, or a shared mail service or one of its subdomains. Addresses parse as with `parse`. Needs the `public-suffix` feature |
| `.matches(address: &str) -> bool` | Whether mail from the bare address, such as `head@westfield.sch.uk`, is from this sender, whatever its case. `evil-westfield.sch.uk` and `westfield.sch.uk.example` don't match a `Domain`. It needs the address alone, not `Name <address>` |

`parse` accepts public suffixes such as `co.uk`. `parse_strict` checks a domain against Mozilla's Public Suffix List, built in through the `psl` crate (its ICANN and private sections, so `github.io` is refused too), and then its registrable domain against these shared mail services:

- `126.com`, `163.com`, `aim.com`, `aol.com`, `att.net`, `btinternet.com`, `comcast.net`, `email.com`, `fastmail.com`, `fastmail.fm`, `free.fr`, `gmail.com`, `gmx.com`, `gmx.de`, `gmx.net`, `googlemail.com`, `hey.com`, `icloud.com`, `mac.com`, `mail.com`, `mail.ru`, `me.com`, `msn.com`, `naver.com`, `orange.fr`, `pm.me`, `proton.me`, `protonmail.ch`, `protonmail.com`, `qq.com`, `rocketmail.com`, `sky.com`, `t-online.de`, `tuta.io`, `tutanota.com`, `verizon.net`, `virginmedia.com`, `web.de`, `ymail.com` and `zoho.com`;
- `hotmail.*`, `live.*`, `outlook.*`, `yahoo.*` and `yandex.*`, on any public suffix, such as `yahoo.co.uk`.

The list has `*.sch.uk`, as English schools are `name.county.sch.uk`, so `westfield.sch.uk` is refused and `westfield.surrey.sch.uk` isn't. The suffix list is the one in the `psl` version your lock file has: `cargo update -p psl` brings in a newer one.

## Results

`Synced`, `Skipped`, `SkipReason` and `Deferred` are `#[non_exhaustive]`, and `Clone` and `Debug`. `Synced` also has `Default`.

| Item | Holds |
| --- | --- |
| `Synced.delivered: usize` | Messages handed to the mailbox routes |
| `Synced.skipped: Vec<Skipped>` | Messages from your senders that weren't handed over |
| `Synced.more: bool` | Matches were left for the next run, past `max_messages` or `max_bytes`. Never set with `deferred` |
| `Synced.deferred: Option<Deferred>` | The message the handler deferred, which stopped the run before it |
| `Skipped.uid: u32` | The UID in the cursor's folder |
| `Skipped.reason: SkipReason` | `TooLarge`: over `max_message_size`, so its body was never downloaded. `NotMime`: its body doesn't parse as a message. `HandlerFailed`: the handler failed on it in `tries` runs, and the earlier ones returned `SyncError::Handler` |
| `Deferred.uid: u32` | The UID in the cursor's folder |
| `Deferred.runs: u32` | How many runs in a row deferred it, this one included. It's reset once a run moves past the message |

`Defer` is a unit struct, `Copy`, `Debug` and `std::error::Error`, for a handler to return as `Err(Defer.into())` when it can't take a message yet, such as when an hourly intake limit is spent. The run stops at that message, with the cursor before it, and returns `Ok` with `deferred` set. The messages after it wait too, so none is handed over before it. No try is counted, so `tries` doesn't skip it. Only a route that runs at once can defer: a queued route has already taken the message.

## Errors

`SyncError` is `Debug`, `Display` and `std::error::Error`, and `#[non_exhaustive]`. `.is_permanent() -> bool` is true for `AuthFailed`, `Tls`, `Refused`, `FolderMissing` and `Invalid`: they stay until the user changes something. It derives laravel-rust's `Status`, so returned with `?` from a request it renders with the status below: a `422` with its `Display` as the message, or a `500`, which Laravel logs and shows as "Server Error". Laravel doesn't report a `422`, from a request or a job. `RateLimited` is a `422`, not a `429`: the server limits the user's account, not the client's requests, and a client that retries a `429` at once would only log in again. `.code() -> &'static str` is the kind below, for an app's JSON body; the names don't change.

| Variant | When | Permanent | Status | `code()` |
| --- | --- | --- | --- | --- |
| `AuthFailed(String)` | `NO` to `LOGIN` or `AUTHENTICATE`, with or without a code, or `AUTHENTICATIONFAILED`, `AUTHORIZATIONFAILED`, `EXPIRED`, `CONTACTADMIN` or `PRIVACYREQUIRED` | Yes | 422 | `auth_failed` |
| `Tls(String)` | A certificate that doesn't verify, is for another name, or a failed or timed-out handshake | Yes | 422 | `tls` |
| `Refused(String)` | No address the host resolves to is allowed | Yes | 422 | `refused` |
| `FolderMissing(String)` | `NONEXISTENT`, or a `NO` with no code to `EXAMINE` | Yes | 422 | `folder_missing` |
| `Invalid(String)` | A bad `from` string, a host that isn't a host name, a line break in the username, password or folder, or a server with `LOGINDISABLED` and no `AUTH=PLAIN` | Yes | 422 | `invalid` |
| `Unreachable(String)` | DNS, connect or read timed out or failed, the connection dropped or closed with `BYE`, or the run took longer than its `timeout` | No | 422 | `unreachable` |
| `RateLimited(String)` | `LIMIT`, `UNAVAILABLE` or `INUSE` (RFC 5530), or a `BYE` carrying one | No | 422 | `rate_limited` |
| `Misbehaved(String)` | `BAD`, a `NO` with no code to anything but `LOGIN`, a response over `max_message_size` plus 64 KiB, more than `max_bytes` plus 1 MiB in a run, a response sent in so many pieces that parsing it again and again would pass that too, a response that doesn't parse, a `PREAUTH` greeting, or a fetch reply without the `INTERNALDATE`, header or body it was asked for | No | 422 | `misbehaved` |
| `Handler(laravel::Error)` | The route's handler returned an error other than `Defer` | No | 500 | `handler` |
| `Config(String)` | The app's setup, the same for every mailbox: trace logging is on, a `.trust` PEM that isn't one, the platform's verifier failed to load, no `deliver_to`, or another folder's cursor | No | 500 | `config` |

`Display` is a sentence with the server's own text, such as `The IMAP server refused the login: [AUTHENTICATIONFAILED] Authentication failed.`, not async-imap's `Debug` of the response. The text in the string variants is the server's, with the password and then the username replaced by `[redacted]` as they are, as `LOGIN` quotes them, and `Debug`-escaped, whatever the case, control characters turned into spaces, and the result cut to 200 characters. Other encodings a hostile server could echo, such as the base64 of an `AUTHENTICATE PLAIN` line, aren't caught.

## Defaults and limits

| Setting | Default |
| --- | --- |
| Port | 993, implicit TLS |
| Folder | `INBOX` |
| `max_messages` | 20 |
| `max_message_size` | 25 MiB |
| `max_bytes` | 100 MiB, plus 1 MiB for the protocol |
| `timeout` | 2 minutes |
| `tries` | 5 |
| Per response | `max_message_size` plus 64 KiB |
| DNS, each connect, the TLS handshake | 10 seconds each |
| A silent read | 30 seconds |
| Senders in one `UID SEARCH` | 20 |
| TLS | 1.2 and 1.3, platform verifier plus `.trust` roots, no ALPN |

A `UID SEARCH` reply is one response, so with a very small `max_message_size` a reply of about 6,000 UIDs or more trips the per-response limit. At the default it can't.

## Application context

`start` calls `laravel::now()`, and `sync` calls `receive` and `laravel::now()`. Both need the application, so call them from a route, a job or a command, or inside `laravel::testing`. Outside it, `now()` panics. `check` and the `testing` helpers don't need it.

## Logging

The crate logs nothing itself in 0.1.0. Any logging it gains will carry the host, counts and UIDs only, never usernames, addresses or subjects.

async-imap logs every command it sends at `log::trace!`, `LOGIN user password` included. Before connecting, the crate checks `log::log_enabled!(target: "async_imap::imap_stream", Trace)`, and when it's on returns `SyncError::Config`, with nothing sent. laravel-rust's log bridge checks the level only, so any channel at `trace` triggers it, even with `async_imap=off`. Set `LOG_LEVEL` to `debug` or lower.

Only a logger answers that check, and the bridge is installed when the app's commands start logging. A `laravel::testing` app has none until the test calls `app.init_logging()`, so a test that sets `LOG_LEVEL=trace` without it sees the sync run.

## Testing

`laravel_mailbox_sync::testing`, behind the `testing` feature, logs in with the builder's account, folder, `.trust` roots and `.allow_private_network()`, for tests against a real server such as Dovecot.

| Item | What it does |
| --- | --- |
| `async testing::create_folder(&imap) -> Result<(), SyncError>` | Creates the builder's folder, or leaves it when it exists |
| `async testing::append(&imap, message, received: Timestamp) -> Result<(), SyncError>` | Puts a whole MIME message, with CRLF line ends, in the folder with `received` as its `INTERNALDATE`. An older date stands for old mail moved in |
| `async testing::flags(&imap) -> Result<Vec<(u32, Vec<String>)>, SyncError>` | Each message's UID and flags, such as `(1, ["\Recent"])`, in UID order, read after `EXAMINE` |

## Features

| Feature | Adds |
| --- | --- |
| `public-suffix` | `Sender::parse_strict`, and the `psl` crate |
| `testing` | The `testing` module. Nothing new to build |

Neither is on by default.
