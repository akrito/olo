# Mail: any IMAP and SMTP server

A plan for letting Olo Mail read and send mail through any provider that
offers IMAP and SMTP, the way Thunderbird, Apple Mail and K-9/Thunderbird
for Android do: the person types an address and a password, Olo finds the
servers, and a manual form is there when it can't.

Status: bundles 1, 2 and 4 are built on the `mail-imap-smtp` branch
(2026-12-12 and 2026-12-13), except for the parts that "Not built yet"
lists at the end. Bundle 3, OAuth for Microsoft, has not been started.
The plan below says what was built where it differs from what was first
proposed.

## What Olo had before this work

This is the account model as it was on 2026-12-12, before the bundles
below. Olo Mail already spoke IMAP and SMTP natively (`crates/mail`,
HACKING.md "Mail's engine"), and the protocol code was generic. What was
closed was the account model around it:

- `Provider` has two variants, `Gmail` and `Fastmail`
  (`crates/mail/src/lib.rs:65`). Each maps to a fixed IMAP host
  (`Provider::host`, a `&'static str`) and a fixed SMTP host
  (`Provider::smtp_host`, `smtp.rs:35`).
- `Server::Tls(&'static str)` always connects to port 993
  (`lib.rs:704`). There is no STARTTLS for IMAP on 143, and this plan
  keeps it that way (see "TLS and STARTTLS" below).
- `Session::open_at` signs in with `LOGIN address password` or
  `AUTHENTICATE XOAUTH2`. The login name is always the address. There is
  no `AUTHENTICATE PLAIN`, no check of `LOGINDISABLED`, no capability
  read before signing in.
- SMTP tries 465 with TLS, then 587 with STARTTLS, and signs in with
  `AUTH PLAIN` or `AUTH XOAUTH2`. `AUTH LOGIN`, which some older servers
  offer alone, is missing.
- Provider rules are hard-coded: `Session::elsewhere` (which mailboxes
  the one-time-code watch looks in), `Provider::keeps_sent` (whether the
  app appends to Sent), and Gmail's label handling in `sync::act_in`.
- Mailbox names are used as the server sends them. IMAP sends non-ASCII
  names in modified UTF-7 (RFC 3501 5.1.3), so a German provider's
  `Entw&APw-rfe` would show as that string instead of "Entwürfe".
  `Role::of` falls back to English names only.
- App passwords are kept in the keyring under the address alone
  (`attributes(address)`), not under the account id.
- Accounts are added only in Preferences ▸ Integrations, on the Google
  and Fastmail tabs. Mail's "Add an Account…" opens that panel.

So the work was mostly around the engine: an account that carries its own
servers, the sign-in and TLS variants real servers need, discovery, and a
place to set it up. The sync, store, book and app need small changes.

## How other clients set up an account

### Finding the servers

Thunderbird's order is the de facto standard, and the IETF mailmaint
group is writing it down as `draft-ietf-mailmaint-autoconfig` (Ben
Bucksch; revision 06, June 2026). For `fred@example.com`:

1. A configuration file bundled with the client or placed by an admin.
2. The provider's own file over HTTPS:
   `https://autoconfig.example.com/mail/config-v1.1.xml?emailaddress=fred@example.com`,
   then `https://example.com/.well-known/autoconfig/mail/config-v1.1.xml`.
   Thunderbird then tries the same over plain HTTP.
3. Mozilla's ISPDB: `https://autoconfig.thunderbird.net/v1.1/example.com`
   (Thunderbird now also uses `live.thunderbird.net`). It covers the large
   providers (GMX, web.de, T-Online, iCloud, Yahoo, mailbox.org, Posteo).
4. The domain's MX record. A domain hosted elsewhere (MX at
   `aspmx.l.google.com`, `*.mail.protection.outlook.com`) is looked up
   again in the ISPDB by the MX host's domain.
5. DNS SRV records, RFC 6186 and RFC 8314: `_imaps._tcp`,
   `_submissions._tcp`, then `_imap._tcp` and `_submission._tcp`.
6. Guessing: `imap.`, `mail.` and the bare domain on 993 (TLS) and 143
   (STARTTLS); `smtp.` and `mail.` on 465 (TLS) and 587 (STARTTLS). Each
   probe reads only the greeting and capabilities. Credentials go to no
   server before the person has seen what was found.

Microsoft's Autodiscover is for Exchange (EWS, ActiveSync). It is not
needed for IMAP.

The XML (`clientConfig` version 1.1) lists `incomingServer` and
`outgoingServer` entries, each with hostname, port, `socketType`
(`SSL`, `STARTTLS`, `plain`), `username` with placeholders
(`%EMAILADDRESS%`, `%EMAILLOCALPART%`), and `authentication`
(`password-cleartext`, `OAuth2`, `password-encrypted`, …). It may also
carry a link to where the provider's app passwords are made.

### Signing in

- Most providers take the account password or an app password over TLS,
  with `AUTHENTICATE PLAIN` (SASL-IR, RFC 4959) or `LOGIN`.
- Microsoft requires OAuth 2. Basic authentication to every Outlook.com
  account ended on 16 September 2024, app passwords included, for IMAP,
  POP and SMTP. Microsoft 365 work accounts have the same rule.
  Thunderbird signs in through Microsoft's sign-in page and uses
  `AUTHENTICATE XOAUTH2` with the scopes
  `https://outlook.office.com/IMAP.AccessAsUser.All` and
  `https://outlook.office.com/SMTP.Send`.
- Yahoo and AOL offer OAuth 2 to approved clients and app passwords to
  everyone. iCloud takes only app-specific passwords.
- The standard for OAuth over SASL is `OAUTHBEARER` (RFC 7628). Google
  and Microsoft also take the older `XOAUTH2`, which Olo already has.

### Talking to servers that differ

Modern clients read capabilities and adapt. The ones that matter here:

| Capability | Why | Before | Now |
|---|---|---|---|
| IMAP STARTTLS (143) | servers without implicit TLS | left out on purpose | left out on purpose |
| SMTP STARTTLS (587), required | Microsoft 365, Outlook.com, iCloud | done | done |
| `LOGINDISABLED`, `AUTH=PLAIN`, SASL-IR | which sign-in to use | LOGIN only | done |
| `ID` (RFC 2971) | NetEase (163.com, 126.com) refuses SELECT without it | missing | done |
| `NAMESPACE` (RFC 2342) | Courier and older Dovecot put folders under `INBOX.` | missing | not built yet |
| `SPECIAL-USE` (RFC 6154), localized names otherwise | finding Sent, Drafts, Trash | flags, English names | flags, then names in many languages |
| modified UTF-7 names, `UTF8=ACCEPT` (RFC 6855) | non-ASCII folder names | missing | UTF-7 done; `UTF8=ACCEPT` not built yet |
| `MOVE`, `UIDPLUS`, `IDLE` | already used, with fallbacks | done | done |
| `CONDSTORE`/`QRESYNC` (RFC 7162) | fetch only changed flags; vanished UIDs | missing (all flags asked) | not built yet |
| `COMPRESS=DEFLATE` (RFC 4978) | less traffic on big mailboxes | missing, later | missing, later |
| SMTP `AUTH LOGIN` | older submission servers | missing | done |
| SMTP `SIZE`, `SMTPUTF8` | a clear error before a big upload; non-ASCII addresses | missing | done |

### Security lessons

- RFC 8314 says to prefer implicit TLS (993, 465) over STARTTLS.
- The "NO STARTTLS" study (Poddebniak et al., USENIX Security 2021) found
  most clients vulnerable to response injection around STARTTLS: bytes
  sent before the TLS handshake were read as if they came through TLS.
  A client must drop everything buffered when it starts TLS, and fail
  when the server sends anything after its `OK` to STARTTLS.
- A client must never fall back to plain text because TLS failed, and
  never send a password before TLS is up. Olo should not offer plain
  connections at all, except to loopback (Proton Bridge, the stand-ins).

### TLS and STARTTLS

Decided 2026-12-12. STARTTLS has no flaw of its own. The
known attacks use two client mistakes: treating TLS as optional, so a
network can strip the server's offer and read the password, and reading
bytes that came before the handshake as if they came through TLS. Olo
makes neither, but it supports STARTTLS only where it has to:

- **IMAP: implicit TLS on 993 only.** No common provider lacks port
  993 (mailbox.org, iCloud, Microsoft, Yahoo, GMX and Posteo all offer
  it). A server that offers only 143 gets a clear error naming the
  port, and nothing is sent to it. Olo has no IMAP STARTTLS code, and
  adds none.
- **SMTP: implicit TLS on 465 first, STARTTLS on 587 where a provider
  offers nothing else.** Microsoft 365 (`smtp.office365.com`),
  Outlook.com (`smtp-mail.outlook.com`) and iCloud (`smtp.mail.me.com`)
  take submissions only on 587 with STARTTLS. Without it, those accounts
  could read mail but not send it. The code is there today and stays
  strict: STARTTLS is required (a server that doesn't offer it is left
  before any password is sent), and bytes already buffered after the
  server's `OK` end the connection (`smtp.rs:132`).
- Self-signed servers (a home Dovecot, Proton Bridge on localhost) need a
  certificate exception. Thunderbird keeps a per-server exception after
  the person confirms the fingerprint. A changed certificate later must
  fail loudly.

## The plan

Four bundles, in the order CLAUDE.md asks for ("Work in large bundles").
Each is built and tested as a whole.

### Bundle 1: the engine takes any server (`crates/mail`)

1. **An account that carries its servers.** Built as `Provider::Imap`
   (shown as "IMAP"). Its accounts are kept in a list of their own,
   `mail-imap.json` beside `mail.json` (`olo_mail::servers`), so
   existing `mail.json` files read unchanged:

   ```rust
   pub struct Endpoint { pub host: String, pub port: u16, pub security: Security, pub pinned: Option<String> }  // IMAP: Tls or Plain
   pub struct SmtpEndpoint { pub host: String, pub port: u16, pub security: Security, pub pinned: Option<String> }
   pub enum Security { Tls, StartTls, Plain }   // Plain: chosen, and to loopback alone
   pub struct Servers {
       pub imap: Endpoint,
       pub smtp: SmtpEndpoint,
       pub username: String,            // often the address, not always
       pub smtp_username: Option<String>,
       pub sent_copy: SentCopy,          // Append, ServerKeeps, Detect
   }
   ```

   Each endpoint keeps its own pinned certificate (SHA-256), since the
   two servers often show different ones. `servers::servers_of` gives an
   IMAP account its endpoints; Gmail's and Fastmail's come from their
   constants as before. `Server::Tls(&'static str)` became
   `Server::Remote(Endpoint)`; `Submission::of` reads the account's SMTP
   endpoint and keeps the 465 to 587 fallback only for Gmail and Fastmail,
   whose servers are known. The account id stays `provider:address`
   (`imap:fred@example.com`).

   A refusal says what kind it is (`olo_mail::Trouble`: not found, no
   answer, port 143, no STARTTLS, TLS not agreed, certificate, sign-in,
   a control character in a user name or password, plain text to
   another computer, stopped, other) beside its English words
   (`olo_mail::Failed`). Preferences says each kind in the person's
   language and frames the field it is about, and quotes the server's
   own reply for a refused sign-in. Any text a server sends is shown or
   logged only with its control characters and runs of spaces collapsed,
   and cut at 160 characters.

   The list is written whole to a temporary file, synced and renamed
   into place, and a list that can't be read is an error rather than an
   empty list that the next save would write over. An edit replaces the
   old account in the same write. What an account reaches (its IMAP
   host, port, security and user name) is kept beside its files in
   Mail's store: when it changes, the store forgets that account's
   mailboxes and messages, and the app and the service start its worker
   and watches again, so nothing from the old server is shown as the
   new one's.

2. **Keyring under the account id.** An IMAP account's password goes
   under `("service","mail"),("account", id)`. Existing entries keyed by
   address stay where they are. A separate SMTP password, under its own
   key when the two differ, is not built yet: both servers are signed in
   to with the one password, each with its own user name.

3. **IMAP sign-in as real servers need it.** Read `CAPABILITY` after the
   greeting (or from it), always over implicit TLS. A `PREAUTH` greeting
   is signed in already: no credentials are sent, and `CAPABILITY` is
   read as after a sign-in. The greeting and `CAPABILITY` are matched
   without regard to case. A password is sent exactly as typed: only
   Google's and Fastmail's app passwords, which they show in groups,
   lose their spaces. A user name or password holding a control
   character is refused before anything is sent. Sign in with
   `AUTHENTICATE PLAIN` (SASL-IR where offered), `LOGIN` where PLAIN is
   absent, never either under `LOGINDISABLED`; `XOAUTH2` or
   `OAUTHBEARER` for tokens. Send `ID ("name" "Olo Mail" "version" …)`
   where offered. Read `CAPABILITY` again after sign-in, since servers
   change the list.

4. **Folders by any server's rules.** Decode and encode modified UTF-7
   in `imap::list_all` and every command that names a mailbox (built:
   `utf7`). Extend `Role::of` with the localized names special-use-less
   servers use ("Gesendet", "Gesendete Objekte", "Entwürfe",
   "Papierkorb", "Gelöschte Elemente", "Spam", "Envoyés", "Brouillons",
   "Corbeille", "Elementos enviados", …), as data in `data/` rather than
   code (built: `data/mail/folder-names.json`). Not built yet: `ENABLE
   UTF8=ACCEPT` where offered, and reading `NAMESPACE` to keep the
   personal prefix for folders Olo creates.

5. **Provider rules become server rules.** `Session::elsewhere` uses the
   Fastmail rule (RFC 6154 flags) for `Other`. Gmail's label handling in
   `sync` keys off `X-GM-EXT-1`, which it already reads, rather than the
   provider. `keeps_sent` becomes `SentCopy`: Gmail `ServerKeeps`,
   Fastmail `Append`, IMAP accounts `Detect`. Office 365 and Yahoo file
   sent mail themselves, and a blind append would show every message
   twice. Detect, as built: after sending, Mail searches Sent for the
   Message-ID (`UID SEARCH HEADER Message-ID`). SMTP's 250 comes before
   a server files its copy, so where it isn't there yet, Mail waits on
   Sent for the server to say a message came (IDLE, or NOOP where the
   server lacks it) and searches again, for 5 seconds at most, then
   appends only if it still isn't there. The wait is on the connection,
   not a timer, and ends when the connection is shut.

6. **SMTP for any server.** Pick the mechanism from EHLO's `AUTH` list,
   and only from it: PLAIN, else LOGIN, for a password; XOAUTH2, else
   OAUTHBEARER, for a token. Where none of those is offered, say which
   the server offers. Nothing is tried that the server didn't advertise. Check `SIZE` before sending and
   say how large the server allows. Use `SMTPUTF8` when an address isn't
   ASCII, and say so when the server lacks it. Quote the enhanced status
   code (`5.7.139`) in the error, since that is what a provider's help
   page names.

7. **Certificates.** The platform verifier stays the rule. When it
   rejects a certificate, the error carries the certificate's SHA-256
   fingerprint, subject and issuer, so the setup form can show them and
   ask. Once the person confirms, the account keeps the fingerprint in
   that endpoint's `pinned`. A pin is an exception, not a replacement: a
   certificate the system trusts is still accepted at that endpoint, and
   the pinned one is accepted besides it. A third certificate is
   refused: the account's row on the IMAP tab says its certificate isn't
   trusted, and Edit Account… asks about the new one in an alert that
   names both fingerprints. The refused certificate travels with that
   attempt's error (`Failed::untrusted`), never in a store shared by
   other attempts, and it carries the host and port: the dialog pins it
   for the server that showed it, at that port, and only while the
   person's fields still name it. A pin goes when its endpoint's host,
   port or security changes, and when the address changes.

   Plain text is the person's choice, never Olo's inference: each
   server's Security menu has "None, this computer only", for Proton
   Bridge on localhost, and Olo refuses it for any host that isn't
   loopback before a byte is sent. A host name never makes a connection
   plain by itself. Port 143 is allowed only with "None".

8. **Sync of large mailboxes (CONDSTORE/QRESYNC).** Where the server
   offers them, keep `HIGHESTMODSEQ` per folder in `folders.json` and ask
   `FETCH … (FLAGS) (CHANGEDSINCE n)` instead of every kept message's
   flags; with QRESYNC, `SELECT … (QRESYNC (…))` also says which UIDs
   vanished. This keeps a full pass cheap at rest ("Fast and light").
   It helps Fastmail and Dovecot users today too. Not built yet.

### Bundle 2: finding the servers (`crates/mail/src/discover.rs`)

`discover(address, cancel) -> impl Iterator<Item = Step>` on a worker
thread, streaming each step ("Asking example.com…", "Looking up
example.com's mail servers…") and cancellable, as "The responsiveness
rule" asks. The order is Thunderbird's with two changes for safety:

1. Known providers bundled as data (`data/mail/providers.json`): Gmail
   and Fastmail point to their Integrations tabs; Outlook.com and
   Microsoft 365 to OAuth; iCloud, Yahoo and AOL to their app-password
   pages.
2. The provider's own `config-v1.1.xml`, HTTPS only (no plain HTTP: a
   network could hand back any server), with `ureq` and the platform
   verifier as Olo's other HTTP calls use, parsed with `roxmltree`
   (the file is small and read once, so a tree is simpler than a
   stream). Only the domain is asked: the address isn't put in the URL.
   Redirects are followed by hand, at most three, each to HTTPS on a
   public address. The file's `emailProvider` must name the address's
   domain, so a domain can't hand out a file it doesn't own.
3. Not the ISPDB (decided 2026-12-13). Asking it sends the domain to
   Mozilla, and a shipped copy would be a second list beside
   `providers.json` that has to be kept current. A provider the other
   steps miss is set up by hand; one that people ask for is added to
   `providers.json`.
4. MX lookup, then step 1 again for the MX host's registrable
   domain (`psl` is already in the workspace). Built with a resolver of
   its own (`crates/mail/src/dns.rs`) rather than `hickory-resolver`:
   only MX and SRV are asked, of the nameservers in `/etc/resolv.conf`,
   over UDP and again over TCP where the answer was cut short.
5. SRV records (RFC 6186, 8314): `_imaps._tcp` for IMAP (`_imap._tcp`
   is ignored), `_submissions._tcp` before `_submission._tcp` for SMTP.
6. Guessed hosts, probed in parallel with a short deadline each: IMAP
   on 993 only; SMTP on 465, then 587 with STARTTLS. A probe reads the
   greeting and capabilities, nothing more.

A provider file that lists IMAP only with `STARTTLS` or `plain` is
treated as no IMAP entry, and the search goes on to the next source.

Whatever a step names is checked before it is shown. A server on a
private, loopback or link-local address is left out, so a domain's file
or DNS can't point Olo at the person's own network. A server that the
domain's file or its DNS names at another domain is shown with a
warning ("These servers are at …, not at your address's domain")
before anything is sent to it.

The resolver takes an answer only as RFC 5452 says: a response to a
standard query, with the query's id, the question asked (name, type and
class IN), and records of class IN owned by the name asked or by a
CNAME reached from it. Compression pointers are followed only
backwards, within the message. An answer still cut short after TCP is
taken as no answer.

What it returns is a `Servers` with how it was found. Continue needs
the address alone. Nothing is signed in to until the person presses
Add Account, and then only to the servers shown. Stop ends a search or
a sign-in at its next step, and what an ended one finds afterwards is
let go of. A password kept for an account goes only to the servers and
user names it was kept for: change the address, a server, a port, the
security or a user name, and the password must be typed again.

### Bundle 3: OAuth for Microsoft (and later Yahoo)

Outlook.com and Microsoft 365 can't be read without it, so the plan isn't
done without this bundle. It reuses the flow `crates/google` has for
Google accounts (system browser, PKCE, loopback redirect, refresh token in
the keyring) behind a provider-neutral `oauth` module. It needs Olo's own
Microsoft Entra application id (a public client). `Auth::Token` gains the
mechanism to use (`XOAUTH2` today, `OAUTHBEARER` for providers that take
it). Whether Microsoft accounts get an Integrations tab of their own, as
Google's do, is a question below.

### Bundle 4: setting it up (Preferences ▸ Integrations ▸ IMAP)

A new Integrations tab named "IMAP", beside "CalDAV", which is also
named for its protocol. Like the CalDAV tab
(`apps/preferences/src/caldav.rs`) it lists the accounts with how each
stands. Adding an account happens in a dialog of its own, so the tab
keeps its height and the dialog keeps its own.

- **The tab:** a list of two-line rows, problems first. A healthy row
  is quiet: `Name · address`, its incoming server under it in grey, and
  how it stands in the Status column ("Connected, 14 mailboxes"). A row
  that can't sign in reads `Name · Can't sign in` in error red, the
  reason under it in grey, and has Edit Account… where its status would
  be. The footer has Add an IMAP Account…, Edit Account…, Remove Account,
  then `Checked HH:MM` and Check Again, as on the other tabs. Edit
  Account… opens the same dialog, filled in. Remove Account is
  confirmed in place as an alert is (a 32 pt warning icon, a bold
  title, the consequence, Cancel the default). Each check runs on a
  worker; a newer check, or the tab closing, stops an older one at its
  next account.
- **The Add an IMAP Account dialog** (a child of Preferences, floating,
  `fits_content`) shows every field from the start and never adds or
  hides one, so its height is the same in every state:
  - Account: name, address, password, and a fixed note about app
    passwords.
  - Servers: Incoming (server, port 993, a `MenuField` for Security
    with TLS and "None, this computer only", user name) and Outgoing
    (server, port, a `MenuField` for Security with TLS, STARTTLS and
    "None, this computer only", user name) side by side. The fields are
    disabled and empty until the lookup has run, then filled and
    editable. Changing Security changes the port when it still holds
    the other one's default (993 and 143; 465 and 587).
  - One status block at the top of Servers, a line and two more for
    why, the same height whatever it says, holds every message the
    dialog gives: what Olo is asking (with a spinner and Stop, while
    looking up and while signing in), where the settings came from,
    that nothing has been sent yet, or the one problem to fix (a red
    line and a grey reason; the field it concerns gets the error
    frame). An incoming port of 143 is refused there, with the reason,
    unless Security is "None", and "None" is refused for a server that
    isn't on this computer.
  - The footer has Cancel and a default button that reads Continue
    before the lookup and Add Account after it.
- **Looking up:** Continue runs discovery, with the address alone; the
  password is needed only to add the account. Name, address and
  password are disabled while it runs, and its progress takes the
  status block. Changing the address afterwards drops what was found
  and trusted for the old one.
  The address of a known provider with its own tab (Gmail, Fastmail)
  points there instead, with a button that opens that tab. A provider
  that wants an app password says so and links to its page, as the
  Fastmail tab does. When nothing is found, the status block says so
  and the server fields open empty for manual entry.
- **Trying:** Add Account signs in to IMAP, lists the mailboxes, opens
  an SMTP connection and signs in (no message sent). The fields are
  disabled meanwhile. A failure is stated once in the status block,
  with what to change and the server's own words: wrong password, a
  host not found, a server that wants OAuth. The dialog closes when
  both servers took the account, and the new row appears on the tab.
  Cancel is off while the account is being kept. A password typed is
  kept in the keyring under a new name for this version of the account
  first, then the list is written, under a lock, with the account
  naming it; if the list can't be written, the new password is taken
  out again, and the last version's password is removed only after the
  list is written. An address another account has is refused before
  anything is written. Closing the dialog stops what it set going.
- **A certificate not trusted** opens a BeOS alert over the dialog (a
  32 pt warning icon, the consequence, issuer, expiry and SHA-256
  fingerprint), with Trust This Certificate and Cancel, which is the
  default button, so Return never trusts a server by accident. A Trust
  counts only for the try that was refused, at the host, port and
  security it was refused with.
- Mail's "Add an Account…" opens the tab and this dialog. The one-time
  code watch reads these accounts too, since `olo_mail::accounts()`
  lists them.

The tab and the dialog follow the design lessons in CLAUDE.md, fit
1280 × 800 with `fits_content`, and are checked light, dark and night
at 1×, 1.5× and 2×, the tab in every tiling layout too. Their words go
into every catalog in `data/words`.

For agents: the dialog is readable and drivable through Agent Screens as
every kit window is, and the engine's `discover` and `check` are a
documented API. An `olo mail add ADDRESS` command that runs discovery
and reads the password from stdin would let an agent add an account
without the GUI; the password itself stays the person's to type.

## Testing

- **Stand-ins** (`crates/mail/src/standin.rs`) grow the variants real
  servers have: IMAP over TLS with a test certificate (which also tests
  the pinned path), a server with only `LOGIN`, one with
  `LOGINDISABLED`, SMTP on 587 that doesn't offer STARTTLS (must be left
  before any password) and one that sends bytes right after its
  STARTTLS `OK` (must be refused), modified UTF-7 and `INBOX.`-prefixed folders, no
  special-use flags with German names, SMTP with only `AUTH LOGIN` and a
  `SIZE` limit, and a server that files sent mail itself (Detect must not
  append). Each test drives the engine as the app does and fails without
  its change.
- **Discovery** against a local HTTPS server serving
  `config-v1.1.xml`, and a resolver seam at the DNS boundary for MX and
  SRV.
- **Plain text to loopback.** The crate's own unit tests treat their
  stand-ins on 127.0.0.1 as servers elsewhere, so TLS, STARTTLS's rules
  and port 143's refusal are tried against them (`plain_here` is off
  under `cfg(test)`). `tests/imap_account.rs`, built without that,
  tries the plain way a Proton Bridge account takes.
- **Real servers, by hand, once per bundle:** Dovecot and Stalwart in a
  container (Stalwart is Rust and does CONDSTORE, QRESYNC and
  OAUTHBEARER), Proton Bridge on loopback, and accounts at iCloud,
  Yahoo, GMX or web.de, mailbox.org or Posteo, and Outlook.com after
  bundle 3.

## Left out on purpose

- **POP3.** Few people choose it now, it can't keep folders or flags in
  step, and every provider that offers POP also offers IMAP.
- **Exchange EWS, ActiveSync and Microsoft Graph.** IMAP with OAuth
  covers Outlook.com and Microsoft 365 mail.
- **JMAP** (RFC 8620/8621). Fastmail's own protocol would bring server
  snooze and masked addresses; it is a separate piece of work.
- **Plain-text connections** to anything but loopback.
- **IMAP STARTTLS** (port 143). Every common provider offers 993, and
  RFC 8314 prefers implicit TLS. SMTP keeps STARTTLS on 587 for the
  providers that offer nothing else ("TLS and STARTTLS").

## Not built yet

What the plan asks for and the branch doesn't have, each for a later
bundle:

- `NAMESPACE` and the personal prefix, and the `INBOX.`-prefixed
  stand-in that tests it.
- `ENABLE UTF8=ACCEPT`.
- A separate SMTP password.
- CONDSTORE and QRESYNC (bundle 1, item 8).
- OAuth for Microsoft (bundle 3). Until then the dialog says that
  Outlook.com and Microsoft 365 need a sign-in Olo doesn't have yet.
- `olo mail add`, the command line for adding an account.

## Open questions

1. Answered (2026-12-13): the ISPDB is not asked, live or as a copy
   (step 3 above). Its data is under the MPL 2.0, 160 providers in
   about 245 KB, if entries are ever taken into `providers.json`.
2. Microsoft OAuth needs an Entra application registered for Olo. Who
   registers it, and does Microsoft get its own Integrations tab like
   Google, or a sign-in button inside the IMAP tab?
3. Should the IMAP tab take Gmail and Fastmail addresses too (as plain
   IMAP accounts with an app password), or always send them to their
   own tabs? Their tabs connect Calendar and Drive as well, so sending
   them there seems right.

## Sources

- Thunderbird autoconfiguration: <https://wiki.mozilla.org/Thunderbird:Autoconfiguration>,
  ISPDB lookups in <https://bugzilla.mozilla.org/show_bug.cgi?id=971347>
- `draft-ietf-mailmaint-autoconfig`: <https://datatracker.ietf.org/doc/draft-ietf-mailmaint-autoconfig/>
- Microsoft, the end of basic authentication for Outlook.com:
  <https://support.microsoft.com/office/c5d65390-9676-4763-b41f-d7986499a90d>
- RFC 6186 (SRV for mail), RFC 8314 (implicit TLS), RFC 9051 (IMAP4rev2),
  RFC 6154 (special use), RFC 6855 (UTF-8), RFC 7162 (CONDSTORE/QRESYNC),
  RFC 7628 (OAUTHBEARER), RFC 2971 (ID), RFC 2342 (NAMESPACE)
- Poddebniak et al., "Why TLS is better without STARTTLS", USENIX
  Security 2021: <https://nostarttls.secvuln.info/>
