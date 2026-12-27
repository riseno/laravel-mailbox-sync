# laravel-mailbox-sync

Fetch mail from IMAP mailboxes in [Laravel Rust](https://laravel.com/rust), and hand it to [laravel-mailbox](https://github.com/riseno/laravel-mailbox)'s routes, as a webhook would.

## Why

A family connects its iCloud, Yahoo or Fastmail mailbox with an app password, and the mail from a few senders, such as the school's, should reach the same handlers as forwarded mail does. This crate is the client for that: it reads one folder, fetches only mail from the senders you chose and received after connecting, hands each message to `laravel_mailbox::receive`, and tells you where it got to. It has no model, migration or job: you store the account and the cursor your way, with the password encrypted.

## Requirements

- Rust 1.99 or newer
- `laravel-rust` 0.7.0 and `laravel-mailbox` 0.6

## Install

```toml
laravel-mailbox-sync = "0.3"
```

0.2 is for laravel-rust 0.5 (with `laravel-mailbox` 0.5). 0.1 is for laravel-rust 0.4 (with `laravel-mailbox` 0.3.2 to 0.4).

## At a glance

```rust
// Connect: test the app password, and start the cursor at the next message
let account = ImapAccount::new("imap.mail.me.com", &form.username, &form.password);
let cursor: Cursor = Imap::new(&account).start().await?; // a wrong password is a 422; older mail is never fetched

// Every 15 minutes: fetch the new mail from these senders
let mut cursor = mailbox.cursor.clone();
let result = Imap::new(&account)
    .from(["westfield.sch.uk", "coach@westfieldswimclub.co.uk"])
    .deliver_to("smith@housebell.app") // what your mailbox routes match
    .sync(&mut cursor)
    .await;
update!(mailbox { cursor }).await?; // save it either way: it moved past each message handed over

match result {
    Ok(synced) => tracing::info!(delivered = synced.delivered, "Checked a mailbox"),
    Err(error) if error.is_permanent() => mailbox.pause(error).await?, // your model's: ask the user to fix it
    Err(error) => mailbox.back_off(error).await?,                       // your model's: try again later
}
```

`pause` and `back_off` are your model's own methods: the crate has no model. Port 993 with TLS only, and the certificate always checked. Limits per run, tests and every type are below and in the [reference](docs/api.md).

## Contents

- [Connect a mailbox](#connect-a-mailbox)
- [Fetch on a schedule](#fetch-on-a-schedule)
- [Choose the senders](#choose-the-senders)
- [Handle errors](#handle-errors)
- [Store the account and the cursor](#store-the-account-and-the-cursor)
- [Limit a run](#limit-a-run)
- [Pick a provider](#pick-a-provider)
- [Security](#security)
- [Test your sync](#test-your-sync)
- [Not supported yet](#not-supported-yet)
- [Testing the crate](#testing-the-crate)

## Connect a mailbox

```rust
let account = ImapAccount::new("imap.fastmail.com", "sam@example.com", app_password);
let cursor = Imap::new(&account).start().await?;
```

`start` logs in, `EXAMINE`s the folder, reads its `UIDVALIDITY` and `UIDNEXT`, and logs out. Run it in the request that takes the app password, so a wrong one fails there: it returns `SyncError::AuthFailed`, and the user can try again. Rate-limit that request for each user: each call is a login, from your servers' addresses, to a server the user names, so unthrottled it lets anyone test passwords against iCloud or Gmail, and the provider may then block your addresses for every family. The cursor it returns starts at the folder's next message, with `since` set to now, so nothing received before connecting is ever fetched. Mail received in the same second as connecting counts as after it, since `INTERNALDATE` has whole seconds.

Returned with `?`, the errors about the user's mailbox render as a `422` with their message, as a failed validation does, such as "The IMAP server refused the login: [AUTHENTICATIONFAILED] Authentication failed." That's every kind but `Handler` and `Config`, which are your app's and a `500`, which Laravel logs and shows as "Server Error". A server limiting the account is `RateLimited`, a `422` rather than a `429`, since retrying at once would only be another login, and a service on the port that isn't IMAP is `Misbehaved`. `error.code()` names the kind for your JSON body, as the variant in snake case (`auth_failed`, `rate_limited`), and the names don't change. The message carries the server's own text, redacted. A browser form gets Laravel's `422` page, so to show the message under a field instead, as validation does, add it to an `InvalidInput`:

```rust
use laravel::validation::InvalidInput;

let cursor = match Imap::new(&account).start().await {
    Ok(cursor) => cursor,
    Err(error @ SyncError::AuthFailed(_)) => {
        let mut errors = InvalidInput::new();
        errors.add("password", error.to_string());
        return Err(errors.into());
    }
    Err(error) => return Err(error.into()),
};
```

Store the cursor, then hand it to each `sync`. It reads `INBOX`; `.folder("Receipts")` reads another one, and only that one. The cursor remembers its folder, and `sync` refuses a cursor made for a different one.

`start` needs the application context, because it stamps the cursor with `laravel::now()`. Call it from a route or a job, or inside `laravel::testing`.

## Fetch on a schedule

```rust
// src/console/mod.rs
use laravel::schedule::{self, Schedule};

use crate::jobs::SyncMailboxes;

#[schedule::tasks]
fn schedule(schedule: &mut Schedule) {
    schedule.job(SyncMailboxes).every_fifteen_minutes().on_one_runner().without_overlapping();
}
```

```rust
// src/jobs/sync_mailboxes.rs
use laravel::prelude::*;
use laravel::queue::{self, Queueable, job};
use laravel::str::Uuid;

use crate::models::MailAccount; // your model, with the account, the cursor and the back-off

/// Dispatches one `SyncMailbox` for each mailbox that's due, so one slow server doesn't hold up
/// the rest.
#[derive(Queueable)]
pub struct SyncMailboxes;

#[job]
impl SyncMailboxes {
    async fn handle(self) -> laravel::Result<()> {
        let due = MailAccount::query()
            .filter(MailAccount::paused_at.is_null() & MailAccount::retry_at.is_past())
            .pluck(MailAccount::id)
            .await?;
        queue::bulk(due.into_iter().map(|id| SyncMailbox { id })).await?;
        Ok(())
    }
}

#[derive(Queueable)]
pub struct SyncMailbox { pub id: Uuid } // the ID only: no password in jobs or failed_jobs

#[job(unique_for = 14.minutes(), timeout = 3.minutes())]
impl SyncMailbox {
    fn unique_id(&self) -> Uuid { self.id }
    async fn handle(self) -> laravel::Result<()> { /* the snippet under "At a glance" */ }
}
```

The scheduler and the queue need a shared cache store for `on_one_runner` and `without_overlapping`, as laravel-rust's scheduling guide says. The crate has no job of its own: Housebell's needs to find its mailboxes outside the tenant's scope and decrypt inside it, and a generic one would need hooks for exactly that.

A run:

1. connects, logs in and `EXAMINE`s the folder, which is read-only, and every fetch is `BODY.PEEK`, so no flag changes and nothing is moved or deleted;
2. searches for the UIDs from `next_uid` on, since the day before `since`, from your senders, 20 senders to a search. It searches the last finished run's new mail again too, and skips the UIDs it already looked at, since a server's search index may not have a message that has only just arrived;
3. downloads only the `From` header, the date and the size of each match, and keeps the ones whose `From` address is exactly one of your senders, received in the second of `since` or later, and no larger than `max_message_size`. A reply without the date or the header fails the run as `Misbehaved`, rather than passing the message as not from a sender;
4. downloads those one at a time, parses each with `InboundEmail::from_mime`, and calls `laravel_mailbox::receive` with `deliver_to` as the envelope recipient and the username as `fetched_from`, moving `cursor.next_uid` past it;
5. when no matches are left, moves the cursor to the folder's `UIDNEXT` and sets `checked_at`.

`sync` returns `Synced { delivered, skipped, more, deferred }`. `more` means matches were left for the next run, past `max_messages` or `max_bytes`. `deferred` is the message your handler deferred (under "Handle errors"). `skipped` lists the messages from your senders that weren't handed over: `TooLarge`, whose body was never downloaded, `NotMime`, and `HandlerFailed` (below). Log them, with the UID.

`sync` needs the application context too, because `receive` runs your routes.

**Mail is handed over at least once.** If the folder is rebuilt (its `UIDVALIDITY` changes), the next run searches again from the day before `checked_at`, and may hand a message over twice. Dedupe by `Message-ID` in your handler, as a webhook's handler must anyway.

**A message your handler keeps failing on is skipped after 5 tries.** Each run whose handler fails on it returns `SyncError::Handler`, with the cursor still before it, so a database that's down for a while loses nothing. The fifth run skips it as `SkipReason::HandlerFailed` and carries on, so one message your handler can't store doesn't hold up the family's mail for good. `.tries(n)` changes the count. The message stays in the user's mailbox: once the handler is fixed, `cursor.rewind(uid)` and save the cursor, and the next run hands it over again, with the messages after it, which your `Message-ID` dedupe drops.

**The handler's `fetched_from` is the username you logged in with.** For iCloud, that is the name part, such as `sam`, not `sam@icloud.com`.

**Make `deliver_to` match the route meant for that mailbox.** A `to` route tries the envelope recipient first, then the message's own `To` and `Cc`, and on fetched mail those are whatever the sender wrote. So if `deliver_to` matched no route, a `To: jones@housebell.app` would pick the Joneses' handler for the Smiths' mail. For the same reason, don't let a `cc` route pick a tenant.

## Choose the senders

```rust
Imap::new(&account).from(["westfield.sch.uk", "coach@westfieldswimclub.co.uk"]);
```

A `Sender` is a domain, which matches mail from the domain and its subdomains, or one address. The match is on the address in the `From` header, exactly, and case-insensitive:

| Sender | Matches | Doesn't match |
| --- | --- | --- |
| `westfield.sch.uk` | `head@westfield.sch.uk`, `news@mail.westfield.sch.uk` | `x@evil-westfield.sch.uk`, `x@westfield.sch.uk.example`, a display name of `westfield.sch.uk` |
| `coach@club.org` | `coach@club.org`, `Coach@Club.org` | `other@club.org`, `coach@mail.club.org` |

IMAP's own `FROM` search is a substring match, so it would match all of the look-alikes. The crate uses it only to narrow the search, then checks each `From` itself.

A message with two `From` headers, or two addresses in one, matches no sender. Parsers disagree about which one counts: the handler's `InboundEmail::from` is the last header's first address, while the provider's DMARC check may have passed another one, from a domain the sender owns.

`Sender::parse` accepts ASCII letters, digits and `. - _ + @`, with internationalized domains as punycode (`xn--...`), and a domain needs at least two labels. Use it in your form's validation:

```rust
let sender = Sender::parse(&form.sender).ok_or("Enter a domain or an email address")?;
```

A string in `.from(..)` that doesn't parse makes `sync` return `SyncError::Invalid` before it connects, so nothing a user types can change an IMAP command.

`Sender::parse` accepts public suffixes such as `co.uk`, and shared providers' domains such as `gmail.com`, each of which matches people who don't know each other. To refuse them in your form, turn on the `public-suffix` feature and use `Sender::parse_strict`, which checks a domain against Mozilla's Public Suffix List and a list of shared mail services (in the [reference](docs/api.md#senders)). An address on one, such as `coach@gmail.com`, still parses: for a person on a shared provider, use their address. The list has `*.sch.uk`, so `westfield.sch.uk` is refused and `westfield.surrey.sch.uk` isn't.

```toml
laravel-mailbox-sync = { version = "0.3", features = ["public-suffix"] }
```

`Sender` serializes as its string, so a `db::Json<Vec<Sender>>` column holds `["westfield.sch.uk", "coach@club.org"]`, and reading it parses each one again.

A sender you add later matches mail from then on only: one cursor stays simple and exact.

## Handle errors

```rust
match Imap::new(&account).from(senders).deliver_to(to).sync(&mut cursor).await {
    Ok(synced) => { /* ... */ }
    Err(error) if error.is_permanent() => mailbox.pause(error).await?, // your model's
    Err(error) => mailbox.back_off(error).await?,                       // your model's
}
```

`is_permanent` is true for the errors that stay until the user changes something. `Config` isn't one: it's your deploy's, the same for every mailbox, so back off and alert yourself rather than pause every family's mailbox.

| `SyncError` | When | What to do |
| --- | --- | --- |
| `AuthFailed` | The server said `NO` to the login | Pause the mailbox at once, with no retries: repeated bad logins can lock the account. Ask for a new app password. The crate makes one attempt, not three |
| `Tls` | The certificate doesn't verify, is for another name, or the handshake failed | Pause it, and say the server's certificate isn't valid |
| `Refused` | The host resolves to a private or reserved address | Pause it, and ask the user for another host |
| `FolderMissing` | The folder doesn't exist | Pause it |
| `Invalid` | A string in `from` isn't a `Sender`, the host isn't a host name, the username or password has a line break, or the server allows neither `LOGIN` nor `AUTHENTICATE PLAIN` | Pause it, and ask the user to fix it. Nothing was sent |
| `Config` | Your app's setup: trace logging is on (below), a `.trust` certificate isn't PEM, `deliver_to` is missing, or the cursor is for another folder | Not permanent: back off, log it as an error, and fix the deploy. Nothing was sent |
| `Unreachable` | DNS, connect or read timed out, the connection dropped, or the run took longer than its timeout | Back off: 15 minutes, 1 hour, 6 hours. After 24 hours of it, tell the user |
| `RateLimited` | RFC 5530's `LIMIT`, `UNAVAILABLE` or `INUSE`, or a `BYE` with one | Back off as for `Unreachable`, starting at 1 hour |
| `Misbehaved` | A response over the limits, one that doesn't parse, or a fetch reply without the date, header or body asked for | Back off, and log the host only |
| `Handler(laravel::Error)` | Your route's handler returned an error | The cursor stays before that message, and the next run hands it over again, as a webhook's `5xx` makes a provider retry, until it has failed in 5 runs and is skipped. Back off |

**Defer a message your app can't take yet.** When your handler refuses a message for a reason of your own that will pass, such as an hourly intake limit, return `Defer` rather than an error. Nothing is wrong with the message, so it doesn't use one of its 5 tries, and it's never skipped:

```rust
use laravel_mailbox_sync::Defer;

async fn family(email: InboundEmail, Params(slug): Params<String>) -> laravel::Result<()> {
    if Intake::spent(&slug).await? { // your hourly limit
        return Err(Defer.into());
    }
    // store the email
    Ok(())
}
```

The run stops at that message, with the cursor before it, and returns `Ok`, with `synced.deferred` set to `Deferred { uid, runs }`. The messages after it wait too, rather than being handed over before it, since your limit would defer them as well. The next scheduled run tries it again. `more` is never set with `deferred`, so don't run again at once. `checked_at` stays where it was. `runs` counts the runs in a row that deferred it, so a deferral that never ends shows as a count that keeps growing: alert when it passes what your limit explains, such as 8 runs, two hours at every fifteen minutes, for an hourly limit. A queued route can't defer, as it has already taken the message.

`SyncError` is `#[non_exhaustive]`, so match with a final `_` arm, and it implements `Display` and `std::error::Error`. Its `Display` is the server's own text, such as "The IMAP server refused the login: [AUTHENTICATIONFAILED] Authentication failed.", fit to log and to show the user.

A paused mailbox keeps its cursor. When the user types a new app password, test it with `check`, which logs in and `EXAMINE`s the folder like `start` but returns no cursor, then save the password and unpause. Keep the old cursor: the mail from the gap is still "after connecting", and a new cursor from `start` would skip it.

```rust
Imap::new(&ImapAccount::new(host, username, &form.password)).check().await?; // a 422 if it's wrong
```

`Display` and `Debug` never contain the password. Server text in an error is cut to 200 characters, with the username and password replaced by `[redacted]`, because a hostile server knows both and could echo them back in a `NO`.

## Store the account and the cursor

`Cursor` is `Serialize` and `Deserialize`, so keep it in one `db::Json<Cursor>` column, and save it after every run, whatever the result: it has moved past each message handed over.

`ImapAccount` has no `Serialize`, and its `Debug` shows `[redacted]` for the password, so it can't end up in a JSON response or a job's payload by accident. Store its host, username and password in your own columns, with the password encrypted:

- **With tenants**, seal it with the tenant's key, such as laravel-organization's `organization.encrypter().await?.encrypt_string(&password)`, so a purge destroys the key and the password can't be read even from a backup.
- **Without**, use `Encrypted<String>` on the model, under `APP_KEY`.

Seal the username the same way, either way: it's usually an address.

Decrypt it in the job, build the `ImapAccount`, and drop it after the run. The job's payload is the mailbox's ID only. The crate doesn't zero the password's memory on drop.

## Limit a run

```rust
Imap::new(&account)
    .max_messages(20)
    .max_message_size(25 * 1024 * 1024)
    .max_bytes(100 * 1024 * 1024)
    .timeout(Duration::from_secs(120));
```

| Limit | Default | What happens past it |
| --- | --- | --- |
| `max_messages` | 20 | The rest wait for the next run, and `more` is set |
| `max_message_size` | 25 MiB | The message is skipped as `TooLarge`, and its body is never downloaded |
| `max_bytes` | 100 MiB | The rest wait for the next run. A server that sends more than this plus 1 MiB of protocol fails the run as `Misbehaved` |
| `timeout` | 2 minutes | The run fails as `Unreachable`. The crate also gives DNS 10 seconds, each connect and the handshake 10, and a silent read 30 |

Keep the job's own timeout above `timeout`, as a backstop.

## Pick a provider

Checked on 2026-12-21. The crate speaks IMAP on 993 with implicit TLS, so a provider needs an app password, or a password, and that port.

| Provider | Host | Sign-in | Notes |
| --- | --- | --- | --- |
| iCloud | `imap.mail.me.com` | An [app-specific password](https://support.apple.com/en-us/102525), which needs two-factor authentication on the Apple Account. Apple says the username is usually the name part of the address, such as `johnappleseed` | Whether the full address works is unverified. Use the name part: `fetched_from` is then that name. Custom-domain iCloud+ addresses log in with the iCloud account (unverified) |
| Yahoo | `imap.mail.yahoo.com` | "Generate App Password" in the [account security settings](https://help.yahoo.com/kb/SLN4075.html) | The free plan can't auto-forward, which is why IMAP is useful there. Whether Yahoo throttles logins from cloud IP ranges is unverified |
| Fastmail | `imap.fastmail.com` | An [app password](https://www.fastmail.com/help/articles/1500000278342), which third-party apps must use | Choose "SSL/TLS", not STARTTLS |
| Gmail | `imap.gmail.com` | An [app password](https://support.google.com/accounts/answer/185833), for personal accounts with 2-Step Verification. Not for work or school accounts, nor under Advanced Protection | Google calls app passwords "not recommended" and could end them. IMAP is always on since January 2025, and the daily download limit is far above what a sync uses. A Gmail account's own password doesn't work |
| Other | The host the user types | A password or app password | Port 993 with implicit TLS. A server that only offers STARTTLS on 143 isn't supported |

**Not yet tested against live providers.** The crate is tested against Dovecot and a scripted hostile server, not against iCloud, Yahoo, Fastmail or Gmail. Expect to find, on a real provider:

- **Search lag.** A message may not be in the server's search index when it arrives. Each run searches the last run's new mail again, which covers a lag up to one run's interval, but a longer one still loses mail.
- **Quirks.** A provider may word a `NO` differently, format a fetch reply in a way the crate doesn't expect (it fails the run as `Misbehaved`, naming the fetch, rather than losing the mail), or throttle logins from cloud addresses.
- **Clock skew.** `since` is your server's clock, compared with the provider's `INTERNALDATE` to the second. A provider's clock that runs behind yours drops mail for the length of the skew after connecting.

Try a new provider with a test mailbox first, and report what you find.

**Outlook.com and Microsoft 365 aren't supported yet.** Microsoft ended basic authentication for Outlook accounts on 16 September 2024, and its IMAP settings ask for OAuth2. Whether an app password still logs in is unverified, and likely not. They wait for XOAUTH2 or Microsoft Graph.

If you show a list of providers in your app, fix their hosts, and offer a typed host only under "Other", so a typo-squatted host can't get a password.

## Security

The crate treats the server as hostile, and the host as something a user typed.

- **TLS only.** Implicit TLS on 993, with TLS 1.2 and 1.3 and the platform's certificate verifier, as laravel-rust's HTTP client uses. The host is both the SNI name and the name checked. There's no STARTTLS and no way to turn the checks off. `.trust(pem)` adds a root, for a private CA, and never replaces the others. Never a fallback to plain text.
- **Private networks refused.** The host is resolved first, and loopback, private, link-local (including the cloud metadata address 169.254.169.254), CGNAT, multicast, reserved and non-global IPv6 addresses are refused, as `SyncError::Refused`. The crate connects only to an address it checked, so DNS rebinding can't swap one in. `.allow_private_network()` lifts this for tests and self-hosted servers: never use it with a host a user typed.
- **Hostile responses.** A stream guard parses every response before async-imap sees it, and fails the run as `Misbehaved` when one claims more than `max_message_size` plus 64 KiB, so a `{4000000000}` literal can't make async-imap allocate. It also turns the `(` after each `BODYSTRUCTURE ` into a space: the crate never asks for one, and imap-proto recurses into a nested one with no limit, so a deep one would overflow the stack and abort the process. In a message that happens to say the words, that's the one byte changed. It caps the bytes a run reads, and fetch replies for UIDs the crate didn't ask for are ignored.
- **No raw input in commands.** A `Sender` has a restricted character set, and every string in a command is quoted.
- **Read-only.** `EXAMINE` and `BODY.PEEK`, so nothing is marked `\Seen`, moved or deleted. Only the chosen folder is read, never Junk or Spam, and only the `From` header, date and size of the matches are downloaded, with the bodies of the exact ones.
- **The password stays out of logs.** async-imap traces every command it sends, `LOGIN user password` included. Before connecting, the crate checks whether trace logging for `async_imap` is on and, if so, returns `SyncError::Config` and sends nothing. Under laravel-rust a `log` check ignores the target, so any logging channel at `trace` triggers it, even with `async_imap=off`: set `LOG_LEVEL` to `debug` or lower. The check asks laravel-rust's log bridge, which the app's commands install. A `laravel::testing` app has none until the test calls `app.init_logging()`, so without that, `LOG_LEVEL=trace` in a test doesn't trip it.
- **A spoofed `From`.** Fetched mail has no spam or DMARC verdicts, so the provider's own filtering is the only check on the sender. Fetched mail has `fetched_from` set, so your handler can treat it differently.

## Test your sync

Test against a real IMAP server: Dovecot in Docker, with a test CA. The `testing` feature puts mail in a folder and reads its flags, so your tests need no IMAP client of their own:

```toml
[dev-dependencies]
laravel-mailbox-sync = { version = "0.3", features = ["testing"] }
```

```rust
use laravel_mailbox_sync::testing;

let account = ImapAccount::new("localhost", "sam", "test-only-password").port(57993);
let imap = Imap::new(&account)
    .trust(include_bytes!("fixtures/test-ca.pem"))
    .allow_private_network()
    .folder("Test trip") // a folder for each test, since they run in parallel
    .from(["westfield.sch.uk"])
    .deliver_to("smith@family.test");
testing::create_folder(&imap).await?;
let mut cursor = imap.start().await?;

let message = "From: head@westfield.sch.uk\r\nSubject: Trip\r\n\r\nOn Friday.\r\n";
testing::append(&imap, message, laravel::now().timestamp()).await?; // received now
let synced = imap.sync(&mut cursor).await?;

assert_eq!(synced.delivered, 1);
let flags = testing::flags(&imap).await?; // each message's UID and flags
assert!(flags.iter().all(|(_, flags)| !flags.iter().any(|flag| flag == "\\Seen")));
```

`testing::append` sets the message's `INTERNALDATE`, so an older date stands for old mail moved in from another folder. Run the tests inside the application, as `laravel::testing` does, with a `Mailbox::to("{slug}@family.test")` route registered, since `sync` hands each message to `receive`. `laravel::now()` can be moved in a test, so `since` is too.

Dovecot 2.4's image logs in any username with the password in `USER_PASSWORD`, serves IMAPS on 31993 inside the container, and reads its certificate and key from `/etc/dovecot/ssl/`:

```yaml
# compose.yaml
services:
  dovecot:
    image: dovecot/dovecot:2.4.5
    environment:
      USER_PASSWORD: test-only-password
    ports:
      - "127.0.0.1:57993:31993"
    volumes:
      - ./tests/fixtures/localhost.pem:/etc/dovecot/ssl/tls.crt:ro
      - ./tests/fixtures/localhost.key:/etc/dovecot/ssl/tls.key:ro
```

Make the CA and the `localhost` certificate once, in `tests/fixtures`. RSA keys work with any `openssl`, including macOS's LibreSSL, which writes EC keys with explicit curve parameters that rustls refuses. macOS's verifier also wants the `serverAuth` usage, a name in `subjectAltName`, and at most 825 days:

```sh
openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=Test CA" -keyout ca.key -out test-ca.pem \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign"
openssl req -newkey rsa:2048 -nodes -subj "/CN=localhost" -keyout localhost.key -out localhost.csr
printf 'extendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost\n' > localhost.ext
openssl x509 -req -in localhost.csr -CA test-ca.pem -CAkey ca.key -CAcreateserial -days 825 \
    -extfile localhost.ext -out localhost.pem
chmod 644 localhost.key # Dovecot reads it as its own user
```

Keep `ca.key` out of the repository, or delete it: the certificates are enough. Dovecot allows a user 10 connections from one address, so run at most 5 Dovecot tests at once, or raise `mail_max_userip_connections`.

## Not supported yet

- STARTTLS, so servers that only offer port 143.
- Gmail's API and Microsoft Graph, and XOAUTH2, so Outlook.com, Microsoft 365 and Gmail work or school accounts.
- IDLE. A 15-minute poll needs no open connection. IDLE would hold one for each mailbox in a long-running worker.
- More than one folder in a run. Make one `Imap` for each.
- Verifying the sender with the provider's `Authentication-Results`. The provider's filtering is trusted.
- Marking, moving or deleting what was fetched.

## Testing the crate

`cargo test` runs the unit tests beside the code and the integration tests in `tests/`. Those that need Dovecot skip unless `DOVECOT_TEST_PORT` is set, and fail when `CI` is set without it:

```sh
export DOVECOT_TEST_PORT=57993
docker compose up --detach --wait
cargo test --all-features
docker compose down -v
```

A scripted hostile TLS server runs inside the tests: huge literals, endless responses, a byte every 29 seconds, a `NO` that echoes the password, a certificate for another name, and fetch replies for UIDs nobody asked for. The test certificate expires on 2029-03-25: `tests/fixtures/make-test-certificates.sh` makes a new one.

## License

MIT. See [LICENSE](LICENSE).
