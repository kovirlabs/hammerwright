+++
title = "Retention and legal holds"
description = "How long form submissions are kept, what the hourly cleanup deletes, legal holds on forms, submissions and content items that nothing can delete past, and engine retention."
weight = 12
+++

A site keeps what it is given until somebody deletes it. Two rules change
that: a **retention rule** deletes a form's submissions after a number of
days, and a **legal hold** keeps something from being deleted at all. A hold
always wins over a rule.

## How long submissions are kept

By default submissions are kept. A form can have a rule of 1 to 36500 days:

- **In the admin**, on the form's page, under *How long submissions are
  kept* (administrators, and roles with the *manage forms* right; not
  developers, who never see submissions).
- **In a form file**, for a form that has one:

  ```toml
  # forms/visit.toml
  title = "Book a visit"
  retention_days = 365
  ```

  The file is then the only place to change it.

A rule that deletes sooner than the one before (the first one included) is
never taken as it comes:

- **The admin** shows how many submissions would go and asks. If more have
  become old enough by the time you confirm, it asks again.
- **A form file** changes nothing by itself. The rule waits until somebody
  confirms it, on the form's page or with `engine retention confirm <form>`.
  Until then the longer rule before it, or none, stays in force.

A rule that keeps more, or no rule any more, needs no question. A longer
`retention_days` in a file is followed by the next cleanup.

Rules count from when a submission was stored, whatever its state in the
moderation queue. A rule stays when its form is deleted, because the
submissions stay too: it goes on deleting them as they get old enough.

### The cleanup

The hourly `engine.cleanup` job (feature `jobs`) deletes what is old enough,
500 submissions per transaction, for at most about two minutes per run; the
next run goes on. With several nodes, one node at a time cleans a form.
Without the job, run `engine retention run` yourself.

Each run writes one row per form to the
[audit log](/docs/model-lifecycle/#the-audit-log): the form, the number of
submissions and the rule. Nothing of what people wrote is in it.

### Files that came with a submission

When a submission is deleted, by the cleanup or by hand, the next cleanup
also deletes the files uploaded with it, unless something else uses them:

- another submission;
- a content item, live or as a staged draft;
- a table of your app with a foreign key to `engine_media (id)`. If your
  app keeps the number of an uploaded file, use a foreign key: without one
  the engine cannot know, and the file goes.

A file in use is looked at again each hour, and goes when its last use has
gone. Files that belonged to submissions deleted before this version stay
in the media library.

Backups made before a cleanup still hold what it deleted, for as long as
[you keep them](/docs/backups/).

## Legal holds

A hold has a name (a case number, say), a reason, and who set it when. It
stands on one of:

| On | Keeps |
|---|---|
| a form | the form, all its submissions, and those still to come |
| one submission | the submission with its files, and its form's definition |
| one content item | the item and all its versions |

While it stands, the cleanup, the admin, the API (`423`, code `legal_hold`)
and the command line cannot delete what it names. **The database refuses**,
by triggers, so that also covers bulk actions, imported bundles, your app's
own code and SQL, and a migration that drops the table of a held item's
type. A form defined in a file can still lose its file; its submissions
stay.

A held item can be edited, published and unpublished. Its history cannot
be changed, and a [staged draft](/docs/admin/) that is replaced, published
or discarded is copied to the table `engine_held_drafts` first, where it
stays until the item itself is deleted. A held submission can still be
approved or rejected in the moderation queue.

### Setting and lifting

Under **Legal holds** (`/admin/holds/`), for admins and super-admins only.
Name the form, or the submission or item by its type and number.

- The page shows names and numbers, never contents: a hold gives an
  administrator no right to read or edit content.
- **Lifting needs a passkey check** at most a few minutes old, like role
  changes.
- Both are in the audit log (object type `legal_hold`), without the reason.
- A lifted hold stays listed: holds are never deleted. Write no more about
  people in the reason than you need.
- People who may open the form or item see that it is held and the hold's
  name; only admins see the reason.

There is no command and no API for setting or lifting.

A hold protects against what goes through the database. It does not stop
somebody who may change the schema from removing the triggers, nor a
restore of an older backup, nor the deletion of a media file that a held
*item* shows (the files of a held *submission* are kept).

## On the command line

```sh
engine retention status            # rules, what is due, standing holds (--json)
engine retention run --dry-run     # what a run would delete; changes nothing
engine retention run               # what the hourly job does, now
engine retention confirm visit     # a file's rule: how many would go
engine retention confirm visit --delete 12
```

`status` lists every form that has submissions or a rule, also forms that
are gone.

## What has no rule yet

Holds and rules cover the stores above. These also hold personal data:

| Store | Today |
|---|---|
| Emails (`engine_jobs`) | the text is cleared once sent; one that failed for good is kept a month |
| Suppressed addresses (`engine_mail_suppressions`) | kept until removed |
| Inbound mail (`engine_mail_inbound`, whole messages) | kept |
| Donors (`engine_donations`), orders and subscriptions | kept; accounting law often asks for years |
| Webhook deliveries (`engine_webhook_deliveries`) | a month |
| Accounts, their sessions and sign-in events | accounts are kept |
| Content items, versions and media files | kept |
| The audit log | `[audit] retention_days`, a year by default |
