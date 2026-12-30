//! Moving the accounts of a one-database site into a users database of its
//! own, and back (`engine db`; DECISIONS.md, "Moving a site's accounts").
//!
//! Everything on the site's side is one transaction ([`split`]): it takes
//! the hold, reads what is copied, compares, and moves the old tables out
//! of reach. If the command dies anywhere before its commit, the server
//! ends the transaction: the hold is gone, the site goes on with its
//! accounts where they were, and the copy in the users database is replaced
//! by the next run. Nothing has to be cleaned up by hand.
//!
//! **The hold.** A statement trigger on each account table takes a shared
//! advisory lock and refuses the write ([`HELD`]) when it can't; the command
//! holds that lock exclusively. So writes stop on every node at once, with
//! no message to any node, and come back the moment the command is gone.

use anyhow::{Context, Result, bail};

use crate::migrate::{self, Migration, Target};
use crate::sql::raw;
use crate::{Db, Pools, Tx, roles};

/// The SQLSTATE of an account write refused while accounts are moved.
pub const HELD: &str = "HWA01";

/// The schema the old account tables wait in until they are dropped.
pub const OLD_SCHEMA: &str = "engine_accounts_before_split";

/// The advisory lock of the hold.
const HOLD_KEY: i64 = 6_843_507;

/// How long the command waits for a lock (a node's open transaction)
/// before it gives up and leaves the site as it was.
const LOCK_WAIT: &str = "30s";

/// Marks the users database's accounts as an unfinished copy.
const COPY_MARK: &str = "engine_accounts_copy";

const MOVED: &str = "this site's accounts were moved to a users database (`engine db split`): set \
    ENGINE_DATABASE_USERS_URL (`[database] users_url`), or go back with `engine db unsplit`";

/// Where [`split`] is, for its caller's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Making the account tables in the users database.
    Preparing,
    /// Account writes are refused from here to the end.
    Held,
    /// One table is copied (not yet committed).
    Copied { table: String, rows: i64 },
    /// Every table is copied and committed; comparing.
    Verifying,
    /// The copies are equal; closing the old tables.
    Switching,
    /// The accounts are in the users database.
    Switched,
}

impl Phase {
    pub fn name(&self) -> &'static str {
        match self {
            Phase::Preparing => "preparing",
            Phase::Held => "held",
            Phase::Copied { .. } => "copying",
            Phase::Verifying => "verifying",
            Phase::Switching => "switching",
            Phase::Switched => "switched",
        }
    }
}

/// Where a site's accounts are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// In the site's own database.
    Site,
    /// Not there: in a users database, or not made yet.
    Elsewhere,
}

/// Where the accounts are, seen from the site's database.
pub async fn place(site: &Db) -> Result<Place> {
    let (there,): (bool,) = crate::query("SELECT to_regclass('engine_users') IS NOT NULL")
        .fetch_one(site)
        .await?;
    Ok(if there { Place::Site } else { Place::Elsewhere })
}

/// Whether the old account tables of a split are still there.
pub async fn old_tables(site: &Db) -> Result<bool> {
    let (there,): (bool,) = crate::query("SELECT to_regnamespace($1) IS NOT NULL")
        .bind(OLD_SCHEMA)
        .fetch_one(site)
        .await?;
    Ok(there)
}

/// An error when the settings and the databases disagree about where the
/// accounts are: a users database beside accounts that were never moved
/// (everyone would be gone, and new accounts would land in the empty one),
/// or none on a site whose accounts were moved out.
pub async fn check_place(pools: &Pools) -> Result<()> {
    let place = place(&pools.site).await?;
    match (pools.split(), place) {
        (Some(_), Place::Site) => bail!(
            "users_url is set, but this site's accounts are still in its own database: run \
             `engine db split` first (docs: \"Move accounts to a users database\"), or unset it"
        ),
        (None, Place::Elsewhere) => {
            let (runner,): (bool,) =
                crate::query("SELECT to_regclass('engine_migrations') IS NOT NULL")
                    .fetch_one(&pools.site)
                    .await?;
            if !runner {
                return Ok(());
            }
            let (made,): (bool,) = crate::query(
                "SELECT EXISTS (SELECT 1 FROM engine_migrations WHERE id = 'auth/0001_accounts')",
            )
            .fetch_one(&pools.site)
            .await?;
            if made {
                bail!(MOVED);
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// One table to move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub name: String,
    pub rows: i64,
    /// With its indexes and large values.
    pub bytes: i64,
}

/// What [`split`] would move.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    /// In an order that satisfies the foreign keys between them.
    pub tables: Vec<Table>,
}

impl Plan {
    pub fn rows(&self) -> i64 {
        self.tables.iter().map(|t| t.rows).sum()
    }

    pub fn bytes(&self) -> i64 {
        self.tables.iter().map(|t| t.bytes).sum()
    }
}

fn q(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The account tables the site's database has, by the migrations that made
/// them.
async fn account_tables(tx: &mut Tx, all: &[Migration], schema: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for t in migrate::tables_made(all, Target::Users) {
        let (there,): (bool,) = crate::query("SELECT to_regclass($1) IS NOT NULL")
            .bind(format!("{}.{}", q(schema), q(&t)))
            .fetch_one(&mut *tx)
            .await?;
        if there {
            out.push(t);
        }
    }
    Ok(out)
}

/// `tables` with every table after those its foreign keys name.
async fn by_reference(tx: &mut Tx, tables: Vec<String>) -> Result<Vec<String>> {
    let keys: Vec<(String, String)> = crate::query(
        "SELECT DISTINCT a.relname::text, b.relname::text
         FROM pg_constraint c
         JOIN pg_class a ON a.oid = c.conrelid JOIN pg_class b ON b.oid = c.confrelid
         WHERE c.contype = 'f' AND a.oid <> b.oid
           AND a.relnamespace = 'public'::regnamespace
           AND b.relnamespace = 'public'::regnamespace",
    )
    .fetch_all(&mut *tx)
    .await?;
    let has = |t: &String| tables.contains(t);
    let across: Vec<String> = keys
        .iter()
        .filter(|(a, b)| has(a) != has(b))
        .map(|(a, b)| format!("{a} -> {b}"))
        .collect();
    if !across.is_empty() {
        bail!(
            "a foreign key can't cross two databases: {}. Drop it in a migration and declare the \
             column with engine_user_ref (docs: \"Databases\"), then run this again",
            across.join(", ")
        );
    }
    let mut left = tables.clone();
    let mut out: Vec<String> = Vec::new();
    while !left.is_empty() {
        let (ready, rest): (Vec<_>, Vec<_>) = left.into_iter().partition(|t| {
            keys.iter()
                .filter(|(a, _)| a == t)
                .all(|(_, b)| out.contains(b))
        });
        if ready.is_empty() {
            bail!("the foreign keys of {} form a circle", rest.join(", "));
        }
        out.extend(ready);
        left = rest;
    }
    Ok(out)
}

/// What would move, with row counts. Changes nothing.
pub async fn plan(site: &Db, all: &[Migration]) -> Result<Plan> {
    let mut tx = site.begin().await?;
    settle(&mut tx).await?;
    plan_in(&mut tx, all).await
}

async fn plan_in(tx: &mut Tx, all: &[Migration]) -> Result<Plan> {
    let tables = account_tables(tx, all, "public").await?;
    if !tables.iter().any(|t| t == "engine_users") {
        bail!("this site has no accounts (no engine_users table): nothing to move");
    }
    let mut plan = Plan::default();
    for name in by_reference(tx, tables).await? {
        let sql = format!(
            "SELECT count(*), pg_total_relation_size('public.{0}'::regclass) FROM public.{0}",
            q(&name)
        );
        let (rows, bytes): (i64, i64) = crate::query(sql.as_str()).fetch_one(&mut *tx).await?;
        plan.tables.push(Table { name, rows, bytes });
    }
    Ok(plan)
}

/// The same text for the same row on both sides, and no time limit that
/// would end a long copy.
async fn settle(tx: &mut Tx) -> Result<()> {
    crate::query(
        "SELECT set_config(s.name, s.v, true) FROM (VALUES
            ('timezone', 'UTC'), ('datestyle', 'ISO, YMD'), ('intervalstyle', 'postgres'),
            ('extra_float_digits', '1'), ('bytea_output', 'hex'),
            ('statement_timeout', '0'), ('idle_in_transaction_session_timeout', '0'),
            ('transaction_timeout', '0'), ('lock_timeout', $1)) AS s(name, v)
         JOIN pg_settings p ON lower(p.name) = s.name",
    )
    .bind(LOCK_WAIT)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// The hold's trigger on every table of `tables`: idle until the lock is
/// taken. Committed on its own, so a crash leaves triggers that do nothing.
async fn install_hold(site: &Db, tables: &[Table]) -> Result<()> {
    let mut tx = site.begin().await?;
    settle(&mut tx).await?;
    raw(
        &mut tx,
        &format!(
            "CREATE OR REPLACE FUNCTION engine_accounts_hold() RETURNS trigger
                 LANGUAGE plpgsql AS $$
             BEGIN
                 IF NOT pg_try_advisory_xact_lock_shared({HOLD_KEY}) THEN
                     RAISE EXCEPTION 'account changes are paused: the accounts are being moved'
                         USING ERRCODE = '{HELD}';
                 END IF;
                 RETURN NULL;
             END $$"
        ),
    )
    .await?;
    for t in tables {
        raw(
            &mut tx,
            &format!(
                "CREATE OR REPLACE TRIGGER engine_accounts_hold
                 BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON public.{}
                 FOR EACH STATEMENT EXECUTE FUNCTION engine_accounts_hold()",
                q(&t.name)
            ),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// The columns a copy writes (generated ones are computed again).
async fn columns(tx: &mut Tx, table: &str) -> Result<Vec<(String, String)>> {
    Ok(crate::query(
        "SELECT attname::text, format_type(atttypid, atttypmod) FROM pg_attribute
         WHERE attrelid = to_regclass($1) AND attnum > 0 AND NOT attisdropped
           AND attgenerated = '' ORDER BY attname",
    )
    .bind(format!("public.{}", q(table)))
    .fetch_all(&mut *tx)
    .await?)
}

/// Rows and an order-independent checksum of `table`.
async fn digest(tx: &mut Tx, table: &str, cols: &str) -> Result<(i64, String)> {
    let sql = format!(
        "SELECT count(*), coalesce(sum(hashtextextended(ROW({cols})::text, 0)::numeric), 0)::text
         FROM public.{}",
        q(table)
    );
    Ok(crate::query(sql.as_str()).fetch_one(&mut *tx).await?)
}

/// The sequences of the columns of `tables`: name, last value, whether used.
async fn sequences(tx: &mut Tx, tables: &[Table]) -> Result<Vec<(String, i64, bool)>> {
    let mut out = Vec::new();
    for t in tables {
        let names: Vec<(String,)> = crate::query(
            "SELECT s.relname::text FROM pg_depend d JOIN pg_class s ON s.oid = d.objid
             WHERE d.classid = 'pg_class'::regclass AND d.refclassid = 'pg_class'::regclass
               AND d.refobjid = to_regclass($1) AND s.relkind = 'S' ORDER BY 1",
        )
        .bind(format!("public.{}", q(&t.name)))
        .fetch_all(&mut *tx)
        .await?;
        for (n,) in names {
            let sql = format!("SELECT last_value, is_called FROM public.{}", q(&n));
            let (v, used): (i64, bool) = crate::query(sql.as_str()).fetch_one(&mut *tx).await?;
            out.push((n, v, used));
        }
    }
    Ok(out)
}

async fn has_mark(ex: impl crate::Exec) -> Result<bool> {
    let (marked,): (bool,) = crate::query("SELECT to_regclass($1) IS NOT NULL")
        .bind(COPY_MARK)
        .fetch_one(ex)
        .await?;
    Ok(marked)
}

/// Move the accounts of `owners.site` into the users database, as the
/// owners of both. `apps`: the request logins (site, users). `replace`:
/// overwrite accounts the users database already has.
///
/// Account writes are refused from [`Phase::Held`] on, for as long as the
/// copy and the comparison take; every read works until the switch. After
/// it, a node that still runs with one database finds no account tables,
/// so it can't go on with a stale copy.
pub async fn split(
    owners: &Pools,
    apps: (&str, &str),
    all: &[Migration],
    replace: bool,
    on: &mut (dyn FnMut(Phase) + Send),
) -> Result<Plan> {
    let users = owners.split().context("needs users_url")?;
    let site = &owners.site;
    if place(site).await? == Place::Elsewhere {
        if old_tables(site).await? {
            // Died between the switch and removing the mark.
            raw(users, &format!("DROP TABLE IF EXISTS {COPY_MARK}")).await?;
            return Ok(Plan::default());
        }
        bail!("this site's database has no accounts to move");
    }
    let pending = migrate::pending(site, all).await?;
    if !pending.is_empty() {
        bail!(
            "{} migration(s) are pending ({}): run `engine migrate` without users_url first",
            pending.len(),
            pending.join(", ")
        );
    }
    let first = plan(site, all).await?;

    on(Phase::Preparing);
    owners.apply(all).await?;
    roles::grant(users, apps.1).await?;
    if !replace && !has_mark(users).await? {
        let (n,): (i64,) = crate::query("SELECT count(*) FROM engine_users")
            .fetch_one(users)
            .await?;
        if n > 0 {
            bail!(
                "the users database already has {n} account(s) this command didn't copy: \
                 `--replace` deletes them and copies the site's"
            );
        }
    }
    install_hold(site, &first.tables).await?;

    let mut from = site.begin().await?;
    settle(&mut from).await?;
    // Waits for the account writes that are under way.
    crate::query("SELECT pg_advisory_xact_lock($1)")
        .bind(HOLD_KEY)
        .execute(&mut from)
        .await
        .context("waiting for the account changes under way to finish")?;
    on(Phase::Held);
    let plan = plan_in(&mut from, all).await?;
    if plan
        .tables
        .iter()
        .map(|t| &t.name)
        .ne(first.tables.iter().map(|t| &t.name))
    {
        bail!("the account tables changed meanwhile (a migration?): run this again");
    }

    let mut to = users.begin().await?;
    settle(&mut to).await?;
    let mut cols = Vec::new();
    for t in &plan.tables {
        let (a, b) = (
            columns(&mut from, &t.name).await?,
            columns(&mut to, &t.name).await?,
        );
        if a != b {
            let odd: Vec<&str> = a
                .iter()
                .filter(|c| !b.contains(c))
                .chain(b.iter().filter(|c| !a.contains(c)))
                .map(|(n, _)| n.as_str())
                .collect();
            bail!(
                "{} differs between the two databases (columns: {}). A migration of the site's \
                 own changed it: add one with `-- migrate:target users` that makes the same \
                 change with IF NOT EXISTS, then run this again",
                t.name,
                odd.join(", ")
            );
        }
        let list: Vec<String> = a.iter().map(|(n, _)| q(n)).collect();
        cols.push(list.join(", "));
    }
    raw(
        &mut to,
        &format!("CREATE TABLE IF NOT EXISTS {COPY_MARK} (at timestamptz NOT NULL DEFAULT now())"),
    )
    .await?;
    let names: Vec<String> = plan
        .tables
        .iter()
        .map(|t| format!("public.{}", q(&t.name)))
        .collect();
    raw(&mut to, &format!("TRUNCATE {}", names.join(", "))).await?;
    for ((t, cols), name) in plan.tables.iter().zip(&cols).zip(&names) {
        // Rows arrive as they are: no new stamp, no queued notice.
        raw(&mut to, &format!("ALTER TABLE {name} DISABLE TRIGGER USER")).await?;
        copy(&mut from, &mut to, name, cols)
            .await
            .with_context(|| format!("copying {}", t.name))?;
        raw(&mut to, &format!("ALTER TABLE {name} ENABLE TRIGGER USER")).await?;
        on(Phase::Copied {
            table: t.name.clone(),
            rows: t.rows,
        });
    }
    let seqs = sequences(&mut from, &plan.tables).await?;
    for (n, v, used) in &seqs {
        crate::query("SELECT setval(to_regclass($1), $2, $3)")
            .bind(format!("public.{}", q(n)))
            .bind(*v)
            .bind(*used)
            .execute(&mut to)
            .await
            .with_context(|| format!("setting {n}"))?;
    }
    // Later stamps of a copied record must be later here too.
    let (clock,): (i64,) = crate::query("SELECT last_value FROM engine_hlc_seq")
        .fetch_one(&mut from)
        .await?;
    crate::query("SELECT engine_hlc_observe($1)")
        .bind(clock)
        .execute(&mut to)
        .await?;
    to.commit().await?;

    on(Phase::Verifying);
    let mut to = users.begin().await?;
    settle(&mut to).await?;
    for (t, cols) in plan.tables.iter().zip(&cols) {
        let a = digest(&mut from, &t.name, cols).await?;
        let b = digest(&mut to, &t.name, cols).await?;
        if a != b {
            bail!(
                "{} is not the same in both databases ({} rows and {}): nothing was switched",
                t.name,
                a.0,
                b.0
            );
        }
    }
    if sequences(&mut to, &plan.tables).await? != seqs {
        bail!("the id sequences are not the same in both databases: nothing was switched");
    }
    drop(to);

    on(Phase::Switching);
    raw(
        &mut from,
        &format!("LOCK TABLE {} IN ACCESS EXCLUSIVE MODE", names.join(", ")),
    )
    .await
    .context("waiting for the reads of the account tables under way to finish")?;
    raw(&mut from, "DROP FUNCTION engine_accounts_hold() CASCADE").await?;
    raw(&mut from, &format!("CREATE SCHEMA {OLD_SCHEMA}")).await?;
    for name in &names {
        // From the owner too when the site has one login: nothing the
        // engine runs may read them by accident.
        raw(
            &mut from,
            &format!("REVOKE ALL ON {name} FROM PUBLIC, {}", q(apps.0)),
        )
        .await?;
        raw(
            &mut from,
            &format!("ALTER TABLE {name} SET SCHEMA {OLD_SCHEMA}"),
        )
        .await?;
    }
    from.commit().await.context(
        "the switch's commit wasn't confirmed: run this again, it tells whether it was made",
    )?;
    on(Phase::Switched);
    raw(users, &format!("DROP TABLE IF EXISTS {COPY_MARK}")).await?;
    Ok(plan)
}

/// Stream one table, row by row, without holding it in memory.
async fn copy(from: &mut Tx, to: &mut Tx, name: &str, cols: &str) -> Result<()> {
    use std::future::poll_fn;
    let mut sink = to
        .conn()
        .copy_in_raw(&format!("COPY {name} ({cols}) FROM STDIN"))
        .await?;
    let read = async {
        let mut rows = from
            .conn()
            .copy_out_raw(&format!("COPY {name} ({cols}) TO STDOUT"))
            .await?;
        while let Some(b) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
            sink.send(b?).await?;
        }
        anyhow::Ok(())
    }
    .await;
    match read {
        Ok(()) => sink.finish().await.map(|_| ()).map_err(Into::into),
        Err(e) => {
            let _ = sink.abort("reading the source failed").await;
            Err(e)
        }
    }
}

/// The old tables, or an error when there are none.
async fn old_names(tx: &mut Tx) -> Result<Vec<String>> {
    let rows: Vec<(String,)> = crate::query(
        "SELECT relname::text FROM pg_class
         WHERE relnamespace = to_regnamespace($1) AND relkind IN ('r', 'p') ORDER BY 1",
    )
    .bind(OLD_SCHEMA)
    .fetch_all(&mut *tx)
    .await?;
    if rows.is_empty() {
        bail!("there are no old account tables: this site was not split, or they were dropped");
    }
    Ok(rows.into_iter().map(|(t,)| t).collect())
}

/// Put the old account tables back in the site's database, as they were at
/// the split, for the request login `app`. Account changes made in the
/// users database since are not in them.
pub async fn unsplit(site: &Db, app: &str) -> Result<usize> {
    let mut tx = site.begin().await?;
    settle(&mut tx).await?;
    let names = old_names(&mut tx).await?;
    for t in &names {
        raw(
            &mut tx,
            &format!("ALTER TABLE {OLD_SCHEMA}.{} SET SCHEMA public", q(t)),
        )
        .await?;
    }
    raw(&mut tx, &format!("DROP SCHEMA {OLD_SCHEMA}")).await?;
    for st in roles::grant_statements(app)? {
        raw(&mut tx, &st).await?;
    }
    tx.commit().await?;
    Ok(names.len())
}

/// Drop the old account tables for good. The users database must have
/// accounts.
pub async fn drop_old(owners: &Pools) -> Result<usize> {
    let users = owners.split().context(
        "set users_url (and users_owner_url): the accounts must be in the users database first",
    )?;
    let (n,): (i64,) = crate::query("SELECT count(*) FROM engine_users")
        .fetch_one(users)
        .await
        .context("reading the users database's accounts")?;
    let mut tx = owners.site.begin().await?;
    settle(&mut tx).await?;
    let names = old_names(&mut tx).await?;
    // A login that owns the tables may have lost its own right to read them.
    raw(
        &mut tx,
        &format!("GRANT SELECT ON {OLD_SCHEMA}.engine_users TO CURRENT_USER"),
    )
    .await?;
    let old = format!("SELECT count(*) FROM {OLD_SCHEMA}.engine_users");
    let (had,): (i64,) = crate::query(old.as_str()).fetch_one(&mut tx).await?;
    if n == 0 && had > 0 {
        bail!("the users database has no accounts, the old tables have {had}: not dropping them");
    }
    let list: Vec<String> = names
        .iter()
        .map(|t| format!("{OLD_SCHEMA}.{}", q(t)))
        .collect();
    raw(&mut tx, &format!("DROP TABLE {}", list.join(", "))).await?;
    raw(&mut tx, &format!("DROP SCHEMA {OLD_SCHEMA}")).await?;
    tx.commit().await?;
    Ok(names.len())
}

/// Whether `e` is an account write refused by the hold, or a query of an
/// account table that has moved away (a node that has not been restarted
/// with `users_url` yet).
pub(crate) fn is_moving(code: &str, message: &str) -> bool {
    const TABLES: [&str; 19] = [
        "engine_users",
        "engine_user_roles",
        "engine_role",
        "engine_sessions",
        "engine_passkey",
        "engine_email_",
        "engine_auth_",
        "engine_api_tokens",
        "engine_org",
        "engine_oidc_",
        "engine_saml_",
        "engine_scim_",
        "engine_group",
        "engine_mapped_roles",
        "engine_outbox",
        "engine_user_keys",
        "engine_user_index",
        "engine_index_keys",
        "engine_account_sealing",
    ];
    code == HELD || (code == "42P01" && TABLES.iter().any(|t| message.contains(&format!("\"{t}"))))
}

#[cfg(test)]
mod tests {
    use super::is_moving;

    #[test]
    fn only_account_tables_count_as_moving() {
        assert!(is_moving("HWA01", ""));
        assert!(is_moving(
            "42P01",
            "relation \"engine_sessions\" does not exist"
        ));
        assert!(!is_moving(
            "42P01",
            "relation \"engine_jobs\" does not exist"
        ));
        assert!(!is_moving(
            "42501",
            "permission denied for table engine_users"
        ));
    }
}
