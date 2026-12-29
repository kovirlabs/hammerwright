//! The site's credentials: API keys, passwords for outside services and
//! the like, encrypted at rest.
//!
//! Each value is sealed with the [site key](crate::sitekey) (ChaCha20-
//! Poly1305, bound to the credential's name) and stored in
//! `engine_credentials`; the key is in the environment or a key file,
//! never in the database, so a dump or a backup holds no usable secret.
//! `engine credentials edit` opens them in `$EDITOR` as TOML,
//! `engine credentials show` lists the names (and prints one value when
//! named). The server decrypts them once at start; run-time code reads
//! them from memory ([`Credentials::get`]). A change is seen after a
//! restart.
//!
//! Values never reach a log line or a debug print: [`Secret`] shows
//! `***`.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use engine_db::{Db, Timestamp};

use crate::sitekey::SiteKey;
use crate::sql;

/// A credential's value; prints as `***`.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(v: impl Into<String>) -> Secret {
        Secret(v.into())
    }
    /// The value, for the code that hands it to the service it is for.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

impl std::fmt::Display for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

/// The site's credentials, decrypted, shared by the server's tasks.
#[derive(Clone, Default)]
pub struct Credentials {
    map: Arc<BTreeMap<String, Secret>>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.map.keys()).finish()
    }
}

impl Credentials {
    /// The credential `name`, if the site has it.
    pub fn get(&self, name: &str) -> Option<&Secret> {
        self.map.get(name)
    }

    /// The names, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.map.keys().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Decrypt every credential. Without a key: none if there are none,
    /// else an error naming what to set.
    pub async fn load(db: &Db, key: Option<&SiteKey>) -> Result<Credentials> {
        let rows = list(db).await?;
        if rows.is_empty() {
            return Ok(Credentials::default());
        }
        let Some(key) = key else {
            bail!(
                "the site has {} credential(s) but no site key to decrypt them: set {} \
                 (or [auth] secret_key_file)",
                rows.len(),
                crate::sitekey::KEY_ENV
            );
        };
        let mut map = BTreeMap::new();
        for r in rows {
            let v = open(key, &r.name, &r.sealed)?;
            map.insert(r.name, v);
        }
        Ok(Credentials { map: Arc::new(map) })
    }

    /// From values already at hand (tests, tools).
    pub fn from_map(map: BTreeMap<String, Secret>) -> Credentials {
        Credentials { map: Arc::new(map) }
    }
}

/// One credential as stored (sealed).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Stored {
    pub name: String,
    pub sealed: String,
    pub updated_at: Timestamp,
}

/// A credential name: 1 to 64 of `a-z0-9_.-`, starting with a letter or
/// digit (the same rule as flag names).
pub fn valid_name(name: &str) -> bool {
    crate::flags::valid_name(name)
}

fn aad(name: &str) -> Vec<u8> {
    format!("engine_credentials:{name}").into_bytes()
}

/// Seal `value` for credential `name`.
pub fn seal(key: &SiteKey, name: &str, value: &str) -> Result<String> {
    key.seal_bound(&aad(name), value)
}

/// Open credential `name`'s stored value.
pub fn open(key: &SiteKey, name: &str, sealed: &str) -> Result<Secret> {
    key.open_bound(&aad(name), sealed)
        .map(Secret)
        .with_context(|| format!("credential {name}"))
}

/// Every credential, sealed, by name.
pub async fn list(db: &Db) -> Result<Vec<Stored>> {
    Ok(sql::LIST_CREDENTIALS.q().fetch_all(db).await?)
}

/// Seal again, with `key`, the credentials only its previous key opens.
/// Returns how many. A value changed meanwhile stays as it is.
pub async fn reseal(db: &Db, key: &SiteKey) -> Result<u64> {
    let mut n = 0;
    for r in list(db).await? {
        let new = key
            .reseal_bound(&aad(&r.name), &r.sealed)
            .with_context(|| format!("credential {}", r.name))?;
        if let Some(new) = new {
            n += sql::RESEAL_CREDENTIAL
                .bind(r.name)
                .bind(new)
                .bind(r.sealed)
                .execute(db)
                .await?;
        }
    }
    Ok(n)
}

/// What [`replace_all`] changed (names only).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }
}

/// Make the stored credentials exactly `wanted`, in one transaction:
/// values that did not change keep their row (and `updated_at`).
pub async fn replace_all(
    db: &Db,
    key: &SiteKey,
    wanted: &BTreeMap<String, String>,
) -> Result<Changes> {
    for name in wanted.keys() {
        if !valid_name(name) {
            bail!("a credential name is 1 to 64 of a-z, 0-9, `_`, `.` and `-`: {name:?}");
        }
    }
    let mut tx = db.begin().await?;
    let current = sql::LIST_CREDENTIALS
        .q()
        .fetch_all::<Stored>(&mut tx)
        .await?;
    let mut have = BTreeMap::new();
    for r in current {
        let v = open(key, &r.name, &r.sealed)?;
        have.insert(r.name, v);
    }
    let mut ch = Changes::default();
    for (name, value) in wanted {
        match have.get(name) {
            Some(old) if old.expose() == value => continue,
            Some(_) => ch.changed.push(name.clone()),
            None => ch.added.push(name.clone()),
        }
        sql::PUT_CREDENTIAL
            .bind(name.as_str())
            .bind(seal(key, name, value)?)
            .execute(&mut tx)
            .await?;
    }
    for name in have.keys().filter(|n| !wanted.contains_key(*n)) {
        sql::DELETE_CREDENTIAL
            .bind(name.as_str())
            .execute(&mut tx)
            .await?;
        ch.removed.push(name.clone());
    }
    tx.commit().await?;
    Ok(ch)
}

/// The credentials as the TOML `engine credentials edit` shows.
pub fn to_toml(map: &BTreeMap<String, String>) -> String {
    let mut s = String::from(
        "# The site's credentials, one `name = \"value\"` per line. Names: a-z, 0-9, _ . -\n\
         # Saved encrypted with the site key when the editor closes; delete a line to\n\
         # remove one. Restart the server to use the changes.\n",
    );
    for (k, v) in map {
        // Quoted: a bare `a.b` would be a dotted key (a table).
        s.push_str(&toml::Value::String(k.clone()).to_string());
        s.push_str(" = ");
        s.push_str(&toml::Value::String(v.clone()).to_string());
        s.push('\n');
    }
    s
}

/// Read what [`to_toml`] wrote, after editing: string values only.
pub fn from_toml(text: &str) -> Result<BTreeMap<String, String>> {
    let table: toml::Table = text.parse().context("the credentials are not valid TOML")?;
    let mut out = BTreeMap::new();
    for (k, v) in table {
        let toml::Value::String(s) = v else {
            bail!(
                "credential {k}: the value must be a string in quotes (a name with a dot is quoted too: \"a.b\" = \"...\")"
            );
        };
        if !valid_name(&k) {
            bail!("a credential name is 1 to 64 of a-z, 0-9, `_`, `.` and `-`: {k:?}");
        }
        out.insert(k, s);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> SiteKey {
        SiteKey::from_text("0123456789abcdef0123456789abcdef-test").unwrap()
    }

    #[test]
    fn sealed_values_are_bound_to_their_name() {
        let k = key();
        let s = seal(&k, "stripe.key", "sk_live_123").unwrap();
        assert!(!s.contains("sk_live"));
        assert_eq!(open(&k, "stripe.key", &s).unwrap().expose(), "sk_live_123");
        assert!(open(&k, "other", &s).is_err(), "copied onto another name");
        // Not a TOTP secret either.
        assert!(k.open(1, &s).is_err());
    }

    #[test]
    fn values_never_print() {
        let c = Credentials::from_map(BTreeMap::from([(
            "smtp.password".to_string(),
            Secret::new("hunter2"),
        )]));
        let shown = format!(
            "{c:?} {:?} {}",
            c.get("smtp.password").unwrap(),
            c.get("smtp.password").unwrap()
        );
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(shown.contains("smtp.password"));
    }

    #[test]
    fn toml_round_trip_and_refusals() {
        let m = BTreeMap::from([
            ("a".to_string(), "x \"quoted\"\nline".to_string()),
            ("b.c".to_string(), String::new()),
        ]);
        assert_eq!(from_toml(&to_toml(&m)).unwrap(), m);
        assert!(from_toml("a = 1").is_err());
        assert!(from_toml("Bad = \"x\"").is_err());
        assert!(from_toml("a = ").is_err());
    }
}
