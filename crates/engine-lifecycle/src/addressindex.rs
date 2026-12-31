//! The keyed index accounts are found by (DECISIONS.md, "Sealed addresses
//! and names").
//!
//! An address is stored sealed ([`crate::userkeys`]) beside its HMAC-SHA256
//! under an *index key*: random, wrapped like the accounts' data keys, in
//! `engine_index_keys`. Two keys are derived from it under their own
//! labels: one hashes addresses, the other seals an address that has no
//! account, so no data key (an invitation's).
//!
//! A process keeps the unwrapped index keys, so finding an account needs
//! the key service only once, and reads again which ones there are after
//! [`KEEP`]. Writers check the current one in their own transaction; `engine
//! keys reindex` gives a new key [`SETTLE`] to reach every node.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use engine_db::{Timestamp, Tx};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::keysource::{DataKey, Keyring, Wrapped};
use crate::sitekey::{open_raw, seal_raw};
use crate::userkeys::UserKeys;

/// How long a process goes on with what it read.
pub const KEEP: Duration = Duration::from_secs(2);
/// After this every process has read what was committed before: [`KEEP`],
/// and as much again for the read itself.
pub const SETTLE: Duration = Duration::from_secs(4);

const HASH_LABEL: &[u8] = b"hammerwright address index v1";
const SEAL_LABEL: &[u8] = b"hammerwright address without account v1";
const PREFIX: &str = "v2:";

engine_db::statements! {
    STATE = "SELECT s.sealed, s.current, k.id, k.key_id, k.wrapped
        FROM engine_account_sealing s LEFT JOIN engine_index_keys k ON true
        ORDER BY k.id";
    STATE_ONLY = "SELECT sealed, current FROM engine_account_sealing";
    // Held to the end of a write: the switch and a new current key wait.
    LOCK_STATE = "SELECT sealed, current FROM engine_account_sealing FOR SHARE";
    LOCK_STATE_ALONE = "SELECT sealed, current FROM engine_account_sealing FOR UPDATE";
    NEXT_KEY = "SELECT nextval(pg_get_serial_sequence('engine_index_keys', 'id'))";
    INSERT_KEY = "INSERT INTO engine_index_keys (id, key_id, wrapped, wrapped_at)
        VALUES ($1, $2, $3, $4)";
    SET_CURRENT = "UPDATE engine_account_sealing SET current = $1";
    INDEX_KEYS = "SELECT id, key_id, wrapped FROM engine_index_keys ORDER BY id";
    REWRAP_KEY = "UPDATE engine_index_keys SET key_id = $3, wrapped = $4, wrapped_at = $5
        WHERE id = $1 AND wrapped = $2";
}

/// One index key, unwrapped; never printed.
pub struct IndexKey {
    pub id: i64,
    hash: [u8; 32],
    seal: [u8; 32],
}

impl std::fmt::Debug for IndexKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "IndexKey({})", self.id)
    }
}

fn hmac(key: &[u8; 32], text: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length");
    mac.update(text);
    mac.finalize().into_bytes().into()
}

impl IndexKey {
    fn new(id: i64, key: &DataKey) -> IndexKey {
        IndexKey {
            id,
            hash: hmac(&key.0, HASH_LABEL),
            seal: hmac(&key.0, SEAL_LABEL),
        }
    }

    /// The hash of a normalised address.
    pub fn hash(&self, address: &str) -> Vec<u8> {
        hmac(&self.hash, address.as_bytes()).to_vec()
    }

    /// Seal a value that belongs to no account, bound to `what` (its
    /// table, column and row).
    pub fn seal(&self, what: &str, plain: &str) -> Result<String> {
        let sealed = seal_raw(&self.seal, what.as_bytes(), plain.as_bytes())?;
        Ok(format!("{PREFIX}{}", STANDARD_NO_PAD.encode(sealed)))
    }

    /// [`IndexKey::seal`] for a file.
    pub fn seal_file(&self, what: &str, plain: &[u8]) -> Result<Vec<u8>> {
        seal_raw(&self.seal, what.as_bytes(), plain)
    }

    pub fn open_file(&self, what: &str, sealed: &[u8]) -> Result<Vec<u8>> {
        open_raw(&self.seal, what.as_bytes(), sealed).context("a sealed file doesn't open")
    }

    /// Names the key itself, whatever number a database gives it.
    pub fn fingerprint(&self) -> String {
        let h = hmac(&self.hash, b"hammerwright index key fingerprint");
        h[..8].iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn open(&self, what: &str, stored: &str) -> Result<String> {
        stored
            .strip_prefix(PREFIX)
            .and_then(|raw| STANDARD_NO_PAD.decode(raw).ok())
            .and_then(|b| open_raw(&self.seal, what.as_bytes(), &b))
            .and_then(|b| String::from_utf8(b).ok())
            .context("a sealed address doesn't open: it was changed, or copied from elsewhere")
    }
}

/// How this site's addresses are stored and found now.
#[derive(Debug, Clone, Default)]
pub struct Index {
    /// The site was moved: no plain address is stored or looked for.
    pub sealed: bool,
    /// The current key first. Empty: the site has no key.
    pub keys: Vec<Arc<IndexKey>>,
    /// The key every sealed account has a row for.
    pub current: Option<i64>,
}

impl Index {
    /// The hashes of a normalised address, by the current key first.
    pub fn hashes(&self, address: &str) -> Vec<Vec<u8>> {
        self.keys.iter().map(|k| k.hash(address)).collect()
    }

    /// The address as looked for among plain ones, while there are any.
    pub fn plain<'a>(&self, address: &'a str) -> Option<&'a str> {
        (!self.sealed).then_some(address)
    }

    pub fn key(&self, id: i64) -> Option<&Arc<IndexKey>> {
        self.keys.iter().find(|k| k.id == id)
    }
}

/// What a process keeps of the index.
#[derive(Default)]
pub struct Cache(Mutex<Option<(Instant, Arc<Index>)>>);

/// A row of [`STATE`]: sealed, current, and a key's id, wrapping key and wrap.
pub type StateRow = (
    bool,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
);

impl UserKeys {
    fn kept(&self) -> Option<(Instant, Arc<Index>)> {
        self.index.0.lock().expect("no panic holds it").clone()
    }

    /// Read the state again at the next use.
    pub fn forget_index(&self) {
        *self.index.0.lock().expect("no panic holds it") = None;
    }

    /// The index as it is now, at most [`KEEP`] old. Makes the first index
    /// key of a site that has a key. Does the same whatever address is
    /// about to be looked up.
    pub async fn index(&self) -> Result<Arc<Index>> {
        let kept = self.kept();
        if let Some((at, i)) = &kept
            && at.elapsed() < KEEP
        {
            return Ok(i.clone());
        }
        let at = Instant::now();
        let mut rows = self.index_rows().await?;
        if let Some(ring) = self.ring()
            && rows.iter().all(|r| r.1.is_none())
        {
            self.new_index_key(ring, true).await?;
            rows = self.index_rows().await?;
        }
        let (sealed, current) = rows
            .first()
            .map(|r| (r.0, r.1))
            .context("engine_account_sealing has no row")?;
        if sealed {
            self.need_ring()?;
        }
        let mut keys: Vec<Arc<IndexKey>> = Vec::new();
        if let Some(ring) = self.ring() {
            for (_, _, id, key_id, wrapped) in rows {
                let (Some(id), Some(key_id), Some(wrapped)) = (id, key_id, wrapped) else {
                    continue;
                };
                // A key's content never changes, only its wrap.
                if let Some(k) = kept.as_ref().and_then(|(_, i)| i.key(id)) {
                    keys.push(k.clone());
                    continue;
                }
                let k = ring
                    .unwrap(&[(-id, Wrapped { key_id, wrapped })])
                    .await?
                    .pop()
                    .context("the key source answered nothing")?
                    .context("the key accounts are found by")?;
                keys.push(Arc::new(IndexKey::new(id, &k)));
            }
            keys.sort_by_key(|k| (Some(k.id) != current, k.id));
        }
        let index = Arc::new(Index {
            sealed,
            keys,
            current,
        });
        *self.index.0.lock().expect("no panic holds it") = Some((at, index.clone()));
        Ok(index)
    }

    async fn index_rows(&self) -> Result<Vec<StateRow>> {
        STATE
            .q()
            .fetch_all(&self.db)
            .await
            .context("reading how addresses are stored")
    }

    /// Store a new index key; the current one at once when `first`, unless
    /// another process was quicker. Its id.
    pub async fn new_index_key(&self, ring: &Keyring, first: bool) -> Result<i64> {
        let id: i64 = NEXT_KEY.q().scalar(&self.db).await?;
        // Index keys wrap under negative ids: never an account's.
        let w = ring
            .writer()
            .wrap(&[(-id, DataKey::random()?)])
            .await?
            .pop()
            .context("the key source wrapped nothing")?;
        let mut tx = self.db.begin().await?;
        if first {
            let (_, current): (bool, Option<i64>) = LOCK_STATE_ALONE.q().fetch_one(&mut tx).await?;
            if let Some(c) = current {
                return Ok(c);
            }
        }
        INSERT_KEY
            .bind(id)
            .bind(w.key_id)
            .bind(w.wrapped)
            .bind(Timestamp::now())
            .execute(&mut tx)
            .await?;
        if first {
            SET_CURRENT.bind(id).execute(&mut tx).await?;
        }
        tx.commit().await?;
        self.forget_index();
        Ok(id)
    }

    /// In a transaction that writes an address: hold the state as it is to
    /// its end. `false`: `index` is out of date; read it again
    /// ([`Self::forget_index`]) and start over.
    pub async fn hold_index(&self, tx: &mut Tx, index: &Index) -> Result<bool> {
        let (sealed, current): (bool, Option<i64>) = LOCK_STATE.q().fetch_one(&mut *tx).await?;
        if sealed && index.keys.is_empty() {
            bail!("account addresses are sealed, but this process has no key");
        }
        Ok(index.keys.is_empty() || current == index.current)
    }

    /// Wrap the index keys with the key named `to`.
    pub(crate) async fn rotate_index_keys(&self, ring: &Keyring, to: &str) -> Result<u64> {
        let rows: Vec<(i64, String, String)> = INDEX_KEYS.q().fetch_all(&self.db).await?;
        let mut n = 0;
        for (id, key_id, wrapped) in rows {
            if key_id == to {
                continue;
            }
            let old = wrapped.clone();
            let key = ring
                .unwrap(&[(-id, Wrapped { key_id, wrapped })])
                .await?
                .pop()
                .context("the key source answered nothing")?
                .context("the key accounts are found by")?;
            let new = ring
                .writer()
                .wrap(&[(-id, key)])
                .await?
                .pop()
                .context("the key source wrapped nothing")?;
            n += REWRAP_KEY
                .bind(id)
                .bind(old)
                .bind(new.key_id)
                .bind(new.wrapped)
                .bind(Timestamp::now())
                .execute(&self.db)
                .await?;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_depend_on_the_key_and_sealed_addresses_on_their_row() {
        let k = IndexKey::new(1, &DataKey::random().unwrap());
        let other = IndexKey::new(2, &DataKey::random().unwrap());
        assert_eq!(k.hash("a@example.org"), k.hash("a@example.org"));
        assert_ne!(k.hash("a@example.org"), k.hash("b@example.org"));
        assert_ne!(k.hash("a@example.org"), other.hash("a@example.org"));
        let s = k.seal("t.c:1", "a@example.org").unwrap();
        assert_eq!(k.open("t.c:1", &s).unwrap(), "a@example.org");
        assert!(k.open("t.c:2", &s).is_err() && other.open("t.c:1", &s).is_err());
        assert_eq!(format!("{k:?}"), "IndexKey(1)");
    }
}
