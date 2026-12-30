//! Federations' metadata: fetched by a background job, checked by
//! [`super::metadata`], and kept in the users database, where a sign-in
//! finds the one entity it is about. A copy counts until the metadata says
//! it ends, however long the federation can't be reached; after that nobody
//! signs in through it.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use axum::body::Bytes;
use engine_db::{Timestamp, Tx};
use ring::digest;
use tokio::sync::mpsc;

use super::cert::Key;
use super::metadata::{Entity, Found, Wanted, find};
use super::{FederationConfig, ProviderConfig, Subject, sql};
use crate::Auth;

/// The job that fetches metadata; its payload is `{"federations": [name]}`.
pub const JOB: &str = "engine.saml_metadata";

/// The longest document read (eduGAIN's was about 100 MB in 2026).
const MAX_DOCUMENT: u64 = 512 * 1024 * 1024;
/// How long one document may take, to fetch and to read.
const DOCUMENT_TIME: Duration = Duration::from_secs(300);
/// How long one MDQ answer may take.
const ENTITY_TIME: Duration = Duration::from_secs(20);
/// MDQ failures in a row after which the service is taken to be down.
const MDQ_FAILURES: usize = 3;
/// Expired rows stay this long, so that the log can say what happened.
const KEEP_EXPIRED_DAYS: i64 = 30;
/// Entities written in one statement.
const BATCH: usize = 500;
/// How many the chooser shows at once.
pub const CHOICES: usize = 20;

/// The identity provider of one sign-in, from `[[auth.saml]]` or a
/// federation.
#[derive(Debug, Clone)]
pub struct Idp {
    /// Its settings' `name`: the provider's or the federation's.
    pub provider: String,
    /// What people are told it is called.
    pub label: String,
    pub entity_id: String,
    pub sso_url: String,
    pub keys: Vec<Key>,
    pub email_attribute: String,
    pub name_attribute: String,
    /// Never for a federation: any member could name any group.
    pub groups_attribute: Option<String>,
    pub subject: Subject,
    pub scopes: Vec<String>,
    /// Its addresses count only in its scopes.
    pub scoped_email: bool,
}

impl From<&ProviderConfig> for Idp {
    fn from(p: &ProviderConfig) -> Idp {
        Idp {
            provider: p.name.clone(),
            label: p.label.clone(),
            entity_id: p.entity_id.clone(),
            sso_url: p.sso_url.clone(),
            keys: p.keys.clone(),
            email_attribute: p.email_attribute.clone(),
            name_attribute: p.name_attribute.clone(),
            groups_attribute: p.groups_attribute.clone(),
            subject: p.subject,
            scopes: p.scopes.clone(),
            scoped_email: false,
        }
    }
}

/// What is known of an entity.
#[derive(Debug, Clone)]
pub enum Known {
    Usable(Box<Idp>),
    /// The text is for the log.
    Expired(String),
    No,
}

/// A line of the chooser.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Choice {
    pub entity_id: String,
    pub name: String,
    pub sso_url: String,
}

#[derive(sqlx::FromRow)]
struct Row {
    feed: String,
    settings: Vec<u8>,
    entity_id: String,
    name: String,
    sso_url: String,
    keys: Vec<String>,
    scopes: Vec<String>,
    expires_at: Timestamp,
    fetched_at: Timestamp,
}

impl FederationConfig {
    /// SHA-256 of what decides which rows there are and who vouched for
    /// them: a certificate taken out of `site.toml` takes the copies it
    /// verified with it.
    fn settings(&self) -> Vec<u8> {
        let keys: Vec<String> = self.keys.iter().map(Key::to_text).collect();
        let all = serde_json::json!([
            self.metadata_file,
            self.metadata_url,
            self.mdq_url,
            keys,
            self.entities,
            self.registration_authorities,
        ]);
        digest::digest(&digest::SHA256, all.to_string().as_bytes())
            .as_ref()
            .to_vec()
    }

    fn wanted(&self) -> Wanted<'_> {
        Wanted {
            entities: &self.entities,
            authorities: &self.registration_authorities,
        }
    }
}

// ----- reading a document ---------------------------------------------------------------

/// Bytes as they come from the network, or what went wrong there.
struct Chunks {
    from: mpsc::Receiver<Result<Bytes, String>>,
    now: Bytes,
}

impl Read for Chunks {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.fill_buf()?.read(buf)?;
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for Chunks {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        while self.now.is_empty() {
            match self.from.blocking_recv() {
                Some(Ok(b)) => self.now = b,
                Some(Err(e)) => return Err(std::io::Error::other(e)),
                None => break,
            }
        }
        Ok(&self.now)
    }

    fn consume(&mut self, n: usize) {
        self.now = self.now.slice(n..);
    }
}

/// A document within its limits of length and time.
struct Bounded<R> {
    inner: R,
    left: u64,
    until: Instant,
}

impl<R: BufRead> Read for Bounded<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.fill_buf()?.read(buf)?;
        self.consume(n);
        Ok(n)
    }
}

impl<R: BufRead> BufRead for Bounded<R> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if Instant::now() > self.until {
            return Err(std::io::Error::other("reading the document took too long"));
        }
        let b = self.inner.fill_buf()?;
        if b.len() as u64 > self.left {
            return Err(std::io::Error::other("the document is too long"));
        }
        Ok(b)
    }

    fn consume(&mut self, n: usize) {
        self.left -= n as u64;
        self.inner.consume(n);
    }
}

/// Read a document on a thread of its own: it is work, not waiting.
async fn read(
    input: impl BufRead + Send + 'static,
    f: FederationConfig,
    max: u64,
) -> anyhow::Result<Found> {
    let input = Bounded {
        inner: input,
        left: max,
        until: Instant::now() + DOCUMENT_TIME,
    };
    tokio::task::spawn_blocking(move || find(input, &f.keys, f.wanted(), Timestamp::now()))
        .await?
        .map_err(anyhow::Error::msg)
}

/// A reqwest error with its causes, without the address (the caller's
/// message has it).
fn why(e: reqwest::Error) -> String {
    let e = e.without_url();
    let mut s = e.to_string();
    let mut next = std::error::Error::source(&e);
    while let Some(c) = next {
        s.push_str(&format!(": {c}"));
        next = c.source();
    }
    s
}

async fn fetch(
    http: &reqwest::Client,
    url: &str,
    time: Duration,
    f: FederationConfig,
    max: u64,
) -> anyhow::Result<Found> {
    let mut resp = http
        .get(url)
        .header("accept", "application/samlmetadata+xml")
        .timeout(time)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!(why(e)))?;
    if resp.status() != reqwest::StatusCode::OK {
        bail!("the answer was {}", resp.status());
    }
    if resp.content_length().is_some_and(|n| n > max) {
        bail!("the document is too long");
    }
    let (tx, from) = mpsc::channel(4);
    let chunks = Chunks {
        from,
        now: Bytes::new(),
    };
    let feed = async move {
        loop {
            let next = match resp.chunk().await {
                Ok(Some(b)) => Ok(b),
                Ok(None) => break,
                Err(e) => Err(why(e)),
            };
            let end = next.is_err();
            // The reader stops at the first thing wrong.
            if tx.send(next).await.is_err() || end {
                break;
            }
        }
    };
    let (found, ()) = tokio::join!(read(chunks, f, max), feed);
    found
}

/// The address of one entity at an MDQ service.
fn mdq_address(base: &str, entity_id: &str) -> String {
    let id = crate::web::url_encode(entity_id).replace('/', "%2F");
    format!("{}/entities/{id}", base.trim_end_matches('/'))
}

/// What a refresh got.
struct Fetched {
    entities: Vec<Entity>,
    /// All the federation has, not only what could be got.
    complete: bool,
    problems: Vec<String>,
}

async fn everything(f: &FederationConfig, site: &Path) -> anyhow::Result<Fetched> {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .user_agent("hammerwright")
        .build()?;
    if let Some(base) = &f.mdq_url {
        let mut all = Fetched {
            entities: Vec::new(),
            complete: false,
            problems: Vec::new(),
        };
        let mut failed = 0;
        for id in &f.entities {
            let mut one = f.clone();
            one.entities = vec![id.clone()];
            // One entity is one part, with the limits of a whole document.
            let max = super::xml::MAX_BYTES as u64;
            match fetch(&http, &mdq_address(base, id), ENTITY_TIME, one, max).await {
                Ok(found) => {
                    failed = 0;
                    if found.entities.is_empty() && found.unusable.is_empty() {
                        all.problems
                            .push(format!("{id}: the answer is of another entity"));
                    }
                    all.entities.extend(found.entities);
                    all.problems.extend(found.unusable);
                }
                Err(e) => {
                    failed += 1;
                    all.problems.push(format!("{id}: {e:#}"));
                    if failed == MDQ_FAILURES {
                        break;
                    }
                }
            }
        }
        return Ok(all);
    }
    let found = match (&f.metadata_url, &f.metadata_file) {
        (Some(url), _) => fetch(&http, url, DOCUMENT_TIME, f.clone(), MAX_DOCUMENT).await?,
        (None, Some(file)) => {
            let file = site.join(file);
            let open = std::fs::File::open(&file)
                .with_context(|| format!("opening {}", file.display()))?;
            read(BufReader::new(open), f.clone(), MAX_DOCUMENT).await?
        }
        (None, None) => bail!("no metadata is configured"),
    };
    let mut problems = found.unusable;
    for id in &f.entities {
        let seen = found.entities.iter().any(|e| &e.entity_id == id)
            || problems.iter().any(|p| p.starts_with(&format!("{id}: ")));
        if !seen {
            problems.push(format!("{id}: not in the metadata"));
        }
    }
    Ok(Fetched {
        entities: found.entities,
        complete: true,
        problems,
    })
}

impl Auth {
    /// Fetch, check and keep a federation's metadata. An error leaves the
    /// last good copy as it was.
    pub async fn saml_refresh(&self, name: &str, site: &Path) -> anyhow::Result<()> {
        let Some(f) = self.saml_federations().iter().find(|f| f.name == name) else {
            // A job from before the settings changed.
            return Ok(());
        };
        let got = everything(f, site)
            .await
            .with_context(|| format!("the metadata of the SAML federation `{name}`"))?;
        for p in got.problems.iter().take(20) {
            eprintln!("saml: {name}: not usable: {p}");
        }
        if got.entities.is_empty() {
            bail!(
                "the metadata of the SAML federation `{name}` has none of the identity providers \
                 this site allows that it can use{}",
                got.problems
                    .first()
                    .map_or(String::new(), |p| format!(" ({p})"))
            );
        }
        let (now, settings) = (Timestamp::now(), f.settings());
        let mut tx = self.db().begin().await?;
        for batch in got.entities.chunks(BATCH) {
            let rows: Vec<serde_json::Value> = batch
                .iter()
                .map(|e| {
                    serde_json::json!({
                        "entity_id": e.entity_id,
                        "name": e.name,
                        "search": e.search,
                        "listed": e.listed,
                        "sso_url": e.sso_url,
                        "keys": e.keys.iter().map(Key::to_text).collect::<Vec<_>>(),
                        "scopes": e.scopes,
                        "expires": e.until.unix(),
                    })
                })
                .collect();
            sql::STORE_ENTITIES
                .bind(name)
                .bind(settings.clone())
                .bind(now)
                .bind(serde_json::Value::from(rows))
                .execute(&mut tx)
                .await?;
        }
        if got.complete {
            sql::DROP_GONE.bind(name).bind(now).execute(&mut tx).await?;
        }
        sql::DROP_STALE
            .bind(name)
            .bind(settings)
            .bind(now.minus_days(KEEP_EXPIRED_DAYS))
            .execute(&mut tx)
            .await?;
        sql::DROP_FEEDS
            .bind(self.feed_names())
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        println!(
            "saml: {name}: {} identity provider(s) from its metadata",
            got.entities.len()
        );
        // Part of an MDQ service's answers failed: what came is kept, and
        // the job tries again.
        if !got.complete && !got.problems.is_empty() {
            bail!(
                "the metadata of the SAML federation `{name}`: {} of {} lookups failed ({})",
                f.entities.len() - got.entities.len(),
                f.entities.len(),
                got.problems[0]
            );
        }
        Ok(())
    }

    fn feed_names(&self) -> Vec<String> {
        let all = self.saml_federations().iter();
        all.map(|f| f.name.clone()).collect()
    }

    /// The federations with no usable copy: new, changed or expired.
    pub async fn saml_unfetched(&self) -> anyhow::Result<Vec<String>> {
        let mut out = Vec::new();
        for f in self.saml_federations() {
            if self.saml_feed_state(f).await?.0 == 0 {
                out.push(f.name.clone());
            }
        }
        Ok(out)
    }

    /// How many entities are usable, and in words for the log why there are
    /// none.
    pub(crate) async fn saml_feed_state(
        &self,
        f: &FederationConfig,
    ) -> anyhow::Result<(i64, String)> {
        let row: (i64, Option<Timestamp>, Option<Timestamp>) = sql::FEED_STATE
            .bind(f.name.as_str())
            .bind(f.settings())
            .bind(Timestamp::now())
            .fetch_one(self.db())
            .await?;
        let see = "`engine jobs list` shows why engine.saml_metadata fails";
        let text = match (row.1, row.2) {
            (Some(at), Some(end)) => format!(
                "its metadata, last fetched {}, ended {} or is from other settings; {see}",
                at.iso(),
                end.iso()
            ),
            _ => format!("its metadata was never fetched; {see}"),
        };
        Ok((row.0, text))
    }

    fn known(&self, row: Option<Row>) -> Known {
        let Some(r) = row else { return Known::No };
        let Some(f) = self.saml_federations().iter().find(|f| f.name == r.feed) else {
            return Known::No;
        };
        if f.settings() != r.settings {
            return Known::No;
        }
        if r.expires_at <= Timestamp::now() {
            return Known::Expired(format!(
                "{}: the metadata of {} ended {} and was last fetched {}; `engine jobs list` \
                 shows why engine.saml_metadata fails",
                f.name,
                r.entity_id,
                r.expires_at.iso(),
                r.fetched_at.iso()
            ));
        }
        Known::Usable(Box::new(Idp {
            provider: r.feed,
            label: r.name,
            entity_id: r.entity_id,
            sso_url: r.sso_url,
            keys: r.keys.iter().filter_map(|k| Key::from_text(k)).collect(),
            email_attribute: f.email_attribute.clone(),
            name_attribute: f.name_attribute.clone(),
            groups_attribute: None,
            subject: f.subject,
            scopes: r.scopes,
            scoped_email: true,
        }))
    }

    /// The entity `entity_id` of the federation `f`.
    pub async fn saml_entity(
        &self,
        f: &FederationConfig,
        entity_id: &str,
    ) -> anyhow::Result<Known> {
        let row = sql::ENTITY
            .bind(f.name.as_str())
            .bind(entity_id)
            .fetch_optional(self.db())
            .await?;
        Ok(self.known(row))
    }

    /// Whose keys an answer is checked with. `issuer` and `request_id` are
    /// what it claims. An entity can be configured by itself and be in
    /// federations: the one that was asked is taken.
    pub(crate) async fn saml_issuer(
        &self,
        issuer: &str,
        request_id: Option<&str>,
    ) -> anyhow::Result<Known> {
        let single = self.saml_providers().iter().find(|p| p.entity_id == issuer);
        let single = single.map(|p| Known::Usable(Box::new(p.into())));
        if self.saml_federations().is_empty() {
            return Ok(single.unwrap_or(Known::No));
        }
        let asked = match request_id {
            Some(id) => self.saml_asked(id).await?.unwrap_or_default(),
            None => String::new(),
        };
        let federated = self.saml_federations().iter().any(|f| f.name == asked);
        if let Some(p) = single
            && !federated
        {
            return Ok(p);
        }
        let row = sql::ENTITY_ANYWHERE
            .bind(issuer)
            .bind(asked)
            .fetch_optional(self.db())
            .await?;
        Ok(self.known(row))
    }

    /// The chooser's entities for the words of `q`, at most [`CHOICES`] and
    /// one, which says that there are more.
    pub(crate) async fn saml_choices(
        &self,
        f: &FederationConfig,
        q: &str,
    ) -> anyhow::Result<Vec<Choice>> {
        let q: String = q.chars().take(200).collect::<String>().to_lowercase();
        let words: Vec<String> = q.split_whitespace().take(8).map(str::to_string).collect();
        Ok(sql::CHOOSE
            .bind(f.name.as_str())
            .bind(f.settings())
            .bind(Timestamp::now())
            .bind(words)
            .bind(CHOICES as i64 + 1)
            .fetch_all(self.db())
            .await?)
    }

    /// How many of these identity issuers are federations' entities that
    /// can still sign someone in.
    pub(crate) async fn usable_federated(
        &self,
        issuers: Vec<String>,
        tx: &mut Tx,
    ) -> anyhow::Result<usize> {
        if issuers.is_empty() || self.saml_federations().is_empty() {
            return Ok(0);
        }
        let n: i64 = sql::USABLE_ISSUERS
            .bind(issuers)
            .bind(self.feed_names())
            .bind(Timestamp::now())
            .scalar(tx)
            .await?;
        Ok(n as usize)
    }

    /// The names of the entities behind these identity issuers.
    pub(crate) async fn federated_names(
        &self,
        issuers: &[String],
    ) -> anyhow::Result<Vec<(String, String)>> {
        let ids: Vec<String> = issuers
            .iter()
            .filter_map(|i| i.strip_prefix("saml:"))
            .map(str::to_string)
            .collect();
        if ids.is_empty() || self.saml_federations().is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<(String, String)> = sql::ENTITY_NAMES
            .bind(ids)
            .bind(self.feed_names())
            .fetch_all(self.db())
            .await?;
        Ok(rows
            .into_iter()
            .map(|(id, name)| (super::identity_issuer(&id), name))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_are_bounded_in_length_and_time() {
        let read = |left, until| {
            let mut out = Vec::new();
            let inner = &b"0123456789"[..];
            let mut b = Bounded { inner, left, until };
            b.read_to_end(&mut out).map(|_| out.len())
        };
        let later = Instant::now() + Duration::from_secs(3600);
        assert_eq!(read(10, later).unwrap(), 10);
        assert!(read(9, later).unwrap_err().to_string().contains("long"));
        let e = read(10, Instant::now() - Duration::from_secs(1)).unwrap_err();
        assert!(e.to_string().contains("too long"), "{e}");
    }

    #[test]
    fn mdq_addresses_escape_the_entity_id() {
        assert_eq!(
            mdq_address("https://mdq.example.org/", "https://idp.example.edu/a?b"),
            "https://mdq.example.org/entities/https%3A%2F%2Fidp.example.edu%2Fa%3Fb"
        );
    }
}
