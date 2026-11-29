+++
title = "Console, seeds and fixtures"
description = "engine console is a SQL and content shell on the site's PostgreSQL; engine db seed loads development data; fixtures are fixed data sets for tests."
weight = 25
+++

## `engine console`

A shell on the site's PostgreSQL (the database of `[database]` or
`ENGINE_DATABASE_URL`), for looking at data and changing content by hand.

```sh
engine console [--site DIR] [--read-only] [-c INPUT]...
```

```text
engine console on /home/me/blog (read-write). \? for help, \q to quit.
engine> SELECT id, slug, status FROM content_article ORDER BY id LIMIT 2;
 id | slug        | status
----+-------------+-----------
 1  | hello-world | published
 2  | second-post | draft
(2 rows, 1.3 ms)
engine> \content publish article second-post
saved article #2 `second-post` (published, version 2): Second post
(done, 6.8 ms; 4 queries in 2.9 ms)
     0.6 ms  SELECT id, slug, status, version, ... FROM content_article WHERE ...
     ...
```

What you can type:

- **SQL.** Any statement; it runs when a line ends with `;` (a statement
  can span lines). The output is a table of what PostgreSQL returned, every
  value in PostgreSQL's own text form, with the number of rows and the
  time. The console holds one connection for the whole session, so `SET`,
  temporary tables and an open `BEGIN` last between statements, as in
  `psql`.
- **Content**, `\content ...`: the [`engine content`](/docs/content-types/#editing-content)
  commands with the same arguments (`list`, `show`, `create`, `set`,
  `publish`, `unpublish`, `delete`, `revisions`, `terms`, `seed`). They go
  through the store the admin uses: fields are validated, a save makes a
  revision and is checked against the item's version, and the change is
  published like any other save (by the `engine serve` or `engine dev`
  that runs for the site, and live regions follow). After each one the
  console lists the queries it ran and their time (the query log of
  [`engine dev`](/docs/dev-server/)).
- **Named queries** of an [app crate](/docs/app-crates/):
  `\query recent_signups 5` runs `App::query("recent_signups", ...)` with
  its arguments (integers, numbers, `true`/`false` and `null` take their
  type, anything else is text; quote text with spaces); `\queries` lists
  them. Run the crate's own binary (`cargo run -- console`): the stock
  `engine` has no app queries.
- `\types` (the content types), `\tables` (the database's tables),
  `\timing on|off`, `\history` (earlier inputs, kept in
  `.engine/console_history`), `\?` and `\q`. The history file is
  readable by you only (0600), and `.engine/` ignores itself in git. An
  input that starts with a space, or mentions a password, secret or
  token, is not kept.

**`--read-only`** for a look at a production database: each SQL input must
be one statement, which runs in a `READ ONLY` transaction that is then
rolled back (PostgreSQL refuses any write, and the statement cannot end the
transaction early); content commands that change something are refused;
named queries run read-only too. For a guarantee against mistakes outside
the console, connect with a PostgreSQL role that may only read.

**In scripts**: `-c` runs its inputs in order (repeat it), and standard
input that is not a terminal is read line by line; the first error stops
the console with status 1.

```sh
engine console -c 'SELECT count(*) FROM content_article' -c '\content list article --all'
echo "\\query signup_count" | cargo run -- console --read-only
```

The console has no line editing of its own (arrow keys, search); run it
under `rlwrap` (`rlwrap engine console`) for that. It is plain standard
input so that it adds nothing to the engine's binary.

## Seeds: development data

`engine db seed` fills the site's database with data to work with. It can
run as often as you like:

1. `seed/*.toml`: content, in the format of
   [`engine content seed`](/docs/content-types/#editing-content) (an item whose slug
   already exists is left alone; relations point at other items by slug);
2. `seed/*.sql`, in name order, each in a transaction. Write them so that
   they can run again: `INSERT ... ON CONFLICT DO NOTHING`;
3. an app crate's seed functions, in the order they were registered, with
   the same contract:

```rust
App::new().seed("signups", |cx| async move {
    engine_db::query(
        "INSERT INTO app_signups (email) VALUES ($1) ON CONFLICT (email) DO NOTHING",
    )
    .bind("ann@example.com")
    .execute(cx.db())
    .await?;
    Ok(())
})
```

`engine generate seed <name>` writes `seed/<name>.toml` with one example
item for each content type (`--type article` for some of them), every field
filled in or commented, or `--sql` an SQL file to start from.

## Fixtures: data for tests

A fixture is a fixed data set for tests, in `fixtures/<name>/`: the same
`.toml` content files and `.sql` files as seeds. It is loaded into a
**fresh** database: every migration is applied, then the content (an item
that already exists is an error), then the SQL files in name order. On a
fresh database the result is the same every time, ids included, so a test
can rely on `article` 1 being the first item of the fixture.

From the command line (for a test database an outside test runner uses):

```sh
ENGINE_DATABASE_URL=postgres://.../blog_test engine db fixtures load default
engine db fixtures list
```

`load` refuses a database that already holds content (`--force` loads
anyway).

From Rust tests, `engine_cli::fixtures::FixtureDb` makes a throwaway
database (next to `ENGINE_TEST_DATABASE_URL`, like the engine's own tests),
migrates it and loads the fixture; without that variable it returns `None`
and the test is skipped:

```rust
use engine_cli::fixtures::FixtureDb;

#[tokio::test(flavor = "multi_thread")]
async fn the_home_page_lists_the_fixture() {
    // An app crate's migrations, seeds and queries: install them first.
    my_site::app().install().unwrap();
    let site = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let Some(f) = FixtureDb::create(site, "default").await else { return };
    let n: i64 = engine_cli::engine_db::query("SELECT count(*) FROM app_signups")
        .scalar(f.db())
        .await
        .unwrap();
    assert_eq!(n, 2);
    f.cleanup().await;
}
```

`f.url()` is the database's URL, for running the site's binary
(`ENGINE_DATABASE_URL`) against it. `engine_cli::fixtures::load` and
`engine_cli::fixtures::seed` load into a database you already have.
