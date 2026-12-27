# Changelog

## 0.3.0

Released on 2026-12-27. Supports laravel-rust 0.7.0.

- `laravel-rust` is now `=0.7.0` and `laravel-mailbox` is `0.6`, the release on laravel-rust 0.7. 0.2 stays the line for laravel-rust 0.5. No change to this crate's API.

### Upgrading

- Move your app to laravel-rust 0.7 and `laravel-mailbox` 0.6 first, following [Laravel Rust's upgrade guide](https://github.com/laravel/rust/blob/v0.7.0/docs/upgrade.md) for 0.6 and 0.7.

## 0.2.0

Released on 2026-12-23. Supports laravel-rust 0.5.0.

- `laravel-rust` is now `=0.5.0` and `laravel-mailbox` is `0.5`, the release on laravel-rust 0.5 (it was `>=0.3.2, <0.5`). 0.1 stays the line for laravel-rust 0.4. No change to this crate's API, and the crate has no database writes of its own.

### Upgrading

- Move your app to laravel-rust 0.5 and `laravel-mailbox` 0.5 first. Laravel 0.5 gives a job dispatch an `Option<JobId>`, so a job of yours that binds the result of `queue::dispatch` needs to handle `None`.

## 0.1.3

Released on 2026-12-21. A server limiting the account, one that isn't IMAP and a missing folder are a `422`, with a code for each kind.

- `FolderMissing`, `RateLimited` and `Misbehaved` render as a `422` with their message when a request returns them with `?`, as the other errors about the user's mailbox do, so an app can say that the provider is limiting the account or that the port isn't IMAP. Only `Handler` and `Config`, the app's own, are still a `500`. `RateLimited` is a `422`, not a `429`: a client that retries a `429` would only log in again.
- `SyncError::code()`: a name for each kind that doesn't change, such as `rate_limited`, for an app's JSON body.
- `Misbehaved`'s message is now "The server isn't an IMAP server, or it answered unexpectedly: ...".

### Upgrading

- laravel-rust doesn't report a `422`, so a job or request that returns one of these three with `?` no longer logs it as an error or sends it to your error tracker. Log it yourself if you want it there. `is_permanent` hasn't changed, so pausing and backing off work as before.

## 0.1.2

Released on 2026-12-21. Accepts laravel-mailbox 0.4.

- `laravel-mailbox` is now `>=0.3.2, <0.5`, so 0.3.2 and later 0.3 releases and 0.4 both work. No change to this crate's API.

## 0.1.1

Released on 2026-12-21. A handler can defer a message.

- `Defer`: a handler returns `Err(Defer.into())` to leave a message for a later run without using one of its `tries`, such as when an app's hourly intake limit is spent. Before, that counted as a failure, and after 5 runs the message was skipped as `HandlerFailed` with nothing wrong with it. The run stops at the message, with the cursor before it, and returns `Ok`. The messages after it wait too, so none is handed over before it.
- `Synced::deferred: Option<Deferred>`, with `Deferred { uid, runs }`: the message the handler deferred, and how many runs in a row deferred it, so a deferral that never ends shows as a growing count. `more` isn't set with it, and `checked_at` doesn't move.
- `Cursor` keeps the deferral count in a new private field. Cursors saved by 0.1.0 load as they are.

## 0.1.0

Released on 2026-12-21. Fetches mail from IMAP mailboxes and hands it to laravel-mailbox's routes, as a webhook would. Requires `laravel-rust` 0.4.0 and `laravel-mailbox` 0.3.2 or newer.

- `ImapAccount`: an IMAP server on port 993 with implicit TLS, its username and an app password. Its `Debug` redacts the password, and it has no `Serialize`.
- `Imap`: the builder. `start()` tests the login and returns a `Cursor` at the folder's next message, so nothing received before connecting is fetched; mail in the same second as connecting counts as after it. `check()` tests a login without a cursor, for a paused mailbox's new app password. `sync(&mut Cursor)` fetches the new mail from the senders you chose, hands each message to `laravel_mailbox::receive` with `deliver_to` as its envelope recipient and the username as `fetched_from`, and moves the cursor past it. Fetches are `BODY.PEEK` on an `EXAMINE`d folder, so no flag changes.
- Each run searches the last finished run's new mail again, deduped by UID, in case the server's search index didn't have a message that had just arrived.
- A message the handler fails on is handed over again by the next run, up to `tries` runs (5), and then skipped as `SkipReason::HandlerFailed`, so it can't hold up the rest. `Cursor::rewind(uid)` hands it over again.
- `Sender`: a domain, which also matches its subdomains, or an address, checked exactly against the `From` address, so `evil-westfield.sch.uk` and a display name don't match, nor does a message with two `From` headers or two addresses in one. It serializes as its string. With the `public-suffix` feature, `Sender::parse_strict` refuses public suffixes and shared mail services such as `gmail.com` as domains.
- `Cursor`, `Synced`, `Skipped` and `SkipReason`.
- `SyncError`, with `is_permanent()`: `AuthFailed`, `Tls`, `Refused`, `FolderMissing`, `Invalid`, `Unreachable`, `RateLimited`, `Misbehaved`, `Handler` and `Config`. `Config` is the app's own setup, such as trace logging, and isn't permanent. Returned with `?` from a request, the errors the user can fix are a `422` with their message, and the rest a `500`. `Display` shows the server's text, redacted and cut to 200 characters.
- Limits per run: `max_messages` (20), `max_message_size` (25 MiB), `max_bytes` (100 MiB), `timeout` (2 minutes) and `tries` (5), and a stream guard that fails a response claiming more than `max_message_size` plus 64 KiB before async-imap allocates it. A fetch reply without the date, header or body it was asked for fails the run as `Misbehaved` rather than passing the message.
- Hosts that resolve to private or reserved addresses are refused, unless you call `allow_private_network()`. `.trust(pem)` adds a root certificate and never turns the checks off.
- It refuses to log in while trace logging could log the password, with `SyncError::Config`. Under laravel-rust, set `LOG_LEVEL` to `debug` or lower.
- The `testing` feature: `testing::create_folder`, `testing::append` with an `INTERNALDATE`, and `testing::flags`, for an app's tests against Dovecot. The README has a Dovecot setup and the commands for its certificates.
- Not supported yet: STARTTLS, XOAUTH2, and so Outlook.com and Microsoft 365, IDLE, and more than one folder in a run.
