+++
title = "Forms"
description = "Forms from files or the admin, server-side validation, stored submissions, a spam guard without captchas, receipts by email."
weight = 12
+++

Engines built with the `app` preset (or the `forms` feature, which needs a
database) show forms on pages, check what people send on the server, store
it, and keep bots out without a third-party captcha. With `mail`, the sender
gets a receipt and your team a notice.

## A form is a file

```toml
# forms/support.toml
title = "Support request"
intro = "Tell us what is wrong. You get a receipt by email."
submit = "Send request"
success = "Thank you. Your request is in."
# redirect = "/thanks/"          # go there instead of showing `success`
# store = true                   # keep submissions (the default)
# retention_days = 365           # delete them after a year (default: keep)
# unique = "email"               # keep each value of this field once

[receipt]                        # email the sender (needs `mail`)
to_field = "email"               # an `email` field
# template = "form_receipt"      # templates/mail/<template>.txt/.html

[notify]                         # email your team
to = ["support@example.org"]

[spam]
min_seconds = 3                  # faster than this is a bot
max_per_hour = 10                # per form and client address

[[fields]]
name = "email"
label = "Your email address"
type = "email"
required = true

[[fields]]
name = "topic"
type = "select"
options = ["Billing", "Bug", "Question"]

[[fields]]
name = "message"
type = "textarea"
required = true
min_length = 10
max_length = 4000
```

Field types: `text`, `email`, `textarea`, `number`, `select`, `radio`,
`checkbox`, `date`, `url`, `tel` and `file` (below). Each field can have
`label`, `required`, `min_length` / `max_length`, `min` / `max` (numbers),
`options` (select and radio), `help`, `placeholder` and `autocomplete`. The
file is checked when the engine starts: an unknown key, a select without
options or a receipt field that is not an `email` field is an error.

### Consents

```toml
[[fields]]
name = "offers"
type = "checkbox"
label = "Send me offers by email, at most once a month."
consent = "offers"               # the purpose, a short name you choose
```

Each post then records the answer, yes or no: see
[consent records](#consent-records). Only a checkbox can be a consent. It
needs a `label`, a form asks for a purpose once, and the form must store its
submissions. The built-in newsletter form asks for `newsletter`.

### File uploads

With the `media` feature a field can take a file:

```toml
[[fields]]
name = "portfolio"
type = "file"
accept = ["image", "pdf"]   # the default; or just one
max_mb = 5                  # at most `[media] max_mb`
required = true
```

The form is sent as `multipart/form-data` (the components set that up).
Each file is checked like every upload, by its content (see
[media](/docs/media/)): the wrong kind of file, or too big a one, comes back
as a field error with the other values kept. Files are stored only when the
whole submission is valid, as **private** media: never served at `/media/`,
downloadable from the submission in the admin by people who may read
submissions. The submission records `{media_id, name, type, bytes}`. A form
takes at most five files, and file fields cannot be in multi-step forms.

The engine has two forms built in, `contact` and `newsletter`, so the
components below work without a file; a `forms/contact.toml` of your own
replaces the built-in one. With `media` there is a third, `upload` (name,
email, one picture or PDF, a note), behind the `file_upload` component.

## Showing a form

Put a component on a page whose route is rendered per request:

```toml
[[routes]]
path = "/support/"
template = "support.html"
mode = "request"
```

```jinja
{{ component("form", name="support") }}
```

| Component | Shows |
| --- | --- |
| `form` | any form, by `name` |
| `contact_form` | the `contact` form (name, email, message; receipt) |
| `newsletter_signup` | the `newsletter` form (email, consent; each address once) |
| `multi_step_form` | a form with `[[steps]]`, one step at a time |
| `file_upload` | with `media`: the `upload` form, or any form with file fields (`name=`); each file input has its label and its accepted kinds in the help text, and TagAction lists the chosen file with a thumbnail for pictures and takes drag and drop |

Forms need `mode = "request"` because each visitor gets their own security
token; on a `build` or `publish` page the engine stops with a message saying
so. The components render plain HTML: labels, `required`, `aria-invalid` and
`aria-describedby` for errors, a fieldset for radio buttons. They work
without JavaScript; TagAction adds its usual behaviour.

## What happens on submit

The form posts to `/_engine/forms/<name>/`. The engine:

1. checks the CSRF token (the session's for signed-in visitors, a cookie's
   for others) and refuses posts from other sites;
2. runs the spam guard (below);
3. validates every field on the server: required, lengths, number ranges,
   choices, email, date, URL and phone shapes;
4. stores the submission (with the account, when signed in), and
5. redirects to `redirect`, or back to the page with `?sent=<name>`, where
   the form shows its `success` message.

If something is wrong, the page is shown again at once with the values and
the messages (status 422; 429 when rate limited).

**When the database is asleep or down.** A post always goes straight to
the database when it is up. When it cannot take the post (stopped,
restarting, unreachable), the post is written to a spool on disk instead,
`fsync`ed before the visitor gets the normal answer, and written to the
database, in the order the posts arrived and each exactly once, as soon as
it answers again; receipts and notifications are queued then. The spool is
`<site>/.engine/spool/forms` (or `ENGINE_FORM_SPOOL_DIR`), one file per
post, readable only by the engine's user (0600), each removed once the
database has it. It holds at most `[limits] form_spool_mb` (by default 1/32
of memory, 16 to 256 MiB): a post that does not fit gets a `503` asking the
visitor to try later. Two things are not taken during an outage: file
uploads (stored as media in the database) and posts to forms made in the
admin (their definition is in the database); both answer `503` with
`Retry-After`. The per-hour rate limit still applies while the database is
down (counted in memory per client), one client may fill at most 1/16 of
the spool, and replayed posts count toward the hour: over the limit, a post
is kept but sends no receipt. A post the database refuses when it is
replayed (bad data) is tried three times and then set aside in
`quarantine/` inside the spool, so the posts after it are not held up;
`engine doctor` lists it.

This holds from the engine's first moment too: a post that arrives while
the engine is starting with its database unreachable (a sleeping
PostgreSQL) is checked against the form files and spooled the same way.
The time-trap key the engine keeps beside the spool (`stamp.key`, 0600)
makes that possible, so it works from the second start on; on the very
first start, and for a signed-in visitor (whose session is in the
database), such a post gets `503` with `Retry-After`.

## Moderation

Posts can wait in a moderation queue (`/admin/moderation/`) before they
have any effect: no receipt, no notification and no app hook runs until a
moderator publishes the post; a rejected post never has them. A form says
which posts wait:

```toml
moderation = "first_posts"   # the default
```

- `first_posts`: a signed-in account's first three published posts (on any
  form) wait; anonymous posts and trusted accounts do not.
- `all`: every post waits. Use it for comments, reviews and anything else
  other visitors will see.
- `none`: nothing waits.

Only stored posts can wait (`store = true`, the default).

## Consent records

For a field with `consent`, every post stores:

- the purpose, and whether the box was ticked;
- the exact words of the label, and the language of the page;
- the time it was sent, also for a post that waited in the spool;
- the form, the submission, and whose consent it is: the address in the form
  (the receipt's or the `unique` one if it has several email fields), else
  the account.

If you change the words while somebody has the form open, their post isn't
taken. They see the form again with the new words and an empty box.

**What holds now** is the newest record for a person and purpose. An empty box
on a later form counts as a no. So does a withdrawal. Records are only added,
never changed. An answer in a post that [waits for a moderator](#moderation)
counts once the post is published, and never if it is rejected.

**Withdrawing.** People withdraw on *Your data* in their account
(`/account/privacy/`). They see what they gave while signed in, and what was
given with their address once they have confirmed it. Somebody without an
account writes to you, and you record it under **Consents** in the admin.

**In the admin**, **Consents** lists what holds now, by purpose and state,
and downloads the same list as CSV. It is for the roles that may read
submissions.

**In your own code**, ask before each mailing:

```rust
use engine_forms::Who;

if cx.consents().given("offers", Who::Address(&to)).await? {
    // send it
}
```

`Who::Account(id)` asks for the person who last answered while signed in to
that account. `App`'s `Context` and `JobContext` both have `consents()`.

The engine doesn't check that an address belongs to the person who typed it.
If you need that, confirm the address yourself before you write to it.

Records stay when a submission is deleted, also by a
[retention rule](/docs/retention/): they are your proof. An
[erasure](/docs/privacy/#erasing) deletes them.

## The spam guard

No captcha, no outside service:

- **Honeypot.** A field people never see (`website`). Bots fill it in; the
  engine answers as if all was well and stores nothing.
- **Time trap.** The form carries a stamp of when it was shown, signed with
  a key the engine keeps in the database. Sent faster than `min_seconds`,
  with a forged stamp, or after `max_age_hours` (24): refused.
- **Rate limit.** At most `max_per_hour` accepted submissions per form and
  client address.

Every refusal is logged with its reason and counted in the admin's forms
list. Behind a proxy, set `[auth] behind_proxy = true` so the limit sees the
real client address.

## Multi-step forms

```toml
[[steps]]
title = "Your team"
fields = ["team", "size"]

[[steps]]
title = "Contact"
fields = ["email", "terms"]
```

**Next** checks the step's fields and shows the next step; earlier answers
travel in the form itself, so nothing is stored until the last step, which
checks every field again.

## Receipts and notifications

With `mail` configured, `[receipt]` emails the address in `to_field` the
`form_receipt` template (the form's title, the submission number and every
answer), and `[notify]` emails `form_notification` to your team. Both go
through the [job queue](/docs/jobs-and-mail/), so a slow mail server never
slows the page. Override the templates in `templates/mail/`.

## Your own submissions

On a request page, `my_submissions(form="support")` lists the signed-in
visitor's own submissions (newest first, fields flattened for tables); for
anyone else it is empty. The small-app example's account page shows them
with the data table, stat card and chart components.

## In the admin

With the `admin` feature, **Forms** (for administrators and roles with the
*manage forms* right) lists every form with its submissions and refused
spam, shows each submission, deletes them, and downloads all as CSV (cells
that a spreadsheet would run as formulas are defused). **New form** builds a
form in the browser (fields added, moved and removed with buttons, no
JavaScript needed); such forms are stored in the database and
version-checked like content. A checkbox can be given a purpose under
*Consent to*. Forms from files are read-only there.

The page of a form also sets how long its submissions are kept, and shows
the legal holds on it: see
[retention and legal holds](/docs/retention/).
