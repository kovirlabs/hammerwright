+++
title = "Security overview"
description = "Answers to the questions a customer's security questionnaire asks: what Hammerwright does, what the operator must do, what is not provided, and the test that shows each answer."
weight = 55
+++

Checked against commit
[`5c40018`](https://github.com/kovirlabs/hammerwright/commit/5c40018) of
`v0.1.3-identity` on 2027-01-01. Hammerwright is pre-1.0; check the page again for the
version you run.

Hammerwright is software you host. "The product" below is the engine, the
control room and the files in `deploy/`. "The operator" is whoever runs
them: you, or the company hosting a site for you. Each section has three
parts (what the product does, what the operator must do, what is not
provided) and names the test that shows it. The tests are in the
[repository](https://github.com/kovirlabs/hammerwright), and you can run
them yourself.

## Short answers

| Question | Answer |
| --- | --- |
| Independent penetration test? | **No**, not yet. The [reviews in the repository](https://github.com/kovirlabs/hammerwright/tree/main/docs/security-reviews) are the project's own |
| SOC 2 report or ISO 27001 certificate? | **No**, neither, for the project or the software. The [mapping below](#control-mapping) is a starting point for an operator |
| Multi-factor sign-in? | Yes: passkeys that check a PIN or biometric. Required by default for administrators and developers. An administrator can [require a second factor](/docs/admin/#sign-in-rules-for-each-role) of each other role; that is off by default |
| Single sign-on? | [OpenID Connect](/docs/oidc/) in a build with `oidc`, [SAML 2.0](/docs/saml/) in one with `saml`. [SCIM 2.0](/docs/provisioning/) makes and blocks accounts, off by default |
| Encrypted in transit? | Yes from the browser to the front door, with the shipped Caddy files. Connections behind it are [the operator's to secure](#encryption-in-transit) |
| Encrypted at rest? | Partly. Accounts' names and addresses, credentials and two-factor secrets are, once the site has a key; backups are if you turn it on. Content, form submissions and uploads are [not encrypted by the product](#encryption-at-rest) |
| Audit log? | Yes, for content, roles, privacy requests and operations, with an export to a SIEM. Sign-ins are [not in it](#logging-and-audit) |
| Tested backups? | Yes, with point-in-time restore, encrypted if you turn it on. Copies elsewhere are the operator's |
| Retention and legal hold? | Yes, for [form submissions and content](/docs/retention/). Not for [every store](/docs/retention/#what-has-no-rule-yet) |
| Software bill of materials? | One for each release binary, in CycloneDX. [No release has been published yet](#supply-chain) |
| Personal data erased on request? | Yes, with a [report](/docs/privacy/) of what is kept and why. Copies in backups and the audit log [stay until they expire](#privacy) |
| Telemetry sent to the project? | None |

## Access control and sign-in

**What the product does**

- Sign-in is by passkey, OpenID Connect provider or emailed code.
  Passwords are off by default, and a host can forbid them for every site
  ([signing in](/docs/admin/#signing-in)).
- Passkeys must verify the person (PIN or biometric), not only presence.
- Super-administrators, administrators and developers can never use a
  password, a two-factor code or an emailed code. Editors and contributors
  can use an emailed code only until they add their first passkey.
- When one of those privileged accounts signs in with a provider, it must
  also use its own passkey or a recovery code before it is signed in,
  whatever the provider checked and whatever `[auth] admin_passkeys` says.
  Without a passkey it is refused.
- An account from an older version that still has to choose its one role,
  and may choose a privileged one, signs in under these same rules. Other
  accounts can change it only if they could change one with that role.
- A session that began without a passkey or recovery code stops working if
  its account is given a privileged role. A passkey or recovery codes added
  in such a session don't change that: sign in again with them.
- Each content role, and members, can be made to use a second factor: a
  passkey, or a password with a two-factor code where passwords are allowed.
  Emailed codes and a provider's own checks don't meet it. Signed-in accounts
  without one are stopped at their next request.
- With [SCIM 2.0](/docs/provisioning/) a directory can make, change and block
  accounts and give roles through groups. It can't touch a privileged account
  or give a privileged role, and its tokens open nothing else.
- [SAML](/docs/saml/#what-is-checked) assertions must be signed, meant for this
  site, in date, used once, and the answer to a sign-in that began here.
- Each role can have a shorter session, a shorter idle time and a limit on
  sessions at once. People can end their own sessions, and account managers
  those of accounts that are not privileged.
- Privileged accounts cannot use the admin without a passkey, and
  administrators also need a backup for it, by default
  (`[auth] admin_passkeys`).
- No default accounts. The first administrator is made on the command line.
- Sessions live in the database; the browser holds a random token in a
  `__Host-`, `Secure`, `HttpOnly`, `SameSite=Lax` cookie and the database
  only its SHA-256. They end after 12 hours, or 2 hours idle.
- Failed sign-ins are limited per account (5 in 15 minutes) and per network
  (30). Passkeys keep working during a hold, so a stranger cannot lock the
  owner out.
- Account pages answer alike, and in the same time, whether or not an
  address has an account.
- Passwords, where allowed, need 12 characters, are hashed with Argon2id
  and can be checked against a local breached-password list.
- A sign-in from a new browser is emailed to the account's owner, with a
  "not me" link that ends every session.
- API tokens have scopes, can expire, and are stored as SHA-256
  ([tokens](/docs/api/#tokens)). Blocking an account revokes them for good.
- Other apps get access only from the person, on a consent page, in a build
  with `oauth` and off by default ([OAuth 2.1](/docs/oauth/)): PKCE is
  required, return addresses match exactly, access tokens last 15 minutes and
  work on the JSON API only, and a refresh token used twice ends the access.
  Administrators and developers confirm with their passkey first. People see
  and end their apps' access at `/account/apps/`.
- Apps can register themselves only after a super-admin turns that on with a
  passkey. The consent page marks them as not checked, and an administrator can
  block one, which ends its tokens at once.
- The admin can have [its own address](/docs/deployment/#a-separate-admin-origin)
  that answers only enrolled devices.
- The host's [control room](/docs/control-room/) is reachable only over
  WireGuard, and its operators sign in with a passkey.

**What the operator must do**

- Set `[auth] behind_proxy = true` behind a proxy, or the limits count the
  proxy's address.
- Block accounts when people leave, or let your directory do it over SCIM,
  which also ends their sessions and API tokens. With a sign-in provider
  alone, removing someone there does not end a session here.
- Protect the host shell: it can make accounts and break-glass links.
- Without a mail server, sign-in links go to the server log: treat it as
  secret.

**What is not provided**

- No LDAP, and no sign-in rule by network or country.
- SAML has no encrypted assertions, signed requests, single logout or sign-in
  started at the provider ([limits](/docs/saml/#limits)).
- A second factor is off for editors, contributors and members until an
  administrator requires it. Until then an editor who never adds a passkey
  signs in by emailed code, so their mailbox is the only factor. With a
  provider, that provider's checks are the only ones.
- The first second factor is added after an ordinary sign-in. Someone who
  already has that person's mailbox or password could add theirs first.
- `[auth] admin_passkeys = 0` lets a privileged account that is signed in
  use the admin without a passkey or a backup on file. Signing in with a
  provider still needs the passkey.

**Shown by**
[`passkeys.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-auth/tests/passkeys.rs),
[`signin.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-auth/tests/signin.rs),
[`policy.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-auth/tests/policy.rs),
[`session_policy.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-auth/tests/session_policy.rs),
[`backup.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-auth/tests/backup.rs),
[`oidc.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/oidc.rs),
[`saml.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/saml.rs),
[`saml_federation.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/saml_federation.rs)
(sign-in);
[`session_rules.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/session_rules.rs)
(a role's second factor and session limits);
[`scim.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-auth/tests/scim.rs)
and
[`scim.rs (end to end)`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/scim.rs)
(provisioning);
[`oauth.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/oauth.rs)
(apps, and attacks on the flow);
[`admin_origin.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/admin_origin.rs)
(admin address);
[`refusals.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/refusals.rs)
and
[`check-refusals.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-refusals.sh)
(equal answers and timing).

## Roles

**What the product does**

- Each account holds one role, and each role has only its own work:
  administrators manage accounts and settings but cannot edit content;
  editors cannot reach settings; developers never see form submissions
  ([accounts and roles](/docs/admin/#accounts-and-roles)).
- Custom roles grant rights per content type and per field, and can be
  [limited to sections and languages](/docs/admin/#roles-limited-to-sections-or-languages)
  of a type. Every request is checked on the server, also bulk actions,
  imports, releases, reviews and the notices about them. A test fails when an
  admin or API route is added without saying how it checks this.
- Giving or taking a privileged role waits for a second administrator. A
  single administrator confirms it with two credentials, one a passkey.
- Changing one's own passkeys or recovery codes needs a fresh check.
- The last active administrator cannot be removed.

**What the operator must do**

- Review accounts and roles regularly, and give each person an account of
  their own.
- Have at least two administrators, so changes get a second pair of eyes.

**What is not provided**

- No scheduled access reviews, time-limited roles or access reports.
- Anyone with the host shell or the database login is outside these roles.

**Shown by**
[`admin_gate.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/admin_gate.rs)
(every admin route refuses the wrong role),
[`scoped_roles.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/scoped_roles.rs)
(roles limited to sections and languages),
[`role_changes.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-auth/tests/role_changes.rs),
[`credential_recheck.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/credential_recheck.rs).

## Tenant isolation

**What the product does**

- On a host with [many sites](/docs/deployment/#many-sites-on-one-host),
  each site has its own process, Unix user, folder, database, database
  logins and site key. Systemd hides other sites' files and processes.
- The login that serves requests can read and write rows, but not change
  the schema or open another site's database
  ([two logins](/docs/databases/#two-logins-owner-and-request-role)).
- Nothing one site issues (session, API token, sign-in link, passkey,
  upload link, webhook signature) works on another.
- A memory ceiling per site and a limit for all sites together keep one
  site from starving the rest.
- Inside one site, [organisations](/docs/organisations/) can be separated
  with PostgreSQL row-level security.

**What the operator must do**

- Use the shipped units, or Ingotyard, and one site key per site.
- Give sites separate buckets, or at least separate prefixes and keys.
- Call `engine_org_rows()` for each table an organisation owns, and use two
  database logins: row-level security does not filter the owner login.

**What is not provided**

- Sites on one host share its kernel and usually one PostgreSQL server.
  They are not in separate virtual machines. A customer who needs that
  needs a host of their own.

**Shown by**
[`check-containment.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-containment.sh)
(one site's user tries to reach another's secrets, files, process, socket
and database),
[`containment.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/containment.rs)
(credentials),
[`check-slice.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-slice.sh)
(one site takes every resource),
[`org_rows.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-auth/tests/org_rows.rs)
(organisations). The containment script tests plain Unix permissions; the
systemd settings are checked as text in
[`deploy_units.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/deploy_units.rs).

## Encryption in transit

**What the product does**

- The shipped front door serves TLS 1.3 and 1.2 with forward-secret,
  authenticated ciphers only, redirects HTTP to HTTPS and sends HSTS for a
  year ([settings](/docs/deployment/#https-http-3-and-security-headers)).
- Outbound webhooks, sign-in providers and signed bucket requests must use
  HTTPS; plain HTTP is accepted only to the same machine.
- TLS in the engine is rustls. CI refuses OpenSSL as a dependency.

**What the operator must do**

- Use `deploy/Caddyfile.tls` or match its settings, and keep certificates
  renewing.
- Secure the connections behind the front door. Caddy, the
  [edge](/docs/edge/) and the engine speak plain HTTP to each other, so keep
  them on one machine or a private, encrypted network.
- Add `sslmode=verify-full` to the URL of a database on another machine.
  Without `sslmode`, the connection uses TLS if the server offers it, does
  not check the certificate and can fall back to plain text.
- Use `smtps://`, or `smtp://` with `?tls=required`, for mail.

**What is not provided**

- The engine and the edge do not terminate TLS themselves.
- `engine doctor` does not warn about a database or mail connection without
  TLS.

**Shown by**
[`check-front-door.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-front-door.sh)
(protocols, ciphers, redirect, HSTS and headers).

## Encryption at rest

| Data | How it is stored |
| --- | --- |
| Site [credentials](/docs/operations/#credentials) (API keys, the DKIM key) | **Encrypted**, ChaCha20-Poly1305, with a site key that is not in the database |
| Two-factor (TOTP) secrets | **Encrypted**, the same way |
| Accounts: names, email addresses, open invitations, session network addresses and browsers, device names, the address a sign-in provider gave, a SCIM client's id for the person | **Encrypted** once the site has a key, ChaCha20-Poly1305, each account with [a data key of its own](/docs/databases/#sealed-account-fields), which the site key or a key service wraps. Without a key: **not encrypted**. A site that had accounts before also has to [move them](/docs/databases/#moving-an-existing-site) |
| Exports of a person's data, kept for 24 hours | **Encrypted** once the site has a key |
| Backups, archived WAL and the list of erased people beside them | **Encrypted** with `[backup] encrypt = true`, ChaCha20-Poly1305, with [a key of their own](/docs/backups/#encryption). Off by default: then **not encrypted**, in a folder target readable by its owner only |
| Passwords | Argon2id hash |
| Session tokens, API tokens, apps' codes, tokens and secrets, sign-in and reset links | SHA-256 of a random value |
| Accounts: everything else, such as roles, group names, dates and a sign-in provider's id for the person | **Not encrypted** |
| Content and revisions | **Not encrypted** |
| The audit log, mail log and queued jobs, which contain people's addresses | **Not encrypted** |
| Form submissions, consent records, orders and received mail | **Not encrypted** |
| Uploaded files, including private attachments | **Not encrypted**, on disk |
| Form posts waiting for the database (spool) | **Not encrypted**, files readable by the engine's user only (0600) |
| The staging folder while a backup runs | **Not encrypted**, in a folder only its user can read (0700), removed when the backup ends |
| A restored folder | **Not encrypted** |
| The site key, database passwords and provider secrets | **Not encrypted**, in the host's environment files (0600, root's) |
| The backup key | **Not encrypted**, in the environment or a file that others than its owner and group can't read (0600 or 0640) |
| The control room's operators, passkeys and log | **Not encrypted**, in a folder only its user can read (0700) |

**What the product does**

- Keys stay out of the database and out of the backups. The data keys can be
  wrapped by a [key service](/docs/site-config/#auth-key-service), the transit
  engine of HashiCorp Vault or OpenBao. If it doesn't answer, nothing is stored
  in plain text instead.
- [`engine keys rotate`](/docs/databases/#changing-the-key) changes the site
  key while the site serves. The backup key
  [can be changed too](/docs/backups/#turning-it-on-changing-the-key).
- A base backup holds both databases of a site whose accounts are
  [in a database of their own](/docs/databases/), encrypted alike. A changed
  file, a wrong key and a missing key are refused.
- `engine doctor` says whether account fields and backups are encrypted. The
  server warns when it starts if scheduled backups have no usable key.

**What the operator must do**

- Set a site key, and move the accounts of a site that had none.
- Turn on `[backup] encrypt`.
- Encrypt the disks or volumes of the database, the sites and the backups.
  Nothing else protects what the table calls not encrypted.
- Turn on encryption in the bucket, if one holds media.
- Keep copies of the site key and the backup key away from the backups and
  from each other. Without them the encrypted values and backups are lost.

**What is not provided**

- No encryption of content, form submissions, orders, uploads or the audit
  log, and no encryption of the whole database.
- No protection from someone who takes over the running engine: it holds the
  key.
- No key service for the site key, credentials or backup key, and no support
  for a hardware module except through the key service.

**Shown by**
[`sealed_accounts.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-auth/tests/sealed_accounts.rs)
(a dump of the accounts' database shows no address or name),
[`user_keys.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-auth/tests/user_keys.rs)
(changed and copied values, rotation, a key service that goes away),
[`keys.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/keys.rs),
the tests in
[`sitekey.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-lifecycle/src/sitekey.rs)
and
[`credentials.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-lifecycle/src/credentials.rs),
and for backups
[`seal/tests.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/src/backup/seal/tests.rs)
and
[`check-restore.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-restore.sh)
(a known text of each database, a file name and the keys are not in an
encrypted backup, which restores).

## Logging and audit

**What the product does**

- The [audit log](/docs/model-lifecycle/#the-audit-log) records who made a
  change, when, from where, and the old and new values, in the same
  transaction as the change. Secrets are shown as `[redacted]`.
- It covers content, app models, redirects, item permissions, role changes,
  the rights and limits of roles, sign-in and session rules,
  accounts and groups changed over SCIM, apps that get access over OAuth,
  someone else's sessions being ended, retention rules and what they deleted,
  legal holds, withdrawn consents, exports and erasures of a person's data,
  changes of encryption keys, the password policy, feature flags, maintenance
  actions, control-room levers and compartment states.
- For accounts it covers: made, blocked, unblocked, renamed or given another
  address or role; passkeys added and removed; recovery codes made; two-factor
  codes turned on or off; a password set or reset; API tokens made and
  revoked. An entry says that an address or a name changed, not what it was or
  is. It never holds a password, code, token or key, nor what somebody called
  a passkey or a token.
- A database trigger refuses to change or delete entries, except the
  retention prune (365 days by default).
- Administrators are alerted to break-glass use, passwords being turned on,
  an owner's "not me" report, a full disk and failed jobs.
- The audit log can be [exported to a SIEM](/docs/model-lifecycle/#exporting-to-a-siem):
  `engine audit export` writes JSON Lines or CEF, and `[audit.export]` pushes
  each entry over HTTPS, signed, in order and at least once.
- Server logs can be [JSON lines](/docs/operations/#structured-logs) with a
  request id. Passwords in URLs are hidden.

**What the operator must do**

- Send the logs to a system of your own, with its own access and retention.
  For the audit log, set up `[audit.export]`; it is off by default.
- Keep the hosts' clocks in sync.
- Turn on the front door's access log if you need one; the shipped Caddy
  files do not.

**What is not provided**

- The audit log does **not** record sign-ins or failed sign-ins, nor that a
  setup or reset link was made (only its use). Sign-in holds go to the server
  log.
- Someone whose role manages accounts can't change their own role, but can
  give another account any role that isn't privileged, also one with more
  rights than theirs. Each step is in the audit log. Give that right only to
  people you would trust with every ordinary role.
- It resists accidents, not a taken-over engine: the engine's own database
  login can run the prune. Copy entries elsewhere if you need proof against
  that ([the export](/docs/model-lifecycle/#exporting-to-a-siem)).
- No intrusion detection.

**Shown by** the audit tests in
[`lifecycle.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-content/tests/lifecycle.rs)
(entries are written with the change, and edits to them refused),
[`export.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-lifecycle/tests/export.rs)
and
[`audit_export.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/audit_export.rs)
(the export skips no entry, and retention waits for it),
[`account_audit.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/account_audit.rs)
(one entry for each change of an account, without addresses or secrets)
and
[`check-control-room.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-control-room.sh)
(a lever pulled while the database is down still reaches the log).

## Backup and restore

**What the product does**

- `engine backup` copies the database, media and published pages to a
  folder or a bucket, on a schedule, with daily and weekly retention
  ([backups](/docs/backups/)).
- With WAL archiving, the database can be restored to a chosen moment. A site
  with a second database for its accounts gets both back at that moment.
- Files, WAL and manifests can be [encrypted](/docs/backups/#encryption) before
  they leave the machine, with a key that is never in the backup.
- A restore checks every file against its SHA-256. An encrypted one that was
  changed, cut short or swapped does not open.

**What the operator must do**

- Turn it on: no backup runs until `[backup]` and PostgreSQL's archiving
  are set.
- Turn on `encrypt`, and keep a copy of the backup key somewhere else.
- Keep a copy on another machine or account, and watch for failed
  `maintenance.backup` jobs.
- Back up the site folder, the site key and the control room's state
  yourself. They are left out on purpose or by design.
- Practise a restore, and set your own recovery time and recovery point.

**What is not provided**

- No hosted backup storage, no immutable copies, no promised recovery time.
- Nothing notices that someone deleted the newest backup. Use the bucket's
  versioning or object lock.

**Shown by**
[`check-restore.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-restore.sh)
(restores a site with two databases to a noted time in a fresh container, from
plain and from encrypted backups: the rows up to then and nothing after, the
files, and no keys in the backup; refused with a missing or a wrong key).

## Vulnerability handling

**What the product does**

- Problems are [reported privately](https://github.com/kovirlabs/hammerwright/blob/main/SECURITY.md).
  The targets are an answer in 5 working days, an assessment in 14 days and
  a published fix within 90.
- Fixes are announced in the changelog and release notes.
- CI checks Rust dependencies against the RustSec advisories. An ignored
  advisory needs a written reason
  ([`deny.toml`](https://github.com/kovirlabs/hammerwright/blob/main/deny.toml)).
- Every site publishes a `/.well-known/security.txt`.

**What the operator must do**

- Follow the releases and upgrade: only the latest 0.x release gets fixes.
- Patch the operating system, PostgreSQL and Caddy.
- Set `[security] contact` to an address you read.

**What is not provided**

- **No independent penetration test yet.** No bug bounty.
- The targets are a small project's, not a contract: there is one
  maintainer.
- Advisories are checked when CI runs, on a push to `main` or a pull
  request, not on a schedule. The editor's npm packages are not checked.

## Secure development

**What the product does**

- Templates escape by default, every form has a CSRF token and an `Origin`
  check, and SQL values are always bound
  ([baseline](/docs/architecture/#security)).
- Features that are not compiled in have no routes.
- Uploads are judged by their content, images are re-encoded, and visitors'
  files wait in [quarantine](/docs/media/#visitors-files-quarantine-scans-and-their-own-origin).
- CI runs formatting, linting, the test suites, dependency checks and
  accessibility checks on every pull request.
- Security-relevant choices are written down in
  [`DECISIONS.md`](https://github.com/kovirlabs/hammerwright/blob/main/DECISIONS.md),
  and larger milestones get a written security review before they merge.

**What the operator must do**

- Review your own templates and site code. They are trusted code, and the
  engine cannot protect a site from them.
- Set a `Content-Security-Policy` for your own pages. The engine sets one
  only on its own.
- Turn on malware scanning (`[media] clamav`) if visitors can send files.

**What is not provided**

- Much of the code is written by AI agents and merged by one maintainer, so
  there is no second human reviewer.
- No static security analyser or fuzzing in CI beyond the compiler and
  clippy.

**Shown by**
[`ci.yml`](https://github.com/kovirlabs/hammerwright/blob/main/.github/workflows/ci.yml),
[`host.yml`](https://github.com/kovirlabs/hammerwright/blob/main/.github/workflows/host.yml)
and
[`check-queries.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-queries.sh).

## Supply chain

**What the product does**

- Rust dependencies come only from crates.io, are locked by checksum, and
  must pass a licence list.
- Releases are built to be [reproducible](/docs/releases/#rebuilding-a-release-yourself):
  anyone can rebuild one and compare. CI builds the static preset twice and
  fails on any difference.
- The release workflow signs every file and refuses to run without a key.
- Release binaries are static and need no other package.
- The release workflow makes a
  [software bill of materials](/docs/releases/#what-is-in-a-binary-sbom) for
  each binary, in CycloneDX 1.6: every Rust crate with its checksum, the C code
  and the npm packages in it. It is signed like the archive, and a release
  whose list is missing or wrong fails.

**What the operator must do**

- [Verify the signature](/docs/releases/#verifying-a-download) of each
  download.
- Get PostgreSQL, Caddy and the system packages from sources you trust.

**What is not provided**

- **No signed release exists yet**, and the release key is not published.
  Until then, build from source.
- No SLSA provenance.
- Nobody scans the bills of materials for you after a release. Give them to a
  scanner from time to time.
- GitHub's own CI actions are pinned to a major version, not to a commit.

**Shown by**
[`release.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/release.sh),
[`check-sbom.py`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-sbom.py)
(compares each bill of materials with what was built)
and the `reproducible`, `audit` and `deny` jobs of `ci.yml`.

## Availability

**What the product does**

- Published pages are files. They are served while the database is down,
  and form posts wait on disk until it is back.
- A failing feature is [cut off](/docs/compartments/) while the rest keeps
  working, and overload refuses the least important work first.
- [Several nodes](/docs/scale-out/) can serve one site, with a replica to
  fail over to.
- Request limits, short bans for probing clients and an optional
  [edge](/docs/edge/) blunt small floods.

**What the operator must do**

- Run more than one node and a replica if you need to survive losing a
  machine, with a tool such as Patroni to promote the replica.
- Watch `/_engine/health` from outside.
- Put a CDN or your provider's protection in front against large attacks.

**What is not provided**

- No uptime promise, status page or on-call support.
- No protection against an attack that fills the network link.

**Shown by**
[`check-nodes.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-nodes.sh)
(a node, then the primary database, killed under load with no published
page failing),
[`check-db-outage.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-db-outage.sh),
[`check-compartments.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-compartments.sh)
and
[`check-edge.sh`](https://github.com/kovirlabs/hammerwright/blob/main/scripts/check-edge.sh).

## Privacy

**What the product does**

- It sends nothing to the project: no telemetry, no licence check. It
  contacts only the services you configure, plus a reverse-DNS lookup for
  clients that claim to be search engines
  ([fake crawlers](/docs/control-room/#fake-crawlers), can be turned off).
- Its own cookies are for sign-in, forms, language and messages. None is
  for tracking.
- Location and camera data are removed from JPEG, PNG and WebP uploads.
- Everything held about one person can be [exported or erased](/docs/privacy/)
  by an administrator after a fresh passkey check. A dry run lists what would
  be deleted, unlinked and kept. People can export their own data.
- An erasure deletes the account and its data key. Payment records are kept
  without the account; what a legal hold names is not touched.
- Submissions can be exported as CSV and deleted one at a time.
- Submissions can be deleted, and content archived and then deleted, by
  [retention rules](/docs/retention/) after a number of days. A
  [legal hold](/docs/retention/#legal-holds) keeps what it names from being
  deleted at all: the database refuses it.
- Content can be [archived](/docs/admin/#the-archive): off the site, feeds,
  search and the API's lists, but kept.
- A form's checkbox can be a [consent](/docs/forms/#consent-records). Each
  answer is kept with the exact words shown, the language and the time. People
  withdraw on their account page; a withdrawal is added and changes no earlier
  record.
- `engine doctor` checks the regions you state for your databases, bucket,
  backups, mail relay, key service and audit export against the ones you allow
  ([`[residency]`](/docs/site-config/#residency)). It checks your statement. It
  can't prove where a server is.
- Card details go to the payment provider's page, never to the engine.

**What the operator must do**

- Act as, or for, the data controller: the legal basis, the privacy notice,
  agreements with your suppliers and the place where data is kept.
- Set how long each form's submissions are kept
  ([retention](/docs/retention/)). Without a rule they are kept until someone
  deletes them, with the sender's address and browser if recorded.
- Put a [legal hold](/docs/retention/#legal-holds) on what must not be deleted,
  and lift it when the reason is gone.
- Check who is asking before you hand over an export or erase anything.
- Remember the copies an erasure doesn't reach: earlier backups, the audit log
  (until its retention removes the rows), and services you sent data on to.
- After restoring a backup, run
  [`engine privacy reapply`](/docs/privacy/#after-restoring-a-backup).

**What is not provided**

- No retention rule for orders, received mail, accounts or media
  ([the list](/docs/retention/#what-has-no-rule-yet)).
- No cookie or consent banner. Consent is recorded for forms only.
- No check that an address in a form belongs to the person who typed it.
- Files sent with a form are named in an export but not included.
- The project offers no data processing agreement: it never receives your
  data.

**Shown by**
[`privacy.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/privacy.rs)
(every table is known, an export holds nobody else's data, an erasure leaves
only what it names),
[`privacy_web.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/privacy_web.rs),
[`retention.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/retention.rs)
and
[`retention.rs (the database)`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-forms/tests/retention.rs)
(rules and legal holds),
[`holds.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-content/tests/holds.rs),
[`archive.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/archive.rs),
[`consents.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-forms/tests/consents.rs)
and
[`consents_web.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-cli/tests/consents_web.rs),
and for regions the tests in
[`residency.rs`](https://github.com/kovirlabs/hammerwright/blob/main/crates/engine-core/src/residency.rs).

## Control mapping

A starting point for someone who runs a hosted offering on Hammerwright and
is preparing for SOC 2 or ISO 27001. **It is not an audit, and no auditor
has reviewed it.** Using Hammerwright does not make an offering compliant.
An auditor looks at your organisation, not at this software.

"Product" means the software gives you something to point to. "Shared" means
it does part and you must do the rest. "Operator" means an organisational
control that is entirely yours.

### SOC 2 Trust Services Criteria

| Criteria | Subject | Who | Start from |
| --- | --- | --- | --- |
| CC1 | Control environment: ethics, oversight, staff | Operator | |
| CC2 | Communication and information | Operator | This page, for describing the system |
| CC3 | Risk assessment | Operator | |
| CC4 | Monitoring of controls | Operator | The check scripts can be evidence |
| CC5 | Control activities and policies | Operator | |
| CC6.1–CC6.3 | Logical access, accounts and roles | Shared | [Access control](#access-control-and-sign-in) with single sign-on and SCIM, [roles](#roles), [tenant isolation](#tenant-isolation), [encryption at rest](#encryption-at-rest) |
| CC6.4 | Physical access | Operator | Your hosting provider's report |
| CC6.5 | Disposal of data and equipment | Shared | [Privacy](#privacy): erasure and retention rules. Equipment is yours |
| CC6.6–CC6.7 | Outside threats, data in transit | Shared | [Encryption in transit](#encryption-in-transit) |
| CC6.8 | Malicious software | Shared | [Secure development](#secure-development), [supply chain](#supply-chain) |
| CC7.1 | Finding vulnerabilities | Shared | [Vulnerability handling](#vulnerability-handling) |
| CC7.2 | Monitoring for anomalies | Shared | [Logging and audit](#logging-and-audit), its export to a SIEM and its gaps |
| CC7.3–CC7.4 | Incident evaluation and response | Operator | The [control room](/docs/control-room/) has the levers |
| CC7.5 | Recovery | Shared | [Backup and restore](#backup-and-restore) |
| CC8.1 | Change management | Shared | [Secure development](#secure-development); your own changes are yours |
| CC9 | Risk mitigation and suppliers | Operator | |
| A1.1 | Capacity | Shared | [Availability](#availability) |
| A1.2–A1.3 | Backup, recovery and testing it | Shared | [Backup and restore](#backup-and-restore) |
| C1 | Confidentiality | Shared | [Encryption at rest](#encryption-at-rest) and its gaps; [retention](/docs/retention/) for disposal |
| PI1 | Processing integrity | Shared | [Model lifecycle](/docs/model-lifecycle/) |
| P1–P8 | Privacy | Shared | [Privacy](#privacy): export, erasure, consent records, retention and stated regions. The notice, legal basis and answers to people are yours |

### ISO/IEC 27001:2022 Annex A

| Theme and controls | Subject | Who | Start from |
| --- | --- | --- | --- |
| A.5, most controls | Policies, responsibilities, assets, legal | Operator | |
| A.5.15–A.5.18 | Access control, identity, access rights | Shared | [Access control](#access-control-and-sign-in) with single sign-on and SCIM, [roles](#roles) |
| A.5.19–A.5.23 | Suppliers and cloud services | Operator | [Supply chain](#supply-chain), with the bill of materials |
| A.5.24–A.5.28 | Incident management | Operator | [Logging and audit](#logging-and-audit) |
| A.5.29–A.5.30 | Continuity | Shared | [Availability](#availability) |
| A.5.33 | Protection of records | Shared | [Legal holds](/docs/retention/#legal-holds), [logging and audit](#logging-and-audit) |
| A.5.34 | Privacy | Shared | [Privacy](#privacy) |
| A.5.35 | Independent review | Operator | None exists for the product |
| A.6, all controls | People: screening, training, remote work | Operator | |
| A.7, all controls | Physical security | Operator | Your hosting provider's certificate |
| A.8.2–A.8.5 | Privileged access, restriction, secure sign-in | Shared | [Access control](#access-control-and-sign-in), [roles](#roles) |
| A.8.6, A.8.14 | Capacity, redundancy | Shared | [Availability](#availability) |
| A.8.7 | Malware | Shared | [Secure development](#secure-development) |
| A.8.8 | Technical vulnerabilities | Shared | [Vulnerability handling](#vulnerability-handling) |
| A.8.10–A.8.12 | Deletion, masking, leakage | Shared | [Privacy](#privacy) and its gaps: deletion only, masking and leakage are yours |
| A.8.13 | Backup | Shared | [Backup and restore](#backup-and-restore), encrypted if you turn it on |
| A.8.15–A.8.16 | Logging, monitoring | Shared | [Logging and audit](#logging-and-audit) and its gaps |
| A.8.17 | Clock synchronisation | Operator | |
| A.8.20–A.8.22 | Networks and their separation | Shared | [Encryption in transit](#encryption-in-transit), [tenant isolation](#tenant-isolation) |
| A.8.24 | Cryptography | Shared | [In transit](#encryption-in-transit), [at rest](#encryption-at-rest) with keys and their rotation |
| A.8.25–A.8.29 | Secure development and testing | Shared | [Secure development](#secure-development): the product's part only |
| A.8.31–A.8.32 | Separate environments, change management | Operator | [Rolling deploys](/docs/scale-out/#rolling-deploys) |
