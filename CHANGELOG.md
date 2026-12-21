# Changelog

## Unreleased

The first release, 0.1.0. Requires `laravel-rust` 0.4.0 and `laravel-mailbox` 0.3.2 or newer.

- `ImapAccount`: an IMAP server on port 993 with implicit TLS, its username and an app password. Its `Debug` redacts the password, and it has no `Serialize`.
- `Imap`: the builder. `start()` tests the login and returns a `Cursor` at the folder's next message, so nothing received before connecting is fetched. `sync(&mut Cursor)` fetches the new mail from the senders you chose, hands each message to `laravel_mailbox::receive` with `deliver_to` as its envelope recipient and the username as `fetched_from`, and moves the cursor past it. Fetches are `BODY.PEEK` on an `EXAMINE`d folder, so no flag changes.
- `Sender`: a domain, which also matches its subdomains, or an address, checked exactly against the `From` address, so `evil-westfield.sch.uk` and a display name don't match, nor does a message with two `From` headers or two addresses in one.
- `Cursor`, `Synced`, `Skipped` and `SkipReason`.
- `SyncError`, with `is_permanent()`: `AuthFailed`, `Tls`, `Refused`, `FolderMissing`, `Unreachable`, `RateLimited`, `Misbehaved`, `Handler` and `Config`. Server text in an error is redacted and cut to 200 characters.
- Limits per run: `max_messages` (20), `max_message_size` (25 MiB), `max_bytes` (100 MiB) and `timeout` (2 minutes), and a stream guard that fails a response claiming more than `max_message_size` plus 64 KiB before async-imap allocates it.
- Hosts that resolve to private or reserved addresses are refused, unless you call `allow_private_network()`. `.trust(pem)` adds a root certificate and never turns the checks off.
- It refuses to log in while trace logging could log the password, with `SyncError::Config`. Under laravel-rust, set `LOG_LEVEL` to `debug` or lower.
- Not supported yet: STARTTLS, XOAUTH2, and so Outlook.com and Microsoft 365, IDLE, and more than one folder in a run.
