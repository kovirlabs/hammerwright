//! Hammerwright's `search` feature: full-text search over published content.
//!
//! A generated `tsvector` (title weighted above body) with a GIN index,
//! queried with `websearch_to_tsquery` (quotes, `or`, `-word` work as
//! people expect), ranked by `ts_rank`; snippets are cut in the engine
//! (`snippet`) or by `ts_headline`. `[search] language` picks the text
//! search configuration (`english` by default; `simple` for no stemming, or
//! any installed one).
//!
//! The index holds one document per *published* item: its title, its text
//! (text and Markdown fields as plain text, text inside blocks, term names)
//! and its URL. `engine serve` keeps it in step from the same change feed
//! that drives publishing; `engine build` and `engine search reindex`
//! rebuild it whole.
//!
//! `[search]` can name facets to filter by (`facets`), synonyms applied to
//! the query (`synonyms`) and what makes a result rank higher
//! ([`Relevance`]). A site that sets none of them runs the same statements
//! as one from before they existed.
//!
//! Templates get `search(q, type=none, limit=10, page=1, filters=none)` and the
//! components `search_box` and `search_results`, which work without
//! JavaScript on a `request` route (`/search/?q=...`). Static sites use
//! Pagefind instead (`[search] pagefind = true`, run by `engine build`; see
//! the docs).

pub mod ext;
pub mod facets;
pub mod snippet;
pub mod sql;
pub mod synonyms;
pub mod typos;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anyhow::{Result, bail};
use engine_content::ContentSite;
use engine_content::store::{Item, ListQuery, Status};
use engine_content::types::{FieldKind, TypeDef};
use engine_db::{Db, Migration, Timestamp};
use serde::{Deserialize, Serialize};

pub use ext::SearchExtension;
pub use facets::{Facet, FacetValue};

/// The `search` feature's schema.
pub fn migrations() -> Vec<Migration> {
    vec![
        Migration::new(
            "search/0001_search",
            include_str!("../migrations/postgres/0001_search.sql"),
        ),
        Migration::new(
            "search/0002_unlogged",
            include_str!("../migrations/postgres/0002_unlogged.sql"),
        ),
        Migration::new(
            "search/0003_tsv_inline",
            include_str!("../migrations/postgres/0003_tsv_inline.sql"),
        ),
        Migration::new(
            "search/0004_locale",
            include_str!("../migrations/postgres/0004_locale.sql"),
        ),
        Migration::new(
            "search/0005_facets",
            include_str!("../migrations/postgres/0005_facets.sql"),
        ),
        Migration::new(
            "search/0006_words",
            include_str!("../migrations/postgres/0006_words.sql"),
        ),
    ]
}

fn d_language() -> String {
    "english".into()
}
fn d_typos() -> bool {
    true
}
fn d_path() -> String {
    "/search/".into()
}

/// `[search]` settings.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchConfig {
    /// PostgreSQL text search configuration.
    #[serde(default = "d_language")]
    pub language: String,
    /// The site's search page, where `search_box` sends queries.
    #[serde(default = "d_path")]
    pub path: String,
    /// Types to leave out of the index.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Static sites: run Pagefind after `engine build` (handled by the
    /// build command, accepted here so one `[search]` serves both).
    #[serde(default)]
    pub pagefind: bool,
    /// A multilingual site: the text search configuration of a language
    /// (`pl = "simple"`), when not the one the engine picks
    /// ([`config_for`]).
    #[serde(default)]
    pub languages: BTreeMap<String, String>,
    /// What visitors can filter the results by: names of vocabularies and
    /// of choice (`select`) fields, at most [`facets::MAX_FACETS`].
    #[serde(default)]
    pub facets: Vec<String>,
    /// Synonyms by language (`en = ["sofa, couch", "laptop => notebook"]`;
    /// see [`synonyms`]).
    #[serde(default)]
    pub synonyms: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub relevance: Relevance,
    /// Correct the words of a query that finds nothing (see [`typos`]).
    /// Turning it on needs a reindex: no words are kept while it is off.
    #[serde(default = "d_typos")]
    pub typos: bool,
}

/// `[search.relevance]`: what makes a result rank higher. The defaults are
/// `ts_rank`'s own weights and nothing else.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Relevance {
    /// Weight of a match in the title and in the text, 0 to 1.
    pub title: f64,
    pub body: f64,
    /// The rank of a type's items is multiplied by this (0.1 to 10).
    pub types: BTreeMap<String, f64>,
    /// How much a brand new item gains: 0 (off) to 10; 1 doubles its rank.
    pub newer: f64,
    /// Days after which that gain has halved.
    pub newer_half_life: i64,
}

impl Default for Relevance {
    fn default() -> Self {
        Relevance {
            title: 1.0,
            body: 0.4,
            types: BTreeMap::new(),
            newer: 0.0,
            newer_half_life: 180,
        }
    }
}

impl Relevance {
    fn check(&self) -> Result<()> {
        // `contains` is false for NaN too.
        if !(0.0..=1.0).contains(&self.title)
            || !(0.0..=1.0).contains(&self.body)
            || self.title + self.body == 0.0
        {
            bail!("[search.relevance] title and body are weights from 0 to 1, not both 0");
        }
        if let Some((t, _)) = self.types.iter().find(|(_, f)| !(0.1..=10.0).contains(*f)) {
            bail!("[search.relevance] types: the factor of `{t}` must be from 0.1 to 10");
        }
        if !(0.0..=10.0).contains(&self.newer) {
            bail!("[search.relevance] newer must be from 0 (off) to 10");
        }
        if !(1..=36500).contains(&self.newer_half_life) {
            bail!("[search.relevance] newer_half_life must be from 1 to 36500 days");
        }
        Ok(())
    }

    /// Whether ranking is anything but PostgreSQL's default.
    fn is_set(&self) -> bool {
        let d = Relevance::default();
        (self.title, self.body, self.newer) != (d.title, d.body, d.newer)
            || self.types.values().any(|f| *f != 1.0)
    }

    /// `ts_rank`'s weights for D, C, B and A (B is the text, A the title;
    /// the index uses no others).
    fn weights(&self) -> Vec<String> {
        vec![
            "0.1".into(),
            "0.2".into(),
            self.body.to_string(),
            self.title.to_string(),
        ]
    }

    /// The boosted types and their factors, as two arrays.
    fn boosts(&self) -> (Vec<String>, Vec<String>) {
        self.types
            .iter()
            .map(|(t, f)| (t.clone(), f.to_string()))
            .unzip()
    }
}

/// PostgreSQL's text search configuration for a language, where it ships
/// one (others, Polish among them, use `simple`: no stemming).
pub fn config_for(tag: &str) -> &'static str {
    match tag.split('-').next().unwrap_or(tag) {
        "ar" => "arabic",
        "hy" => "armenian",
        "eu" => "basque",
        "ca" => "catalan",
        "da" => "danish",
        "nl" => "dutch",
        "en" => "english",
        "fi" => "finnish",
        "fr" => "french",
        "de" => "german",
        "el" => "greek",
        "hi" => "hindi",
        "hu" => "hungarian",
        "id" => "indonesian",
        "ga" => "irish",
        "it" => "italian",
        "lt" => "lithuanian",
        "ne" => "nepali",
        "nb" | "nn" | "no" => "norwegian",
        "pt" => "portuguese",
        "ro" => "romanian",
        "ru" => "russian",
        "sr" => "serbian",
        "es" => "spanish",
        "sv" => "swedish",
        "ta" => "tamil",
        "tr" => "turkish",
        "yi" => "yiddish",
        _ => "simple",
    }
}

fn valid_config_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 40 && n.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

impl Default for SearchConfig {
    fn default() -> Self {
        toml::from_str("").expect("defaults")
    }
}

impl SearchConfig {
    pub fn from_site(section: Option<&toml::Table>) -> Result<Self> {
        let cfg: SearchConfig = match section {
            Some(t) => t
                .clone()
                .try_into()
                .map_err(|e| anyhow::anyhow!("[search]: {e}"))?,
            None => SearchConfig::default(),
        };
        if !valid_config_name(&cfg.language)
            || cfg.languages.values().any(|l| !valid_config_name(l))
        {
            anyhow::bail!(
                "[search] language must be a text search configuration name like `english`"
            );
        }
        let p = &cfg.path;
        if !p.starts_with('/')
            || p.starts_with("//")
            || p.chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
        {
            anyhow::bail!("[search] path must be a path on this site, like `/search/`");
        }
        cfg.relevance.check()?;
        synonyms::check(&cfg.synonyms).map_err(|e| anyhow::anyhow!("[search.synonyms]: {e}"))?;
        Ok(cfg)
    }
}

/// One result.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Hit {
    #[serde(rename = "type")]
    pub content_type: String,
    pub id: i64,
    pub title: String,
    pub url: Option<String>,
    pub published_at: Option<String>,
    /// HTML: the text around the matches, escaped, with `<mark>`s.
    pub snippet: String,
    pub rank: f64,
}

/// A page of results.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Results {
    /// What was searched for: the query as typed, or corrected.
    pub query: String,
    /// What the visitor typed, when that found nothing and `query` is a
    /// correction of it.
    pub typed: Option<String>,
    pub hits: Vec<Hit>,
    pub total: i64,
    pub page: i64,
    pub pages: i64,
    /// The configured facets that have values for this query.
    pub facets: Vec<Facet>,
}

/// A search.
#[derive(Debug, Clone, Default)]
pub struct Request<'a> {
    /// What the visitor typed.
    pub q: &'a str,
    /// Only this content type.
    pub type_name: Option<&'a str>,
    pub limit: i64,
    /// From 1.
    pub page: i64,
    /// The page's language (a multilingual site).
    pub locale: Option<&'a str>,
    /// Names and values from the address. Those that are no configured
    /// facet, or no value of it, are ignored.
    pub filters: &'a [(String, String)],
    /// Search for what was typed and nothing else: no typo is corrected.
    pub exact: bool,
}

/// Why a hit ranks where it does ([`SearchIndex::why`]): its rank is
/// `words * type_boost * newer`.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Why {
    pub content_type: String,
    pub item_id: i64,
    /// `ts_rank` of the document; `title` and `body` are what each alone
    /// would give.
    pub words: f64,
    pub title: f64,
    pub body: f64,
    pub type_boost: f64,
    pub newer: f64,
    /// The query as PostgreSQL ran it, synonyms included.
    pub query: String,
}

/// A row of `sql::PAGE`: `snippet` is the document's text (or, with
/// `PAGE_HEADLINE`, the headline), `total` the number of matches.
#[derive(sqlx::FromRow)]
struct HitRow {
    content_type: String,
    item_id: i64,
    title: String,
    path: Option<String>,
    published_at: Option<Timestamp>,
    snippet: Option<String>,
    rank: f64,
    total: i64,
    lexemes: String,
}

type FacetRow = (String, String, String, i64, bool);

/// A row of `sql::PAGE_TUNED`: no hit on a page without any.
#[derive(sqlx::FromRow)]
struct TunedRow {
    total: i64,
    lexemes: Option<String>,
    facets: Option<sqlx::types::Json<Vec<FacetRow>>>,
    content_type: Option<String>,
    item_id: Option<i64>,
    title: Option<String>,
    path: Option<String>,
    published_at: Option<Timestamp>,
    rank: Option<f64>,
    snippet: Option<String>,
}

/// The published words kept for typo tolerance, and the documents whose
/// words are not (indexed before migration 0006, or with `typos` off).
pub async fn words(db: &Db) -> Result<(i64, i64)> {
    Ok(sql::WORDS.q().fetch_one(db).await?)
}

/// The index of one site.
#[derive(Clone)]
pub struct SearchIndex {
    db: Db,
    site: ContentSite,
    cfg: SearchConfig,
    /// The site's languages, when it has more than one.
    locales: Option<std::sync::Arc<engine_core::i18n::Locales>>,
    facets: Arc<[facets::FacetDef]>,
    /// By language; on a site with one language, its own.
    synonyms: Arc<HashMap<String, synonyms::Synonyms>>,
    /// The text search configurations this PostgreSQL server has (read
    /// once, by the first rebuild).
    installed: std::sync::Arc<std::sync::OnceLock<std::collections::HashSet<String>>>,
}

impl SearchIndex {
    /// Fails when the settings name a type, facet or language the site
    /// does not have.
    pub fn new(db: Db, site: ContentSite, cfg: SearchConfig) -> Result<Self> {
        let reg = site.registry();
        let all = reg.locales();
        let facets = facets::resolve(&cfg.facets, reg, &cfg.exclude)?.into();
        if let Some(t) = cfg.relevance.types.keys().find(|t| reg.get(t).is_none()) {
            bail!("[search.relevance] types: no content type `{t}`");
        }
        if let Some(l) = cfg.synonyms.keys().find(|l| all.get(l).is_none()) {
            bail!("[search.synonyms]: `{l}` is not a language of this site");
        }
        let locales = Some(all).filter(|l| l.is_multilingual());
        let mut index = SearchIndex {
            db,
            site,
            cfg,
            locales,
            facets,
            synonyms: Default::default(),
            installed: Default::default(),
        };
        let mut lists = HashMap::new();
        for (l, list) in &index.cfg.synonyms {
            let language = snippet::Language::for_config(&index.config_of(Some(l)));
            lists.insert(l.clone(), synonyms::Synonyms::new(language, list)?);
        }
        index.synonyms = Arc::new(lists);
        Ok(index)
    }

    /// The text search configuration of a language: `[search] languages`,
    /// else PostgreSQL's for it when this server has it, else `simple`. On
    /// a site with one language, `[search] language`.
    pub fn config_of(&self, locale: Option<&str>) -> String {
        let (Some(_), Some(l)) = (&self.locales, locale) else {
            return self.cfg.language.clone();
        };
        if let Some(c) = self.cfg.languages.get(l) {
            return c.clone();
        }
        let c = config_for(l);
        match self.installed.get() {
            Some(set) if !set.contains(c) => "simple".into(),
            _ => c.into(),
        }
    }

    /// Read which configurations the server has (once).
    async fn read_installed(&self) -> Result<()> {
        if self.locales.is_none() || self.installed.get().is_some() {
            return Ok(());
        }
        let names: Vec<String> = sql::TS_CONFIGS.q().scalars(&self.db).await?;
        let _ = self.installed.set(names.into_iter().collect());
        Ok(())
    }

    /// The language a document is filed under: a translatable item's own;
    /// none for others (found in every language).
    fn doc_locale(&self, item: &Item) -> Option<String> {
        self.locales.as_ref().and(item.locale.clone())
    }

    pub fn config(&self) -> &SearchConfig {
        &self.cfg
    }

    /// The site's languages, when it has more than one.
    pub fn locales(&self) -> Option<std::sync::Arc<engine_core::i18n::Locales>> {
        self.locales.clone()
    }

    fn indexed(&self, t: &TypeDef) -> bool {
        !t.singleton && !self.cfg.exclude.contains(&t.name)
    }

    /// Bring one item's document up to date: written if the item is
    /// published, removed otherwise.
    pub async fn reindex_item(&self, type_name: &str, id: i64) -> Result<()> {
        let Some(t) = self.site.registry().get(type_name).cloned() else {
            return Ok(());
        };
        let item = self
            .site
            .store()
            .get(
                type_name,
                &engine_content::Key::Id(id),
                Some(Status::Published),
            )
            .await?;
        match item.filter(|_| self.indexed(&t)) {
            Some(item) => self.write(&t, &item).await,
            None => {
                let mut tx = self.db.begin_relaxed().await?;
                sql::LOCK_ONE.q().execute(&mut tx).await?;
                sql::REMOVE
                    .bind(type_name)
                    .bind(id)
                    .execute(&mut tx)
                    .await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    /// Every write to the index commits without waiting for the
    /// write-ahead log to reach the disk ([`Db::begin_relaxed`]): on
    /// Postgres the index is an unlogged table, so there is nothing durable
    /// to wait for, but a transaction that happens to write any WAL at all
    /// (PostgreSQL pruning dead catalog rows while planning, for one, which
    /// a fresh database has after its migrations) would otherwise wait for
    /// a sync at commit, which on a slow disk took seconds (DECISIONS.md,
    /// "the stall that remained").
    async fn write(&self, t: &TypeDef, item: &Item) -> Result<()> {
        let mut tx = self.db.begin_relaxed().await?;
        sql::LOCK_ONE.q().execute(&mut tx).await?;
        self.write_in(&mut tx, t, item).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn write_in(&self, tx: &mut engine_db::Tx, t: &TypeDef, item: &Item) -> Result<()> {
        self.read_installed().await?;
        let doc = document(t, item);
        let locale = self.doc_locale(item);
        // A document of no language is stemmed as the default language's.
        let lang = self.config_of(
            locale
                .as_deref()
                .or(self.locales.as_ref().map(|l| &*l.default().tag)),
        );
        sql::UPSERT
            .bind(lang.as_str())
            .bind(t.name.as_str())
            .bind(item.id)
            .bind(doc.title)
            .bind(doc.body)
            .bind(self.site.item_path(item))
            .bind(item.published_at.as_deref().and_then(Timestamp::parse))
            .bind(Timestamp::now())
            .bind(locale)
            .bind(facets::of_item(&self.facets, t, item))
            .bind(self.cfg.typos)
            .execute(&mut *tx)
            .await?;
        Ok(())
    }

    /// Rebuild the whole index. Returns the number of documents.
    ///
    /// One transaction: searches never see a half-built index, and the
    /// database syncs its log once instead of once per document (a
    /// 1000-article rebuild went from about 20 s of commit waits on
    /// Postgres to well under a second).
    ///
    /// On Postgres the index is an unlogged table (it is derived from the
    /// content and rebuilt whenever it is found empty, see
    /// [`Self::ensure_built`]), every document goes in one statement, and
    /// only documents that changed are written: rebuilding an index that is
    /// already current writes nothing and waits for no disk sync.
    pub async fn reindex_all(&self) -> Result<usize> {
        use engine_core::timings::phase;
        let mut docs = Vec::new();
        let types: Vec<TypeDef> = self.site.registry().types().cloned().collect();
        let p = phase("list items");
        for t in types.iter().filter(|t| self.indexed(t)) {
            let items = self
                .site
                .store()
                .list(
                    &t.name,
                    &ListQuery {
                        status: Some(Status::Published),
                        ..Default::default()
                    },
                )
                .await?;
            for item in items {
                docs.push((t.clone(), item));
            }
        }
        drop(p);
        let n = docs.len();
        let _p = phase("write documents");
        self.write_all(&docs).await?;
        Ok(n)
    }

    async fn write_all(&self, docs: &[(TypeDef, Item)]) -> Result<()> {
        self.read_installed().await?;
        let mut langs = Vec::with_capacity(docs.len());
        let mut locales = Vec::with_capacity(docs.len());
        let mut types = Vec::with_capacity(docs.len());
        let mut ids = Vec::with_capacity(docs.len());
        let mut titles = Vec::with_capacity(docs.len());
        let mut bodies = Vec::with_capacity(docs.len());
        let mut paths = Vec::with_capacity(docs.len());
        let mut dates = Vec::with_capacity(docs.len());
        let mut facets = Vec::with_capacity(docs.len());
        for (t, item) in docs {
            let doc = document(t, item);
            let locale = self.doc_locale(item);
            langs.push(
                self.config_of(
                    locale
                        .as_deref()
                        .or(self.locales.as_ref().map(|l| &*l.default().tag)),
                ),
            );
            locales.push(locale.unwrap_or_default());
            facets.push(facets::of_item(&self.facets, t, item));
            types.push(t.name.clone());
            ids.push(item.id);
            titles.push(doc.title);
            bodies.push(doc.body);
            paths.push(self.site.item_path(item).unwrap_or_default());
            dates.push(
                item.published_at
                    .as_deref()
                    .and_then(Timestamp::parse)
                    .map(|t| t.iso())
                    .unwrap_or_default(),
            );
        }
        // Relaxed commit: see `write`.
        let mut tx = self.db.begin_relaxed().await?;
        sql::LOCK_ALL.q().execute(&mut tx).await?;
        sql::PRUNE
            .bind(types.clone())
            .bind(ids.clone())
            .execute(&mut tx)
            .await?;
        sql::BULK_UPSERT
            .bind(langs)
            .bind(types)
            .bind(ids)
            .bind(titles)
            .bind(bodies)
            .bind(paths)
            .bind(dates)
            .bind(Timestamp::now())
            .bind(locales)
            .bind(facets)
            .bind(self.cfg.typos)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Build the index if it holds no document at all: a new database, one
    /// restored from a backup without it, or (Postgres, where the index is
    /// an unlogged table) after the database server crashed or failed
    /// over, which empties unlogged tables. Returns the documents written,
    /// if it ran.
    pub async fn ensure_built(&self) -> Result<Option<usize>> {
        if sql::ANY_DOCS.q().scalar::<bool>(&self.db).await? {
            return Ok(None);
        }
        Ok(Some(self.reindex_all().await?))
    }

    /// Documents in the index.
    pub async fn len(&self) -> Result<i64> {
        Ok(sql::COUNT_DOCS.q().scalar(&self.db).await?)
    }

    /// Search. `page` counts from 1; an empty query finds nothing.
    pub async fn search(
        &self,
        q: &str,
        type_name: Option<&str>,
        limit: i64,
        page: i64,
    ) -> Result<Results> {
        self.search_in(q, type_name, limit, page, None).await
    }

    /// [`Self::search`] in a language (a multilingual site): its documents
    /// and those of no language, the query stemmed as that language.
    pub async fn search_in(
        &self,
        q: &str,
        type_name: Option<&str>,
        limit: i64,
        page: i64,
        locale: Option<&str>,
    ) -> Result<Results> {
        self.find(&Request {
            q,
            type_name,
            limit,
            page,
            locale,
            filters: &[],
            exact: false,
        })
        .await
    }

    /// Search, with the filters of an address. When the query as typed
    /// finds nothing, its misspelt words are corrected and it is run once
    /// more (`[search] typos`); a query with hits costs nothing more.
    pub async fn find(&self, r: &Request<'_>) -> Result<Results> {
        let mut query = visitor_query(r.q);
        let limit = r.limit.clamp(1, 100);
        // An offset must fit: no site has this many pages.
        let page = r.page.clamp(1, 1_000_000_000);
        if query.is_empty() {
            return Ok(Results {
                query,
                typed: None,
                hits: Vec::new(),
                total: 0,
                page: 1,
                pages: 0,
                facets: Vec::new(),
            });
        }
        let clean = Request {
            limit,
            page,
            locale: r.locale.filter(|_| self.locales.is_some()),
            ..r.clone()
        };
        let mut found = self.run(&query, &clean).await?;
        let mut typed = None;
        if found.0 == 0
            && self.cfg.typos
            && !r.exact
            && let Some(better) = self.correct(&query, clean.locale).await?
        {
            let again = self.run(&better, &clean).await?;
            if again.0 > 0 {
                found = again;
                typed = Some(std::mem::replace(&mut query, better));
            }
        }
        engine_core::tags::record(engine_core::tags::CacheTag::collection("search"));
        let (total, hits, facets) = found;
        Ok(Results {
            query,
            typed,
            hits,
            total,
            page,
            pages: (total + limit - 1) / limit,
            facets,
        })
    }

    /// One page of a cleaned request, for this query.
    async fn run(&self, query: &str, r: &Request<'_>) -> Result<(i64, Vec<Hit>, Vec<Facet>)> {
        let expanded = self.expand(query, r.locale);
        if expanded.is_some() || !self.facets.is_empty() || self.cfg.relevance.is_set() {
            let r = Request {
                q: query,
                ..r.clone()
            };
            return self.page_tuned(&r, expanded).await;
        }
        let (total, hits) = self
            .page(query, r.type_name, r.limit, r.page, r.locale)
            .await?;
        Ok((total, hits, Vec::new()))
    }

    /// The query with its unknown words replaced by the nearest published
    /// ones; `None` when none has any.
    async fn correct(&self, query: &str, locale: Option<&str>) -> Result<Option<String>> {
        let synonyms = self.synonyms_of(locale);
        let mut places = typos::words(query);
        places.retain(|p| !synonyms.is_some_and(|s| s.knows(&query[p.clone()])));
        if places.is_empty() {
            return Ok(None);
        }
        let words: Vec<String> = places
            .iter()
            .map(|p| query[p.clone()].to_lowercase())
            .collect();
        let rows: Vec<(i64, String, i64)> = sql::NEAR
            .bind(self.config_of(locale))
            .bind(words)
            .bind(locale)
            .bind(typos::MAX_CANDIDATES)
            .fetch_all(&self.db)
            .await?;
        let mut out = query.to_string();
        // From the end, so the places before stay where they are.
        for (i, p) in places.iter().enumerate().rev() {
            let near = rows
                .iter()
                .filter(|(n, _, _)| *n == i as i64 + 1)
                .map(|(_, word, docs)| (word.as_str(), *docs));
            if let Some(word) = typos::best(&query[p.clone()], near) {
                out.replace_range(p.clone(), word);
            }
        }
        Ok((out != query).then_some(out))
    }

    fn synonyms_of(&self, locale: Option<&str>) -> Option<&synonyms::Synonyms> {
        if self.synonyms.is_empty() {
            return None;
        }
        match locale {
            Some(l) => self.synonyms.get(l),
            None => self
                .synonyms
                .get(&*self.site.registry().locales().default().tag),
        }
    }

    /// The query with the language's synonyms, when one applies.
    fn expand(&self, query: &str, locale: Option<&str>) -> Option<String> {
        self.synonyms_of(locale)?.expand(query)
    }

    /// One page with facets, relevance settings and synonyms, in one
    /// statement (`sql::PAGE_TUNED`). `r` is already cleaned.
    async fn page_tuned(
        &self,
        r: &Request<'_>,
        expanded: Option<String>,
    ) -> Result<(i64, Vec<Hit>, Vec<Facet>)> {
        let lang = self.config_of(r.locale);
        let language = snippet::Language::for_config(&lang);
        let rel = &self.cfg.relevance;
        let (types, factors) = rel.boosts();
        let (choices, terms) = facets::filters(&self.facets, r.filters);
        let names = |vocabularies: bool| -> Vec<String> {
            self.facets
                .iter()
                .filter(|f| !vocabularies || f.options.is_none())
                .map(|f| f.name.clone())
                .collect()
        };
        let rows: Vec<TunedRow> = sql::PAGE_TUNED
            .bind(lang.as_str())
            .bind(r.q)
            .bind(r.type_name)
            .bind(r.limit)
            .bind((r.page - 1) * r.limit)
            .bind(r.locale)
            .bind(expanded)
            .bind(language.is_none())
            .bind(rel.weights())
            .bind(types)
            .bind(factors)
            .bind(rel.newer)
            .bind(rel.newer_half_life as f64)
            .bind(names(false))
            .bind(names(true))
            .bind(choices)
            .bind(terms)
            .bind(facets::MAX_VALUES)
            .fetch_all(&self.db)
            .await?;
        let mut rows = rows.into_iter().peekable();
        let (mut total, mut facets, mut cut) = (0, Vec::new(), None);
        if let Some(first) = rows.peek_mut() {
            total = first.total;
            let values = first.facets.take().map(|j| j.0).unwrap_or_default();
            facets = facets::of_results(&self.facets, values);
            let lexemes = first.lexemes.take().unwrap_or_default();
            cut = language.map(|l| snippet::Snippets::new(l, snippet::query_lexemes(&lexemes)));
        }
        let hits = rows
            .filter_map(|r| {
                let (content_type, id) = (r.content_type?, r.item_id?);
                let text = r.snippet.as_deref().unwrap_or("");
                Some(Hit {
                    content_type,
                    id,
                    title: r.title.unwrap_or_default(),
                    url: r.path,
                    published_at: r.published_at.map(|t| t.iso()),
                    snippet: match &mut cut {
                        Some(c) => highlight(&c.cut(text)),
                        None => highlight(text),
                    },
                    rank: r.rank.unwrap_or_default(),
                })
            })
            .collect();
        Ok((total, hits, facets))
    }

    /// Why `hits` of a search rank where they do, in their order (the
    /// command line; a page of results never asks).
    pub async fn why(&self, r: &Request<'_>, hits: &[Hit]) -> Result<Vec<Why>> {
        let locale = r.locale.filter(|_| self.locales.is_some());
        let query = visitor_query(r.q);
        let rel = &self.cfg.relevance;
        let (types, factors) = rel.boosts();
        let mut rows: Vec<Why> = sql::WHY
            .bind(self.config_of(locale))
            .bind(query.as_str())
            .bind(
                hits.iter()
                    .map(|h| h.content_type.clone())
                    .collect::<Vec<_>>(),
            )
            .bind(hits.iter().map(|h| h.id).collect::<Vec<_>>())
            .bind(rel.weights())
            .bind(types)
            .bind(factors)
            .bind(rel.newer)
            .bind(rel.newer_half_life as f64)
            .bind(self.expand(&query, locale))
            .fetch_all(&self.db)
            .await?;
        rows.sort_by_key(|w| {
            hits.iter()
                .position(|h| h.id == w.item_id && h.content_type == w.content_type)
        });
        Ok(rows)
    }

    /// One page of results in one statement (see `sql::PAGE`), with the
    /// snippets cut here (`snippet.rs`) when the text search configuration
    /// has a stemmer in the engine.
    async fn page(
        &self,
        term: &str,
        type_name: Option<&str>,
        limit: i64,
        page: i64,
        locale: Option<&str>,
    ) -> Result<(i64, Vec<Hit>)> {
        let lang_owned = self.config_of(locale);
        let lang = lang_owned.as_str();
        let language = snippet::Language::for_config(lang);
        // One language's statements on a multilingual site; the others
        // unchanged (a site with one language runs exactly what it did).
        let stmt = match (locale.is_some(), language.is_some()) {
            (false, true) => &sql::PAGE,
            (false, false) => &sql::PAGE_HEADLINE,
            (true, true) => &sql::PAGE_LOCALE,
            (true, false) => &sql::PAGE_HEADLINE_LOCALE,
        };
        let mut q = stmt
            .bind(lang)
            .bind(term)
            .bind(type_name)
            .bind(limit)
            .bind((page - 1) * limit);
        if let Some(l) = locale {
            q = q.bind(l);
        }
        let rows: Vec<HitRow> = q.fetch_all(&self.db).await?;
        let total = match rows.first() {
            Some(r) => r.total,
            // Past the last page the window count has no row to ride on.
            None if page > 1 => match locale {
                None => {
                    sql::COUNT
                        .bind(lang)
                        .bind(term)
                        .bind(type_name)
                        .scalar(&self.db)
                        .await?
                }
                Some(l) => {
                    sql::COUNT_LOCALE
                        .bind(lang)
                        .bind(term)
                        .bind(type_name)
                        .bind(l)
                        .scalar(&self.db)
                        .await?
                }
            },
            None => 0,
        };
        let mut cut = match (language, rows.first()) {
            (Some(l), Some(r)) => Some(snippet::Snippets::new(
                l,
                snippet::query_lexemes(&r.lexemes),
            )),
            _ => None,
        };
        let hits = rows
            .into_iter()
            .map(|r| {
                let text = r.snippet.as_deref().unwrap_or("");
                let snippet = match &mut cut {
                    Some(c) => highlight(&c.cut(text)),
                    None => highlight(text),
                };
                Hit {
                    content_type: r.content_type,
                    id: r.item_id,
                    title: r.title,
                    url: r.path,
                    published_at: r.published_at.map(|t| t.iso()),
                    snippet,
                    rank: r.rank,
                }
            })
            .collect();
        Ok((total, hits))
    }
}

/// An item's searchable text.
pub struct Document {
    pub title: String,
    pub body: String,
}

/// Plain text of Markdown (no markup, no HTML).
pub fn markdown_text(md: &str) -> String {
    use pulldown_cmark::{Event, Parser};
    let mut out = String::new();
    for ev in Parser::new(md) {
        match ev {
            Event::Text(t) | Event::Code(t) => {
                out.push_str(&t);
            }
            Event::SoftBreak | Event::HardBreak | Event::End(_) => out.push(' '),
            _ => {}
        }
    }
    out
}

fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() || c.is_control() {
            space = true;
        } else {
            if space && !out.is_empty() {
                out.push(' ');
            }
            space = false;
            out.push(c);
        }
    }
    out
}

fn block_text(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) => out.push(markdown_text(s)),
        serde_json::Value::Array(a) => a.iter().for_each(|x| block_text(x, out)),
        serde_json::Value::Object(m) => {
            for (k, x) in m {
                // `type` names the block and `id` is its stable id; links
                // are not prose.
                if k != "type" && k != "id" && !k.ends_with("href") && !k.ends_with("url") {
                    block_text(x, out);
                }
            }
        }
        _ => {}
    }
}

/// What goes into the index for `item`.
pub fn document(t: &TypeDef, item: &Item) -> Document {
    let title = t
        .title_field
        .as_ref()
        .and_then(|f| item.fields.get(f))
        .and_then(|v| v.as_str())
        .map(clean)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| item.slug.replace('-', " "));
    let mut parts = Vec::new();
    for f in &t.fields {
        if Some(&f.name) == t.title_field.as_ref() {
            continue;
        }
        let Some(v) = item.fields.get(&f.name) else {
            continue;
        };
        match f.kind {
            FieldKind::Text | FieldKind::Select => {
                if let Some(s) = v.as_str() {
                    parts.push(s.to_string());
                }
            }
            FieldKind::Markdown => {
                if let Some(s) = v.as_str() {
                    parts.push(markdown_text(s));
                }
            }
            FieldKind::Blocks => block_text(v, &mut parts),
            FieldKind::Terms => {
                for term in v.as_array().into_iter().flatten() {
                    if let Some(n) = term.get("name").and_then(|n| n.as_str()) {
                        parts.push(n.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    Document {
        title,
        body: clean(&parts.join(" ")),
    }
}

/// A visitor's search as it goes to `websearch_to_tsquery`: control
/// characters dropped (they also mark highlights), at most 200 characters,
/// trimmed. `websearch_to_tsquery` never fails on its input, so nothing else
/// needs escaping.
pub fn visitor_query(q: &str) -> String {
    let query: String = q.chars().filter(|c| !c.is_control()).take(200).collect();
    query.trim().to_string()
}

/// Escape a snippet and turn the \x01..\x02 markers into `<mark>`.
pub fn highlight(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let mut open = false;
    for c in s.chars() {
        match c {
            '\u{1}' if !open => {
                out.push_str("<mark>");
                open = true;
            }
            '\u{2}' if open => {
                out.push_str("</mark>");
                open = false;
            }
            '\u{1}' | '\u{2}' => {}
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    if open {
        out.push_str("</mark>");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visitor_queries_are_cleaned() {
        assert_eq!(visitor_query("  rust web "), "rust web");
        assert_eq!(visitor_query("  "), "");
        assert_eq!(visitor_query("a\u{1}b\u{2}c\nd"), "abcd");
        assert_eq!(
            visitor_query("\"iron gates\" -rust or x"),
            "\"iron gates\" -rust or x"
        );
        assert_eq!(visitor_query(&"x".repeat(500)).len(), 200);
    }

    #[test]
    fn snippets_are_escaped_and_marked() {
        assert_eq!(
            highlight("a <b>\u{1}rust\u{2}</b> & \u{1}x"),
            "a &lt;b&gt;<mark>rust</mark>&lt;/b&gt; &amp; <mark>x</mark>"
        );
    }

    #[test]
    fn markdown_becomes_text() {
        let t =
            markdown_text("# Title\n\nSome *emphasis* and <script>x</script> [a link](http://x).");
        assert!(t.contains("Title") && t.contains("emphasis") && t.contains("a link"));
        assert!(!t.contains('*') && !t.contains("http://x"));
    }

    #[test]
    fn relevance_and_synonym_settings_are_checked() {
        let cfg = |s: &str| SearchConfig::from_site(Some(&toml::from_str(s).unwrap()));
        let c = cfg("[relevance]\nnewer_half_life = 30\n[relevance.types]\npost = 1.0").unwrap();
        assert!(!c.relevance.is_set(), "nothing that changes the order");
        assert!(cfg("[relevance]\ntitle = 0.5").unwrap().relevance.is_set());
        for bad in [
            "[relevance]\ntitle = 1.5",
            "[relevance]\ntitle = nan",
            "[relevance]\ntitle = 0.0\nbody = 0.0",
            "[relevance]\nnewer = -1.0",
            "[relevance]\nnewer_half_life = 0",
            "[relevance.types]\npost = 0.0",
            "[relevance]\ntitel = 1.0",
            "[synonyms]\nen = [\"alone\"]",
        ] {
            assert!(cfg(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn config_checks() {
        assert_eq!(SearchConfig::from_site(None).unwrap().language, "english");
        let t: toml::Table = toml::from_str("language = \"english'; drop\"").unwrap();
        assert!(SearchConfig::from_site(Some(&t)).is_err());
        let t: toml::Table = toml::from_str("path = \"//evil\"").unwrap();
        assert!(SearchConfig::from_site(Some(&t)).is_err());
    }
}
