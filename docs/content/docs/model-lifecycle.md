+++
title = "Model lifecycle"
description = "Validation rules, hooks before and after saves, app models, data migrations and rollback, outbound webhooks and the audit log: one path for every save."
weight = 27
+++

Every save of a content item or of a row of an app's own table goes
through the same steps, wherever it comes from: the admin, the JSON API,
`engine console`, `engine content`, seeds, fixtures, factories in tests, or
the site crate's own handlers and jobs.

1. The field rules of the type file (or the model) are checked.
2. A transaction begins and the row as it was is read and locked.
3. **Before hooks** registered for the type and action run inside that
   transaction. They can change values or refuse the save with a field
   error.
4. The record as a whole is checked: cross-field checks, `unique`, and the
   app's validators.
5. The change is written, with its revision (content), its **audit log**
   row, and the event handed to the **sinks** (outbound webhooks, jobs
   queued with `after_job`), all in that transaction, which then commits.
6. **After hooks** run, once the change is committed.

Nothing in steps 3, 4 and 6 costs anything for a type that has no hook or
validator: the registrations are looked up once per save in memory.

## Validation rules

### In type files

Field attributes, next to `required`:

- `min_length`, `max_length`: text, markdown and url, in characters.
- `pattern`: text and url; a regular expression the whole value must match
  (written without `^` and `$`). `pattern_message` replaces the default
  message.
- `one_of = ["talk", "workshop"]`: text, url and integer. A `select` field
  has `options` for its menu instead.
- `min`, `max`: integer.
- `unique = true`: text, url, integer, date and select. Checked when saving,
  and guaranteed by a unique index that `engine types sync` adds (two saves
  at the same moment get the same field error).
- `sensitive = true`: the value is never shown in the audit log or sent in
  webhooks (`[redacted]`). Fields named like secrets (`password`,
  `password_hash`, `api_token`...) are redacted anyway.

Checks across fields go in `[[checks]]`, one condition each:

```toml
# types/event.toml
[[fields]]
name = "code"
type = "text"
pattern = "[A-Z]{2}[0-9]{2}"
pattern_message = "must be two capitals and two digits, like AB12"
unique = true

[[checks]]
field = "ends_on"
after = "starts_on"        # or before = "..."; dates, numbers, text

[[checks]]
field = "venue"
required_when = { field = "format", equals = "workshop" }

[[checks]]
field = "venue_url"
required_with = "venue"    # required when venue is given
message = "needs a link when there is a venue"
```

A check is skipped when a value it compares is empty; `required` decides
whether a field must be given.

### In Rust

A site crate adds what a file cannot say:

```rust
App::new().validate("event", |r, errors| {
    if r.text("title").is_some_and(|t| t.contains("TODO")) {
        errors.push("title", "still says TODO");
    }
})
```

The record is the item as it will be saved (`r.get`, `r.text`,
`r.before`, `r.is_new()`). `*` validates every type. An error on `_` is
about the record as a whole.

### Where errors show

- **The admin** shows each error on its field: the input gets
  `aria-invalid="true"` and `aria-describedby` names the error text, and a
  summary at the top says the item was not saved. An error on `_` is the
  summary itself.
- **The JSON API** answers `422` with an `error` whose `code` is
  `invalid`, `fields` (the first message per field) and `errors` (every
  message, in order: `[{"field": "code", "message": "..."}]`).
- **`engine content`, the console, seeds and factories** fail with the
  same messages.

Forms (`forms/*.toml`) take `pattern` and `pattern_message` too, checked by
the same code.

## App models

A site crate's own tables can be saved through the lifecycle as models:

```rust
use engine_cli::lifecycle::{Rules, model::Model};

App::new().model(
    Model::new("signup", "app_signups")
        .field("email", Rules::new().required().max_length(254)
            .pattern("[^@\\s]+@[^@\\s]+\\.[^@\\s]+").unique()),
)
```

`cx.models()` (in handlers, jobs, seeds, factories and after hooks) saves
rows of them: `create(name, json!({...}), &actor)`, `update(name, id,
json!({...}), &actor)`, `delete(name, id, &actor)`, `get(name, id)`. Values
are JSON; PostgreSQL turns them into the columns' types, and rows come back
as JSON. A key that is not a column is a field error. The key column is a
`bigint` (`id` unless `.key("...")`). Model names share the namespace of
content types (a model may not have a type's name): hooks, validators and
webhook events name them the same way (`model.signup.create`).

`Actor` says who makes the change, for the audit log: `Actor::app("signup
form")` in the site's code, `cx.actor()` in a job (the job's kind).

## Hooks

```rust
use engine_cli::lifecycle::Action;

App::new()
    .before("note", Action::SAVES, |mut ch| async move {
        if let Some(t) = ch.text("title") {
            let tidy = t.split_whitespace().collect::<Vec<_>>().join(" ");
            ch.set("title", tidy);
        }
        if ch.text("title") == Some("forbidden") {
            return Err(ch.reject("title", "is not allowed"));
        }
        Ok(ch)
    })
    .after("note", &[Action::Publish], |cx, ev| async move {
        println!("{} published by {:?}", ev.object_id, ev.actor.name);
        Ok(())
    })
    .after_job("note", &[Action::Create, Action::Publish], "note.published")
```

The actions are `Create`, `Update`, `Delete`, `Publish` and `Unpublish`.
An update that changes a content item's status is a `Publish` or an
`Unpublish`, not an `Update`: register for both when a hook should see
either (`Action::SAVES` is every action but delete). `*` as the type means
every type and model.

**Ordering and failures:**

- Before hooks run in registration order, after the field rules and before
  the record checks, inside the save's transaction (`ch.tx()` runs queries
  in it). A value a hook sets (`ch.set`) is checked again with its field's
  rules. The first hook that returns an error stops the save: a
  `ch.reject(field, message)` is shown like any validation error; any other
  error fails the save. Either way the transaction rolls back and later
  hooks do not run.
- Sinks run after the write, in the transaction: an error there rolls the
  save back too.
- After hooks run in registration order once the transaction committed, in
  the process that saved, before the save returns to its caller. An error
  is printed and the save stands; later hooks still run. A crash after the
  commit skips them.
- Work that must happen (or is slow) belongs in a job: `after_job` queues a
  job of the given kind in the save's own transaction, with the event as its
  payload (`event`, `object`, `actor`, `data`, `changes`, secrets
  redacted), so it is committed with the change and retried by the queue.

## Data migrations

Data migrations live in the same numbered history as schema migrations,
run once, in order, and are recorded.

- **SQL**, in the site folder (`migrations/postgres/NNNN_name.sql`) or an
  app crate (`App::migration`): a first line `-- migrate:data` marks it as a
  data migration. It runs in one transaction with its record.
- **Batched SQL** for large tables:

  ```sql
  -- migrate:batch table=app_signups key=id size=1000
  UPDATE app_signups SET email = lower(email) WHERE id > $1 AND id <= $2
  ```

  The one statement runs once per batch of `size` rows in `key` order (an
  integer column), `$1` the batch's lowest key (exclusive) and `$2` its
  highest (inclusive). Each batch commits with the progress, so the table is
  never one long transaction and an interrupted run resumes after the last
  finished batch. Progress is printed about once a second.
- **Rust**, in an app crate:

  ```rust
  App::new().data_migration("0003_signup_source", |cx| async move {
      cx.batches("app_signups", "id", 500, |b| async move {
          engine_db::query("UPDATE app_signups SET source = 'web'
                            WHERE id > $1 AND id <= $2 AND source IS NULL")
              .bind(b.from).bind(b.to)
              .execute(&mut *b.tx().await).await?;
          Ok(())
      }).await?;
      Ok(())
  })
  ```

  `cx.tx()` is the migration's transaction (committed with its record),
  `cx.batches(...)` the batched form. The name is the checksum of a Rust
  migration: code cannot be hashed, so changing its body is not detected.

`engine migrate --status` lists each migration with its kind, whether it can
be rolled back and the progress of an interrupted batched one:

```text
applied  schema content/0001_base
applied  schema app/0002_note_events  (can roll back)
applied  data   app/0003_signup_source  (can roll back)
pending  data   site/0004_backfill  (batched, interrupted after 4000 rows: resumes)
```

## Rollback

```sh
engine migrate rollback               # the last applied migration
engine migrate rollback --to 0002_x   # every one applied after 0002_x
```

Migrations are undone newest first, each with its down step and the removal
of its record in one transaction, and are pending again afterwards. A SQL
migration's down step is the part after a line `-- migrate:down` (it does
not change the checksum, so one can be added to an applied migration); a
Rust one's is the second function of `App::data_migration_with_down`. If
any migration to undo has no down step, nothing is changed and the command
names it. The engine's own migrations never roll back: restore a backup.

**Content** is rolled back to an earlier revision rather than migrated:
the admin's revision page has *Restore this version*, and

```sh
engine content restore article 12 --version 3
```

(or `\content restore article 12 --version 3` in the console) saves the
fields of version 3 as a new version, through the same checks and hooks,
recorded in the audit log as an update with the note `restored version 3`.
Slug and status stay as they are; nothing is lost. On a published item the
restored fields are staged as a draft; publish it to change the page.

## Outbound webhooks

```toml
# site.toml
[[webhooks]]
name = "crm"                         # names it in the delivery log
url = "https://crm.example/hooks/site"
events = ["content.article.publish", "model.signup.*"]
secret_env = "CRM_WEBHOOK_SECRET"    # the signing secret, from the environment
# timeout_seconds = 10
# max_attempts = 12                  # with the queue's backoff, about a day
```

Events are named `<source>.<type>.<action>`: `content.article.publish`,
`model.signup.delete`. A pattern's last `*` matches the rest
(`content.*`), another `*` one part (`*.*.delete`), and `*` alone every
event.

Saving never waits for an endpoint: for each endpoint that wants the event,
the save writes a delivery (the exact body) and queues a job, in its own
transaction, so a save that rolls back sends nothing and a committed one is
never lost. The job (in `engine serve`'s workers or `engine jobs work`)
sends:

```text
POST /hooks/site
Content-Type: application/json
Hammerwright-Event: content.article.publish
Hammerwright-Delivery: 41
Hammerwright-Signature: t=1764460800,v1=<64 hex digits>
```

```json
{"id": "9f2c...", "event": "content.article.publish", "occurred_at": "...",
 "object": {"source": "content", "type": "article", "id": "12"},
 "action": "publish", "actor": {"kind": "admin", "name": "ed@example.org", "request_id": "..."},
 "data": {"title": "...", "slug": "...", "status": "published"},
 "changes": {"status": {"from": "draft", "to": "published"}}}
```

To verify a delivery, compute HMAC-SHA256 with the secret over the
timestamp, a `.` and the raw body (`"<t>.<body>"`), compare it in constant
time with `v1`, and refuse a timestamp more than **5 minutes** from your
clock: that is the replay window. Every attempt is signed afresh with a new
timestamp; the body and `Hammerwright-Delivery` stay the same, and the
body's `id` identifies the event, so a receiver can drop duplicates. It is
the scheme Stripe uses; Rust receivers can call
`engine_webhooks::signature::verify`.

Any 2xx answer delivers it; anything else (a redirect too: never followed)
fails the attempt, which the queue retries with backoff until
`max_attempts`. The URL must be HTTPS (plain HTTP only to this machine);
a setting in `[[webhooks]]` named like a secret is refused by name, and
errors, the admin and `engine doctor` never show the URL's query string.
Deliveries need the `jobs` feature (the `app` preset).

The admin's **Webhooks** page lists deliveries, newest first, by status and
endpoint, with the attempts, the last answer and the last error. Deliveries
are kept 30 days.

## The audit log

Every change to content items and app models is recorded in the same
transaction as the change: who (an account's email, a token's owner, the
local user of a command, a job's kind), from where (`admin`, `api`,
`console`, `cli`, `app`, `job`, `system`), the action, the object, the
request's id (the client's `X-Request-Id` when it sends a sane one), the
time, and the fields that changed with their old and new values. Secrets are
recorded as changed, with `[redacted]` for both values; long values are cut
at 2,000 characters (the revision keeps the whole item).

The table is append-only: a trigger refuses updates and deletes, except the
retention prune.

- **Admin:** the *Audit log* page (administrators) filters by who, from
  where, action, type, id, request and dates; each item's page links to its
  own entries.
- **Command line:** `engine audit list [--type t] [--id n] [--actor a]
  [--action a] [--json]`.
- **Retention:**

  ```toml
  [audit]
  retention_days = 365   # the default; 0 keeps everything
  ```

  The hourly cleanup job (with `jobs`) removes older entries; without the
  job queue, run `engine audit prune` from a timer.
