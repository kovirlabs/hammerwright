# Changelog

All notable changes to Hammerwright are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/) (before 1.0, a minor version may
break things; breaking changes are called out). The reasons behind each
change are in [DECISIONS.md](DECISIONS.md).

## [Unreleased] - v0.1.3 identity

### Added
- **Consent records** (docs: "Forms"). `consent = "<purpose>"` on a form's
  checkbox stores each answer with the exact words shown, the language and the
  time it was sent. People withdraw on their account page; administrators
  list, filter and export consents and record withdrawals under *Consents*.
  App code asks with `cx.consents().given(..)`. The built-in newsletter form
  uses it. Exports and erasures cover the records.
- **`[residency]`** states the allowed regions and the region of each place
  data goes to. `engine doctor` lists them and fails on one that is outside or
  not stated. It checks the statement, not where a server is.
- **Export and erase what is held about a person** (docs: "Privacy"), under
  *Personal data* in the admin and with `engine privacy`. A background job
  makes a zip of JSON files, kept for 24 hours. An erasure starts from a check
  that lists what is deleted, unlinked and kept, with reasons; legal holds
  win, and payment records stay without the account. People can export their
  own data from their account page.
- `engine privacy reapply` erases people again after a backup is restored. The
  list is also kept in `erasures/` in the backup target.
- `App::personal_data` describes an app's own tables for both.
- Deleting a role writes an audit entry with the label and rights it had.
- An account can no longer change the rights or limits of a role it holds,
  unless it is a super-admin.
- Nobody can change their own role under *Accounts*; somebody else has to.
  Requests for privileged roles work as before.
- The audit log records accounts being made, blocked, unblocked, renamed or
  given another address or role, passkeys added and removed, recovery codes
  made, two-factor codes turned on or off, passwords set or reset, and API
  tokens made and revoked. Addresses and names are recorded only as changed.
  In code, the `Auth` and `TokenStore` methods for these take the `Actor`.
- **`saml` feature: sign in with a SAML 2.0 identity provider** (docs:
  "Single sign-on (SAML)"). `[[auth.saml]]` takes the provider's entity id,
  sign-on address and signing certificates (several while it changes its key).
  The site's own metadata is at `/account/saml/metadata/`. Sign-ins start on
  the site only, assertions must be signed (SHA-256 or stronger) and not
  encrypted, and the NameID must be persistent. Accounts, linking and the
  passkey for privileged roles work as with OpenID Connect. Off by default
  and in no preset.
- **SAML federations** (InCommon, and eduGAIN through your own federation;
  docs: "Single sign-on (SAML)"). `[[auth.saml_federation]]` takes identity
  providers from signed metadata: an aggregate, an MDQ service or a file, with
  the federation's certificate pinned and an allow list by entity id or
  registration authority. A background job refreshes it, the last good copy
  counts until its `validUntil`, and every signing key a provider publishes is
  accepted. People choose their provider on a page that works without
  JavaScript. Scoped identifiers must be in the provider's own scope. Needs
  `jobs`.
- `[[auth.saml]]` takes `subject` (`pairwise-id`, `subject-id`,
  `eduPersonPrincipalName`; the persistent NameID stays the default) and
  `scopes`. `[auth] saml_certificates` publishes certificates in the site's own
  metadata, the next one beside the current one.
- **SCIM 2.0 provisioning** (`roles` feature, `[auth.scim] enabled = true`, off
  by default; docs: "Provisioning (SCIM) and roles from groups"). An identity
  provider makes, changes and blocks accounts and keeps groups at
  `/_engine/scim/v2`, with a token of its own made at `/admin/security/`.
  Blocking ends sessions and API tokens at once. DELETE blocks and erases
  nothing. A client reaches only accounts it made.
- **Roles from groups**, one table at `/admin/security/` for SCIM groups, the
  claim named by `[[auth.oidc]] groups_claim` and the attribute named by
  `[[auth.saml]] groups_attribute`. The first match in the given order counts.
  Privileged roles and accounts that hold one are never touched; a try is
  refused, audited and raised as the operator alert `provisioning_refused`.
- The control room's "revoke all" also revokes SCIM tokens.
- **Sign-in rules for each role** at `/admin/security/` (docs: "Admin").
  Content roles and members can be made to use a second factor (a passkey, or a
  password with TOTP), and every role can have shorter sessions and a limit on
  how many at once. `[auth] session_hours` and `idle_minutes` are the upper
  bounds. Off by default. Stricter rules reach existing sessions at their next
  request.
- **Roles limited to sections and languages** (docs: "Admin"). A content
  role's rights on a type can cover only some sections (`path:<prefix>`,
  `term:<name>`, as in workflows) and languages. The admin's lists, counts,
  search and item pages, the visual editor and the content API keep to them,
  and no save takes an item across a limit. So do bulk actions, CSV, XLIFF
  and bundle imports, translations, releases, item schedules, shared content,
  a file's "used by" list and `engine console --as`.
- **Workflow steps follow those limits** (docs: "Editorial workflow"). A
  person decides a step only for items inside their role's limits; the Review
  page, the people to assign, notifications and due-date reminders leave out
  who can't act. The Workflows page warns of a step nobody can complete.
- Making a role and changing its rights are in the audit log.
- **`oauth` feature: the site as an OAuth 2.1 authorisation server** (docs:
  "Apps that act for an account"). Administrators register apps at
  `/admin/apps/`; people allow them on a consent page; the app gets short-lived
  tokens for the JSON API. Authorisation code with PKCE S256 only, exact
  redirect URIs, rotating refresh tokens, revocation and server metadata. Off by
  default (`[api.oauth] enabled = true`) and in no preset. Needs
  `engine migrate`.
- **Apps can register themselves** (RFC 7591) once a super-admin turns that on
  at `/admin/security/`. They are marked as not checked on the consent page, and
  administrators approve, block or remove them at `/admin/apps/`.
- **`/account/apps/`** lists the apps an account allowed, what they may do and
  their last use, and ends their access.
- The JSON API's `401` names its OAuth metadata (RFC 9728) when OAuth is on.
- **`/account/sessions/`** lists an account's own sessions and ends them.
  Account managers can end those of others on the account's admin page.
- Templates have `accounts.providers`, the sign-in providers of both
  protocols with the address their form posts to (`start`). `accounts.oidc`
  stays as it was; a site with its own `login_form` needs the new list to
  show SAML providers.
- **An optional users database with logins of its own** (docs: "Databases").
  `[database] users_url` (`ENGINE_DATABASE_USERS_URL`), with owner, direct
  and replica URLs, opens a second pool that takes its part of
  `max_connections`. A new site with it keeps accounts, sessions,
  credentials, roles, organisations and API tokens there, where the site's
  login can't read them. A site without it keeps one database as before.
- **`engine db split`** moves an existing site's accounts to a users database
  (docs: "Move accounts to a users database"), with a dry run. Account changes
  pause on every node while it copies and compares; published pages keep
  serving, and sessions, passkeys and API tokens survive. `engine db unsplit`
  goes back, losing account changes made since; `engine db drop-old-accounts`
  removes the old tables. `engine migrate roles --users-only` prints the SQL
  for the second database. `engine doctor` suggests the move.
- **Migrations have a target.** `-- migrate:target users` puts a migration in
  the users database. `engine migrate`, `--status`, `rollback`, `lint`,
  `engine doctor`, the health detail and readiness cover both databases.

- **Sealed account fields** (docs: "Databases"). With a site key set, session
  addresses and browsers, known devices' names and providers' email addresses
  are stored encrypted, with a random data key per account. Existing rows are
  sealed in the background at the next start. Without a key nothing changes,
  and `engine doctor` says the fields are plain. A running server can read
  them, and losing the key loses them.
- **Account addresses and names are sealed too**, and those of invitations
  (docs: "Databases"). Accounts are found by a keyed hash of the address. A new
  site with a key starts that way. **An existing site moves with `engine keys
  move-accounts`, once every node runs this release**; until then nothing
  changes. `--prepare` and `--back` go back. `engine keys reindex` changes the
  key of the hashes. The audit log, the mail log, jobs and form submissions
  still hold plain addresses.
- **`engine keys status`, `seal` and `rotate`**, and
  `ENGINE_SECRET_KEY_PREVIOUS` (`[auth] previous_secret_key_file`), so the site
  key can be changed while nodes run. Two-factor secrets and credentials move
  to the new key too.
- **`[auth.key_service]`**: Vault's or OpenBao's transit engine can wrap the
  data keys, so the wrapping key never reaches the engine's host.
- The site key can be the systemd credential `engine_secret_key`.
- **`engine_user_ref`** for a site's own tables that name accounts, and
  `Auth::people` to look up many accounts in one query (docs: "Databases").

### Changed
- **Blocking an account revokes its API tokens**, whoever blocks it. Before,
  only a SCIM client's block did, and unblocking revived the tokens.
- **A refused bearer token is answered with `error="invalid_token"`** in
  `WWW-Authenticate`; the body is unchanged.
- **Signing in with a provider also needs the passkey on super-admin,
  administrator and developer accounts** (docs: "The admin", "Signing in").
  A recovery code works too. An account without a passkey is refused and needs
  a setup link (`engine user setup-link`). `[auth] admin_passkeys = 0` doesn't
  change this. Other accounts sign in as before. An account that still has to
  choose its one role follows the same rule if one of these roles is among its
  choices, and can't use a password or an emailed code either. Only those who
  could change an account with that role can change it.
- **Deleting a role no longer offers an account roles it never held.** An account
  from before one role per account, left with a single role, could choose
  `super_admin`. It now keeps the role it has; only accounts with the old
  all-powerful `admin` choose among all of them.
- An account that may choose a privileged role but whose lowest role opens no
  admin page (such as `member`) now gets to the choice.
- **Administrators and developers sign in once more after this upgrade.** A
  session now records whether a passkey was used, and one without it stops
  working when its account is given a privileged role; sessions from before
  don't have the record.
- `Auth::start_session` takes a `SignedBy`, and `Stage` has a `Passkey` variant.
- **Lists of accounts are in the order they were made**, not by address: the
  admin's shows 100 to a page and finds one by its whole address.
  `Auth::users` is now `Auth::users_after(after, limit)`.
- An address with a colon before the `@` is no longer accepted.
- **New sites have two databases.** `engine new` writes a `compose.yml` that
  makes both and sets `users_url`; the Ingotyard role and
  `deploy/compose.site-db.yml` make both too. Existing sites don't change.
- `ENGINE_DATABASE_URL` replaces both databases named in `site.toml`: a
  `users_url` in the file is then ignored, with a warning, unless
  `ENGINE_DATABASE_USERS_URL` is set.
- The engine refuses to start when `users_url` and the place the accounts are
  in don't match.
- `engine backup` names both databases in the manifest and refuses to run when
  they are on different servers.
- The passkey button says why when the accounts can't be reached (it answered
  500 before, now 503).
- **Tables that name accounts have no foreign key to them**, with one
  database or two: workflow, releases, grants on single items, carts, orders,
  donations and subscriptions. When an account is deleted, a clean-up queued
  with the deletion does what the keys did. A site's own migrations can
  still reference `engine_users`, but only with one database.
- Audit entries of account changes go through an outbox in the accounts'
  database and reach the audit log once, even if the engine stops between.
- `Auth::new` takes the site's `Pools` (one `Db` still works), and
  `Auth::db()` is the accounts' database; `Auth::site()` is the site's.
- A name that belonged to a deleted account shows as "deleted account" in
  reviews, comments and releases (it was "Someone").
- `engine migrate roles` prints the SQL for two databases, `<site>` and
  `<site>_users`, each with its owner and request login. The second stays
  empty until its URLs are set.
- `engine migrate lint` fails on a malformed `-- migrate:` line, as
  `engine migrate` already did.

### Fixed
- A page that a reader opened between its save and the publish batch is now
  listed in the sitemap. It was left out until the next page appeared or went.

## [Unreleased] - v0.1.3 supply chain

### Added
- **A software bill of materials with every release** (spec v1.3 "Supply
  chain"; docs: "Releases and verification"). Each archive has a CycloneDX
  1.6 file, `<archive name>.cdx.json`, listing the crates compiled into that
  binary (licence, source, `Cargo.lock` checksum), the bundled C code, musl
  and Rust's standard library, the npm packages in the editor bundle and the
  toolchain; build-only entries are marked. It is in `SHA256SUMS`, signed
  and reproducible like the archives. `scripts/check-sbom.py` fails a
  release, or a dry run, whose SBOM is missing, invalid or does not match
  `cargo tree`.

## [Unreleased] - v0.1.3 audit log export

### Added
- **The audit log exports to a SIEM** (docs: "Model lifecycle", "Exporting
  to a SIEM"). `engine audit export` writes JSON Lines (shape
  `hammerwright.audit.v1`) or CEF to stdout or a file, with filters and a
  resume cursor. `[audit.export]` pushes the log over HTTPS through the job
  queue, signed like the webhooks: at least once, in order, with its own
  backoff. An entry that commits late is never skipped. `engine doctor` and
  the health detail show the lag and the last error.

### Changed
- **Retention waits for the push**: with `[audit.export]`, entries past
  `retention_days` that were not sent are held for `hold_days` (30) more,
  then removed with an error in the log and an `export_gap` entry.

### Upgrade
- Run `engine migrate` (`lifecycle/0006_audit_export`, a new table).

## [Unreleased] - v0.1.3

### Added
- **Retention rules for form submissions** (docs: "Retention and legal
  holds"). A form can delete its submissions after a number of days, set on
  its admin page or as `retention_days` in its file; the default is still
  to keep them. A rule that deletes sooner is confirmed first, with the
  number of submissions that would go. The hourly cleanup deletes in
  batches, on one node per form, and writes one audit row per form and run
  with the count. `engine retention status`, `run [--dry-run]` and
  `confirm`. Migration `forms/0005_retention`.
- **Legal holds** on a form, a submission or a content item, enforced by
  the database: no delete path gets past one, and no version of a held
  item is lost. Set and lifted at `/admin/holds/` by admins and
  super-admins, audited; lifting needs a fresh passkey check. The API
  answers `423` (`legal_hold`). Migrations `lifecycle/0007_legal_holds`
  and `content/0011_legal_holds`.
- **An archive for content** (docs: "The admin"). Archive an item, or many
  from a list, and it leaves the site, feeds, sitemap, search, the lists and
  the API's lists, with its files, versions and address kept; nothing can
  change it until it is restored, as a draft. Refused for an item in an open
  release or in review. `engine content archive` / `unarchive` / `list
  --archived`, `Store::archive`. Migration `content/0012_archive`.
- **Retention rules for content**: per type, archive items nobody changed for
  a number of days and optionally delete them a number of days later. Off by
  default; set with `engine retention content`, which first says how many
  items would go; run by the hourly cleanup.
- Drafts a legal hold kept have a read-only page, linked from the item.

### Changed
- A media file that an item under a legal hold shows cannot be deleted.
- `ListQuery` has an `archived` field; a list of any status or of drafts
  leaves archived items out by default.
- Deleting a form submission also deletes the files uploaded with it, at
  the next hourly cleanup, unless something else uses them. An app that
  keeps the number of such a file needs a foreign key to
  `engine_media (id)` to keep the file.
- `FormStore::delete_submission` returns `SaveError`; `SaveError` of forms
  and content and `MediaError` have a `Held` variant.

## [Unreleased] - v0.1.3 encrypted backups

### Added
- **Encrypted backups** (spec v1.3, "Data protection"; docs: "Backups",
  "Encryption"). `[backup] encrypt = true` encrypts files, WAL segments and
  manifests on their way to the folder or bucket, with a backup key of its
  own from `ENGINE_BACKUP_KEY`, `key_file` or a systemd credential.
  `engine backup new-key` makes one. File names in the target become keyed
  hashes; unchanged files are still stored once. Changed, cut, reordered or
  swapped files are refused. An earlier key still reads
  (`ENGINE_BACKUP_KEY_PREVIOUS`, `previous_key_file`), and unencrypted
  backups from before restore with `--allow-plain`. `engine doctor` warns
  about an unencrypted bucket.

### Changed
- `engine backup wal-fetch` exits with 200, not 1, when it fails for
  another reason than a missing file. PostgreSQL then stops the recovery;
  before, it took a network error for the end of the archive and opened the
  database there.
- A backup stopped by SIGTERM or Ctrl-C ends `pg_basebackup` and empties its
  staging folder; what a killed one left is removed by the next.
- Backups store files with the same content once within one backup too, and
  a restore syncs its files together at the end, which is several times
  faster on a busy disk.
- The list of erased people in the backup target (`erasures/`) is encrypted
  when the backups are, and encrypted again by the first prune after the key
  changes. `engine privacy reapply` refuses a plain entry then, unless given
  `--allow-plain`.
- `engine backup prune` removes unfinished files older than a day from a
  folder target's `.tmp`.
- The server and `engine jobs work` warn at start when scheduled backups have
  no usable key.
- `Bucket::get_file` (`engine-s3`) no longer syncs each file it writes; a
  restore syncs them together at its end.

## [Unreleased] - v0.1.2 editorial at scale

### Security
- Review gate for v0.1.2 (`docs/security-reviews/`): an edit during a
  stepped review starts its steps again (migration
  `workflow/0007_version`); environment bundles pass the admin's own
  checks and change no setting outside `[ui]`; private files stay private
  in a bundle; share bundles do not name unpublished items; releases
  publish only the versions their checks read; XLIFF exports leave out
  fields hidden from the role and `sensitive` ones.

### Added
- **Drafts over live pages** (D053; docs: "The admin", "Content
  releases"). A published item can hold one staged draft beside its live
  version: save it, then
  preview, review, publish or discard it. The live page, feeds, sitemap,
  search, API and webhooks do not change until it is published, through
  the same versioned save as ever (embargoes hold it; a live version that
  moved meanwhile is a conflict). Releases accept published items that
  have one. A rollback also restores an item's slug and keeps a newer
  staged draft; copying a rolled-back release stages the replaced pages'
  drafts again. `Store::{working, stage, discard_staged, publish_staged}`
  (and on `Batch`). Migrations `content/0008_staged_drafts`,
  `workflow/0006_staged`.
- **Content shared between sites** (spec v1.2, D055; docs: "Shared
  content", "The control room"). A site can be its organisation's
  library: its admins offer types or single items, other sites' admins
  subscribe, and the control room moves the bundles, signed with the
  library cell's key, over each site's own control socket. No site reads
  another's database, files or socket. Shared items arrive as drafts
  (staged over a published copy), read-only until a field is overridden;
  a library's update fills the other fields and flags the overridden ones
  it changed. Forged, unsigned, altered, replayed and other
  organisations' bundles change nothing. Admin pages `/admin/sharing/`
  and `/admin/sharing/{type}/{id}/`; commands `engine control-room share`,
  `site organisation`, `site forget-cell` and `site add --organisation`.
  Each cell's Ed25519 key is made and kept in the control room's state
  folder (D017). Migration `content/0010_sharing`.
- **Environments** (spec v1.2; docs: "Environments", "Command line").
  `engine env export [--config [all|build|operate]] [--content
  <type|type:slugs|release:id>]` writes a versioned bundle (zip with a
  manifest naming the source's migrations and a SHA-256 per entry) of the
  site's build files and design tokens, forms made in the admin, flags,
  hand-made redirects, workflow definitions, and chosen items or a
  release's with their translations, relations by slug and media by hash.
  Credentials, secrets, sessions, users, the audit log, submissions and
  `sensitive` fields are never exported and are refused on import.
  `engine env import <bundle> --dry-run|--apply [--overwrite]` prints the
  diff (added, changed, removed, conflicting) and applies it in one
  transaction after checking migrations; content lands as drafts or a new
  draft release, never published; the target's newer edit wins unless
  `--overwrite`. Admin page `/admin/environments/` (upload, diff, apply;
  passkey re-check, D039 roles per part, audited). Migration
  `content/0007_bundle_imports`.
- **Quality checks before publish** (spec v1.2; docs: "Review
  workflows", "Quality checks before publish"). The workflow's last
  approval and every release publish (now or scheduled) check the page as
  the public would see it: broken internal links (a release is checked as
  a whole site, so links between its drafts resolve), images without alt
  text, skipped heading levels, title and description present and within
  60 and 160 characters, and the page's language. External links are
  listed, never fetched. Each check blocks or warns, set per type and
  section on the workflow definition (default: links and alt text block,
  the rest warn). Nobody waives a block; an editor who may publish
  overrides warnings with a reason, kept in the audit log. A scheduled
  release that fails a block is held (marked failed) and its owners are
  emailed (`release_held`). Results panel on the item's edit page and the
  release page (text labels, catalogue strings). Migration
  `workflow/0005_quality` (one defaulted column).
- **XLIFF 2.0 export and import for translation vendors** (spec v1.2
  translation workflow; docs: "Languages", "Working with a translation
  vendor"). From `/admin/translations/`: export a language's missing and
  out-of-date items, every item, or a content release's items, as one
  `.xlf` file or a zip per type; import a file (or a zip) with a preview
  first, then save it all or nothing in one transaction. Units whose
  source changed since the export are flagged and left out unless asked
  for; items are marked up to date only when every unit matches the
  current source. Files are read without DTDs or entity expansion,
  bounded in size and units, and unknown items, types or fields refuse
  the file. Content roles only; one audit entry per import. Migration
  `content/0006_translation_imports` (a new table).
- **Translation status and language fallbacks** (spec v1.2 translation
  workflow; docs: "Languages"). `/admin/translations/` counts, per site
  language and translatable type, the items missing, draft, out of date
  and up to date, with a list filtered by language, type and state (two
  statements per type; cards at 360 px; content roles only). `[i18n]
  fallback` sets each language's ordered fallback chain (default: the
  default language) and `fallback_pages = true` shows the fallback's
  content at the missing translation's address (default: `404` as
  before), marked with its own `lang`, canonical to the source, without
  `hreflang` and out of the sitemap. Unknown languages and cycles are
  refused; `engine doctor` prints the chains.
- **Configurable approvals** (spec v1.2; docs: "Review workflows").
  Workflows per content type and optional section (`path:` prefix or
  `term:`), with ordered steps, each for a role or one named person, a
  quorum and a due time. Items get a current step, an assignee and a due
  date; steps can be reassigned; threaded comments (up to 4000
  characters, in the history and the audit log). Notices by mail (or the
  log) for assignment, due soon, overdue (job `engine.workflow.due`, once
  across nodes) and sending back. The last step publishes through the
  versioned save with the publish re-check. `/admin/workflows/` (admins)
  and a card-based `/admin/review/` (assigned to me, my team, overdue,
  sent by me). Migration `workflow/0002_steps` is expand-only.
- **Content releases** (spec v1.2; docs: "Content releases"). A set of
  drafts across items, built by editors at `/admin/releases/` (cards),
  previewed as the whole site (drafts shown as published, links kept
  inside the preview, admin origin only, behind the session, `no-store`,
  `noindex`, never written) and published together by admins, now or at
  a set time, after the publish re-check and audited. Every member is
  written in one transaction (all or nothing; a failure marks the release
  failed with the reason). Scheduled releases are published by
  `engine.releases.due` (every minute, once across nodes); a time missed
  while every node was down is published at the next start and logged.
  An item is in one open release at a time; members must clear their
  approval, and editing one marks the release "changed since approval".
  Migration `workflow/0003_releases` is expand-only.
- **Release rollback, scheduled unpublish and embargoes** (spec v1.2;
  docs: "Content releases"). An admin rolls a published release back in
  one action (one transaction, one rebuild, after the publish re-check,
  audited): replaced versions are live again, items new in it go back to
  draft; items edited since are listed for confirmation first. A
  rolled-back release can be copied into a new draft release, not
  republished. Releases and single items can be unpublished at a set
  time by `engine.releases.due`. An embargo on an item or a release is
  enforced by the content store on every publishing save, so nothing of
  it reaches pages, feeds, the sitemap, search or webhooks early (webhook
  events wait in the delivery log until it ends). Migrations
  `content/0005_holds` and `workflow/0004_rollback` are expand-only.
- `scripts/check-campaign.sh` (ci): a twenty-page campaign in two
  languages through a two-step, two-role workflow, previewed whole,
  published at a set time and rolled back, checking the published output
  at each stage; plus embargo leaks and scheduled unpublish.
- **The health detail says whether a node has reached the primary** (docs:
  "Several engine nodes", "Operations"). `database.primary_reachable` is
  `false` from the moment the node loses the primary until it reaches a
  server that takes writes, and `database.primary_losses` counts the
  losses, so a failover drill has something to wait on. `/_engine/ready` is
  unchanged: still `200` on the published copy.
- **Engine migrations need a down step**: a test fails, naming the file,
  when one has no `-- migrate:down` part. Migrations released without one
  are listed in the test.
- **Asset library, part 1** (spec v1.2; docs: "Media"). Files have a title,
  caption, credit, keywords, a rights note and a last day of use.
  - **Focal point**: tap the picture or type two numbers;
    `media(id, ratio="16:9")` gives copies cropped around it.
  - **Rights that end**: expired and soon-to-expire files are marked in the
    library and the picker, and listed under "Expiring". They stay on the
    site by default; `[media] withdraw_expired = true` answers 410 for them.
  - **Where a file is used**: each file's page lists the content items that
    use it, kept current by every save; deleting a used file asks first.
    `engine media reindex` rebuilds the list after direct SQL changes.
- **Asset library, part 2** (docs: "Media").
  - **Renditions**: name a site's sizes and crops in `[media.renditions]` and
    use them with `media(id, rendition="card")`. Made when first asked for,
    kept by content hash, listed on each picture's page.
  - **Several files in one upload**, up to 100, one after the other over the
    resumable uploads, with one folder, credit, rights and set of keywords.
  - **Folders** with move and rename, and a **search** by name, description,
    keyword, folder, rights and their last day.
  - **Select files** moves, tags or sets the rights of the ticked files or of
    everything that matches.
  - `finish/` of the upload API takes the new details too.
- **Asset library with drafts over live pages and bundles**: a file only a
  staged draft uses counts as used (its page says "staged, not live yet",
  and deleting it asks first). Environment and share bundles carry a file's
  title, caption, credit, keywords, rights and focal point.
- **The v0.1.2 acceptance** (docs: "Content releases"):
  `scripts/check-acceptance-v012.sh` runs a step per v1.2 deliverable, side
  by side, and lists every failure at the end (host job `acceptance-v012`).
  `scripts/check-campaign.sh` gains a scenario that crosses the features:
  edits staged over live pages go through a two-role workflow and the
  quality checks, a whole-site preview, a set publish time and one
  rollback, with only the live version public until their time. The admin's
  environments page has an HTTP test.

### Changed
- **Breaking: saving a published item no longer changes the live page**
  (D053, D054; docs: "The admin", "API", "Command line"). Every save
  stages a draft over it: the edit form, visual editor, list editing, bulk
  changes, revision restore, CSV and XLIFF imports, the API and
  `engine content set|restore|import`. The page changes on an explicit
  publish: "Save and publish", `"status": "published"` in an API `PATCH`,
  `--publish` or `engine content publish`, which publish the change with
  everything staged in one transaction. **Scripts** that relied on
  `content set` or `PATCH` to update a live page must add this.
  API answers to changes say `"staged": true|false`, and
  `GET ...?draft=true` reads the staged draft; `content show --draft`
  does on the command line. A change or delete based on the live version
  while a draft is staged is a conflict (409). Unpublishing turns a staged
  draft into the item's draft. An environment import stages over published
  items instead of reporting a conflict, and its release takes those
  drafts. In Rust: `Store::save` (and `Batch::save`) is the writers' path;
  `Store::update` still saves in place; `Store::restore` returns `Saved`;
  `Store::delete` takes the draft's version. Migration
  `content/0009_staged_versions` (staged drafts get new versions, so
  approvals of those from a pre-release build ask again).
- A workflow step that names one user must name an account with a content
  role (D052): an admin, super-admin or developer account, or one with no
  role, is refused with the user error when the definition is saved. A
  step saved earlier with such an account shows on `/admin/workflows/` as
  needing a new user, and items waiting at it fall to anyone who may
  publish the type (who can approve or reassign them) instead of stalling.
- Review comments keep their line breaks (`white-space: pre-line`). The
  content preview's banner and its "No preview" page come from the message
  catalogue.
- The last approval of an item that is in an open release marks it
  approved for the release instead of publishing it.
- Items no workflow covers keep the one-step review unchanged. The review
  history on the edit page names each action in the site's language.
- The XLIFF reader uses quick-xml 0.41 (was 0.38), which fixes
  RUSTSEC-2026-0194 and RUSTSEC-2026-0195. The migration
  `content/0006_translation_imports` gained its down step, so
  `engine migrate rollback` can undo the content records again.
- A change of a file's folder, keywords or rights note no longer writes the
  pages that show it again: none of them is on a page.
- Deleting a media file that content uses needs the page's new box ticked;
  a script posting the old form gets a 409.

### Fixed
- The broken-link check no longer reports a link to a path that has a
  redirect. A `410 Gone` path still counts as broken.
- `engine-cli` builds again without warnings when `roles` is off.
- The load generator's editors and the benchmark's edit timing publish
  their edits instead of only staging them (D053). The generator's editors
  open published items only, and sign in again when publishing asks for a
  fresh credential check. The benchmark's account is now an editor, since a
  super-admin holds no content rights.
- `engine-admin` builds again without the `media` feature (environment
  bundles; such a bundle carries an empty media list).
- Phones: the bulk-action bar on `/admin/jobs/` no longer covers job cards
  before a job is ticked. It stays at the end of the list until then, and
  follows the screen once one is.
- Phones: the item links on `/admin/translations/` are 44 px tall.
- The workflow and release migrations of v0.1.2 have down steps.

## [Unreleased] - v0.1.1 capsule (roadmap item 14)

The control room as its own host process (the capsule, D010), reached
only over WireGuard; each site keeps a read-only readings page (D032).

### Added
- **Evidence pages in the docs** (spec v1.3 "Evidence"; docs: "Security
  overview", "Accessibility conformance report"). Answers for a customer's
  security questionnaire, with what the operator must do, what is not
  provided and a starting-point mapping to SOC 2 and ISO 27001; and a WCAG
  2.2 A and AA report for the admin and the starter themes.
- **PgBouncer transaction mode: the 1.21+ requirement is named and
  checked** (D051; docs: "Databases", "Several engine nodes", "Site
  configuration"). With `pooler = "transaction"` the engine keeps its
  prepared statements, which needs PgBouncer 1.21 or later with
  `max_prepared_statements` above 0. This departs on purpose from the
  spec's wording, which turns them off. `engine doctor` reads
  `SHOW VERSION` and `SHOW CONFIG` from PgBouncer's admin console and
  says "NOT MET" with what falls short, or warns that it can't tell when
  the console can't be reached; a serving node warns on start when it
  isn't met. `deploy/pgbouncer.ini` is a working example.
- **`engine rebuild` takes the publish lock**: it refuses, naming the
  holder, while a serving node leads, so a rebuild from the command line
  never races the leader's builds.
- **Backups with point-in-time restore** (spec v1.1 "Backup and restore";
  docs: "Backups and point-in-time restore"). `engine backup run` takes a
  `pg_basebackup` base backup, the media and the published output into a
  folder or an S3 bucket, each file stored once by its SHA-256 under a
  manifest of checksums; `[backup] every` schedules it as a leader-only
  job refused past the disk watermark. `engine backup wal-push` and
  `wal-fetch` are PostgreSQL's archive and restore commands; `prune`
  keeps `keep_daily` and `keep_weekly`; `restore --to <time|latest>`
  rebuilds a data folder for point-in-time recovery, the media and the
  output, checked file by file. `scripts/check-restore.sh` (host job
  `restore`) restores to a noted time in a fresh container and checks
  the rows, files and that no signing key is in the backup.
- **Database failover, read replicas and PgBouncer** (spec v1.1 "Database
  resilience"; docs: "Several engine nodes"). `[database] url` may list
  several hosts with `target_session_attrs=read-write`: the engine finds
  the new primary after a failover without a restart, drops connections to
  the old one, and the publish lock and `LISTEN` reconnect there.
  `replica_urls` sends signed-out request-rendered page reads to streaming
  replicas, each left out while it lags more than `replica_max_lag`
  (default 5 s) or doesn't answer. `pooler = "transaction"` with
  `direct_url` for PgBouncer; `engine doctor` warns when they don't match
  the URLs. `/_engine/ready` fails while the database has a contract
  migration this binary doesn't know.
- **Published output in generations, rolling deploys and the kill-a-node
  check** (spec v1.1; docs: "Several engine nodes"). `public/` is a link to
  a generation folder that a build switches in one rename; every node
  follows it (NOTIFY plus a once-a-second stat); unchanged files are hard
  links; old generations are cleared after `ENGINE_KEEP_GENERATIONS`
  swaps, sooner past the disk watermark. A bucket gets the pointer object
  `.engine-current.json` after the files. `SIGTERM` gives up the publish
  lock as draining begins. `engine migrate lint` and
  `scripts/check-rolling.sh` hold migrations to expand/contract;
  `scripts/check-nodes.sh` kills the leader under load, then the primary
  database (its replica promoted), with edits saved through a signed-in
  editor and no published page failing (host workflow job `nodes`; docs:
  "Scale-out", "The failover drill").
- **Held-back sites queue their visitors** (D011; docs: "Deployment", "The
  supervisor: shares that stretch"). The PSI supervisor publishes each
  site's level in a file only that site's unit can see
  (`/run/hammerwright-share/share.json`, and for a future edge under
  `/run/hammerwright-supervisor/sites/`). Held back, the engine queues
  visitors' requests for fewer places with a 2-second bound before a `503`,
  and pauses background jobs; sign-in, editing, health and the control
  room keep their shares. A stale file counts as nominal. A small
  `Balancer` interface (host summary, per-site pressure and share, a
  "would move" hint) has only a local no-op for now.
  `scripts/check-slice.sh` now runs the supervisor as shipped, with its
  polkit rule, and fails unless a busy site is held back while its
  neighbour has visitors, the neighbour and the capsule stay within their
  latency bounds, and the busy site is let go once the load stops.
  `scripts/check-memory.sh` reports the supervisor's memory.
- **The capsule in the starvation and phone checks** (D033, D005; docs:
  "Operations"). `scripts/check-slice.sh` runs the control room as its
  shipped unit, outside the sites' slice, and fails unless it answers within
  the neighbour's bounds while one site takes everything; `check-phone.sh`
  checks the room's pages at 360 and 390 px, right to left and on slow 3G.
- **Each site's readings, read-only, in its own admin** (D032; docs:
  "The control room"). `/admin/readings/` shows the site's gauges,
  compartments with their state and reason, feature flags and the last
  five minutes of traffic, from the readings the site keeps in memory.
  Super-admins, admins and developers only; other roles get `404`. GET
  only: levers stay in the control-room capsule, and the page says so
  without linking to its door.
- **Control room: host scans, live WireGuard, certificate reload**
  (docs: "The control room", "On a host"). The room's "Host scans" page
  (and `engine control-room scan`) reads SMART through `smartctl --json`
  (or says it is not available), filesystem space, inodes and kernel-log
  errors, and checks the engine binary and the room's unit against a
  manifest signed with the room's key (`engine control-room manifest`);
  each run is audited. `peer add`/`peer remove` set the kernel's
  WireGuard device through netlink, so a revoked device is gone at once;
  `hwcr0.conf` stays the record. The door reloads a renewed TLS
  certificate without a restart (folder watch and SIGHUP).

### Changed
- **The supervisor runs as a static system user** (D011; docs:
  "Deployment", "The supervisor: shares that stretch"). New
  `engine host supervisor-user` (root, safe to repeat) makes
  `hammerwright-supervisor`: a system uid, its own group, no home, no
  login shell. `hammerwright-supervisor.service` runs as it in place of a
  systemd dynamic user, which the classic dbus-daemon (Ubuntu 26.04 LTS's
  default) cut off from the bus. The unit keeps every sandbox line and the
  ones the dynamic user implied; the polkit rule still allows only
  `set-property` on `hammerwright-site@<name>.service`, now for that user.
  `engine doctor` warns if the user is missing or has gained a shell or a
  group. nss-systemd is no longer needed.

### Fixed
- The control room's forms work in a browser again: the room sent
  `Referrer-Policy: no-referrer`, under which a browser posts a form with
  `Origin: null`, and its same-origin check refused every sign-in, setup
  and lever form. It now sends `same-origin`. The browser checks
  (`scripts/check-a11y.sh`, `scripts/check-control-room.sh`) drive the
  capsule on a loopback door that only fault-injection debug builds have
  (D026), so they would catch this.

### Removed
- **Breaking: the in-site control-room door** (D010; docs: "The control
  room"). `/admin/control/` and its sign-in, sessions and live feed are
  gone from every site; operators use the control-room capsule
  (`engine control-room serve`), whose pages now carry the full panel
  (cards per site, gauges, graphs, compartments, flags, approvals, every
  lever) with the site's preview before a lever and a fresh passkey
  re-check from the room's own store. A `site.toml` that still sets
  `[control] listen` or `origin` (D013, retired) fails to load with a
  message naming the capsule; `allow`, `session_minutes`, `idle_minutes`
  and `require_2fa` are ignored with a warning. `engine admin
  break-glass` is retired in favour of `engine control-room break-glass`;
  `engine control` keeps working from a host shell with no database.

## [Unreleased] - v0.1.1 site maintenance (roadmap item 14)

### Added
- **Site maintenance page** (`/admin/maintenance/`, D039), for a site's
  administrators and super-admins: re-render all pages or those of some
  cache tags; check every published file against the hashes recorded when
  it was published and write missing or damaged ones again (on disk and,
  now, in an S3 bucket); rebuild the search and tag indexes; clear the
  render caches; retry every dead background job of one kind, webhook
  deliveries included, after a confirmation page that shows how many; and
  purge the CDN by cache tag (where `[cache.cdn] purge` is set; never the
  whole site). Each action is a low-priority background job, audited,
  refused while the server sheds load or is short of storage, one at a time
  with a cooldown, and the heavy ones ask for a fresh passkey check. Each
  action's card shows the counts of its last successful run. Phone first:
  cards and text-labelled buttons.
- An S3 publish target answers the manifest check with one HEAD request per
  object: pages and their compressed copies now carry their SHA-256 as
  `x-amz-meta-sha256`; objects uploaded before are compared by ETag.

## [Unreleased] - v0.1.1 edge (roadmap item 14)

### Added
- **Edge binary, foundation** (roadmap item 14): `hammerwright-edge`
  (crate `engine-edge`), its own process in front of the engine nodes. An
  ordered pipeline, cheapest first: connection and head limits, method and
  path sanity, IP allow and deny, token-bucket rate limits per network and
  per key (in memory, so they hold without PostgreSQL), then a round-robin
  proxy with health checks on `/_engine/ready` and passive ejection. Every
  rule declares `fail = "open"` or `"closed"`; the edge refuses to start
  without it. Config in `edge.toml` (`deploy/edge.toml`), checked by
  `--check-config`. Plain HTTP: Caddy still does TLS in front of it.
  `scripts/check-edge.sh` floods a local edge in ci (`edge`). Docs: "Edge".
- **Edge: counts shared between front doors** (roadmap item 14): a
  `[cluster]` table in `edge.toml` makes several doors of one cell share
  their rate-limit counts. Each door sends what it let through to its peers
  every `interval_ms` over UDP, signed with HMAC-SHA256 from a 0600 key
  file; stale, replayed and tampered messages are dropped. While a peer is
  lost, a `fail = "closed"` rate rule allows its limit divided by the doors
  and an open one counts locally. `/_edge/status` (loopback only) shows
  each rule's mode and the peers. No database, no consensus. Docs: "Edge",
  "Several front doors".
- **Edge: liveness names a node's state** (D049): when a node fails its
  readiness check, the edge asks `alive_path` (`/_engine/alive`) and logs
  and shows (`/_edge/status`, `nodes`) `alive, not ready` apart from
  `down`; routing stays on readiness alone. `scripts/check-edge.sh` now
  also checks the edge in front of two real engine nodes: drain, kill,
  exit.
- **v0.1.1 acceptance:** `scripts/check-acceptance-v011.sh` runs the
  capsule, maintenance, supervisor and slice, nodes (both kill halves),
  restore and edge checks and `check-features.sh`, and lists every
  failure at the end. host.yml's `acceptance-v011` runs it.

### Fixed
- `check-control-room.sh` and `check-speed.sh` build their wrk image under
  tags of their own instead of reusing `wrought-bench-loadgen`, which on a
  bench host can name the proving ground's generator. `bench/allocator.sh`
  does the same (`wrought-bench-alloc-wrk`).
- `scripts/test-postgres.sh -p <crate>` tests only that crate; it used to
  run the whole workspace all the same.
- engine-cli's `control` test names the features it needs instead of
  running 0 tests, and says why when it is skipped for want of a database.

### Security
- **Client address behind a proxy.** From a trusted proxy, only the
  rightmost `hops` entries of `X-Forwarded-For` are read, as raw bytes;
  anything the client wrote to their left is ignored, whatever its bytes.
  If those entries are missing or not addresses, the client is unknown,
  never the proxy's address: the edge's IP rules and rate limits apply
  their `fail` mode, the engine's gate puts unknown clients in one shared
  rate bucket. Same rule in the engine and the edge, checked by one
  shared table of cases.

## [Unreleased] - v0.1.0 prep (roadmap item 13)

The work that prepares the v0.1.0 proving ground. All of it is checked in
one run by `scripts/check-acceptance-v010-prep.sh` (host job
`acceptance-v010-prep`); docs: "Proving ground".

### Added
- **Uploads from a phone** (D005): the media page sends files in parts,
  continues after a lost connection or a reload, and has a progress bar with
  Pause, Continue and Cancel. Large JPEG, PNG and WebP photos are made smaller
  on the device first, to the `[media]` limits (`widths`, `max_megapixels`,
  `jpeg_quality`), unless "Send the original" is ticked. Signing out clears
  the one cookie this needs. The form still works without JavaScript.
- **Uploads that continue** (D005, server side): the admin's media library
  takes a file in parts at `/admin/api/media/uploads/` and goes on after a
  lost connection or a restart (tus 1.0 with creation, expiration and
  termination, and a `finish/` that runs every upload check). 10 unfinished
  uploads per account, 100 per site, removed after 24 idle hours.
- **A host-shell code for a single administrator's role change** (D019):
  `engine user role-code` prints a one-time code (10 minutes) that confirms
  one waiting privileged role change after the administrator's passkey, in
  place of a second passkey or a recovery code. It is refused when another
  administrator could approve, and works for nothing else. Making and using
  one are audited and raise a `break_glass` alert. Run `engine migrate`
  (`roles/0005_host_code`).
- **A speed budget per layer** (`bench/layer-budget.toml`,
  `scripts/check-layers.sh`, host CI): what the client address, rate limit,
  compartment, session, access check, CSRF, organisation scope, rendering
  and the other layers of a request cost in microseconds, each with a limit,
  and how much of a whole signed-in request they explain.
- **The sites' slice** (D033): every site unit runs in
  `hammerwright-sites.slice`, whose hard memory, CPU and task limits are the
  machine minus a reserve for the OS and the control room. The reserve is
  computed from the hardware or set in `[reserve]` in `host.toml`;
  `engine host slice --write` writes the limits and `engine doctor` checks
  them. The sites get none of the host's swap (`MemorySwapMax=0`), so the
  memory limit is a hard one. Existing hosts: install the slice and the new
  units, then restart the sites. A fractional CPU quota now counts as a whole
  CPU when the engine sizes its threads.
- **A memory ceiling per site** (D042, interim): each site unit may use at
  most 75% of the sites' memory, so a runaway site is killed and restarted by
  itself and its neighbours are not. `engine host slice --write` writes it
  with the slice's limits, `[reserve] site_memory_percent` in `host.toml`
  changes the share for all sites, and `engine doctor` shows it. Existing
  hosts: install the new units, run `engine host slice --write` and
  `systemctl daemon-reload`, then restart the sites. Interim, for the owner to
  confirm. Not covered yet: several runaway sites together can still fill
  the slice, and the kernel then chooses among all sites (v0.1.1).
- **The storage floor** (D033): disk space that site writes never use, a
  twentieth of the disk (512 MiB to 5 GiB) or `[reserve] storage` in
  `host.toml`. Past it, publishing, uploads, form posts, inbound mail and
  saved content are refused with `507` and administrators get a
  `storage_full` alert; pages, sign-in and deleting keep working. Give the
  sites a filesystem or quota of their own as well (docs, "Agency
  operations"). `engine doctor` shows the floor, the free space and the
  headroom. The control room's files move from `.engine/` to
  `/var/lib/hammerwright/sites/<site>`, and a site's `/tmp` is in memory.
  Existing hosts: install the new `hammerwright-site@` and
  `hammerwright-migrate@` units, then restart the sites.
- **`scripts/check-slice.sh`** (host CI): one site takes all the CPU,
  memory, tasks and disk it can while its neighbour must keep answering.
  The load starts again whatever the kernel kills of it, and must still be
  working at the end.
- **Federation-ready records, part 1** (D004): each site has a cell
  identity, and terms, redirects, media, form entries and content types
  get `record_id` (UUIDv7), `origin_cell`, a hybrid-logical-clock `hlc`,
  `deleted`, `owner` and `published`. A trigger stamps every write, and
  existing rows are backfilled by reversible migrations
  (`content/0004_records`, `media/0004_records`, `forms/0004_records`).
- **Organisations as records** (D036): organisations and memberships get
  the same records columns and enter the sync format
  (`organisations/0003_records`); invitations, accounts, sessions, jobs
  and the audit log stay cell-local. Row-level security is unchanged.
- **DKIM signatures on outgoing mail** (docs: "Jobs and mail", Signing
  mail): with `[mail] dkim_selector` set and a key imported, every message
  is signed (`rsa-sha256`, relaxed/relaxed) over the bytes the relay gets.
  `engine mail dkim-key` imports an RSA key you made with `openssl`, stores
  it with the site's encrypted credentials and prints the DNS record;
  `engine doctor` compares the published key with the stored one. A
  selector without a key is warned about at start-up and by `engine
  doctor`.
- `scripts/check-memory.sh PATH` checks an `engine` binary already built, and
  host CI runs it on the static musl release binary.
- **Swahili, Hindi and Bengali** catalogues for the engine's own text
  (`sw`, `hi`, `bn`; the same messages Spanish covers), machine-drafted
  first passes that need a fluent speaker's review (D034). Their CLDR
  plural rules (Hindi and Bengali: `one` for 0, fractions below 1 and 1)
  and formats: dates, numbers, money, Bengali digits, and lakh/crore
  grouping (`12,34,567`) for Hindi and Bengali. Other languages' number
  output is unchanged.
- The accessibility check's per-language admin run covers the three new
  languages and fails a page wider than a 360 px phone screen.
- **Ingotyard: an Ansible role and cloud-init for Ubuntu LTS**
  (`deploy/ingotyard/`, MIT OR Apache-2.0; `scripts/check-ingotyard.sh`,
  host.yml job `ingotyard`): a fresh Ubuntu 26.04 server (x86-64 or ARM64)
  becomes a Hammerwright host with PostgreSQL, Caddy 2.11.8, the engine from
  a release archive checked against its SHA-256, the shipped units and
  Caddy files, and many sites laid out as "Many sites on one host". Each
  site's database logins and site key are made on the server once and
  never printed or replaced. No account or password is made; the README
  shows how to print the first administrator's setup link. The cloud-init
  file installs a pinned ansible-core and runs the role locally.
- `deploy/Caddyfile.sites`: one Caddy for many sites, a file per site in
  `sites.d/`.
- **Ingotyard: a Proxmox VE test host with OpenTofu**
  (`deploy/ingotyard/tofu/proxmox/`, MIT OR Apache-2.0;
  `scripts/check-ingotyard-tofu.sh`, ci.yml job `ingotyard-tofu`): one
  Ubuntu 26.04 VM from the cloud image pinned by URL and SHA-256, with a
  login user for your SSH key and qemu-guest-agent set up by cloud-init,
  sized and placed by variables (node, datastores, bridge, VLAN, DHCP or a
  static address). Provider `bpg/proxmox` 0.125.2, pinned and locked; the
  endpoint and API token come only from the environment, and everything
  goes through the Proxmox API. Outputs the VM's address and an Ansible
  inventory for `site.yml`. The README is a runbook from a locally built
  release archive to the first administrator's setup link, with the API
  token's privileges. Checked with a mocked provider; not yet applied to a
  real Proxmox server.

- **The v0.1.0 prep acceptance** (docs: "Proving ground"):
  `scripts/check-acceptance-v010-prep.sh` builds the static musl binaries
  for x86-64 and ARM64 twice and compares them byte for byte, checks that
  mimalloc is linked and the memory limit on the musl binary, and runs the
  slice, refusal, layer, phone, upload, host-shell code, DKIM, language,
  card and Ingotyard checks and the load generator's smoke run against a
  local engine. A test that runs nothing or skips fails it. The steps a
  maintainer takes by hand on the test host (LXD, names and certificates,
  payment sandbox, one Android phone, a Raspberry Pi 5 with 16 KiB pages)
  are listed in the same page.
  The smoke run's check reads each result's new run-wide `counts`: the
  spike's only sign-up and its sign-in can finish in the `before` phase's
  3 s settling time, which no phase counts, so a fast runner failed it.

### Changed
- An editor's upload is answered with `503` (was `415`) when the malware
  scan can't check it at the moment.
- **The engine's own pages are lighter:** `/_engine/ui/` files (styles,
  scripts, the visual editor) are sent Brotli- or gzip-compressed. A first
  visit to an admin page takes about 50 KB instead of 160 KB.
- **The phone check is a release gate** (D005, D034): `scripts/check-phone.sh`
  runs in host CI and also fails on page size, on slow 3G load times and on
  the Arabic pages. Short checkbox labels, list checkboxes, short links and
  the editor's toolbar buttons are now at least 44 px wide.
- **Release binaries are static** (docs: "Releases"): x86-64 and ARM64 Linux,
  musl, no C library or other package needed, and reproducible byte for byte.
- **The static binaries use mimalloc**: about a third more requests a second
  than with musl's allocator, and 10 MiB instead of 26 MiB kept after a heavy
  load (DECISIONS.md, "Allocator of the musl release binaries"). `engine
  doctor`'s "allocator arenas" line says which allocator is in use. Builds
  for glibc are unchanged.
- **Social cards in more scripts** (docs: "SEO and sharing"): Arabic letters
  join and right-to-left titles start at the right edge, Hindi and Bengali
  are drawn with bundled Noto Sans Bold fonts, a word wider than its box is
  broken or shortened instead of running off the card, and a character no
  built-in font has shows as one box. Every existing card is drawn again
  once, at its page's next publish.
- `deploy/hammerwright-site.caddy`: the routing is also a snippet that takes
  the site's folder, output folder and engine address as arguments,
  `hammerwright_site_at`; `hammerwright_site` now imports it with the
  environment's values, and its Caddy configuration is unchanged.

### Fixed
- Admin times (updated, created, last used, jobs) now show in the admin's
  chosen language and time zone, with the zone named, instead of being
  rewritten in the browser's language; a new `time` template filter writes
  them. Currency symbols for KES, TZS, UGX and BDT.

### Security
- The memory a social card takes is bounded by the card's size: a title of
  stacked combining marks no longer makes the drawing area grow with it.
- The unmaintained `ttf-parser` (RUSTSEC-2026-0192) is out of the
  dependency tree: social cards use `skrifa` and `harfrust` instead of
  `fontdue`.
- lettre updated for RUSTSEC-2026-0665 to 0669. An SMTP URL with a parameter
  other than `tls`, or with a `#` fragment, is now refused at start-up.
- **Uniform refusals**: sign-in, emailed codes, password reset, recovery
  codes and registration answer the same, in the same time, whether or not
  an address has an account. Accounts with only a passkey no longer answer
  a password faster, wrong emailed codes count for every address, and
  account mail is prepared after the answer. With `[auth] verify_email` on,
  registering a taken address no longer says so: its owner gets the new
  `already_registered` message. Adds a migration
  (`auth/0012_uniform_signin`). An emailed sign-in is armed only while the
  browser still asks for that address: asking again for another one in the
  moment before the first is armed voids the first (review of 2026-12-13).
- Pages with a form token are sent as `private, no-store, no-transform` and
  the shipped Caddyfile does not compress them (BREACH). Existing hosts:
  install the new `deploy/hammerwright-site.caddy`.

## [0.0.9-alpha] - pending release (tag `v0.0.9a`) "many sites"

The v0.9 stack in one release: roles with confirmed privileged changes,
passkeys with a confirmed backup, a separate admin origin behind the door,
the user-content origin, compartments and the control room, translations,
inbound mail and notifications, payments and subscriptions through the fake
provider, organisations with row-level security, cross-site containment,
and the AGPL licence with its extension exception. The version scheme
changes from 0.7.0 to 0.0.9-alpha (see Changed).

### Added
- **Acceptance: v0.0.9a end to end** (`scripts/check-acceptance-v009a.sh`,
  host.yml job `acceptance-v009a`): a new `engine-cli` `acceptance_v009a`
  test walks the first administrator's setup link, passkey and confirmed
  backup, the admin origin and its door, a privileged role change approved
  by a second super-admin, a new-browser notice, and a visitor's upload
  released from quarantine and handed out from the user-content origin;
  the script then runs the inbound-mail, payments, organisation and
  row-level-security suites, and fails when any of them skips or runs no
  test.
- **Acceptance: cross-site containment** (D012; docs: "Deployment", many
  sites on one host): `engine-cli` `containment` test (two `engine serve`
  processes, own keys, admin and user-content origins: B refuses A's session
  and door cookies, API token, setup link, emailed code and link, passkey,
  upload link and webhook signature), `engine-db` `containment` test (A's
  request role can't open B's database, change role, reach across or slip
  out of row-level security) and root-only `scripts/check-containment.sh`
  (host CI: two site users; A can't read B's secrets, folder, media, control
  socket, process environment or database).

- **Subscriptions** (docs: "Payments", Subscriptions): `[payments.plans]`,
  personal or organisation subscriptions on Stripe, PayPal and the fake
  provider (start, pause, resume, cancel; renewals, failed renewals and the
  end kept in sync from webhooks), an account page `/account/payments/` with
  the member's subscriptions and donations and a confirmation page for each
  change, row-level security on organisation-owned subscriptions, and
  `fake_shape = "stripe" | "paypal"` for the fake provider. An organisation's
  owner and admins now manage its subscriptions (was the owner only).
- **Acceptance: two sites, two languages, two gateways** (`engine-cli`
  `two_sites` test): one binary serves an English shop paying through the
  fake Stripe and a French one through the fake PayPal; neither sees the
  other's orders, subscriptions or webhooks.
- **Inbound mail, deliverability checks and the suppression list** (docs: "Jobs and
  mail"): received mail from the provider's signed webhook is size-capped,
  parsed (`mail-parser`), its attachments content-checked like uploads,
  stored and routed by address or pattern to a job
  (`[[mail.inbound.routes]]`); permanent bounces and complaints feed a
  per-site suppression list that every delivery checks first (`engine
  mail suppressed | suppress | unsuppress`); `engine doctor` checks the
  sending domain's SPF, DKIM (`[mail] dkim_selector`) and DMARC records
  and prints what to add.
- **Organisations and teams, with row-level security** (docs:
  "Organisations and teams"): memberships, roles, invitations by email,
  the owner hand-over; PostgreSQL row-level security keeps each
  organisation's rows (the engine's and a site's own tables, through
  `engine_org_rows`) out of other organisations' transactions.
- **Closed-world routing** (docs: "The control room", "The closed
  world"): misses are sorted into typos, strays and impossible probes
  (`/wp-login.php`, `/.env`, `/.git/`, `.php`); a probe gets the site's
  404 page without a render and marks the client in the reflex list
  (`.engine/reflex/`), which Caddy reads so the client's next misses are
  refused without waking the engine. Bans are short (15 minutes, doubling,
  4 hours at most) and cover misses only. `[defense]` in site.toml.
  Hidden-file probes (`/.env`, `/.git/config`) get the same 404 and mark
  as any other probe, also behind Caddy, which now passes dot-paths to
  the engine instead of answering them itself.
- **Fake-crawler check:** clients claiming to be Googlebot, Bingbot,
  Applebot, YandexBot or Baiduspider must pass forward-confirmed reverse
  DNS, looked up off the request path and cached; failures are flagged
  and logged, not refused.
- Agency operations (docs: "Agency operations"):
  - **Encrypted credentials** per site: `engine credentials edit`, `show`,
    `set` and `remove`; sealed with the site key, decrypted once at start,
    read by site code through `Context::credentials()`; never printed.
  - **Feature flags** per site: `engine flags list|on|off|delete`, a
    "Feature flags" section in the control room, an audit entry for every
    change, and `Context::flags().is_on(..)` reading memory, not the
    database.
  - **Structured logs:** `ENGINE_LOG_FORMAT=json` for one JSON object per
    line with the request id, site and compartment; URL passwords hidden;
    an `ErrorReporter` hook (`engine_cli::log::add_reporter`).
  - The health report hides passwords in the reasons it quotes.
  - **Two database logins:** migrations run as the schema's owner
    (`ENGINE_DATABASE_OWNER_URL` or `[database] owner_url`, read only by
    `engine migrate`); requests, jobs and other commands run as a role that
    may read and write rows and nothing else. `engine migrate roles --name
    <site>` prints the SQL for both; `engine migrate` grants the request
    role its tables; `engine doctor` lists any extra right the request
    login has.
  - **Many sites on one host,** kept apart: a Unix user per site, the
    other sites' folders and secrets hidden by the systemd units, other
    users' processes hidden, no login able to open another site's database,
    and a `hammerwright-migrate@` unit that alone holds the owner login
    (docs: "Many sites on one host").
  - **OpenAPI:** `GET /api/v1/openapi.json`, made from the same table as
    the API's routes.
- Internationalisation (docs: "Languages"):
  - **Message catalogues** in Fluent syntax for the engine's own text and
    for a site's (`locales/<tag>.ftl`), with plurals; `t()` in templates.
    English ships complete; Spanish, French, Portuguese and Simplified
    Chinese cover the visitors' pages, account pages, mail and the admin's
    main screens, and an Arabic sample proves right to left: all of them
    machine-drafted first passes that need review (their files say so).
    Missing messages fall back to the default language and
    are listed by `engine doctor`; a broken catalogue loses only its broken
    entries and never stops serving.
  - **Gaps are never silent:** a test checks every English message is in
    each of the engine's catalogues or listed in
    `locales/untranslated.txt`, and a docs page, "Adding a language", says
    how to contribute a catalogue.
  - **Dates, numbers and money per language** (`format_date`,
    `format_time`, `format_datetime`, `format_number`, `format_currency`,
    `format_percent`), from a small CLDR table; **time zones** by IANA
    name (`[i18n] time_zone`, a visitor's or account's choice), with
    stored times kept in UTC.
  - **Translated content:** `translatable = true` in a type file; each
    translation is its own item in a translation group, validated, hooked,
    audited and sent to webhooks on its own, with `locale` and `group` in
    every event. The admin shows translations side by side, makes a
    translation from its source and flags translations that are out of
    date.
  - **Addresses per language:** a prefix (`/pl/`) or a domain per
    language, translated route paths and slugs, `about.pl.md` for
    Markdown, a sitemap and feeds per language, slug-change redirects
    within a language, `hreflang` alternates with `x-default`, and `lang`
    and `dir` on `<html>`.
  - **The visitor's language:** a switcher (`/_engine/lang/`) and the
    account's choice, kept in a cookie; `Accept-Language` only at `/`
    when every language has a prefix. Published pages never vary on it.
  - **Search per language,** with PostgreSQL's text search configuration
    for each language where it has one.
- The contrib set (docs: "Lists, bulk actions and CSV", "Redirects"):
  - **Feeds:** Atom or RSS of a content type or a named query, as a
    route with `[routes.feed]`; published files, rewritten whenever what
    they list changes; linked from every page's `<head>`.
  - **Redirects manager:** 301, 302 and 410 kept in the database, edited
    in the admin (**Redirects**), `engine redirects` or a CSV import, and
    written into the published output (`.engine-redirects`), which the
    file server answers from memory with no database query. Loops and
    chains over five hops are refused; targets are a path here or an
    http(s) address only. A published item whose slug changes gets a
    redirect from its old address in the same transaction.
  - **Flash messages:** one short message after an action, in a polite
    live region that never moves focus; carried in a one-minute cookie.
    The admin's saves use them, and forms that redirect elsewhere carry
    their success message to the next page.
  - **Admin lists:** filters by title, status, creator and fields, kept
    in the URL; `[admin] list` columns in a type file; editing simple
    fields in place (htmx, or a one-field form without JavaScript).
  - **Bulk actions:** publish, unpublish, delete and set a field on the
    selected items, each through the content store with its own audit row
    and webhook event and one shared `batch` id; failures are listed and
    never stop the rest. The audit log filters by batch.
  - **CSV import and export** of content types (admin and
    `engine content export|import`) and app models (admin): a preview and
    dry run that checks every row with the save's rules and reports errors
    per row; saves through the store, audited; exports defused against
    spreadsheet formulas; size and row limits sized from the machine
    (`[limits] csv_import_mb`).
  - **Object-level permissions** (`roles`): rights to see, edit, publish
    or delete one item for a role or an account, on top of the roles;
    enforced in the admin, bulk actions, CSV, the JSON API and the console
    (`engine console --as EMAIL`); lists filtered in SQL.
- SEO and sharing (docs: "SEO and sharing"):
  - Canonical addresses, Open Graph and Twitter card tags on every page of
    the built-in layout (`seo.html`).
  - **Social cards:** a PNG per page drawn at publish from a card template
    (`templates/cards/default.toml`) with a bundled font, no outside
    service; drawn again only when what it shows changes (`[seo]`).
  - **JSON-LD** from a type file's `[jsonld]` table, and a `WebSite` on
    the home page.
  - **Sitemaps** rewritten by the publisher whenever a page appears or
    goes (before, only `engine build` wrote it).
  - An `hreflang` seam (`alternates(page)`), empty until
    internationalisation lands.
- A `sharing` compartment: feeds, the sitemap, social cards and the
  redirect file are written in it; one failing never stops a publish and
  keeps its last good copy. It is in the fault-injection suite
  (`tests/sharing.rs`, `scripts/check-compartments.sh`).
- The control room (docs: "The control room"): the operators' panel at
  `/admin/control/`, reachable when everything else struggles.
  - **Panel:** a status light per compartment with its reason; gauges
    for the database pool and its shares, memory, disk, the job queue and
    the shedding level; live graphs of requests, latency and errors (five
    minutes in memory); every reading also as text; live through the
    real-time feed, current on reload without it.
  - **Reserved capacity:** its own thread and runtime, its own small
    database pool, no compartment, no render slot.
  - **Its own door:** an optional listener with an allow-list (`[control]
    listen`, `allow`), short in-memory sessions, the password or a
    two-factor code again before each lever that cuts service, `no-store`
    and no CDN header.
  - **Levers**, each audited, previewed and reversible where possible:
    switch a compartment off or bring it back; read-only and
    published-files-only modes; the shedding level; pause and resume job
    queues, publishing and editing; a rate limit per address; blocks of
    addresses and networks; an "under attack" cookie check for every
    visitor; revoke every session and API token (optionally needing a
    second operator); rotate the engine's own secrets; purge the CDN.
    Roll back and country blocks are not available yet.
  - **Manual over automatic:** an operator's switch-off is never undone
    by automation; a hold stops automatic recovery; the levers' state
    survives a restart (`.engine/control.json`).
  - **Break-glass:** `engine control <lever>` and `engine admin
    break-glass` (a one-time sign-in link and a confirmation code) work
    with the database down, through the host credential
    (`.engine/control.key`, 0600) and an owner-only control socket. Each
    use is logged (on the host while the database is down, replayed into
    the audit log later) and alerted (an error-level `ALERT` line and the
    health endpoint's detail).
  - `scripts/check-control-room.sh` (and a `host` CI job) runs the spec's
    two acceptance tests: a flooded site with two failing compartments
    put right by an operator, and break-glass with the database stopped.
- Compartments (docs: "Compartments"): a broken feature fails on its own
  while published pages and every other feature keep serving.
  - **Isolation:** a panic, error or deadline in a feature's handler, job
    or template ends that request or job only; a page that fails in a
    build or a publish keeps its last good copy and the rest goes out.
  - **Shares:** each compartment (health, sign-in, pages, publish, forms,
    payments, search, realtime, api, app, editing, jobs, mail, webhooks)
    has its own share of the database pool, of requests in flight and of
    job workers, and its own deadline, sized from the machine.
  - **Circuit breakers:** repeated failures mark a compartment degraded;
    its routes answer at once with a styled, accessible "temporarily
    unavailable" page (JSON for the API) and `Retry-After`, and one trial
    request brings it back.
  - **Start degraded:** a shop without its payment key, an API whose
    settings it cannot use, or a feature whose own migrations are not
    applied is left off and retried; the engine and the other features
    start.
  - **Shedding:** under overload, background jobs, then editing, then
    pages rendered per request, then sign-in are refused; published files
    and health never are.
  - **Visible:** `/_engine/health` lists each compartment (`?format=text`
    too) for a local caller or one with the health token; anyone else
    gets the status alone. `engine doctor` prints their shares and last states, and each
    change is in the audit log.
  - **Fault-injection suite:** `scripts/check-compartments.sh` (and a
    `host` CI job) breaks each compartment with a panic, a database error,
    a timeout, a misconfiguration and an exhausted pool share. The hooks
    exist only with the `fault-injection` feature in a debug build.
- The model lifecycle (docs: "Model lifecycle"), one path for every save of
  a content item or an app model, whether it comes from the admin, the API,
  `engine console`, `engine content`, seeds, fixtures, factories or the site
  crate's code. New crate `engine-lifecycle`.
  - **Validation rules** in type files: `min_length`, `pattern` (with
    `pattern_message`), `one_of`, `unique` (checked on save and backed by a
    unique index that `engine types sync` writes), `sensitive`, and
    `[[checks]]` across fields (`after`, `before`, `required_with`,
    `required_when`); in Rust, `App::validate(type, f)`. Errors per field:
    inline in the admin (`aria-invalid`, `aria-describedby`, a summary; `_`
    for the whole record) and, from the API, `fields` plus a new `errors`
    list of every message. Forms take `pattern` and `pattern_message`,
    checked by the same code.
  - **Hooks**: `App::before(type, actions, f)` inside the save's
    transaction (change values with `Change::set`, refuse with
    `Change::reject`), `App::after(type, actions, f)` after the commit, and
    `App::after_job(type, actions, kind)`, a job queued in the save's own
    transaction. Actions: create, update, delete, publish, unpublish (a
    status change); `*` for every type. No cost for a type without hooks.
  - **App models**: `App::model(Model::new(name, table).field(col,
    Rules...))` and `cx.models().create/update/delete/get` in handlers,
    jobs, seeds, factories and hooks: the rules, hooks, audit log and
    webhooks of content items for the site's own tables.
  - **Data migrations**: `-- migrate:data` and batched `-- migrate:batch
    table=... key=... size=...` SQL migrations (each batch committed with
    its progress; an interrupted run resumes), and Rust ones
    (`App::data_migration`, `DataContext::tx`, `DataContext::batches`), in
    the same numbered history; `engine migrate --status` shows the kind,
    whether it can roll back and an interrupted run's progress.
  - **Rollback**: `engine migrate rollback [--to <name>]` with `-- migrate:down`
    parts and `App::data_migration_with_down`; refuses (changing nothing)
    when a migration has no down step, and never rolls back the engine's
    own. Content: `Store::restore`, used by the admin's *Restore*, and the
    new `engine content restore <type> <key> --version N` (also
    `\content restore` in the console).
  - **Outbound webhooks** (`[[webhooks]]`, with `jobs`; new crate
    `engine-webhooks`): endpoints with an event filter (`content.*`,
    `model.signup.create`, `*.*.delete`) and a signing secret from the
    environment. Each save writes a delivery and queues an `engine.webhook`
    job in its own transaction; the job POSTs the JSON with
    `Hammerwright-Signature: t=..,v1=<HMAC-SHA256>` (5-minute replay
    window), `Hammerwright-Event` and `Hammerwright-Delivery`, retried with
    the queue's backoff. Reuses the CDN webhook's URL checks (HTTPS or
    loopback, no redirects, no query string in errors), refuses secrets in
    site.toml by name; `engine doctor` lists the endpoints. Delivery log in
    the admin (*Webhooks*); deliveries kept 30 days.
  - **Audit log**: every change, written in its transaction, with the
    actor (admin, api, console, cli, app, job, system), the action, the
    object, the request id (`X-Request-Id` when sane), the time and the
    changed fields before and after, secrets redacted. Append-only (a
    trigger), *Audit log* in the admin for administrators (filters; a link
    from each item), `engine audit list`, and `[audit] retention_days`
    (default 365) applied by the hourly cleanup job or `engine audit prune`.
- Surrogate keys and purge by tag (`[cache.cdn]`, off by default; docs:
  "Deployment", "Behind a CDN"). Shared pages (published, and `request`
  pages that are the same for every visitor) and their 304s carry their
  cache tags as `Cache-Tag` (comma-separated) and `Surrogate-Key`
  (space-separated), plus `CDN-Cache-Control` and `Surrogate-Control`
  (`max-age=<shared_max_age>, stale-while-revalidate=...`, 60 s each by
  default) for shared caches only; browsers keep `no-cache` with the ETag,
  hashed files keep `immutable`, and nothing personal carries any of them
  (the safety layer removes them from whatever it makes `private`). Tags
  outside `A-Z a-z 0-9 . _ : -` or longer than 64 bytes are sent as `h:` and
  16 hex digits of their SHA-256; every page also carries `hw:all`; a
  page's list stays within 180 bytes (`engine_core::cdn`). Published files
  get theirs from a marker the engine writes under `.engine-keys/` in the
  output, which `deploy/hammerwright-site.caddy` reads with one glob when
  Caddy runs with `HAMMERWRIGHT_CDN=on` (no request to the engine).
  `purge = "webhook"` (with `jobs`): each publish batch's keys go into one
  `engine.cdn_purge` job that later batches join while it waits, sent as
  `{"tags": [...]}` to `[cache.cdn.webhook] url` with a token from
  `token_env`, `max_keys` per request and one request per `interval_ms`,
  retried by the queue; a template change, a full `engine rebuild` and
  `engine build` purge `hw:all`. New crate `engine-cdn` (`CdnPurger`,
  `WebhookPurger`, `RecordingPurger`); `engine doctor` shows the settings;
  `scripts/check-caching.sh` checks the headers through `engine serve` and
  Caddy. No CDN provider's API is called or bundled.
- `engine_jobs::Jobs::enqueue_merged`: add items to a queued job that has
  not run yet instead of queueing another (batching).
- The test client and factories (`engine_cli::testing`, feature `testing`,
  for a site crate's `[dev-dependencies]`): `TestApp` is the site's whole
  `engine serve` server in the test's process (the router driven with
  `tower::oneshot`, no binary, no port) on a fresh PostgreSQL database
  (`FixtureDb`, every migration, an optional fixture) and its own copy of
  the site folder, built at start. `Client` is a browser: cookie jar,
  redirects, `Origin` on unsafe requests, forms read from their page and
  submitted with their hidden fields (`response.form(...).set(...)
  .submit()`), `login` / `login_as(roles)` through the account pages, live
  streams (`client.live(tags)`, `stream(path)`). Responses carry the
  queries their request ran (`assert_queries_at_most`,
  `assert_no_n_plus_one`) and HTML helpers over a small CSS-selector
  subset (no new dependency). `run_jobs()` runs due jobs on the test's
  task, `mail()` is the mail they delivered (captured, never sent),
  `publish()` publishes pending changes now. Factories:
  `app.factory("note").set("title", "x").create()` for every content type
  from its type file (required fields filled, sequences, relations), and
  `App::factory(name, f)` for an app crate's own tables. Docs: "Testing".
- `engine generate` writes tests that use the test client: `handler` (GET
  page, or JSON with a cross-site refusal), `job` (queued and run),
  `mailer` (sent and delivered), and in an app crate `type` (items
  published, page and list, no N+1) and `form` (posted from its page);
  `generate app` adds the `testing` dev-dependency.
- `scripts/check-app-acceptance.sh` (host CI): the v0.8 acceptance check, a
  generated app crate with its own handler, job and mailer tested and
  served on PostgreSQL alone, its mail delivered to Mailpit.
- `engine_jobs::run_pending` (every due job on the calling task),
  `engine_db::testing::TestDb::cleanup_blocking`,
  `engine_cli::fixtures::FixtureDb::fresh`.
- `engine console`: a shell on the site's PostgreSQL. SQL (ended by `;`)
  on one held session, printed as tables with row counts and time;
  `\content` runs the `engine content` commands through the admin's store
  and lists the queries each ran (the dev query log); `\query` / `\queries`
  run an app crate's named queries; `\types`, `\tables`, `\timing`,
  `\history`. `-c` (repeatable) and standard input for scripts (the first
  error exits 1); `--read-only` runs each input as one statement in a
  rolled-back `READ ONLY` transaction and refuses content changes. Plain
  standard input, no line-editor dependency. Docs: "Console, seeds and
  fixtures".
- `engine db seed`: `seed/*.toml` (content, existing items skipped),
  `seed/*.sql` (each in a transaction) and an app crate's
  `App::seed(name, f)` functions, safe to run again.
- Fixtures: `fixtures/<name>/` with the same `.toml` and `.sql` files,
  loaded into a fresh database (every migration applied; an existing item is
  an error) by `engine db fixtures load [name]` (`list`) and, in Rust tests,
  `engine_cli::fixtures::FixtureDb::create(site, name)` on a throwaway
  database; `engine_cli::fixtures::{load, seed}` for a database you have.
  `App::install()` puts an app crate's registrations in place for such
  tests without running the command line.
- `engine generate seed <name> [--type t] [--sql]`.
- `engine content publish|unpublish <type> [key]`.
- `engine_db::sql::console` (simple-protocol statements with text values),
  `engine_content::seed::seed_from` with `Existing::{Skip, Fail}`,
  `engine_core::dev::on_thread`.
- Dev server tools (`engine dev`): a site with a database is now served by
  the same server as `engine serve` (request pages, accounts, forms, the
  admin, job workers, live regions, an app crate's handlers) with rebuilds
  and live reload, instead of the published files only. Under `engine dev`
  only: a `500` shows the error chain, the template file and line with the
  source around it, the request and its queries; a `404` lists the nearest
  routes; a refused live-region stream (`403`) says which tags are not
  public and why. Every request's queries (statement shape, time, rows,
  call site) go to the terminal, the request's page at
  `/_engine/dev/requests/<id>` and a small overlay on HTML pages; a
  statement run `--n-plus-one` times (default 5) in one request is
  reported as a likely N+1 with its first call site. Mail is captured, not
  sent, and shown at `/_engine/dev/mail/` (headers, text, HTML), with a
  preview of every mail template from `templates/mail/<name>.sample.json`
  (built-in templates ship theirs; `engine generate mailer` writes one).
  The tools are switched on by the command only, never by a setting;
  `engine serve` is unchanged. Docs: "The dev server".
- `MailTemplates::names` and `MailTemplates::sample`; `Mailer::captured`;
  `engine_core::dev` (the request query log); `engine_db::Query::named`.
- Real-time: the `realtime` feature (new crate `engine-realtime`, in the
  `app` preset) with live regions. `{{ component("live_region", id=...,
  tags=["c:article"], body=...) }}` marks a part of a page that fetches
  itself again when the data under its cache tags changes; one small
  module per page opens one server-sent event stream for all its regions
  (`GET /_engine/live?tags=...`), works with htmx (`hx-trigger="live"`)
  and dispatches `hammerwright:live` events for a page's own script.
  Events come from the change feed (after each publish batch has written
  its pages and the fragment cache dropped what it touched), from an app
  crate's `Context::evict` and from `Context::notify(tags, payload)` /
  `JobContext::notify` / `engine_realtime::notify`; every engine process
  gets them through PostgreSQL `NOTIFY engine_realtime`, received by one
  `LISTEN` connection per process that exists only while the process has
  subscribers, and fanned out in memory (no Redis). The engine's endpoint
  streams public tags only (the site's content types and vocabularies,
  plus `App::live_public` patterns); others get `403`, and a site's own
  handler streams private tags after checking the visitor
  (`Context::live`, a region's `endpoint`). Per-subscriber buffers bounded
  in bytes (`[limits] live_buffer_kb`; slower clients are disconnected),
  at most `[limits] live_subscribers` streams (both scaled to the machine,
  shown by `engine doctor` with the open-file limit, which `serve` raises
  to the hard limit), a heartbeat every 25 s, `Last-Event-ID` resume from
  recent history or a `reset`. Open streams do not keep an idle site
  awake: the idle exit ends them with `bye` (pages reconnect on the
  visitor's next action) and the sleeping database's watchdog ignores
  them, unless the hosting admin sets `live_keeps_awake = true` in
  `host.toml`. The shipped Caddy configuration passes `/_engine/live`
  through unbuffered. Health detail: `live`. Docs: "Real-time".
- `ServeConfig::on_shutdown`: called when the server begins to stop,
  before it waits for requests in flight (long-lived responses end there).
- Generators: `engine generate type|route|form|mailer|app|handler|job`.
  `type` writes `types/<name>.toml` from field specs
  (`name[:type[:arg]][!]`), an item and a list template, their two
  `publish` routes and the type's migration (as `engine types sync`);
  `route` a `[[routes]]` entry and its template; `form` `forms/<name>.toml`
  and a `request` page with the form component; `mailer` the `.txt` and
  `.html` mail templates and, in an app crate, a sender with a test;
  `app` makes the site its own Rust crate (`Cargo.toml`, `src/lib.rs`,
  `src/main.rs`, a test); `handler` and `job` write Rust modules
  registered on the app with tests (on a site that is not an app crate
  they stop and point at `generate app`). Files that exist are refused
  unless `--force`; `--dry-run` lists the plan; a failed check (the
  configuration, the type registry) puts every file back. The templates
  are embedded in the binary. Docs: "Generators and routes".
- `engine routes [--json]`: every route of the site with its methods,
  source, render mode, template and the cache tags each page recorded in
  the last build (pattern routes with the tags their pages carry), the app
  crate's handlers (methods read from the registration), form endpoints and
  the engine's own endpoints for the features of the build. No database,
  nothing rendered.
- `engine_core::serve::same_origin` (also still `web::same_origin`), so an
  app crate's handlers can check the origin in builds without the
  `request` feature.
- App crates: a site can be its own Rust crate. `engine-cli` is now a
  library as well as the `engine` binary; a site crate's `main.rs` builds
  an `engine_cli::App`, registers HTTP handlers (axum handlers with
  `State<Context>`: the database, sessions, rendering through the site's
  templates, cache-tag eviction, the job queue and mail), named SQL queries
  for templates (`query("name", args...)`, rows as maps, prepared at
  startup, with cache tags), job handlers on the PostgreSQL queue, hooks
  after publish batches and accepted form posts, migrations embedded in
  the binary (`app/<name>`, before the site folder's) and extra commands,
  and `.run()` gives the whole `engine` command line plus the site's own.
  The stock `engine` binary is the empty app (no behaviour change).
  Example: `examples/custom-app`, tested end to end on PostgreSQL; docs:
  "App crates".
- Surviving a sleeping or restarting database. A query whose pooled
  connection broke (PostgreSQL restarted) is retried on a fresh one when
  that is safe: reads always, writes only when the server ended the session
  before the statement ran; connections idle since the break are checked
  before use, others are not (no round trip per query on the normal path).
  While the database is unreachable, queries fail at once instead of
  waiting for the pool, published pages are served as before, a page
  rendered per request is served from its published copy if it has one and
  otherwise answers `503` with `Retry-After`. `GET /_engine/health` reports
  the database (`?check` probes now) and the form spool; `engine doctor`
  connects and says whether the database answers. Form posts that the
  database cannot take go to an on-disk spool (`fsync`ed, files 0600,
  bounded by `[limits] form_spool_mb`, by default 1/32 of memory, 16 to
  256 MiB) and are written to it in order, exactly once, with their mail,
  when it is back (migration `forms/0002_form_spool`). Checked by
  `scripts/check-db-outage.sh` on a container of its own. A spooled post
  the database refuses is set aside in `quarantine/` after three tries so
  later posts go on; while spooling, the per-hour limit is counted in
  memory per client, one client may hold at most 1/16 of the spool, and
  replayed posts count toward the limit (over it: stored, no mail). The
  health endpoint gives the public only the status; detail for local
  callers or `ENGINE_HEALTH_TOKEN`; `?check` probes at most every 10 s.
- The HTTPS front door: `deploy/Caddyfile.tls` (a real domain, certificate
  by ACME) with `deploy/front-door.caddy`: TLS 1.3 preferred, TLS 1.2 the
  minimum with only ECDHE and AEAD suites, an ECDSA P-256 certificate,
  HTTP/3 alongside HTTP/2, HSTS for a year (no `includeSubDomains` or
  `preload` by default; the docs explain when to add them), and
  `nosniff`, referrer, framing and permissions headers that defer to the
  engine's own stricter ones. The publishing routing moved into
  `deploy/hammerwright-site.caddy`, shared by `Caddyfile.publish` and
  `Caddyfile.tls` (mount it next to them). Checked by
  `scripts/check-front-door.sh` with Caddy's internal CA.
- Browser caching without purges: every asset the engine emits has a
  content-hashed name and is served `public, max-age=31536000, immutable`
  (TagBrush, TagAction, the token stylesheet `theme.<hash>.css`, component
  files); the `asset()` template function links a site's `static/` files the
  same way (`/css/site.3f2a9c1d0b.css`), and `[ui] css`/`behaviour` site
  paths too. Everything else is `no-cache` with a strong ETag, also
  `static/` files linked by a plain path (were `max-age=3600`). Pages
  rendered per request that are the same for every visitor get an ETag and
  a 304 without rendering while none of their cache tags changed. Anything
  personal, admin and account pages and responses without a policy are
  `private, no-store`. `engine serve` republishes on `static/` edits. Both
  shipped Caddyfiles follow the same rules. Checked in headless Chromium by
  `scripts/check-caching.sh`.
- Limits scaled to the machine: worker and blocking threads, the database
  pool (also the renders at once), job workers, image variants at once and
  the caches are sized from the CPUs and memory the engine may use
  (container quotas and limits honoured), with no separate small mode.
  Each can be set: `[limits]` (`worker_threads`, `blocking_threads`,
  `background_threads`, `value_cache_mb`, `etag_cache_entries`) or where it
  always was (`[database] max_connections`, `[jobs] workers`, `[cache]
  max_mb`). Defaults changed: the pool from 5 to CPUs + 4 (4 to 32; one CPU
  still gets 5), job workers from 4 to one per CPU (2 to 16), the fragment
  cache from 64 MiB to 1/64 of memory (4 to 256 MiB).
- `engine doctor`: prints the detected CPUs and memory and every limit with
  its formula and whether the configuration set it.
- Image processing and the threads compressing a bulk publish run at a
  lower scheduling priority (nice 10), image processing at most
  `background_threads` at once, so heavy background work cannot starve
  serving; on an idle machine it still uses every CPU.
- `engine build --timings`: the time of each phase of a build.
- Resource benchmarks: whole-stack memory and CPU per 1,000 requests from
  cgroups, smallest workable memory limit, page weight in headless
  Chromium, 20 sites on one PostgreSQL, a density estimate; Hugo and Zola
  build targets; target groups (`--group core|extended|all`,
  `--targets`).
- `scripts/check-speed.sh` and the `speed` CI job (host.yml): the `cms`
  preset on PostgreSQL, release build, engine on one CPU, must serve a
  published article at 4,400 requests a second or more, the article
  rendered per request at 750 and search at 1,550 (62 % of the mean of
  five runs on the benchmark machine). About 40 s after the build.
- `scripts/check-memory.sh` and the `memory-budget` CI job: idle memory of
  the `cms` preset on PostgreSQL must stay under 28 MiB RSS (measured
  23.8 MiB, 4.0 MiB of it heap).
- Benchmark targets Phoenix 1.8.17 (Elixir, OTP release) and Loco 1.3.1
  (Rust, release build) on PostgreSQL in the core serving group: article,
  listing and search under load, application and database memory
  separately, CPU per 1,000 requests, cold start, page weight, edit to
  published; Hammerwright rendered per request beside them.
- `bench/run.sh stall [N] [CORES]`: repeat the 1000-article PostgreSQL
  build with phase timings and the disk's own sync latency beside each run.

- Pre-compressed publish output: every text file gets `.br` (Brotli 5)
  and `.gz` (gzip 6) copies, written in the build's atomic swap and by every
  publish, removed with the file, never stale. Caddy serves them
  (`precompressed br gzip` in the shipped Caddyfiles, no more per-request
  `encode` for files); `engine serve` serves them with a strong
  content-derived ETag per encoding, `Vary: Accept-Encoding`, `304`s and
  `Cache-Control: no-cache` for HTML and other documents; the bucket target
  uploads them with `Content-Encoding`.

### Fixed
- `engine control` against a control socket the user may not open says
  "permission denied" and fails, instead of reporting no running server.
- Sign-in's `next` and the return pages of forms and the shop share one
  check, `engine_core::routes::safe_path`, for every redirect to a path a
  request names: a path of this site with no backslash, control character
  or whitespace anywhere (browsers drop a tab from a URL, so
  `/<tab>/evil.example` would become `//evil.example`).
- Job workers: releasing a job stopped at shutdown committed synchronously,
  so a shutdown could wait several seconds for the disk's sync (the cause of
  `shutdown_finishes_or_releases_running_jobs` failing under load); it
  commits like the other job bookkeeping now. A job's heartbeat task no
  longer outlives a run aborted at shutdown.
- Doctests on a machine whose `/tmp` is mounted `noexec`: the test scripts
  point `TMPDIR` at a folder that can run programs (rustdoc runs each
  doctest from the temporary folder). The App API examples are real
  doctests again.
- Start (listen first): a connection the early server accepted at the
  moment the full server took over, or a browser's kept-alive connection
  from the start, was closed without an answer. They are now answered by
  the full server and end with it. Seen as rare empty answers in the test
  suite right after an `engine serve` started.
- Security: `engine dev`'s tools (`/_engine/dev/` with captured mail and
  request logs, the `500` detail, `404` suggestions, the overlay) answer
  only requests whose `Host` is `localhost`, a loopback address or the
  site's own host (no DNS rebinding); listening beyond loopback they also
  need a per-run token printed in the terminal. Docs: "The dev server".
- A page rendered per request whose template function (`list_items`,
  `search()`, `media()`, forms, the shop) found the database unavailable
  answered `500` instead of its published copy or `503` when the database
  was already marked up again by the time the render failed: template
  functions flattened the query's error into a string, so only the health
  flag was left to go by. Their errors now keep the cause, and every
  handler (request renders, admin pages and JSON endpoints, account pages,
  the API, forms, the shop and its webhooks) answers `503` with
  `Retry-After` when the error's chain says the database is unavailable;
  the admin no longer sends a signed-in editor to the sign-in page when
  the session cannot be read for that reason.
- Creating a new SQLite database could fail with "pool timed out while
  waiting for an open connection" on a disk with slow syncs: the four
  syncs of making the file ran inside the pool's 15 s wait for a
  connection. A new file is now made on a connection of its own first.
- Check scripts wait for their engine to exit (and refuse to start when
  an earlier run's engine still holds the port).
- Visual editor: keys typed right after clicking a rich-text toolbar button
  (Bold, Italic, ...) could be lost, and a space pressed the button again,
  because the button took the focus until the next animation frame. The
  toolbar no longer takes the focus from the text on a pointer press
  (keyboard users still reach it with Tab). This was the intermittent
  editor test failure in CI.
- The PostgreSQL build could still stall for 5–8 s in a memory-capped
  container: the search index's commit waited for a write-ahead-log sync
  (PostgreSQL had pruned dead catalog rows in that transaction), although
  the index is unlogged. Writes to the search index now commit without
  waiting for the sync. In the bench stack, 25 builds: worst 9.6 s → 2.9 s,
  stalls 4 → 0.
- Opening the forms feature wrote its stamp key on every build and server
  start (a commit and a disk sync); it is read first and made by
  `engine migrate`.
- Intermittent build stalls on PostgreSQL (one build in three took 7–14 s
  longer): the build waited for write-ahead-log syncs that took seconds on a
  disk slow to sync. The search index is now an unlogged table written in
  one statement (only changed documents), and the build's tag index commits
  without waiting for the sync. 1000 articles, one core, 30 builds: median
  2.98 s → 1.70 s, worst 16.9 s → 3.3 s.
- Edit to published on PostgreSQL took about a second when the edit
  touched many pages: the edited page is now written first, large batches
  render from one content snapshot, and the batch records its index and
  cursor in one transaction (median 1.73 s → 0.11 s on the benchmark site).

### Changed
- **Roles (D039):** each account holds one role; any second role is
  refused ("each role needs its own account with its own email address and
  passkeys"). Accounts that held several choose one on their next admin
  visit and have only their lowest role's rights until then; the choice is
  audited and alerts the administrators (`role_chosen`). Developers now
  build only (components, themes, styles, content models, form
  definitions, embeds): jobs, webhooks, redirects, form submissions and
  moderation are for administrators and super-admins. `[auth]
  default_roles` takes at most one, non-privileged role.
- **Licence:** the engine is now `AGPL-3.0-or-later` (`LICENSE`), with an
  extension exception (`LICENSE-EXCEPTION.md`, a draft pending legal review):
  App crates using the documented `App` registration API, WebAssembly
  plugins, themes, templates, content and configuration, and programs that
  talk to a site over HTTP, the API or MCP may be under any licence. The
  editor's sources, the themes and the examples stay MIT OR Apache-2.0.
  Release archives carry all four licence files.
- **Version:** the workspace version is `0.0.9-alpha` (was 0.7.0); releases
  are tagged in short form, `v0.0.9a`. `hammerwright.manifest.toml` lists
  engine, edge, Ingotyard, editor and themes with version, licence and
  release stage, checked against Cargo.toml by `scripts/check-manifest.py`.
- **Contributions:** commits in pull requests from forks need a DCO
  `Signed-off-by` line (`scripts/check-dco.sh`, the `dco` CI job); still no
  CLA.
- The engine's pages (the admin, sign-in, account) show times in the
  reader's language and time zone with the zone named (`Nov 30, 2026,
  10:00 AM UTC`), where they showed `2026-11-30 10:00 UTC`.
- The built-in layouts write `dir` on `<html>` beside `lang`.
- Webhook bodies name the item's `locale` and `group` under `object`
  (translatable types only), and the audit log keeps them in two new
  columns.
- `engine build` writes the pages that rendered when some fail (those keep
  their last good copy) and still exits with an error naming them.
- A page rendered when its file is missing answers "temporarily
  unavailable" (`503`) when its template fails, instead of `404`.
- `engine_jobs::WorkerOptions` has a `compartments` field (`None` keeps the
  old behaviour); `engine_core::serve::MissHandler` returns
  `Result<bool, Response>`.
- `engine_content::Store::create`, `update` and `delete` take an `&Actor`
  (who makes the change) instead of an author string; a revision's author
  is the actor's name (an admin's email as before; `name (kind)` for the
  others, e.g. `seed (cli)`). `engine content --author` is optional (the
  local user by default).
- `engine_db::Migration` has a kind, an optional down step and batch, and
  is no longer `derive`d (`Migration::new` keeps its signature; its
  checksum ignores a `-- migrate:down` part).
- The webhook signature module moved from `engine-payments` to
  `engine-webhooks` (`engine_payments::signature` still names it).
- An update locks and reads the item first (one more statement per save),
  so the version check, the hooks and the audit log see the row as it was.
- `examples/custom-app` is a library plus a thin binary (`src/lib.rs` has
  `app()`), so its tests reach the registrations; it registers a factory.
- `engine serve`'s wiring is one function the test client shares
  (`server::wire`); nothing changes on the request path.
- A change to a row of a table that feeds the change log but is not a
  content type (`media`, a site's own tables) now also carries the
  collection tag `c:<kind>`, so pages listing such rows are republished.
- Renamed the product from Wrought to Hammerwright, and its serving stack
  from Bloomery to Ingotyard (2026-11-28): `WROUGHT_*` variables are
  `HAMMERWRIGHT_*`, `/etc/wrought/` is `/etc/hammerwright/`, the deploy
  files, units, cookies and headers follow; crates and the `engine` binary
  keep their names, exceptions in DECISIONS.md ("Rename to Hammerwright").
- Builds use one pinned Rust toolchain, 1.100.0 (`rust-toolchain.toml`,
  with clippy and rustfmt), locally and in every CI job, so a new stable
  release cannot turn CI red on its own. Guards that return a page instead
  of going on now box it (`clippy::result_large_err`, no blanket allow).
  CI actions moved to their Node.js 24 releases.
- Pages rendered per request and search are much cheaper (DECISIONS.md,
  "Faster request rendering and search"). A page's queries share one
  database connection (sqlx checked a connection with a round trip on every
  checkout and return); related items are two statements instead of eight;
  an item's terms come with its row on PostgreSQL; items' rendered Markdown
  is kept (bounded in bytes) and reused while the item is unchanged; the
  route table is built once per load, not per request; renders at once are
  limited to the pool's connections. Search is one statement per page: the
  ranking and the total in one pass, the text only for the page's rows, and
  the extracts cut in the engine with Snowball stemmers instead of
  `ts_headline` (which stays for custom text search configurations). The
  search index keeps each `tsvector` in its row (migration
  `search/0003_tsv_inline` empties the index; `engine serve` and `engine
  build` refill it).
- A signed-out visitor gets the form-token cookie only from a page that
  carries the token (a form), not from every page rendered per request.
- `engine serve` holds on to less memory after load: glibc arenas are
  capped at eight per CPU the process may use (not per CPU of the host),
  and free memory is handed back once requests stop. The engine container
  again serves the load test at a 12 MiB limit (16 MiB before).
- Benchmarks page and README: the complete run of 2026-11-27 (core and
  extended groups), with Phoenix, Loco and Rails beside Hammerwright rendered
  per request, Hugo and Zola beside Hammerwright's build with and without
  compressed copies, WordPress with and without a page cache, application
  and database memory separately with their anonymous part.
- Pre-compressed copies are written with Google's Brotli (one-shot) and
  libdeflate instead of the Rust ports: the same Brotli bytes, gzip copies
  0.6 % smaller, and a quarter less time compressing (1000-article build on
  one core: 0.79 → 0.66 s locally). `ENGINE_BUILD_PRECOMPRESS=0` builds
  without copies, for measuring what they cost.
- A publish no longer rewrites a page whose bytes did not change.
- `static/` files named like a pre-compressed copy (`app.css.gz`) are
  refused by `engine build`.
- PostgreSQL migration `search/0002_unlogged` makes `engine_search`
  unlogged. Standbys and physical backups do not contain it; the engine
  rebuilds it when it finds it empty.

- `engine new --preset cms|app` writes the site's own `compose.yml`
  (PostgreSQL 17 in Docker on a free port of 127.0.0.1, a password made
  for that folder) and points `[database] url` at it, so `docker compose
  up -d --wait` in the new folder is the one step to a database;
  `ENGINE_DATABASE_URL` still overrides it. A connection error on such a
  site says how to start it.
- CI: the pull-request workflow runs the whole suite and the statement
  catalogue on PostgreSQL in a `services: postgres` container (and gives
  the accessibility, editor and caching checks one); the check scripts
  use throwaway databases on `wrought-test-postgres` or on
  `HAMMERWRIGHT_PG_URL`.

### Removed
- **SQLite (breaking).** PostgreSQL is the only database: one SQL dialect,
  one code path. Gone: the `db-sqlite` feature and the bundled libsqlite3,
  every `migrations/sqlite/` folder (engine and examples), the SQLite
  texts of the statement catalogue, the FTS5 search index, the publisher's
  file watch and two-second poll, `scripts/test-sqlite.sh` and the SQLite
  CI jobs. A `site.toml` or `ENGINE_DATABASE_URL` that names a `sqlite:`
  database is refused with a message saying what to do instead (create a
  PostgreSQL database, point the URL at it, `engine migrate`); `engine
  doctor` points out a leftover `migrations/sqlite/` folder. The `static`
  preset still has no database code at all. `content`, `auth`, `forms`,
  `media` and `jobs` now switch on `db-postgres` themselves.

## [0.7.0] - 2026-11-26 "visual editor"

### Added
- `visual-editor` feature (in the `cms` and `app` presets): a block editor
  at `/admin/editor/<type>/<id>/` for an item's block fields. Block library
  driven by block type files and component manifests, rich text (Tiptap)
  reading and writing Markdown, reordering by buttons, Alt+arrow keys and
  drag and drop (also inside the preview), copy, remove, undo, a live
  preview rendered by the engine from the unsaved blocks, click-to-edit in
  the preview, design choices from the site's tokens, save and publish with
  the version check and a conflict dialog. Svelte 5 + Tiptap 3, built from
  `editor/` into a committed, embedded bundle (`scripts/build-editor.sh`;
  CI and releases rebuild and compare it). Keyboard-operable; checked with
  axe and TagCheck; `scripts/check-editor.sh` drives it in headless
  Chromium.
- `POST /admin/api/items/<type>/<id>/preview/` (render posted blocks without
  saving, validated and sanitised exactly like a save) and
  `PUT /admin/api/items/<type>/<id>/blocks/` (save all block fields in one
  revision, optional status), plus the editor's preview frame.
- Stable block ids (`id` in every block; kept, or assigned by the store).
- `token` field type: a design token name from a group (`color`,
  `background`, `font`, `spacing`), printed as `data-*` attributes that the
  engine's token stylesheet maps onto the tokens; `token_assets()`.
- Block type files take `description`, `[editor]` hints and field
  `default`s; a component block without `[[fields]]` takes them from the
  manifest. `GET /admin/api/items/...` now lists each block field's allowed
  types and their fields and merged editor hints.

### Changed
- The `markdown` template filter passes HTML the engine already made safe
  through unchanged (a block's Markdown field drawn by a component such as
  `rich_text` showed its tags as text).
- The OIDC test client's redirect ports moved from 59111-59119 to
  31111-31119 (`deploy/dex/config.yml`), below the kernel's ephemeral port
  range.

### Fixed
- An intermittent failure of the test suites from a cold start: the OIDC
  end-to-end test listened on a fixed port inside the ephemeral range, which
  any outgoing connection could hold ("Address already in use"). Fixed
  ports are now outside it, checked by the test helper.

## [0.6.0] - 2026-11-26 "completion"

### Added
- `s3` feature (`engine-s3`, in the `cms` and `app` presets): an
  S3-compatible publish target (`[publish] target = "s3"`) for `engine build`
  and publish mode. Uploads only objects whose bytes changed, deletes stale
  ones, then invalidates exactly the changed paths at the CDN (CloudFront or
  Google Cloud CDN behind a provider trait; `log`, `file` and `none` too).
  SigV4 signing written in-house; credentials from the environment or the
  machine's role only. Public media are copied to the bucket under
  `media/`. Tested against MinIO.
- `oidc` feature (in `engine-auth`): single sign-on with OpenID Connect:
  authorization code flow with PKCE, state and nonce, discovery and JWKS,
  ID-token signature and claim checks with `ring`, identities matched by
  issuer and subject only (an unlinked identity is never signed in to an
  account with the same email), linking and unlinking on the profile page.
  Tested against Dex.
- `payments` feature (`engine-payments`, PostgreSQL only): a provider
  trait, a Stripe Checkout adapter, an in-process fake provider, signed
  webhooks with replay protection and idempotency, an order state machine
  applied by jobs (with `processing` and `returned` for bank debits, and
  unmatched events kept for later record types), a server-side cart,
  integer minor units throughout, an orders screen in the admin, and the
  Commerce components (product card, product grid, cart, checkout summary,
  order history). Example site `examples/shop`.
- The rest of the built-in component library: Layout (section, columns,
  grid, stack, container, spacer, divider), Navigation (menu, mobile menu,
  tabs), Content (rich text, video embed, timeline) and Forms (file
  upload). Every component has a manifest (semantic version, group,
  features, typed arguments, editor hints, example); `engine components
  [--json]`, `/admin/api/components` and `/admin/api/tokens` expose the
  catalogue and design tokens as data; block types can render through a
  component. Component scripts and styles load only on pages that use them.
  A versioning policy and a gallery of every component in the docs.
- Starter themes for `engine new --theme`: `docs`, `business` (any preset)
  and `dashboard` (cms, app), built only from components.
- Block trees as JSON in the admin (`/admin/api/items/...`) with the
  version check, for the visual editor.
- `engine build --jobs` / `ENGINE_BUILD_JOBS`: parallel rendering
  (`ENGINE_BUILD_PIN_CPUS=1` for `isolcpus` hosts).
- PostgreSQL over a Unix socket (`?host=/run/postgresql`), and a server
  tuning profile in the docs.
- Accessibility checks: `scripts/check-a11y.sh` runs TagCheck and axe-core
  (light, dark, phone) over the examples, the starter themes, the docs with
  the gallery and the signed-in admin.
- CI for Forgejo Actions and GitHub Actions (`.github/workflows/`):
  formatting, clippy, tests on SQLite and PostgreSQL, the statement
  catalogue, the feature matrix, `cargo audit`, `cargo deny`, accessibility;
  container jobs in a separate workflow that pull requests cannot start.
- `deny.toml` and `.cargo/audit.toml`.
- Signed release binaries: `scripts/release.sh` and a tag-only release
  workflow (SSH signatures, SHA-256 sums, clean builds, `--locked`).
- Project files: `SECURITY.md`, `CONTRIBUTING.md`, `GOVERNANCE.md`, an
  architecture guide and this changelog.

### Changed
- Whole-site renders (`engine build`, full rebuilds) read the database once
  per content type instead of several queries per page; the tag index and
  the search index are written in one transaction each; list pages use a
  new partial index (`engine types sync` adds it to existing sites) and
  related items a covering term index. A 1000-article build on PostgreSQL
  and on SQLite takes a fraction of the time it did (see the benchmark).
- Publish batches record their tag index entries in one transaction.
- Job bookkeeping commits without waiting for the WAL
  (`synchronous_commit = off` per transaction; never for content).
- Prepared statements: up to 512 kept per connection; one connection opened
  at start.
- sqlx 0.8 → 0.9.1 and the bundled SQLite 3.46 → 3.54.1 (libsqlite3-sys
  0.39.1). The minimum Rust version is now 1.94 (required by sqlx 0.9).
- Test containers are named `wrought-test-*`.
- Image decoding and resizing are optimised in debug and test builds too.

### Fixed
- Intermittent PostgreSQL test failures: the publisher's and job workers'
  `LISTEN` connections each held a connection of the shared pool for good,
  starving requests and publish batches.
- Signing in from real browsers failed ("Form expired"):
  `Referrer-Policy: no-referrer` made browsers send `Origin: null`; now
  `same-origin`.
- The search index was rebuilt with one commit per document.

### Security
- Credentials are only sent to checked endpoints: HTTPS (plain HTTP only to
  loopback), exact host allow-lists for Google bearer tokens, CloudFront and
  Stripe, OIDC endpoints on the issuer's host, no user info in URLs, no
  redirects followed by clients that carry credentials.
- One admin gate (session, admin access, TOTP enrolment) for the HTML admin
  and its JSON endpoints, with a test over every admin route.
- Release signing keys only reach tag builds, behind a protected
  environment; container jobs never run for fork pull requests.
- Bundled SQLite updated to 3.54.1 (RUSTSEC-2026-0459); ctutils 0.4.2 →
  0.4.8 (RUSTSEC-2026-0385).

### Deferred
- An optional `askama` compiled-template path (see DECISIONS.md: needs a
  public library API for site crates, planned with v0.8).

## [0.5.0] - 2026-11-26 "polish"

### Added
- `media` feature (`engine-media`): uploads checked by their content (JPEG,
  PNG, GIF, WebP, PDF; SVG and HTML refused), size and pixel limits,
  engine-made file names, EXIF/XMP stripped, responsive variants, sandboxed
  serving under `/media/`, a media library in the admin, `media` content
  fields, `image` and `gallery` components with `srcset`.
- File upload fields in forms (stored privately, downloaded through the
  admin).
- `search` feature (`engine-search`): PostgreSQL `tsvector` or SQLite FTS5,
  fed from the publish change feed; search box and results, content list,
  filtered list, tag cloud and related items components, all working
  without JavaScript; Pagefind for static sites as an external tool.
- `api` feature (`engine-api`): JSON API for content types under
  `/api/v1/`, hashed, scoped, revocable tokens managed in the admin,
  roles and per-field rights, mandatory version checks (`If-Match`),
  pagination, rate limits and one error shape.
- SQLite parity: every feature that needs a database runs on SQLite as
  well as PostgreSQL (jobs and mail stay PostgreSQL-only, with a clear
  error).
- Email verification for registrations, TOTP for members, a jobs screen in
  the admin.
- `bench/`: a one-command benchmark against WordPress, Drupal and Astro,
  with results on the docs site.

### Changed
- Engine queries moved from `sqlx::query!` to a statement catalogue
  (`engine_db::statements!`) checked against both backends by a test;
  `.sqlx/` offline data and `scripts/sqlx-prepare.sh` removed, and builds
  need no database.
- The `cms` preset compiles both database backends plus `media` and
  `search`; `app` adds `api`.
- `related_items` is two indexed lookups instead of a self-join (a
  1000-article build went from 7.2 s to 4.2 s).

## [0.4.0] - 2026-11-26 "app"

### Added
- `request` render mode with a fragment cache (moka): `fragment()` in
  templates, eviction by cache tags from the publish change feed, shared
  fragments rendered without user data, per-user fragments keyed by
  account; `X-Wrought-Fragments` header.
- `forms` feature (`engine-forms`): forms from files or built in the
  admin, server-side validation, stored submissions, honeypot, time trap
  and rate limits, CSV export; contact, newsletter and multi-step
  components.
- `jobs` feature (`engine-jobs`): PostgreSQL job queue with
  `FOR UPDATE SKIP LOCKED`, leases, retries with backoff, dead jobs,
  schedules and graceful shutdown; `engine jobs` commands.
- `mail` feature (`engine-mail`): SMTP through lettre with text and HTML
  templates, sent from jobs.
- `workflow`: review before publishing, draft preview, notifications.
- Accounts components (login, register, password reset, profile, account
  menu), opt-in registration, and the App UI components.
- The `app` preset and `engine new --preset app` (`examples/small-app`).

### Changed
- TOTP secrets are encrypted at rest (`ENGINE_SECRET_KEY`); QR codes are
  drawn on the server.

### Fixed
- Flaky database tests: a readiness race on fresh PostgreSQL volumes, an
  unbounded number of test connections, and overlapping runs dropping each
  other's databases.

## [0.3.0] - 2026-11-26 "admin"

### Added
- `auth` feature (`engine-auth`): accounts with Argon2id, server-side
  sessions, `__Host-` Secure/HttpOnly/SameSite cookies, CSRF on every form,
  login rate limits, password reset, optional TOTP.
- `roles`: roles with per-type and per-field rights, enforced on the
  server.
- `admin` feature (`engine-admin`): server-rendered admin (minijinja,
  bundled htmx 2.0.11) for content, taxonomy, revisions, users and roles;
  a conflict screen for stale saves that keeps the editor's changes.
- A first `request` mode (`requires = "auth"`, the session and query-string
  rule), `engine user` commands, paginated database listings, template
  reload in `engine serve`.

### Security
- Engine-made HTML reaches templates as safe values and every `| safe` was
  removed; the built-in `page_list` component printed a plain-text summary
  unescaped (stored XSS). Builds warn about `| safe` in site templates.

## [0.2.0] - 2026-11-26 "publish"

### Added
- `db-postgres` feature (`engine-db`): connection pool, migration runner
  with checksums and an advisory lock, throwaway test databases.
- `content` feature (`engine-content`): content types from `types/*.toml`
  (fields, relations, taxonomy, blocks, singletons), `engine types sync`,
  optimistic locking with revisions in the same transaction, stable slugs,
  sanitised rendering, seed files, template functions.
- `publish` render mode (`engine-publish`): change log and NOTIFY
  listener, tag index, atomic disk target, render on miss,
  `engine rebuild [--tag]`.
- The `cms` preset (`examples/cms-site`), a Caddy front door with fallback
  to the engine, and a PostgreSQL Compose file.

## [0.1.0] - 2026-11-26 "static"

### Added
- `engine-core` and the `engine` binary: `engine new`, `dev`, `build`,
  `serve` and `check`.
- Build mode with minijinja templates, Markdown content with TOML front
  matter, sections and pages, cache tags, an atomic output swap.
- The core component set, with TagBrush.css 2.0.1 and TagAction 0.2.0
  bundled and served from the site's origin; TagCheck as an external
  checker.
- The documentation site, built with the engine.

[Unreleased]: https://github.com/kovirlabs/hammerwright/compare/v0.6.0...HEAD
[0.6.0]: https://github.com/kovirlabs/hammerwright/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/kovirlabs/hammerwright/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/kovirlabs/hammerwright/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/kovirlabs/hammerwright/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/kovirlabs/hammerwright/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/kovirlabs/hammerwright/releases/tag/v0.1.0
