//! Accounts' addresses and names: sealed, found by a keyed hash, and moved
//! there on a site that stored them plain (DECISIONS.md, "Sealed addresses
//! and names"; the index itself is [`engine_lifecycle::addressindex`]).
//!
//! Every statement works before and after the move, so nodes need no
//! message: before it a site with a key stores both forms, after it the
//! database refuses a plain one, also from the release before this.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use anyhow::{Context, Result, bail, ensure};
use engine_db::{Timestamp, Tx};
use engine_lifecycle::Actor;
use engine_lifecycle::addressindex::{self, Index, SETTLE};
use engine_lifecycle::keysource::Wrapped;
use engine_lifecycle::userkeys::{Counted, SealedRow, USER_EMAIL, USER_NAME, is_sealed};
use serde_json::json;

use crate::accounts::Person;
use crate::{Auth, normalize_email, sql};

/// Accounts read, sealed or compared at a time.
const BATCH: i64 = 200;

/// Who an account is, as stored: plain or sealed.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct StoredPerson {
    pub id: i64,
    pub email: String,
    pub name: String,
    pub key_id: Option<String>,
    pub wrapped: Option<String>,
}

fn wrapped(key_id: Option<String>, wrapped: Option<String>) -> Option<Wrapped> {
    Some(Wrapped {
        key_id: key_id?,
        wrapped: wrapped?,
    })
}

impl StoredPerson {
    fn row(self) -> SealedRow<2> {
        SealedRow {
            user_id: self.id,
            key: wrapped(self.key_id, self.wrapped),
            values: [(USER_EMAIL, self.email), (USER_NAME, self.name)],
        }
    }
}

/// Shown for an account whose address doesn't open now. Never an address,
/// so nothing is sent to it or counted by it ([`crate::User::address`]).
fn unopened(id: i64) -> Person {
    Person {
        name: String::new(),
        email: format!("account {id}"),
    }
}

/// Say at most once a minute that addresses don't open.
fn complain(e: &anyhow::Error) {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let last = LAST.load(Ordering::Relaxed);
    if now - last >= 60
        && LAST
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        eprintln!("auth: an account's address can't be shown: {e:#}");
    }
}

/// How far [`Auth::move_accounts`] or another long change got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Accounts sealed so far; their plain values are still there.
    Sealed(u64),
    /// Accounts whose sealed values were compared with the plain ones.
    Verified(u64),
    /// Plain addresses are refused from here on.
    Switched,
    /// Accounts whose plain values are gone.
    Cleared(u64),
    /// Accounts whose plain values are back.
    Restored(u64),
    /// Accounts with a row under the new index key.
    Indexed(u64),
}

type Progress<'a> = &'a mut (dyn FnMut(Step) -> Result<()> + Send);

impl Auth {
    pub(crate) async fn index(&self) -> Result<Arc<Index>> {
        self.user_keys().index().await
    }

    /// The account with this address. The one way an account is found by
    /// address; the same work with and without one.
    pub(crate) async fn id_by_email(&self, email: &str) -> Result<Option<i64>> {
        let email = normalize_email(email);
        let index = self.index().await?;
        Ok(sql::USER_ID_BY_EMAIL
            .bind(index.hashes(&email))
            .bind(index.plain(&email))
            .scalar_opt(self.db())
            .await?)
    }

    /// Addresses and names in plain text, in the order given, with one
    /// question to the key source. One that doesn't open is shown as
    /// `account <id>` (logged): a key service that is away keeps nobody
    /// with a passkey or a session out.
    pub(crate) async fn open_people(&self, rows: Vec<StoredPerson>) -> Vec<Person> {
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let rows = rows.into_iter().map(StoredPerson::row).collect();
        let opened = self.user_keys().open_rows(rows).await;
        ids.into_iter()
            .zip(opened)
            .map(|(id, r)| match r {
                Ok([email, name]) => Person { name, email },
                Err(e) => {
                    complain(&e);
                    unopened(id)
                }
            })
            .collect()
    }

    /// Store the hashes of account `id`'s address; `false` when another
    /// account has it.
    pub(crate) async fn store_index(
        &self,
        tx: &mut Tx,
        index: &Index,
        id: i64,
        email: &str,
    ) -> Result<bool> {
        if index.keys.is_empty() {
            return Ok(true);
        }
        let stored: Vec<i64> = sql::INSERT_USER_INDEX
            .bind(id)
            .bind(index.hashes(email))
            .bind(index.keys.iter().map(|k| k.id).collect::<Vec<i64>>())
            .scalars(&mut *tx)
            .await?;
        Ok(index.current.is_some_and(|c| stored.contains(&c)))
    }

    /// A site without accounts has nothing to move: from its first account
    /// on, addresses are sealed only. In the transaction that makes it.
    pub(crate) async fn seal_from_the_start(&self, tx: &mut Tx, index: &Index) -> Result<()> {
        if index.sealed || index.keys.is_empty() {
            return Ok(());
        }
        let any: bool = sql::ANY_ACCOUNT.q().scalar(&mut *tx).await?;
        if any {
            return Ok(());
        }
        // Waits for an account being made elsewhere, then looks again.
        let _: (bool, Option<i64>) = addressindex::LOCK_STATE_ALONE
            .q()
            .fetch_one(&mut *tx)
            .await?;
        let any: bool = sql::ANY_ACCOUNT.q().scalar(&mut *tx).await?;
        if !any {
            self.set_sealed(tx, true).await?;
        }
        Ok(())
    }

    async fn set_sealed(&self, tx: &mut Tx, sealed: bool) -> Result<()> {
        sql::SET_SEALED
            .bind(sealed)
            .bind(sealed.then(Timestamp::now))
            .execute(&mut *tx)
            .await?;
        Ok(())
    }

    /// At start: whether this process can find the site's accounts. An
    /// error when it never will (sealed, and no key for them here); a key
    /// service that doesn't answer now is not one.
    pub async fn check_sealing(&self) -> Result<()> {
        let rows: Vec<addressindex::StateRow> =
            addressindex::STATE.q().fetch_all(self.db()).await?;
        if !rows.iter().any(|r| r.0) {
            return Ok(());
        }
        let ring = self.user_keys().ring().with_context(|| {
            format!(
                "account addresses are sealed, but no key is set: set {} or [auth] \
                 secret_key_file",
                crate::sitekey::KEY_ENV
            )
        })?;
        for id in rows.iter().filter_map(|r| r.3.as_deref()) {
            ensure!(
                ring.reads(id),
                "account addresses are found by a key wrapped by {id}, which this site has no \
                 key for (was the site key changed? set the old one as {} and run `engine keys \
                 rotate`)",
                crate::sitekey::PREVIOUS_ENV
            );
        }
        Ok(())
    }

    /// Whether the site was moved, and how many accounts are stored sealed
    /// only and how many still have plain values.
    pub async fn sealing_status(&self) -> Result<(bool, Vec<Counted>)> {
        let sealed: bool = {
            let rows: Vec<(bool, Option<i64>)> =
                addressindex::STATE_ONLY.q().fetch_all(self.db()).await?;
            rows.first().is_some_and(|r| r.0)
        };
        let (only, plain): (i64, i64) = sql::PERSON_COUNTS.q().fetch_one(self.db()).await?;
        let of = |column| Counted {
            column,
            sealed: only,
            plain,
        };
        Ok((sealed, vec![of(USER_EMAIL), of(USER_NAME)]))
    }

    // ----- the move ------------------------------------------------------------------

    /// Move an existing site: seal every account's address and name beside
    /// the plain ones, compare them, then refuse plain ones and clear them.
    /// With `prepare` it stops before that, and `engine migrate` can still
    /// go back. Commits in batches; stopped anywhere, the next run goes on.
    /// Every node must run this release: the one before can't read an
    /// account whose plain values are gone.
    pub async fn move_accounts(
        &self,
        actor: &Actor,
        prepare: bool,
        on: Progress<'_>,
    ) -> Result<()> {
        self.need_key()?;
        let start = if prepare {
            "seal_prepare"
        } else {
            "seal_start"
        };
        self.audit_keys(actor, start, json!({}), "started").await?;
        let done = self.move_steps(prepare, on).await;
        let (action, note) = match &done {
            Ok(n) => (
                if prepare { "seal_prepared" } else { "seal" },
                format!("{n} account(s) sealed in this run"),
            ),
            Err(e) => ("seal_stopped", format!("{e:#}")),
        };
        let logged = self.audit_keys(actor, action, json!({}), &note).await;
        done?;
        logged
    }

    fn need_key(&self) -> Result<()> {
        ensure!(
            self.user_keys().ring().is_some(),
            "no key is set: set {} or [auth] secret_key_file",
            crate::sitekey::KEY_ENV
        );
        Ok(())
    }

    async fn move_steps(&self, prepare: bool, on: Progress<'_>) -> Result<u64> {
        let mut index = self.index().await?;
        let mut total = 0;
        if !index.sealed {
            // Accounts are made and changed meanwhile, by nodes that seal
            // them too; the release before leaves some for the next round.
            let mut rounds = 0;
            loop {
                total += self.seal_accounts(&index, total, on).await?;
                self.seal_invitations(&index, false).await?;
                self.verify_sealed(&index, on).await?;
                if prepare {
                    return Ok(total);
                }
                if self.switch().await? {
                    break;
                }
                rounds += 1;
                ensure!(
                    rounds < 20,
                    "accounts are still being stored in plain text: is every node on this \
                     release, with the key?"
                );
                self.user_keys().forget_index();
                index = self.index().await?;
            }
            on(Step::Switched)?;
        }
        if prepare {
            return Ok(total);
        }
        self.user_keys().forget_index();
        let index = self.index().await?;
        self.seal_invitations(&index, true).await?;
        let mut cleared = 0;
        loop {
            let n = sql::CLEAR_PLAIN.bind(BATCH).execute(self.db()).await?;
            cleared += n;
            if n == 0 {
                let left: bool = sql::PLAIN_LEFT.q().scalar(self.db()).await?;
                if !left {
                    break;
                }
                // Someone holds them: a sign-in, for a moment.
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                continue;
            }
            on(Step::Cleared(cleared))?;
        }
        self.rekey_plain().await?;
        Ok(total)
    }

    async fn seal_accounts(&self, index: &Index, before: u64, on: Progress<'_>) -> Result<u64> {
        let mut total = 0;
        // A pass that seals nothing ends it: the switch looks for the rest.
        loop {
            let (mut after, mut pass) = (0, 0);
            loop {
                let rows: Vec<(i64, String, String)> = sql::UNSEALED_AFTER
                    .bind(after)
                    .bind(BATCH)
                    .fetch_all(self.db())
                    .await?;
                let Some(last) = rows.last() else { break };
                after = last.0;
                let plain: Vec<_> = rows
                    .iter()
                    .map(|(id, e, n)| (*id, [(USER_EMAIL, e.as_str()), (USER_NAME, n.as_str())]))
                    .collect();
                let sealed = self.user_keys().seal_rows(&plain).await?;
                let mut cols: [Vec<String>; 4] = Default::default();
                let (mut ids, mut hashes) = (Vec::new(), Vec::new());
                for ((id, email, name), s) in rows.into_iter().zip(sealed) {
                    // Deleted meanwhile.
                    let Some([e, n]) = s else { continue };
                    ids.push(id);
                    hashes.push(index.hashes(&normalize_email(&email)));
                    for (c, v) in cols.iter_mut().zip([email, name, e, n]) {
                        c.push(v);
                    }
                }
                let [emails, names, email_s, name_s] = cols;
                let mut tx = self.db().begin().await?;
                let stored: Vec<i64> = sql::STORE_SEALED
                    .bind(ids.as_slice())
                    .bind(emails)
                    .bind(names)
                    .bind(email_s)
                    .bind(name_s)
                    .scalars(&mut tx)
                    .await?;
                let stored: std::collections::HashSet<i64> = stored.into_iter().collect();
                let (mut of, mut hash, mut key) = (vec![], vec![], vec![]);
                for (id, hs) in ids.into_iter().zip(hashes) {
                    if stored.contains(&id) {
                        for (h, k) in hs.into_iter().zip(&index.keys) {
                            of.push(id);
                            hash.push(h);
                            key.push(k.id);
                        }
                    }
                }
                sql::STORE_INDEX
                    .bind(of)
                    .bind(hash)
                    .bind(key)
                    .execute(&mut tx)
                    .await?;
                tx.commit().await?;
                pass += stored.len() as u64;
                on(Step::Sealed(before + total + pass))?;
            }
            total += pass;
            if pass == 0 {
                return Ok(total);
            }
        }
    }

    /// Open every sealed copy that still has its plain original and compare
    /// them, and the hash the account is found by.
    async fn verify_sealed(&self, index: &Index, on: Progress<'_>) -> Result<()> {
        type Both = (
            i64,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<Vec<u8>>,
        );
        let current = index.keys.first().context("no index key")?;
        ensure!(Some(current.id) == index.current, "no current index key");
        let (mut after, mut seen, mut wrong) = (0, 0, Vec::new());
        loop {
            let rows: Vec<Both> = sql::BOTH_AFTER
                .bind(after)
                .bind(BATCH)
                .bind(current.id)
                .fetch_all(self.db())
                .await?;
            let Some(last) = rows.last() else { break };
            after = last.0;
            seen += rows.len() as u64;
            let (mut ask, mut want) = (Vec::new(), Vec::new());
            for (user_id, email, name, email_s, name_s, key_id, w, hash) in rows {
                let hashed = hash == Some(current.hash(&normalize_email(&email)));
                ask.push(SealedRow {
                    user_id,
                    key: wrapped(key_id, w),
                    values: [
                        (USER_EMAIL, email_s),
                        (USER_NAME, name_s.unwrap_or_default()),
                    ],
                });
                want.push((user_id, [email, name], hashed));
            }
            for ((id, plain, hashed), got) in
                want.into_iter().zip(self.user_keys().open_rows(ask).await)
            {
                match got {
                    Ok(g) if g == plain && hashed => {}
                    Ok(_) => wrong.push(format!("account {id}: the copy differs")),
                    Err(e) => wrong.push(format!("account {id}: {e:#}")),
                }
            }
            on(Step::Verified(seen))?;
        }
        if !wrong.is_empty() {
            let n = wrong.len();
            wrong.truncate(10);
            bail!(
                "{n} sealed account(s) don't match; nothing was cleared:\n  {}",
                wrong.join("\n  ")
            );
        }
        Ok(())
    }

    /// Refuse plain addresses from now on, unless an account has no sealed
    /// copy yet (`false`).
    async fn switch(&self) -> Result<bool> {
        let mut tx = self.db().begin().await?;
        // Waits for the account writes under way; new ones wait for it.
        let (_, current): (bool, Option<i64>) = addressindex::LOCK_STATE_ALONE
            .q()
            .fetch_one(&mut tx)
            .await?;
        let behind: bool = sql::LEFT_BEHIND.bind(current).scalar(&mut tx).await?;
        if behind {
            return Ok(false);
        }
        self.set_sealed(&mut tx, true).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Hash the addresses left in the counters, holds and pending sign-ins.
    async fn rekey_plain(&self) -> Result<()> {
        loop {
            let old: Vec<String> = sql::PLAIN_KEYS.bind(BATCH).scalars(self.db()).await?;
            if old.is_empty() {
                return Ok(());
            }
            let mut new = Vec::with_capacity(old.len());
            for k in &old {
                let address = k.strip_prefix("email:").unwrap_or(k);
                new.push(self.account_key(address).await?.written().to_string());
            }
            for s in [
                &sql::REKEY_EVENTS,
                &sql::REKEY_HOLDS,
                &sql::REKEY_EMAIL_SIGNINS,
            ] {
                s.bind(old.as_slice())
                    .bind(new.as_slice())
                    .execute(self.db())
                    .await?;
            }
        }
    }

    /// Undo [`Self::move_accounts`]: accept plain addresses again and store
    /// every one plain. For going back to a release before this one, or to
    /// a site without a key.
    pub async fn move_accounts_back(&self, actor: &Actor, on: Progress<'_>) -> Result<()> {
        self.need_key()?;
        self.audit_keys(actor, "unseal_start", json!({}), "started")
            .await?;
        let mut tx = self.db().begin().await?;
        self.set_sealed(&mut tx, false).await?;
        tx.commit().await?;
        self.user_keys().forget_index();
        // From here on every node looks among plain addresses too.
        tokio::time::sleep(SETTLE).await;
        let (mut total, mut failed);
        let mut all = 0;
        loop {
            (total, failed) = (0, Vec::new());
            let mut after = 0;
            loop {
                let rows: Vec<StoredPerson> = sql::SEALED_AFTER
                    .bind(after)
                    .bind(BATCH)
                    .fetch_all(self.db())
                    .await?;
                let Some(last) = rows.last() else { break };
                after = last.id;
                let was: Vec<(i64, String)> =
                    rows.iter().map(|r| (r.id, r.email.clone())).collect();
                let ask = rows.into_iter().map(StoredPerson::row).collect();
                for ((id, sealed), r) in was.into_iter().zip(self.user_keys().open_rows(ask).await)
                {
                    match r {
                        Ok([email, name]) => {
                            total += sql::STORE_PLAIN
                                .bind(id)
                                .bind(email)
                                .bind(name)
                                .bind(sealed)
                                .execute(self.db())
                                .await?;
                        }
                        Err(e) => failed.push(format!("account {id}: {e:#}")),
                    }
                }
                on(Step::Restored(all + total))?;
            }
            all += total;
            if total == 0 {
                break;
            }
        }
        #[cfg(feature = "organisations")]
        self.unseal_invitations().await?;
        let note = format!(
            "{all} account(s) stored in plain text, {} failed",
            failed.len()
        );
        self.audit_keys(actor, "unseal", json!({}), &note).await?;
        if !failed.is_empty() {
            let n = failed.len();
            failed.truncate(10);
            bail!("{n} account(s) don't open:\n  {}", failed.join("\n  "));
        }
        Ok(())
    }

    // ----- a new index key ------------------------------------------------------------

    /// Find accounts by a new index key: hash every address under it beside
    /// the current one, make it the current one, and forget the old one.
    /// Commits in batches while nodes run; stopped anywhere, the next run
    /// goes on with the same new key.
    pub async fn reindex(&self, actor: &Actor, on: Progress<'_>) -> Result<()> {
        self.need_key()?;
        self.audit_keys(actor, "reindex_start", json!({}), "started")
            .await?;
        let done = self.reindex_steps(on).await;
        let (action, note) = match &done {
            Ok(n) => ("reindex", format!("{n} account(s) indexed in this run")),
            Err(e) => ("reindex_stopped", format!("{e:#}")),
        };
        let logged = self.audit_keys(actor, action, json!({}), &note).await;
        done?;
        logged
    }

    async fn reindex_steps(&self, on: Progress<'_>) -> Result<u64> {
        let ring = self.user_keys().ring().context("no key is set")?;
        self.user_keys().forget_index();
        let mut index = self.index().await?;
        let current = index.current.context("no current index key")?;
        let newest = index.keys.iter().map(|k| k.id).max().unwrap_or(current);
        // An older key beside the current one: only the cleaning up is left.
        let retiring = index.keys.iter().any(|k| k.id < current);
        let mut total = 0;
        if !retiring {
            let new = if newest > current {
                newest
            } else {
                self.user_keys().new_index_key(ring, false).await?
            };
            // Every node writes and looks for both from here on.
            tokio::time::sleep(SETTLE).await;
            self.user_keys().forget_index();
            index = self.index().await?;
            loop {
                total += self.index_accounts(&index, new, total, on).await?;
                if self.make_current(new).await? {
                    break;
                }
            }
            self.user_keys().forget_index();
            // The last writes under the old one alone.
            tokio::time::sleep(SETTLE).await;
        }
        self.user_keys().forget_index();
        index = self.index().await?;
        let current = index.current.context("no current index key")?;
        self.seal_invitations(&index, false).await?;
        for k in index.keys.iter().filter(|k| k.id != current) {
            for s in [&sql::FOLLOW_EVENTS, &sql::FOLLOW_HOLDS] {
                s.bind(k.id).bind(current).execute(self.db()).await?;
            }
        }
        while sql::DROP_OLD_INDEX
            .bind(current)
            .bind(BATCH)
            .execute(self.db())
            .await?
            > 0
        {}
        // Nodes write a row for every key there is until the old one is
        // gone, so the last rows and the key go while no write is under way.
        let mut tx = self.db().begin().await?;
        let _: (bool, Option<i64>) = addressindex::LOCK_STATE_ALONE
            .q()
            .fetch_one(&mut tx)
            .await?;
        while sql::DROP_OLD_INDEX
            .bind(current)
            .bind(BATCH)
            .execute(&mut tx)
            .await?
            > 0
        {}
        sql::DROP_OLD_KEYS
            .bind(current)
            .execute(&mut tx)
            .await
            .context("the old index key is still in use: run this again")?;
        tx.commit().await?;
        self.user_keys().forget_index();
        Ok(total)
    }

    async fn index_accounts(
        &self,
        index: &Index,
        new: i64,
        before: u64,
        on: Progress<'_>,
    ) -> Result<u64> {
        #[derive(sqlx::FromRow)]
        struct Row {
            id: i64,
            email: String,
            key_id: Option<String>,
            wrapped: Option<String>,
        }
        let key = index.key(new).context("the new index key is gone")?;
        let (mut after, mut total) = (0, 0);
        loop {
            let rows: Vec<Row> = sql::UNINDEXED_AFTER
                .bind(after)
                .bind(new)
                .bind(BATCH)
                .fetch_all(self.db())
                .await?;
            let Some(last) = rows.last() else {
                return Ok(total);
            };
            after = last.id;
            let (mut ids, mut sealed, mut ask) = (vec![], vec![], vec![]);
            for r in rows {
                ids.push(r.id);
                sealed.push(r.email.clone());
                ask.push(SealedRow {
                    user_id: r.id,
                    key: wrapped(r.key_id, r.wrapped),
                    values: [(USER_EMAIL, r.email)],
                });
            }
            let mut hashes = Vec::with_capacity(ids.len());
            for r in self.user_keys().open_rows(ask).await {
                let [email] = r.context("an address that doesn't open can't be indexed")?;
                hashes.push(key.hash(&normalize_email(&email)));
            }
            total += sql::INDEX_SEALED
                .bind(ids)
                .bind(sealed)
                .bind(hashes)
                .bind(new)
                .execute(self.db())
                .await?;
            on(Step::Indexed(before + total))?;
        }
    }

    async fn make_current(&self, new: i64) -> Result<bool> {
        let mut tx = self.db().begin().await?;
        let _: (bool, Option<i64>) = addressindex::LOCK_STATE_ALONE
            .q()
            .fetch_one(&mut tx)
            .await?;
        let left: bool = sql::ANY_UNINDEXED.bind(new).scalar(&mut tx).await?;
        if left {
            return Ok(false);
        }
        addressindex::SET_CURRENT.bind(new).execute(&mut tx).await?;
        tx.commit().await?;
        Ok(true)
    }

    // ----- invitations -----------------------------------------------------------------

    /// Seal every invitation's address under the current index key; `clear`
    /// also empties the plain ones.
    async fn seal_invitations(&self, index: &Index, clear: bool) -> Result<()> {
        #[cfg(feature = "organisations")]
        self.each_organisation(async |auth: &Auth, org| {
            auth.seal_invitations_of(index, org, clear).await
        })
        .await?;
        #[cfg(not(feature = "organisations"))]
        let _ = (index, clear);
        Ok(())
    }

    #[cfg(feature = "organisations")]
    async fn unseal_invitations(&self) -> Result<()> {
        self.user_keys().forget_index();
        let index = self.index().await?;
        self.each_organisation(async |auth: &Auth, org| {
            auth.unseal_invitations_of(&index, org).await
        })
        .await
    }

    #[cfg(feature = "organisations")]
    async fn each_organisation(&self, work: impl AsyncFn(&Auth, i64) -> Result<()>) -> Result<()> {
        let mut after = 0;
        loop {
            let orgs: Vec<i64> = crate::orgs::sql::ORGS_AFTER
                .bind(after)
                .bind(BATCH)
                .scalars(self.db())
                .await?;
            let Some(last) = orgs.last() else {
                return Ok(());
            };
            after = *last;
            for org in orgs {
                work(self, org).await?;
            }
        }
    }
}

/// Whether an address is one that can be written to, not a placeholder or
/// something sealed.
pub(crate) fn is_address(s: &str) -> bool {
    s.contains('@') && !is_sealed(s)
}
