+++
title = "The admin, accounts and roles"
description = "Signing in, registration, the admin UI, conflicts between editors, revisions, review before publishing, roles and per-field access, two-factor sign-in and password resets."
weight = 9
+++

Engines built with the `cms` or `app` preset have accounts (`auth`), roles
(`roles`), a server-rendered admin (`admin`) at `/admin/` and review before
publishing (`workflow`). A `static` engine has none of it: no routes,
nothing to probe.

## The first administrator

There are no default credentials. Create the first account from the command
line; it becomes an administrator:

```sh
engine user create --site my-site --email you@example.org --name "You"
```

It prints a single-use link to choose a password (valid one hour). On a
local server, open it with the address `engine serve` prints. To set the
password directly instead, pipe it in: `... --password-stdin`.

Then run `engine serve` and open `/admin/`.

## Signing in

`/account/login/` offers a passkey, the site's sign-in providers and an
emailed code. **Passwords and two-factor codes (TOTP) are one policy, off
by default.** The site's administrators (or a super-admin) can turn it on
at `/admin/security/`, in one step: acknowledge the disclosure, type the
confirmation phrase (the site's domain) and confirm with one of their
passkeys (a fresh check, not the session's). Turning it off needs none of
that. Both are written to the [audit log](#audit-log-and-webhooks); the
host shell can also use `engine user passwords on --accept-risk`. The
hosting admin can forbid passwords for every site on the host with
`[auth] passwords = "forbid"` in `/etc/hammerwright/host.toml`: the switch
is then shown read-only and refused, and a site is never looser than its
host. Super-admins, administrators and developers never sign in with a
password or a two-factor code, whatever the setting; they use a passkey or
a recovery code, and so does the [control room](/docs/control-room/).

A super-admin, administrator or developer who signs in with a provider is
then asked for their passkey, or one of their recovery codes, and is signed
in only after it. They have ten minutes. An account without a passkey is
refused: open a setup link first (`engine user setup-link --email ...` on
the server). This holds with `[auth] admin_passkeys = 0` too. Someone who
signed in without a passkey and is then given one of these roles has to
sign in again. An account that still has to choose its one role after an
upgrade follows all of these rules if one of these roles is among its
choices.

`/account/register/` (with `[auth] registration = "open"`) always leads
with a passkey and the site's sign-in providers; with passwords on, a
password is offered after them. A passkey sign-up goes straight to adding
the passkey, or, when the address must be confirmed, the welcome email
carries the link that does (valid one hour). Accounts signed in with a
password or an emailed code and no passkey yet are offered one first (a
page they may skip).

A known limit: a person who uses the same password on two sites can be
caught on the second when the first leaks. The breached-password list and
the sign-in limits below reduce it; sites with passwords off are immune.
With passwords on,
they are hashed with Argon2id and need at least 12 characters (length,
not symbols, makes them strong). Sessions are stored in the database; the browser only holds a
random token in a cookie that is `Secure`, `HttpOnly`, `SameSite=Lax` and
`__Host-` prefixed. Sessions end after `[auth] session_hours` (12) or
`idle_minutes` (120) without a request, and on sign-out; a
[role's own rules](#sign-in-rules-for-each-role) can end them sooner.

After 5 failed sign-ins for an account (or 30 from one address) within 15
minutes, sign-in is refused for a while, even with the right password.

Every form carries a CSRF token, and a `POST` whose `Origin` names another
site is refused.

### Forgotten passwords

`/account/reset/` sends a single-use link (one hour) to the account's
address, and answers the same whether or not the account exists. With the
`mail` feature and an SMTP server it is an email (template
`password_reset`, see [jobs and mail](/docs/jobs-and-mail/)); otherwise the
link is written to the server's log (`auth: password reset requested for
...`) for an operator to pass on, so treat that log as secret. Setting a
new password signs the account out everywhere. Administrators can also send
a link from the account's admin page, and `engine user reset-link` prints
one.

### Breached passwords

New passwords are refused if they are on a list of passwords exposed in
data breaches. The list is kept on the server: no password, hash or hash
prefix is ever sent anywhere. To set it up, download the Pwned Passwords
list with its official downloader (an open-source .NET tool from the
`HaveIBeenPwned/PwnedPasswordsDownloader` project; it writes
`SHA1HEX:COUNT` lines sorted by hash, about 40 GB), then convert it:

```sh
haveibeenpwned-downloader pwnedpasswords            # writes pwnedpasswords.txt
engine user breached-import pwnedpasswords.txt /var/lib/hammerwright/breached.bin --min-count 10
```

and point `[auth] breached_passwords` at the result. The file keeps the
first 8 bytes of each SHA-1 (8 bytes per password; `--min-count` leaves out
rarely seen ones for a smaller file) and is searched with a few positioned
reads, never loaded into memory. Refresh it now and then the same way.
`/admin/security/` shows how many passwords the list holds.

### Registration and the profile page

With `[auth] registration = "open"` (and the `roles` feature) visitors
create accounts at `/account/register/`, or through the `register_form`
component on a page of your own. New accounts get the one role in `[auth] default_roles`
(none by default, so no admin access; never a privileged role) and get a `welcome` email with a
link to confirm their address (valid 48 hours); they can sign in once they
have followed it. Signing in before that sends a fresh link (at most three
an hour). `[auth] verify_email = false` turns confirmation off; accounts made
by administrators or `engine user create` count as confirmed. With
confirmation on, the page answers the same when the address already has an
account; its owner gets a message saying so (`already_registered`) and
nothing changes. With it off, the visitor is signed in at once, so the page
has to say that an address is taken, and anyone can ask. Registration
has a honeypot field and a limit per client address
(`max_registrations_per_address`, 5 an hour). Every signed-in
person can change their name and password at `/account/profile/` (or the
`profile_form` component). Members without admin rights land on the site,
not the admin, after signing in.

### Two-factor sign-in

While passwords are on, every account that may use one (not super-admins,
administrators or developers) can turn on two-factor sign-in: editors and
contributors on their admin profile page (`/admin/profile/`), members on
the site's `/account/profile/` page (or the `profile_form` component). With
passwords off, enrolment is hidden and sign-in asks for no code; stored
secrets are kept for when the policy comes back on. Scan the QR code (drawn by the server; the secret
goes to no one else) or type the key into an authenticator app, and enter
the code it shows. From then on, signing in also asks for the current code;
codes cannot be reused. (`[auth] require_totp_for_admins` is retired:
`true` is a config error, since administrators never use TOTP.) A lost device: `engine user totp-off --email
...` or the account's admin page.

Two-factor secrets are stored encrypted (ChaCha20-Poly1305) with a site key
that is not in the database: set `ENGINE_SECRET_KEY` to 32 or more random
characters (`openssl rand -base64 48`), or point `[auth] secret_key_file` at
a file holding it. Without a key, two-factor sign-in cannot be turned on
(the profile page says so), and `engine serve` will not start while any account uses it. Secrets stored by
0.3 are encrypted the first time the server starts with a key. Keep the key
with your other secrets: losing it means turning two-factor sign-in off and
on again for every account.

## Editing content

The admin lists the items of every type in `types/*.toml` (search, status
filter, 25 per page) and edits them with forms generated from the type:
text, Markdown, numbers, dates, links, selects, relations (a list of the
target's items), terms (comma-separated) and blocks (add, remove, reorder).
Publishing an item, changing it or deleting it rewrites the published pages
within a moment, exactly as with `engine content`.

Everything works without JavaScript. With it, the bundled htmx (served from
your own site, like TagBrush and TagAction) swaps pages without full reloads
and filters lists as you type.

### A draft over a live page

Saving a published item never changes the live page. The edit waits beside
it as the item's **staged draft**, and the page keeps serving until someone
publishes. An item has at most one staged draft. Pages, feeds, the sitemap,
search, the API's normal reads and webhooks see only the live version.

This holds for every way of saving: the edit form, the visual editor,
editing in a list, bulk changes, restoring a version, CSV and translation
imports, environment bundles, the API and the command line.

On the edit page of a published item:

- **Save as draft over the live page** (then **Save the staged draft**)
  stages the change. From then on the page opens the staged draft, as the
  visual editor and the list's edit forms do.
- **Save and publish** saves and publishes in one step, with everything
  staged so far. It needs the right to publish and asks for the publish
  re-check.
- **Publish the staged draft** publishes it as last saved.
- **Discard the staged draft** deletes it. This cannot be undone.
- **Unpublish** takes the page off the site. The staged draft is kept: it
  becomes the item's draft, and the version that was live stays in the
  history.

Publishing is the item's normal save: hooks, checks, a revision, an audit
row, and refused while an embargo holds the item. The draft can also be sent
for review or added to a [release](/docs/content-releases/).

Lists show such an item as *published, with staged changes*, and
**Translations** as *live, with staged changes*. A list's columns show the
live values. Deleting an item deletes its staged draft too; the
confirmation says so.

If the live page changes after the draft was made from it (a release
rollback, or the site's own code), the draft is not published over changes
it does not have. Compare the two, tick **I have checked live version N**
on the form and save it; it can then be published.

### The archive

What you no longer show, but do not want to lose, goes into the archive.
**Archive…** on an item's page, or *Archive* on many items in a list
([bulk actions](/docs/admin-tools/#bulk-actions)), needs the right to publish
the item.

An archived item:

- is off the site: its page, the lists, feeds, the sitemap and search, as if
  it had been unpublished;
- is left out of the admin's lists, the relation choices, the translations
  page, the API's lists and exports. The list's status filter **Archived**
  shows it;
- keeps its files, versions and permissions, and its address: another item
  cannot take it;
- cannot be edited, published, reviewed or added to a release, by nobody and
  in no way, until it is restored.

**Restore from the archive** gives a draft, never a live page.

What else may stand on the item:

| On the item | Archiving it |
|---|---|
| a staged draft over the live page | becomes the item's draft; the version that was live stays in the history |
| an open [release](/docs/content-releases/) (scheduled or not) | is refused: take the item out of the release first |
| a review that waits | is refused: decide or withdraw it first |
| a time to unpublish it | is dropped, as the page is off the site already |
| an embargo | stays, and still counts after a restore |
| a [legal hold](/docs/retention/#legal-holds) | is allowed; the item still cannot be deleted |

A type with a single item (a singleton) has no archive: unpublish it. Each
language of a translated item is archived by itself. An environment bundle,
a CSV or a library's update that would change an archived item leaves it
alone and says so; undoing a release that published it is refused until it
is restored.

A type can also archive [by itself](/docs/retention/#how-long-content-is-kept)
what nobody has changed for a long time.

### When two people edit the same item

Each form remembers the version it was opened at. If someone else saved the
item in between, saving does not overwrite their work. Instead you get a
conflict page that:

- says who saved, when, and which version it is now;
- shows, field by field, your value next to the current one, and marks fields
  you both changed;
- keeps all your changes in the form.

Choose **Save my version** to replace the current version with yours
(knowingly; if it changed yet again, you are asked again), or reload to
keep theirs. Deleting and restoring check versions the same way.

### History

Every save writes a revision with the whole item, who saved it and when.
The item's **History** page lists them; open one to see its values and
**Restore** it, which saves those values as a new version (slug and status
stay as they are). Administrators also get the item's entries in the
**Audit log**.

### Validation

A save that breaks a rule of the type file, a check across fields or one of
the site crate's validators is not saved: each error is shown under its
field (`aria-invalid` on the input, the message tied to it with
`aria-describedby`), with a summary at the top. See
[Model lifecycle](/docs/model-lifecycle/#validation-rules).

### Review before publishing

With `workflow` (in the `cms` and `app` presets), people whose roles let
them edit a type but not publish it send a draft for review from its edit
page, with a note. Everyone who may publish that type is notified (email
with `mail`, otherwise the server log) and finds it under **Review**. They
open **Preview**, which shows the draft in the site's own page template
(never cached, `noindex`), then **Approve and publish** (a version-checked
save: if someone changed the item meanwhile, nothing is published) or
**Send back for changes** with a note. The author is notified either way,
and can withdraw a request. The item's history of requests and decisions is
on its edit page.

Admins can give a type (or one section of it) several review steps, each
for a role or one person, with quorums, due dates, reassignment and
comments: see [Review workflows](/docs/workflow/).

Drafts of many items can be gathered in a release, previewed as the whole
site and published together, now or at a set time: see
[Content releases](/docs/content-releases/).

Before anything is published through the workflow or a release, its page
goes through the **quality checks**: broken internal links, images
without alt text, skipped heading levels, a missing or long title or
description, and a missing language. Broken links and missing alt text
block publishing; the rest warn. See
[Quality checks before publish](/docs/workflow/#quality-checks-before-publish).

### Taxonomy

Terms are created when an item first uses them. **Taxonomy** renames terms
(their address stays) and deletes them.

### The visual editor

Items with block fields also have **Open in the visual editor**: the
blocks next to a live preview of the page, with rich text, drag and drop and
design choices from the site's tokens. See [the visual editor](/docs/visual-editor/).

## Accounts and roles

Administrators manage accounts under **Accounts**: create one (with a
password, or without and the owner gets a link), block it, change its roles,
send a reset link, turn off two-factor sign-in. The list is in the order the
accounts were made, 100 to a page; to find one, search for its whole address
([why](/docs/databases/#how-accounts-are-found)).

Each account holds **one role**. A person who needs two (say, developer
and editor) gets two accounts, each with its own email address and its own
passkeys, so handing one to someone else never exposes the other. The
admin refuses any second role with "each role needs its own account with
its own email address and passkeys". A role's own rights include the ones
below it (an editor can do what a contributor can); that is still one role.

Who may manage accounts can also change roles below administrator, but not the
rights and limits of the role they hold themselves: another administrator, or a
super-admin, does that. Nor can anybody give their own account another role
under **Accounts**; somebody else does. Making, changing and deleting a role is in the
[audit log](/docs/model-lifecycle/#the-audit-log).

| Role | Can |
| --- | --- |
| `super_admin` | everything an administrator can, plus security policy, the control room and administrator roles |
| `admin` | keeps the site in trust: settings, accounts and roles below administrator, `/admin/security/`, the audit log, jobs, webhooks, redirects, form submissions and moderation, and everything a developer can |
| `developer` | build work that can be handed to a third party: components, themes, styles, content models, form definitions and embeds; never jobs, webhooks, redirects, submissions, settings, accounts or security |
| `editor` | view, create, edit, delete and publish every type; manage terms |
| `contributor` | view, create and edit every type; no publishing |
| `member` | no admin access (an end user of the site) |

Super-admins, administrators and developers never edit content: content
work is done from an editor or contributor account. Every admin page
checks the account's role on the server, whatever its menu shows. A
developer can build and change forms made in the admin but never sees
their submissions, which hold personal data.

### Roles limited to sections or languages

A content role (editor, contributor and the roles made here) can be limited
in each content type. Under **Accounts → Roles**, open the role and, below the
type's rights, **Limit to sections or languages**:

- **Sections**, one on each line. `path:/news-` covers items whose slug
  starts with `news-`; `term:sport` covers items with that term, by its slug
  or name. An item needs one of the sections.
- **Languages** (sites with several, types that can be translated). An item
  needs one of the ticked languages, and with sections too, both. An item of
  a type that can't be translated has no language, so a language limit under
  "Every other type" shuts the role out of those types.

Left empty, nothing is limited. Super-admins, administrators and developers
hold no content rights and can't be limited.

A limited account doesn't see other items in the admin's lists, counts,
search and relation choices, and their addresses answer "not found". Its API
tokens have the same limits. It can create items inside its limits, but no
save can take an item into or out of them by changing its slug, terms or
language. While someone else's staged draft would move an item out, the
account still finds the live version in lists and the API but can't open the
draft or change the item.

A [permission on one item](/docs/admin-tools/#object-level-permissions) still adds only the
rights it names on that item, also outside the limits. The item can't then be
moved inside.

Two site-wide rights reach past the limits: renaming terms can change which
items a `term:` section covers, and managing accounts and roles includes
changing the limits. Leave both off for a role you mean to confine. Somebody
who manages accounts can't change their own role, but can give another account
any role that isn't privileged.

A change reaches people who are signed in at their next request and is in the
audit log with the old and new rights. In a
[rolling deploy](/docs/scale-out/#rolling-deploys), a node from before v0.1.3
answers an account of a limited role with an error, never with the whole type.
Set limits once every node runs the new version.

The limits hold wherever content is worked on:

- **Bulk actions and CSV import** decide for each item. An item outside the
  limits is counted as not permitted, never named, and the others go through.
  CSV export holds only the items the account sees.
- **Translations:** the panel, the comparison and the status page show only the
  languages and items inside the limits. Making or exporting a translation
  copies its source, so the limits must cover the source too: include the
  site's default language in a translator's languages.
- **XLIFF and environment bundles** are imported whole or not at all, so one
  item outside the limits refuses the file. The refusal names the item only if
  the account may see it.
- **Releases:** the account adds and removes only items inside its limits, sees
  other members by number, and previews the site only if it may see every
  member. See [who publishes a release](/docs/content-releases/).
- **Reviews:** see [people and limits](/docs/workflow/#people-and-limits).
- **Shared content, a file's "used by" list and item schedules** follow the
  same rule.
- **`engine console --as`** checks the account's limits as the admin does.
  `\content seed` still needs a role without limits.

### Sign-in rules for each role

`/admin/security/` lists the roles with what each one asks. An
administrator changes a content role's rules, a super-admin also those of
`super_admin`, `admin` and `developer`. Saving needs a passkey check from the
last five minutes, and writes the old and new values to the audit log.

- **Require a second factor** (content roles and `member`; off by default).
  It is met by a passkey, or by a password with a two-factor code (TOTP)
  while the site has [passwords on](#signing-in). An emailed code doesn't
  count, with or without TOTP, and neither does what a sign-in provider says
  it checked. The page shows how many accounts would have to add one.
- **Longest session** and **longest time without activity**, in minutes: at
  least 15 and 5, at most the host's `[auth] session_hours` and
  `idle_minutes`. Empty means the host's.
- **Most sessions at once** (1 to 50, empty for no limit). A sign-in over the
  limit ends the oldest one.

An account without a role follows the rules of `member`. Stricter rules reach
people who are signed in at their next request. Someone whose second factor is
missing then sees only one page, where they use the one they have or add their
first, and go on to where they were. Until then they are not signed in. An
account that loses its last passkey adds a new one the same way.

Super-admins, administrators and developers always need a passkey, and no
setting here changes that.

### Ending sessions

`/account/sessions/` (linked from the profile page) shows where an account is
signed in. Its owner can end one session or all the others. Someone with the
users right finds the same list, without network addresses, on the account's
page under `/admin/users/`, and can end one or all; only a super-admin can do
that for a super-admin, administrator or developer. Ending another account's
sessions is in the audit log.

### Privileged role changes

Giving or taking a privileged role (super-administrator, administrator,
developer) never happens at once. It waits up to 24 hours under **Role
changes** for another administrator who may approve it. When there is
nobody else, the administrator who asked confirms it with two different
credentials, one of them a passkey: a passkey check, then one of

* another passkey;
* a recovery code (it is used up);
* a one-time code from the host shell.

For the last one, the confirmation page shows the command to run in the
site's folder on the server:

```sh
engine user role-code --email=you@example.org --for=colleague@example.org
```

It prints the account and its roles before and after, then the code.
The code works once, within 10 minutes, for exactly that change: a newer
request (even for the same roles) or a newer code makes it worthless. It
is accepted only after a passkey, never after a recovery code, and only
while nobody else could approve. It can't sign anyone in or confirm
anything else. Making and using one are written to the audit log, and
each raises a `break_glass` alert to the administrators. Wrong codes count
against the visitor's address like wrong recovery codes.

### Accounts with several roles

Accounts from before this rule that hold several roles are asked to choose
one on their next admin visit, after a fresh passkey check. Until they
choose they have only the rights of their lowest role. The choice is
written to the audit log and the site's administrators are alerted.

Until then, an account that may choose a privileged role is protected as if
it held that role: only those who could change such an account can change its
address, role or two-factor codes, send it a reset link or suspend it.
Deleting a role takes it off the accounts that held it. With one role left
there is nothing to choose.

**Roles** makes more. A role grants, per content type (or for "every other
type"): view, create, edit, delete and publish; and per field: read and
change, read only, or hidden. It can also allow managing terms, managing
accounts and roles, and (with `forms`) managing forms and reading their
submissions.

Rights are checked on the server for every request, not just in the forms:
a read-only field has no input, a hidden field is not shown anywhere
(including history), and a request that tries to change either anyway, for
example a hand-made `POST`, is refused with nothing saved. Only
administrators can give administrator roles or change administrators'
accounts, and the last active administrator cannot be removed.

## Forms

With `forms`, the admin also lists forms and their submissions and builds
new forms; see [forms](/docs/forms/#in-the-admin). Uploaded files of a
submission are downloaded from it.

## Media

With `media`, **Media** lists the library (images and PDFs) and takes uploads,
up to 100 files in one go with the same folder, keywords and rights. Its search
covers names, descriptions and keywords, with filters for folder, keyword,
type and rights. **Select files** changes the ticked files, or everything that
matches, at once: folder, keyword, rights. **Folders** is the tree to make, rename
and move folders in. A file's page has its details, focal point, the site's
renditions, its copies, address and a template snippet, where it is used, and
deletes it. Anyone who may create or edit some content type
can use it; administrators can't, as they hold no content rights. Form attachments are listed apart and only people who may read
submissions can download them. See [media](/docs/media/).

## Jobs

On a PostgreSQL site with `jobs`, administrators get **Jobs**: counts per
status, the queue filtered by status (dead jobs first), each job's attempts
and last error, and buttons to *retry* a dead job (with a fresh set of
attempts) or *delete* one that is not running. Payloads are not shown: a
queued email holds a whole message, reset links included.

## Personal data

Administrators can give a person a copy of everything the site holds about
them, or erase it, under *Personal data* or from the person's account page.
Both need a fresh passkey check. See [privacy](/docs/privacy/).

## Audit log and webhooks

Administrators get the **Audit log**: every change to content and to the
site's own records, who made it and from where (the admin, the API, the
console, the site's code, a job), the fields it changed (secrets as
`[redacted]`), and every change to an account, its credentials and its API
tokens, filtered by person, origin, action, type, id, request and
dates. With `jobs`, **Webhooks** lists the deliveries of outbound webhooks
with their status, attempts and last answer. See
[Model lifecycle](/docs/model-lifecycle/).

## API tokens

With `api`, **API tokens** lists your tokens (administrators: everyone's),
makes new ones (name, scopes, lifetime; the token is shown once) and revokes
them. Making and revoking one is in the audit log. See [the JSON API](/docs/api/).

## Pages for signed-in people

Routes can use the `request` render mode and `requires = "auth"`; see
[the render dial](/docs/render-dial/#what-request-does). The CMS example's
`/account/` page and the small app's `/me/` are such pages; the
[Accounts and App UI components](/docs/app-components/) build them.
