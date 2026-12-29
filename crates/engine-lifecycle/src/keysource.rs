//! Where the key-encryption key is: what wraps the data keys of accounts
//! ([`crate::userkeys`]).
//!
//! * [`LocalKey`]: derived from the site key ([`crate::sitekey`]) under its
//!   own label. The site key itself comes from the environment, a file or a
//!   systemd credential.
//! * [`Transit`]: HashiCorp Vault's or OpenBao's transit engine
//!   (`[auth.key_service]`). The key-encryption key never leaves the
//!   service; it wraps and unwraps over HTTPS.
//!
//! A source that can't be reached is an error that says so. Nothing here
//! or above it falls back to storing plain text.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::sitekey::{SiteKey, open_raw, seal_raw, secret_text};

/// The label of the key-encryption key derived from the site key. Changing
/// it would make every stored data key unreadable.
const KEK_LABEL: &[u8] = b"hammerwright user data keys v1";
/// The label of a local key's public name.
const ID_LABEL: &[u8] = b"hammerwright key id v1";

/// The key service's token (`[auth.key_service] token_file`, or the systemd
/// credential `engine_key_service_token`).
pub const TOKEN_ENV: &str = "ENGINE_KEY_SERVICE_TOKEN";

/// One account's data key; never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct DataKey(pub(crate) [u8; 32]);

impl DataKey {
    pub(crate) fn random() -> Result<DataKey> {
        let mut k = [0u8; 32];
        getrandom::getrandom(&mut k)
            .map_err(|e| anyhow::anyhow!("the system's random source: {e}"))?;
        Ok(DataKey(k))
    }

    fn from_bytes(bytes: &[u8]) -> Result<DataKey> {
        Ok(DataKey(
            bytes
                .try_into()
                .context("a data key has the wrong length")?,
        ))
    }
}

impl std::fmt::Debug for DataKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DataKey(***)")
    }
}

/// A data key as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wrapped {
    /// Which key wrapped it: a name, never key material.
    pub key_id: String,
    pub wrapped: String,
}

pub type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// Something that wraps and unwraps data keys, each for one account id: a
/// key wrapped for one account doesn't unwrap for another.
pub trait KeySource: Send + Sync {
    /// For people: `the site key`, `the key service at ...`.
    fn describe(&self) -> String;
    /// Whether this source unwraps what `key_id` names.
    fn reads(&self, key_id: &str) -> bool;
    /// The id new keys are wrapped under now. Fails when the source can't
    /// wrap.
    fn current(&self) -> Answer<'_, String>;
    /// In the order given.
    fn wrap<'a>(&'a self, keys: &'a [(i64, DataKey)]) -> Answer<'a, Vec<Wrapped>>;
    /// In the order given. The outer error: the source didn't answer. An
    /// inner one: this key is damaged, or another account's.
    fn unwrap<'a>(&'a self, keys: &'a [(i64, Wrapped)]) -> Answer<'a, Vec<Result<DataKey>>>;
}

/// What a wrapped key belongs to, as associated data.
fn aad(user_id: i64) -> Vec<u8> {
    format!("engine_user_keys.wrapped:{user_id}").into_bytes()
}

// ----- the site key --------------------------------------------------------------

struct Kek {
    key: [u8; 32],
    id: String,
}

impl Kek {
    fn new(key: [u8; 32]) -> Kek {
        use hmac::{Hmac, Mac};
        let mut mac = <Hmac<sha2::Sha256> as Mac>::new_from_slice(&key).expect("any key length");
        mac.update(ID_LABEL);
        let tag = mac.finalize().into_bytes();
        let hex: String = tag[..8].iter().map(|b| format!("{b:02x}")).collect();
        Kek {
            key,
            id: format!("local:{hex}"),
        }
    }
}

/// The key-encryption key derived from the site key, and from the previous
/// site key while one is set.
pub struct LocalKey {
    current: Kek,
    previous: Option<Kek>,
}

impl LocalKey {
    pub fn new(site_key: &SiteKey) -> LocalKey {
        LocalKey {
            current: Kek::new(site_key.derive(KEK_LABEL)),
            previous: site_key.derive_previous(KEK_LABEL).map(Kek::new),
        }
    }

    fn kek(&self, id: &str) -> Option<&Kek> {
        std::iter::once(&self.current)
            .chain(&self.previous)
            .find(|k| k.id == id)
    }

    fn unwrap_one(&self, user_id: i64, w: &Wrapped) -> Result<DataKey> {
        let kek = self.kek(&w.key_id).context("no key for this id")?;
        let sealed = STANDARD_NO_PAD
            .decode(&w.wrapped)
            .context("the stored data key is not base64")?;
        let plain = open_raw(&kek.key, &aad(user_id), &sealed)
            .context("the stored data key was changed, or is another account's")?;
        DataKey::from_bytes(&plain)
    }
}

impl KeySource for LocalKey {
    fn describe(&self) -> String {
        "the site key".into()
    }

    fn reads(&self, key_id: &str) -> bool {
        self.kek(key_id).is_some()
    }

    fn current(&self) -> Answer<'_, String> {
        Box::pin(async { Ok(self.current.id.clone()) })
    }

    fn wrap<'a>(&'a self, keys: &'a [(i64, DataKey)]) -> Answer<'a, Vec<Wrapped>> {
        Box::pin(async move {
            keys.iter()
                .map(|(user, k)| {
                    let sealed = seal_raw(&self.current.key, &aad(*user), &k.0)?;
                    Ok(Wrapped {
                        key_id: self.current.id.clone(),
                        wrapped: STANDARD_NO_PAD.encode(sealed),
                    })
                })
                .collect()
        })
    }

    fn unwrap<'a>(&'a self, keys: &'a [(i64, Wrapped)]) -> Answer<'a, Vec<Result<DataKey>>> {
        Box::pin(async move { Ok(keys.iter().map(|(u, w)| self.unwrap_one(*u, w)).collect()) })
    }
}

// ----- an external key service -----------------------------------------------------

/// `[auth.key_service]`: a transit engine (HashiCorp Vault, OpenBao).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyServiceConfig {
    /// `https://vault.example.org:8200`. Plain http only on this machine.
    pub url: String,
    /// The transit key's name.
    pub key: String,
    /// Where the transit engine is mounted.
    #[serde(default = "default_mount")]
    pub mount: String,
    /// A file with the token, read again for every request, so an agent can
    /// renew it. [`TOKEN_ENV`] wins.
    #[serde(default)]
    pub token_file: Option<String>,
    /// The PEM certificate of a private authority that signed the service's
    /// certificate.
    #[serde(default)]
    pub ca_file: Option<String>,
    /// Moving away from the service: still unwrap with it, wrap with the
    /// site key.
    #[serde(default)]
    pub retiring: bool,
}

fn default_mount() -> String {
    "transit".into()
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const TIMEOUT: Duration = Duration::from_secs(5);
/// After a failure to reach the service, how long requests fail at once
/// instead of each waiting for [`TIMEOUT`].
const REST: Duration = Duration::from_secs(5);
/// How long an unwrapped key is kept, so not every use asks the service. A
/// token or key withdrawn there takes effect here after this time.
const KEEP: Duration = Duration::from_secs(300);
/// Unwrapped keys kept at once (about 200 bytes each).
const KEEP_MAX: usize = 2048;
const MAX_BODY: usize = 4 * 1024 * 1024;

/// [`KeyServiceConfig`]'s client.
pub struct Transit {
    cfg: KeyServiceConfig,
    /// `transit:<mount>/<key>:`, followed by the key's version there.
    prefix: String,
    http: reqwest::Client,
    /// Unwrapped keys by account and stored text. A changed row is another
    /// text, so an entry is never wrong, only unused.
    kept: Mutex<HashMap<(i64, String), (DataKey, Instant)>>,
    down: Mutex<Option<(Instant, String)>>,
}

impl Transit {
    pub fn new(cfg: &KeyServiceConfig) -> Result<Transit> {
        let mut cfg = cfg.clone();
        cfg.url = cfg.url.trim_end_matches('/').to_string();
        let url = reqwest::Url::parse(&cfg.url).context("[auth.key_service] url")?;
        let loopback = match url.host_str() {
            Some("localhost") => true,
            Some(h) => h
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback()),
            None => false,
        };
        if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
            bail!("[auth.key_service] url must be https:// (http:// only on this machine)");
        }
        if !url.username().is_empty() || url.password().is_some() || url.query().is_some() {
            bail!("[auth.key_service] url holds only the address: the token goes in {TOKEN_ENV}");
        }
        let plain = |s: &str, slash: bool| {
            !s.is_empty()
                && !s.starts_with(['/', '.'])
                && !s.ends_with('/')
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c) || (slash && c == '/'))
        };
        if !plain(&cfg.key, false) || !plain(&cfg.mount, true) || cfg.mount.contains("..") {
            bail!("[auth.key_service] key and mount are names of letters, digits, `_`, `-`, `.`");
        }
        let mut http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TIMEOUT)
            .user_agent("hammerwright");
        if let Some(p) = &cfg.ca_file {
            let pem = std::fs::read(p)
                .with_context(|| format!("[auth.key_service] ca_file: reading {p}"))?;
            let ca = reqwest::Certificate::from_pem(&pem)
                .with_context(|| format!("[auth.key_service] ca_file {p}"))?;
            http = http.add_root_certificate(ca);
        }
        Ok(Transit {
            prefix: format!("transit:{}/{}:", cfg.mount, cfg.key),
            http: http.build().context("[auth.key_service]")?,
            cfg,
            kept: Mutex::default(),
            down: Mutex::default(),
        })
    }

    /// The token, checked at start too: a missing one is a mistake in the
    /// set-up, not an outage.
    fn token(&self) -> Result<String> {
        let (t, _) = secret_text(
            &|k| std::env::var(k).ok(),
            TOKEN_ENV,
            "key_service.token_file",
            self.cfg.token_file.as_deref(),
        )?
        .with_context(|| {
            format!(
                "the key service needs a token: set {TOKEN_ENV} or [auth.key_service] token_file"
            )
        })?;
        Ok(t.trim().to_string())
    }

    /// `op` on a batch: one result per item. Messages carry the service's
    /// own error texts, never what was sent.
    async fn batch(&self, op: &str, items: Vec<Json>) -> Result<Vec<Json>> {
        let at = format!("the key service at {}", self.cfg.url);
        let resting = {
            let mut down = self.down.lock().unwrap_or_else(|p| p.into_inner());
            if down.as_ref().is_some_and(|(t, _)| t.elapsed() >= REST) {
                *down = None;
            }
            down.as_ref().map(|(_, e)| e.clone())
        };
        if let Some(e) = resting {
            bail!("{at} can't be reached: {e}");
        }
        let sent = items.len();
        let req = self
            .http
            .post(format!(
                "{}/v1/{}/{op}/{}",
                self.cfg.url, self.cfg.mount, self.cfg.key
            ))
            .header("X-Vault-Token", self.token()?)
            .header("X-Vault-Request", "true")
            .header("content-type", "application/json")
            .body(json!({ "batch_input": items }).to_string());
        let answer = async {
            let mut resp = req.send().await?;
            let status = resp.status();
            let mut body = Vec::new();
            while let Some(c) = resp.chunk().await? {
                body.extend_from_slice(&c);
                if body.len() > MAX_BODY {
                    break;
                }
            }
            Ok::<_, reqwest::Error>((status, body))
        };
        let (status, body) = match answer.await {
            Ok(a) => a,
            Err(e) => {
                let why = reason(&e);
                *self.down.lock().unwrap_or_else(|p| p.into_inner()) =
                    Some((Instant::now(), why.clone()));
                bail!("{at} can't be reached: {why}");
            }
        };
        let body: Json = serde_json::from_slice(&body).unwrap_or_default();
        // A batch with one bad item answers 400 and still has its results.
        if let Some(r) = body["data"]["batch_results"].as_array()
            && r.len() == sent
        {
            return Ok(r.clone());
        }
        let said: Vec<&str> = body["errors"]
            .as_array()
            .map(|e| e.iter().filter_map(Json::as_str).collect())
            .unwrap_or_default();
        let said: String = said.join("; ").chars().take(300).collect();
        bail!(
            "{at} refused to {op} with the key {}: status {}{}{said}",
            self.cfg.key,
            status.as_u16(),
            if said.is_empty() { "" } else { ", " },
        )
    }

    fn kept(&self, user: i64, w: &Wrapped) -> Option<DataKey> {
        let kept = self.kept.lock().unwrap_or_else(|p| p.into_inner());
        kept.get(&(user, w.wrapped.clone()))
            .filter(|(_, at)| at.elapsed() < KEEP)
            .map(|(k, _)| k.clone())
    }

    fn keep(&self, user: i64, w: &str, key: &DataKey) {
        let mut kept = self.kept.lock().unwrap_or_else(|p| p.into_inner());
        if kept.len() >= KEEP_MAX {
            kept.retain(|_, (_, at)| at.elapsed() < KEEP);
            if kept.len() >= KEEP_MAX {
                kept.clear();
            }
        }
        kept.insert((user, w.to_string()), (key.clone(), Instant::now()));
    }
}

/// Why a request failed, without the URL (the caller names it).
fn reason(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return format!("no answer within {} s", TIMEOUT.as_secs());
    }
    let mut last: &dyn std::error::Error = e;
    while let Some(s) = last.source() {
        last = s;
    }
    last.to_string()
}

fn item_error(r: &Json) -> Option<String> {
    r["error"]
        .as_str()
        .filter(|e| !e.is_empty())
        .map(|e| e.chars().take(300).collect())
}

impl KeySource for Transit {
    fn describe(&self) -> String {
        format!(
            "the key service at {} ({}/{})",
            self.cfg.url, self.cfg.mount, self.cfg.key
        )
    }

    fn reads(&self, key_id: &str) -> bool {
        key_id.starts_with(&self.prefix)
    }

    /// Wraps a throw-away key: needs no right beyond the two in use.
    fn current(&self) -> Answer<'_, String> {
        Box::pin(async {
            let probe = [(0, DataKey::random()?)];
            let w = self.wrap(&probe).await?;
            Ok(w.into_iter().next().context("no answer")?.key_id)
        })
    }

    fn wrap<'a>(&'a self, keys: &'a [(i64, DataKey)]) -> Answer<'a, Vec<Wrapped>> {
        Box::pin(async move {
            if keys.is_empty() {
                return Ok(Vec::new());
            }
            let items = keys
                .iter()
                .map(|(user, k)| {
                    json!({
                        "plaintext": STANDARD.encode(k.0),
                        "associated_data": STANDARD.encode(aad(*user)),
                    })
                })
                .collect();
            let mut out = Vec::with_capacity(keys.len());
            for (r, (user, key)) in self.batch("encrypt", items).await?.iter().zip(keys) {
                if let Some(e) = item_error(r) {
                    bail!("the key service refused to wrap a data key: {e}");
                }
                let wrapped = r["ciphertext"].as_str().unwrap_or_default();
                // `vault:v3:...`: the version of the key there.
                let version = wrapped
                    .strip_prefix("vault:")
                    .and_then(|s| s.split_once(':'))
                    .map(|(v, _)| v)
                    .filter(|v| v.starts_with('v') && v.len() < 12)
                    .context("the key service's answer has no ciphertext")?;
                self.keep(*user, wrapped, key);
                out.push(Wrapped {
                    key_id: format!("{}{version}", self.prefix),
                    wrapped: wrapped.to_string(),
                });
            }
            Ok(out)
        })
    }

    fn unwrap<'a>(&'a self, keys: &'a [(i64, Wrapped)]) -> Answer<'a, Vec<Result<DataKey>>> {
        Box::pin(async move {
            let mut out: Vec<Option<Result<DataKey>>> =
                keys.iter().map(|(u, w)| self.kept(*u, w).map(Ok)).collect();
            let ask: Vec<usize> = (0..keys.len()).filter(|i| out[*i].is_none()).collect();
            if !ask.is_empty() {
                let items = ask
                    .iter()
                    .map(|i| {
                        json!({
                            "ciphertext": keys[*i].1.wrapped,
                            "associated_data": STANDARD.encode(aad(keys[*i].0)),
                        })
                    })
                    .collect();
                for (i, r) in ask.iter().zip(self.batch("decrypt", items).await?) {
                    let (user, w) = &keys[*i];
                    out[*i] = Some(match item_error(&r) {
                        Some(e) => Err(anyhow::anyhow!("the key service can't unwrap it: {e}")),
                        None => STANDARD
                            .decode(r["plaintext"].as_str().unwrap_or_default())
                            .context("the key service's answer is not base64")
                            .and_then(|b| DataKey::from_bytes(&b))
                            .inspect(|k| self.keep(*user, &w.wrapped, k)),
                    });
                }
            }
            Ok(out.into_iter().flatten().collect())
        })
    }
}

// ----- the site's sources -------------------------------------------------------------

/// The source that wraps, and all that unwrap.
pub struct Keyring {
    write: Arc<dyn KeySource>,
    read: Vec<Arc<dyn KeySource>>,
}

impl std::fmt::Debug for Keyring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Keyring({})", self.write.describe())
    }
}

impl Keyring {
    /// The key service when one is set, else the site key. `None` with
    /// neither: account fields stay plain. Contacts nothing.
    pub fn new(
        site_key: Option<&SiteKey>,
        service: Option<&KeyServiceConfig>,
    ) -> Result<Option<Keyring>> {
        let local = site_key.map(|k| Arc::new(LocalKey::new(k)) as Arc<dyn KeySource>);
        let Some(cfg) = service else {
            return Ok(local.map(|l| Keyring {
                write: l.clone(),
                read: vec![l],
            }));
        };
        let transit = Transit::new(cfg)?;
        transit.token()?;
        let transit: Arc<dyn KeySource> = Arc::new(transit);
        let write = match (cfg.retiring, &local) {
            (false, _) => transit.clone(),
            (true, Some(l)) => l.clone(),
            (true, None) => bail!(
                "[auth.key_service] retiring = true needs the site key ({}) to take over",
                crate::sitekey::KEY_ENV
            ),
        };
        Ok(Some(Keyring {
            write,
            read: std::iter::once(transit).chain(local).collect(),
        }))
    }

    /// From sources already made (tests).
    pub fn from_sources(write: Arc<dyn KeySource>, others: Vec<Arc<dyn KeySource>>) -> Keyring {
        Keyring {
            read: std::iter::once(write.clone()).chain(others).collect(),
            write,
        }
    }

    /// The source new data keys are wrapped by.
    pub fn writer(&self) -> &dyn KeySource {
        &*self.write
    }

    /// Whether a source is set that unwraps what `key_id` names.
    pub fn reads(&self, key_id: &str) -> bool {
        self.read.iter().any(|s| s.reads(key_id))
    }

    /// Unwrap keys of any source, in the order given (errors as in
    /// [`KeySource::unwrap`]).
    pub async fn unwrap(&self, keys: &[(i64, Wrapped)]) -> Result<Vec<Result<DataKey>>> {
        let mut out: Vec<Option<Result<DataKey>>> = keys.iter().map(|_| None).collect();
        for s in &self.read {
            let mine: Vec<usize> = (0..keys.len())
                .filter(|i| out[*i].is_none() && s.reads(&keys[*i].1.key_id))
                .collect();
            if mine.is_empty() {
                continue;
            }
            let ask: Vec<(i64, Wrapped)> = mine.iter().map(|i| keys[*i].clone()).collect();
            for (i, k) in mine.into_iter().zip(s.unwrap(&ask).await?) {
                out[i] = Some(k);
            }
        }
        Ok(out
            .into_iter()
            .zip(keys)
            .map(|(k, (user, w))| {
                k.unwrap_or_else(|| {
                    Err(anyhow::anyhow!(
                        "wrapped by {}, which this process has no key for (was the site key \
                         changed? set the old one as {} and run `engine keys rotate`)",
                        w.key_id,
                        crate::sitekey::PREVIOUS_ENV
                    ))
                })
                .with_context(|| format!("the data key of account {user}"))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site_key(t: &str) -> SiteKey {
        SiteKey::from_text(t).unwrap()
    }

    #[tokio::test]
    async fn a_local_key_wraps_for_one_account() {
        let site = site_key("0123456789abcdef0123456789abcdef-test");
        let k = LocalKey::new(&site);
        assert_ne!(site.derive(KEK_LABEL), site.derive(ID_LABEL));
        let dek = DataKey::random().unwrap();
        let w = k.wrap(&[(7, dek.clone())]).await.unwrap().remove(0);
        assert_eq!(w.key_id, k.current().await.unwrap());
        let mut bad = w.clone();
        let c = if bad.wrapped.starts_with('A') {
            "B"
        } else {
            "A"
        };
        bad.wrapped.replace_range(0..1, c);
        let r = k
            .unwrap(&[(7, w.clone()), (8, w.clone()), (7, bad)])
            .await
            .unwrap();
        assert_eq!(r[0].as_ref().unwrap(), &dek);
        assert!(r[1].is_err(), "another account's");
        assert!(r[2].is_err(), "changed");
        assert!(!format!("{dek:?}").contains("["));

        // Another site key: not readable, and named as such; as the
        // previous one it still unwraps.
        let new = site_key("another key that is long enough!!!!");
        let ring = Keyring::new(Some(&new), None).unwrap().unwrap();
        let e = ring.unwrap(&[(7, w.clone())]).await.unwrap().remove(0);
        let e = format!("{:#}", e.unwrap_err());
        assert!(e.contains("account 7") && e.contains("PREVIOUS"), "{e}");
        let both = new.with_previous(&site);
        let ring = Keyring::new(Some(&both), None).unwrap().unwrap();
        assert_eq!(
            ring.unwrap(&[(7, w)]).await.unwrap().remove(0).unwrap(),
            dek
        );
    }

    #[test]
    fn a_key_service_needs_https_and_plain_names() {
        let cfg = |url: &str, key: &str| KeyServiceConfig {
            url: url.into(),
            key: key.into(),
            mount: default_mount(),
            token_file: None,
            ca_file: None,
            retiring: false,
        };
        assert!(Transit::new(&cfg("https://vault.example.org:8200/", "site")).is_ok());
        assert!(Transit::new(&cfg("http://127.0.0.1:8200", "site")).is_ok());
        assert!(Transit::new(&cfg("http://[::1]:8200", "site")).is_ok());
        for (url, key) in [
            ("http://vault.example.org", "site"),
            ("http://127.0.0.1.example.org", "site"),
            ("https://user:pw@vault.example.org", "site"),
            ("ftp://127.0.0.1", "site"),
            ("https://vault.example.org", "a/b"),
            ("https://vault.example.org", "../keys"),
            ("https://vault.example.org", ""),
        ] {
            assert!(Transit::new(&cfg(url, key)).is_err(), "{url} {key}");
        }
    }
}
