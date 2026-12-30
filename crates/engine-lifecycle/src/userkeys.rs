//! Envelope encryption of account fields (DECISIONS.md, "Sealed account
//! fields").
//!
//! Each account has a random data key, stored wrapped in
//! `engine_user_keys` beside the account and named by the key that wrapped
//! it ([`crate::keysource`]). A sealed field is `v2:` + base64(nonce ‖
//! ciphertext ‖ tag) under the account's data key, with the table, the
//! column and the account id as associated data: a value copied to another
//! column or account doesn't open. Changing the wrapping key touches the
//! data keys only ([`UserKeys::rotate`]).
//!
//! Without a key the fields are stored plain, as before. With one, a value
//! is never stored plain: a key that can't be had is an error.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use engine_db::{Db, Timestamp, query};

use crate::keysource::{DataKey, Keyring, Wrapped};
use crate::sitekey::{open_raw, seal_raw};

const PREFIX: &str = "v2:";
/// Rows sealed at a time.
const SEAL_BATCH: i64 = 500;
/// Data keys wrapped again at a time (one request to a key service).
const ROTATE_BATCH: i64 = 200;

/// A sealed column of the accounts' database. Its table has a `user_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Column {
    pub table: &'static str,
    pub column: &'static str,
}

impl Column {
    fn aad(&self, user_id: i64) -> Vec<u8> {
        format!("{}.{}:{user_id}", self.table, self.column).into_bytes()
    }
}

pub const SESSION_IP: Column = Column {
    table: "engine_sessions",
    column: "ip",
};
pub const SESSION_AGENT: Column = Column {
    table: "engine_sessions",
    column: "user_agent",
};
pub const DEVICE_NAME: Column = Column {
    table: "engine_known_devices",
    column: "name",
};
pub const PROVIDER_EMAIL: Column = Column {
    table: "engine_oidc_identities",
    column: "email",
};

/// Found by its SHA-256 beside it.
pub const SCIM_EXTERNAL_ID: Column = Column {
    table: "engine_scim_users",
    column: "external_id",
};
/// Stored in `email_sealed` and `name_sealed`; written with the account and
/// by the move ([`crate::addressindex`]), so not in [`COLUMNS`].
pub const USER_EMAIL: Column = Column {
    table: "engine_users",
    column: "email",
};
pub const USER_NAME: Column = Column {
    table: "engine_users",
    column: "name",
};

/// Every column the background batch seals in place. No SQL may filter, join or sort on one.
pub const COLUMNS: &[Column] = &[
    SESSION_IP,
    SESSION_AGENT,
    DEVICE_NAME,
    PROVIDER_EMAIL,
    SCIM_EXTERNAL_ID,
];

/// Whether a stored field is sealed.
pub fn is_sealed(stored: &str) -> bool {
    stored.starts_with(PREFIX)
}

engine_db::statements! {
    KEYS_OF = "SELECT user_id, key_id, wrapped FROM engine_user_keys WHERE user_id = ANY($1)";
    // Not for an account deleted meanwhile; another node's key stands.
    INSERT_KEYS = "INSERT INTO engine_user_keys (user_id, key_id, wrapped, wrapped_at)
        SELECT n.user_id, n.key_id, n.wrapped, $4
        FROM unnest($1::bigint[], $2::text[], $3::text[]) AS n(user_id, key_id, wrapped)
        JOIN engine_users u ON u.id = n.user_id
        ORDER BY n.user_id
        ON CONFLICT (user_id) DO NOTHING";
    KEYS_TO_ROTATE = "SELECT user_id, key_id, wrapped FROM engine_user_keys
        WHERE user_id > $1 AND key_id <> $2 ORDER BY user_id LIMIT $3";
    // Only a row still as it was read, and never waiting for one: what
    // another process holds is left to it or to the next pass.
    REWRAP_KEYS = "WITH n AS (
            SELECT * FROM unnest($1::bigint[], $2::text[], $3::text[], $4::text[])
                AS n(user_id, old, key_id, wrapped)),
        l AS (SELECT k.user_id, n.key_id, n.wrapped
            FROM engine_user_keys k JOIN n ON k.user_id = n.user_id AND k.wrapped = n.old
            FOR UPDATE OF k SKIP LOCKED)
        UPDATE engine_user_keys k
            SET key_id = l.key_id, wrapped = l.wrapped, wrapped_at = $5
            FROM l WHERE k.user_id = l.user_id";
    KEY_COUNTS = "SELECT key_id, count(*) FROM (SELECT key_id FROM engine_user_keys
        UNION ALL SELECT key_id FROM engine_index_keys) k GROUP BY key_id ORDER BY key_id";
}

/// A column's rows: sealed and plain (empty ones are neither).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counted {
    pub column: Column,
    pub sealed: i64,
    pub plain: i64,
}

/// What [`UserKeys::rotate`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rotated {
    /// The key everything is wrapped by now.
    pub to: String,
    pub rewrapped: u64,
    /// Accounts whose data key doesn't unwrap, with the reason.
    pub failed: BTreeMap<i64, String>,
}

/// Sealed fields as read together with their account's data key, so
/// opening them needs no other query ([`UserKeys::open_rows`]).
#[derive(Debug, Clone)]
pub struct SealedRow<const N: usize> {
    pub user_id: i64,
    pub key: Option<Wrapped>,
    pub values: [(Column, String); N],
}

/// A new data key, wrapped, and values it sealed ([`UserKeys::seal_new`]).
#[derive(Debug, Clone)]
pub struct NewKey<const N: usize> {
    pub key: Wrapped,
    pub values: [String; N],
}

/// The data keys and sealed fields of the accounts in one database. Cheap
/// to clone.
#[derive(Clone)]
pub struct UserKeys {
    pub(crate) db: Db,
    ring: Option<Arc<Keyring>>,
    pub(crate) index: Arc<crate::addressindex::Cache>,
}

impl UserKeys {
    /// `db`: where the accounts are. No `ring`: fields stay plain.
    pub fn new(db: Db, ring: Option<Arc<Keyring>>) -> UserKeys {
        UserKeys {
            db,
            ring,
            index: Arc::default(),
        }
    }

    pub fn ring(&self) -> Option<&Keyring> {
        self.ring.as_deref()
    }

    pub(crate) fn need_ring(&self) -> Result<&Keyring> {
        self.ring().with_context(|| {
            format!(
                "account fields are sealed, but no key is set: set {} or [auth] secret_key_file",
                crate::sitekey::KEY_ENV
            )
        })
    }

    /// The data keys of `users`, made for those that have none when `make`.
    /// An account without one afterwards is not in the answer. A key that
    /// is there but doesn't unwrap is an error, never replaced: what it
    /// sealed would be lost.
    async fn keys(
        &self,
        ring: &Keyring,
        users: &[i64],
        make: bool,
    ) -> Result<HashMap<i64, Result<DataKey>>> {
        let mut out = HashMap::with_capacity(users.len());
        // Twice at most: after making keys, read what is there, which may
        // be another node's.
        for round in 0..2 {
            let missing: Vec<i64> = users
                .iter()
                .copied()
                .filter(|u| !out.contains_key(u))
                .collect();
            if missing.is_empty() {
                break;
            }
            let rows: Vec<(i64, String, String)> = KEYS_OF
                .bind(missing.as_slice())
                .fetch_all(&self.db)
                .await
                .context("reading the data keys")?;
            let rows: Vec<(i64, Wrapped)> = rows.into_iter().map(stored).collect();
            for ((user, _), k) in rows.iter().zip(ring.unwrap(&rows).await?) {
                out.insert(*user, k);
            }
            if round == 1 || !make {
                break;
            }
            let mut new = Vec::new();
            for u in missing.into_iter().filter(|u| !out.contains_key(u)) {
                new.push((u, DataKey::random()?));
            }
            if new.is_empty() {
                break;
            }
            let wrapped = ring.writer().wrap(&new).await?;
            let (ids, texts): (Vec<String>, Vec<String>) =
                wrapped.into_iter().map(|w| (w.key_id, w.wrapped)).unzip();
            INSERT_KEYS
                .bind(new.iter().map(|(u, _)| *u).collect::<Vec<i64>>())
                .bind(ids)
                .bind(texts)
                .bind(Timestamp::now())
                .execute(&self.db)
                .await
                .context("storing a data key")?;
        }
        Ok(out)
    }

    /// `values` of account `user_id` as they are stored: sealed, or plain
    /// when the site has no key. Empty values stay empty.
    pub async fn seal(&self, user_id: i64, values: &[(Column, &str)]) -> Result<Vec<String>> {
        let Some(ring) = self.ring() else {
            // A plain value must not look sealed: it comes from outside (a
            // browser's name for itself) and would never open again.
            return Ok(values
                .iter()
                .map(|(_, v)| if is_sealed(v) { "" } else { v }.to_string())
                .collect());
        };
        if values.iter().all(|(_, v)| v.is_empty()) {
            return Ok(values.iter().map(|_| String::new()).collect());
        }
        let key = self
            .keys(ring, &[user_id], true)
            .await?
            .remove(&user_id)
            .with_context(|| format!("no account {user_id}"))??;
        values
            .iter()
            .map(|(c, v)| seal_with(&key, *c, user_id, v))
            .collect()
    }

    /// Stored values of account `user_id` in plain text; one stored before
    /// the site had a key is as it is.
    pub async fn open(&self, user_id: i64, values: &[(Column, &str)]) -> Result<Vec<String>> {
        if !values.iter().any(|(_, v)| is_sealed(v)) {
            return Ok(values.iter().map(|(_, v)| v.to_string()).collect());
        }
        let key = self
            .keys(self.need_ring()?, &[user_id], false)
            .await?
            .remove(&user_id)
            .with_context(|| format!("account {user_id} has sealed fields but no data key"))??;
        values
            .iter()
            .map(|(c, v)| open_with(&key, *c, user_id, v))
            .collect()
    }

    /// `values` sealed for account `user_id`, which is about to be made,
    /// with the data key to store beside it. `None` without a key.
    pub async fn seal_new<const N: usize>(
        &self,
        user_id: i64,
        values: [(Column, &str); N],
    ) -> Result<Option<NewKey<N>>> {
        let Some(ring) = self.ring() else {
            return Ok(None);
        };
        let key = [(user_id, DataKey::random()?)];
        let wrapped = ring.writer().wrap(&key).await?.pop();
        let mut out = std::array::from_fn(|_| String::new());
        for (o, (c, v)) in out.iter_mut().zip(values) {
            *o = seal_with(&key[0].1, c, user_id, v)?;
        }
        Ok(Some(NewKey {
            key: wrapped.context("the key source wrapped nothing")?,
            values: out,
        }))
    }

    /// [`Self::seal`] for many accounts at once, one answer from the key
    /// source for all. An account deleted meanwhile is `None`.
    pub async fn seal_rows<const N: usize>(
        &self,
        rows: &[(i64, [(Column, &str); N])],
    ) -> Result<Vec<Option<[String; N]>>> {
        let ids: Vec<i64> = rows.iter().map(|r| r.0).collect();
        let keys = self.keys(self.need_ring()?, &ids, true).await?;
        let mut all = Vec::with_capacity(rows.len());
        for (user, values) in rows {
            let key = match keys.get(user) {
                Some(Ok(k)) => k,
                Some(Err(e)) => bail!("{e:#}"),
                None => {
                    all.push(None);
                    continue;
                }
            };
            let mut out = std::array::from_fn(|_| String::new());
            for (o, (c, v)) in out.iter_mut().zip(values) {
                *o = seal_with(key, *c, *user, v)?;
            }
            all.push(Some(out));
        }
        Ok(all)
    }

    /// The values of `rows` in plain text, in the order given, asking the
    /// key source once. Plain ones are as they are; a row that doesn't open
    /// is an error of its own.
    pub async fn open_rows<const N: usize>(
        &self,
        rows: Vec<SealedRow<N>>,
    ) -> Vec<Result<[String; N]>> {
        let ask: Vec<(i64, Wrapped)> = rows
            .iter()
            .filter(|r| r.values.iter().any(|(_, v)| is_sealed(v)))
            .filter_map(|r| Some((r.user_id, r.key.clone()?)))
            .collect();
        let mut keys: HashMap<i64, Result<DataKey, String>> = HashMap::new();
        if !ask.is_empty() {
            let got = match self.need_ring() {
                Ok(ring) => ring.unwrap(&ask).await,
                Err(e) => Err(e),
            };
            match got {
                Ok(got) => keys.extend(
                    ask.iter()
                        .zip(got)
                        .map(|((u, _), k)| (*u, k.map_err(|e| format!("{e:#}")))),
                ),
                Err(e) => {
                    let e = format!("{e:#}");
                    keys.extend(ask.iter().map(|(u, _)| (*u, Err(e.clone()))));
                }
            }
        }
        rows.into_iter()
            .map(|r| {
                let mut out = std::array::from_fn(|_| String::new());
                for (o, (c, v)) in out.iter_mut().zip(r.values) {
                    *o = if is_sealed(&v) {
                        match keys.get(&r.user_id) {
                            Some(Ok(k)) => open_with(k, c, r.user_id, &v)?,
                            Some(Err(e)) => bail!("{e}"),
                            None => bail!("account {} has no data key", r.user_id),
                        }
                    } else {
                        v
                    };
                }
                Ok(out)
            })
            .collect()
    }

    /// The sealed columns this database has (a provider's need `oidc`).
    async fn columns(&self) -> Result<Vec<Column>> {
        let mut out = Vec::new();
        for c in COLUMNS {
            let there: bool = query("SELECT to_regclass($1) IS NOT NULL")
                .bind(c.table)
                .scalar(&self.db)
                .await?;
            if there {
                out.push(*c);
            }
        }
        Ok(out)
    }

    /// Seal what is still plain, in batches that each commit: stopping it
    /// anywhere loses nothing, and the next run goes on. Safe beside
    /// running nodes and beside itself. Returns how many values it sealed;
    /// 0 without a key.
    pub async fn seal_stored(&self) -> Result<u64> {
        let Some(ring) = self.ring() else {
            return Ok(0);
        };
        let mut total = 0;
        for c in self.columns().await? {
            // A row that moved or was locked meanwhile is the next pass's.
            loop {
                let n = self.seal_pass(ring, c).await?;
                total += n;
                if n == 0 {
                    break;
                }
            }
        }
        Ok(total)
    }

    async fn seal_pass(&self, ring: &Keyring, c: Column) -> Result<u64> {
        let Column { table, column } = c;
        let page = format!(
            "SELECT ctid::text, user_id, {column} FROM {table}
             WHERE ctid > $1::text::tid AND {column} <> '' AND {column} NOT LIKE '{PREFIX}%'
             ORDER BY ctid LIMIT $2"
        );
        // Only a value still as it was read, and without waiting for a row
        // someone holds, so this never blocks a sign-in or deadlocks.
        let write = format!(
            "WITH n AS (
                SELECT * FROM unnest($1::text[], $2::bigint[], $3::text[], $4::text[])
                    AS n(id, user_id, old, new)),
             l AS (SELECT t.ctid AS id, n.new FROM {table} t
                JOIN n ON t.ctid = n.id::tid AND t.user_id = n.user_id AND t.{column} = n.old
                FOR UPDATE OF t SKIP LOCKED)
             UPDATE {table} t SET {column} = l.new FROM l WHERE t.ctid = l.id"
        );
        let (mut after, mut sealed) = ("(0,0)".to_string(), 0);
        loop {
            let rows: Vec<(String, i64, String)> = query(page.as_str())
                .bind(after.as_str())
                .bind(SEAL_BATCH)
                .fetch_all(&self.db)
                .await
                .with_context(|| format!("reading {table}.{column}"))?;
            let Some(last) = rows.last() else {
                return Ok(sealed);
            };
            after = last.0.clone();
            let mut users: Vec<i64> = rows.iter().map(|r| r.1).collect();
            users.sort_unstable();
            users.dedup();
            let keys = self.keys(ring, &users, true).await?;
            let (mut ids, mut of, mut old, mut new) = (vec![], vec![], vec![], vec![]);
            for (id, user, value) in rows {
                match keys.get(&user) {
                    Some(Ok(k)) => new.push(seal_with(k, c, user, &value)?),
                    Some(Err(e)) => bail!("{e:#}"),
                    // Deleted meanwhile, its rows with it.
                    None => continue,
                }
                ids.push(id);
                of.push(user);
                old.push(value);
            }
            sealed += query(write.as_str())
                .bind(ids)
                .bind(of)
                .bind(old)
                .bind(new)
                .execute(&self.db)
                .await
                .with_context(|| format!("sealing {table}.{column}"))?;
        }
    }

    /// Wrap every data key with the key new ones get ([`Rotated::to`]), in
    /// batches that each commit: stopping it anywhere loses nothing, and
    /// the next run goes on with the rest. The data keys themselves and
    /// what they sealed don't change, so nodes go on reading and writing,
    /// as long as each has both wrapping keys. `progress` gets the count so
    /// far after each batch; an error from it stops the rotation there.
    pub async fn rotate(&self, mut progress: impl FnMut(u64) -> Result<()>) -> Result<Rotated> {
        let ring = self.need_ring()?;
        let mut r = Rotated {
            to: ring.writer().current().await?,
            ..Rotated::default()
        };
        r.rewrapped = self.rotate_index_keys(ring, &r.to).await?;
        // A pass that wraps nothing ends it: what is left failed.
        loop {
            let (mut after, mut wrapped_now) = (i64::MIN, 0);
            loop {
                let rows: Vec<(i64, String, String)> = KEYS_TO_ROTATE
                    .bind(after)
                    .bind(r.to.as_str())
                    .bind(ROTATE_BATCH)
                    .fetch_all(&self.db)
                    .await
                    .context("reading the data keys")?;
                let Some(last) = rows.last() else { break };
                after = last.0;
                let rows: Vec<(i64, Wrapped)> = rows.into_iter().map(stored).collect();
                let (mut keys, mut old) = (Vec::new(), Vec::new());
                for ((user, w), k) in rows.iter().zip(ring.unwrap(&rows).await?) {
                    match k {
                        Ok(k) => {
                            r.failed.remove(user);
                            keys.push((*user, k));
                            old.push(w.wrapped.clone());
                        }
                        Err(e) => {
                            r.failed.insert(*user, format!("{e:#}"));
                        }
                    }
                }
                if keys.is_empty() {
                    continue;
                }
                let new = ring.writer().wrap(&keys).await?;
                // The service's key got a newer version meanwhile.
                if let Some(w) = new.last() {
                    r.to.clone_from(&w.key_id);
                }
                let (ids, texts): (Vec<String>, Vec<String>) =
                    new.into_iter().map(|w| (w.key_id, w.wrapped)).unzip();
                wrapped_now += REWRAP_KEYS
                    .bind(keys.iter().map(|(u, _)| *u).collect::<Vec<i64>>())
                    .bind(old)
                    .bind(ids)
                    .bind(texts)
                    .bind(Timestamp::now())
                    .execute(&self.db)
                    .await
                    .context("storing the data keys")?;
                progress(r.rewrapped + wrapped_now)?;
            }
            r.rewrapped += wrapped_now;
            if wrapped_now == 0 {
                return Ok(r);
            }
        }
    }

    /// Data keys by the id of the key that wraps them.
    pub async fn key_counts(&self) -> Result<Vec<(String, i64)>> {
        Ok(KEY_COUNTS.q().fetch_all(&self.db).await?)
    }

    /// How much of each sealed column is sealed.
    pub async fn field_counts(&self) -> Result<Vec<Counted>> {
        let mut out = Vec::new();
        for c in self.columns().await? {
            let sql = format!(
                "SELECT count(*) FILTER (WHERE {0} LIKE '{PREFIX}%'),
                    count(*) FILTER (WHERE {0} <> '' AND {0} NOT LIKE '{PREFIX}%') FROM {1}",
                c.column, c.table
            );
            let (sealed, plain) = query(sql).fetch_one(&self.db).await?;
            out.push(Counted {
                column: c,
                sealed,
                plain,
            });
        }
        Ok(out)
    }
}

fn stored((user, key_id, wrapped): (i64, String, String)) -> (i64, Wrapped) {
    (user, Wrapped { key_id, wrapped })
}

fn seal_with(key: &DataKey, c: Column, user_id: i64, plain: &str) -> Result<String> {
    if plain.is_empty() {
        return Ok(String::new());
    }
    let sealed = seal_raw(&key.0, &c.aad(user_id), plain.as_bytes())?;
    Ok(format!("{PREFIX}{}", STANDARD_NO_PAD.encode(sealed)))
}

fn open_with(key: &DataKey, c: Column, user_id: i64, stored: &str) -> Result<String> {
    let Some(raw) = stored.strip_prefix(PREFIX) else {
        return Ok(stored.to_string());
    };
    STANDARD_NO_PAD
        .decode(raw)
        .ok()
        .and_then(|b| open_raw(&key.0, &c.aad(user_id), &b))
        .and_then(|b| String::from_utf8(b).ok())
        .with_context(|| {
            format!(
                "{}.{} of account {user_id} doesn't open: it was changed, or copied from \
                 elsewhere",
                c.table, c.column
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_opens_only_where_it_was_sealed() {
        let k = DataKey::random().unwrap();
        let s = seal_with(&k, SESSION_IP, 7, "203.0.113.9").unwrap();
        assert!(is_sealed(&s) && !s.contains("203"));
        assert_ne!(s, seal_with(&k, SESSION_IP, 7, "203.0.113.9").unwrap());
        assert_eq!(open_with(&k, SESSION_IP, 7, &s).unwrap(), "203.0.113.9");
        assert!(open_with(&k, SESSION_IP, 8, &s).is_err(), "another account");
        assert!(
            open_with(&k, SESSION_AGENT, 7, &s).is_err(),
            "another column"
        );
        let other = DataKey::random().unwrap();
        assert!(open_with(&other, SESSION_IP, 7, &s).is_err(), "another key");
        for i in PREFIX.len()..s.len() {
            let c = if s.as_bytes()[i] == b'A' { "B" } else { "A" };
            let mut bad = s.clone();
            bad.replace_range(i..=i, c);
            assert!(open_with(&k, SESSION_IP, 7, &bad).is_err(), "byte {i}");
        }
        assert_eq!(seal_with(&k, SESSION_IP, 7, "").unwrap(), "");
    }
}
