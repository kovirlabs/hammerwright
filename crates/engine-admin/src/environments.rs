//! Environments (spec v1.2): configuration and content moved between a
//! site's development, staging and production copies as a versioned
//! bundle (DECISIONS.md, "Environment bundles").
//!
//! A bundle is a zip with `manifest.json` (format, version, the source's
//! applied migrations, and a SHA-256 for every other entry) and:
//!
//! - **build parts** (developer, admin, super-admin; D039): the site's
//!   `types/`, `components/`, `templates/`, `forms/` and `static/css/`
//!   files under `build/files/`, its `[ui]` tables (design tokens) as
//!   `build/site-ui.toml`, and the forms made in the admin as
//!   `build/forms.json`;
//! - **operating parts** (admin, super-admin): `config/flags.json`,
//!   `config/redirects.json` (hand-made ones) and `config/workflows.json`;
//! - **content** (content rights on each type): `content/items.json`
//!   (chosen items or a release's, with their translations; relations by
//!   slug, media files by hash), `content/media.json` and the media files
//!   as `media/<sha256>`; `content/release.json` names the release.
//!
//! Never exported, and refused on import: credentials, secrets, sessions,
//! users, the audit log and form submissions (D001: a site's secrets stay
//! in that site), and fields a type marks `sensitive`.
//!
//! The import checks the bundle (hashes, paths, secrets) and that every
//! migration the source had is applied here, then plans a diff (added,
//! changed, removed, conflicting) and applies it in one transaction. An
//! item edited here after the source's copy wins unless `overwrite`; a
//! published page never changes: imported content lands as drafts, over a
//! published item as its staged draft (or all in a new draft release), so the quality gates and the workflow
//! still apply. The import runs on the target site's own database and
//! login only (D012).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use engine_content::store::{Actor, Changes, Item, ListQuery, Status, Store};
use engine_content::types::{FieldKind, TypeDef};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};

use crate::bundle_zip::{self, ZipWriter};

/// `manifest.json`'s `format`.
pub const FORMAT: &str = "hammerwright-bundle";
/// The bundle format this engine writes and reads.
pub const VERSION: u32 = 1;

/// The site folders a bundle's build part carries.
pub const BUILD_DIRS: &[&str] = &["types", "components", "templates", "forms", "static/css"];

/// Path parts never carried by a bundle, whichever part they would be in
/// (D001). Matched against each `/`-separated part, lowercased.
const NEVER: &[&str] = &[
    "secret",
    "secrets",
    "credential",
    "credentials",
    "session",
    "sessions",
    "users",
    "audit",
    "submissions",
    ".env",
    "id_rsa",
    "id_ed25519",
];
/// File endings never carried (keys and certificates).
const NEVER_EXT: &[&str] = &[".pem", ".key", ".p12", ".pfx", ".env"];
/// JSON keys refused anywhere in a configuration entry.
const SECRET_KEYS: &[&str] = &[
    "secret",
    "password",
    "password_hash",
    "token",
    "api_key",
    "apikey",
    "private_key",
    "credential",
    "credentials",
    "client_secret",
    "session",
    "totp",
];

/// How big a bundle may be.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The zip itself.
    pub max_bytes: usize,
    /// Its entries, inflated.
    pub max_total: u64,
    pub max_entries: usize,
}

impl Limits {
    /// Sized with the machine's other import limits: sixteen times the
    /// CSV import's size (at least 16 MiB, at most 256 MiB) for the zip,
    /// twice that inflated.
    pub fn for_machine() -> Limits {
        let csv = engine_core::limits::current().csv_import_bytes;
        let max = csv.saturating_mul(16).clamp(16 << 20, 256 << 20) as usize;
        Limits {
            max_bytes: max,
            max_total: 2 * max as u64,
            max_entries: 20_000,
        }
    }
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    b.iter()
        .fold(String::with_capacity(b.len() * 2), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
}

pub fn sha256_hex(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub version: u32,
    pub engine: String,
    pub created_at: String,
    /// The source site's name (`[site] name`), for the reader.
    #[serde(default)]
    pub source: String,
    /// The parts it carries: `build`, `config`, `content`.
    pub parts: Vec<String>,
    /// Every migration applied on the source.
    pub migrations: Vec<String>,
    pub entries: Vec<Entry>,
}

/// One item as carried by a bundle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemRecord {
    #[serde(rename = "type")]
    pub ty: String,
    pub slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    /// A translation's default-language item, by slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub status: String,
    pub updated_at: String,
    pub fields: Map<String, Json>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaRecord {
    pub sha256: String,
    pub name: String,
    pub ext: String,
    /// Served to nobody but the admin on the source: the same here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
    #[serde(default)]
    pub alt: String,
    /// What the library says about the file; its folder is the site's own.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub caption: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub credit: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rights_note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rights_expires: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub keywords: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focal: Option<(f64, f64)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RedirectRecord {
    pub from: String,
    pub to: String,
    pub status: i32,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepRecord {
    pub name: String,
    #[serde(default)]
    pub role: Option<String>,
    /// The step named one account here; accounts are never carried, so
    /// the target keeps its own choice at that step (or none).
    #[serde(default)]
    pub one_user: bool,
    pub quorum: i32,
    pub due_hours: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRecord {
    pub item_type: String,
    pub section: String,
    pub name: String,
    pub steps: Vec<StepRecord>,
}

/// What to export.
#[derive(Debug, Clone, Default)]
pub struct ExportSpec {
    /// The build parts (files, design tokens, forms made in the admin).
    pub build: bool,
    /// The operating parts (flags, redirects, workflow definitions).
    pub operate: bool,
    /// `type`, `type:slug,slug` or `release:<id>`.
    pub content: Vec<String>,
    /// For another site (a share bundle, D055): only published items,
    /// no private or held files, no list of this site's migrations.
    pub public: bool,
}

/// The site a bundle is exported from or imported into.
pub struct Site<'a> {
    pub store: &'a Store,
    pub dir: &'a Path,
    #[cfg(feature = "media")]
    pub media: Option<&'a engine_media::MediaStore>,
}

async fn table_exists(store: &Store, name: &str) -> anyhow::Result<bool> {
    Ok(engine_db::query("SELECT to_regclass($1) IS NOT NULL")
        .bind(name)
        .scalar(store.db())
        .await?)
}

async fn applied_migrations(store: &Store) -> anyhow::Result<Vec<String>> {
    if !table_exists(store, "engine_migrations").await? {
        return Ok(Vec::new());
    }
    Ok(
        engine_db::query("SELECT id FROM engine_migrations ORDER BY id")
            .scalars(store.db())
            .await?,
    )
}

fn never_carried(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    p.split('/').any(|part| {
        // `sessions.json` as well as `sessions/`.
        let stem = part.split('.').next().unwrap_or(part);
        NEVER.contains(&part) || NEVER.contains(&stem) || part.starts_with(".env")
    }) || NEVER_EXT.iter().any(|e| p.ends_with(e))
}

/// The first secret-like key in `v`, at any depth.
fn secret_key(v: &Json) -> Option<String> {
    match v {
        Json::Object(m) => m.iter().find_map(|(k, v)| {
            let lk = k.to_ascii_lowercase();
            if SECRET_KEYS.contains(&lk.as_str())
                || lk.ends_with("_secret")
                || lk.ends_with("_password")
            {
                Some(k.clone())
            } else {
                secret_key(v)
            }
        }),
        Json::Array(a) => a.iter().find_map(secret_key),
        _ => None,
    }
}

/// The `[ui]` tables of `site.toml` (headers `[ui]`, `[ui.*]`,
/// `[[ui.*]]`, with their keys), and the rest.
fn split_ui(site_toml: &str) -> (String, String) {
    let (mut ui, mut rest) = (String::new(), String::new());
    let mut in_ui = false;
    for line in site_toml.lines() {
        let t = line.trim_start();
        if t.starts_with('[') {
            let name = t.trim_start_matches('[');
            let name = name.split(']').next().unwrap_or("").trim();
            in_ui = name == "ui" || name.starts_with("ui.");
        }
        let into = if in_ui { &mut ui } else { &mut rest };
        into.push_str(line);
        into.push('\n');
    }
    (ui.trim().to_string(), rest)
}

/// `site_toml` with its `[ui]` tables replaced by `ui`, a bundle's. Refused
/// unless that changes the design tokens and nothing else: the file also
/// holds the site's security settings, which are not the build part's.
fn with_ui(site_toml: &str, ui: &str) -> anyhow::Result<String> {
    let (_, rest) = split_ui(site_toml);
    let next = format!("{}\n{ui}\n", rest.trim_end());
    let others = |text: &str, what: &str| -> anyhow::Result<toml::Table> {
        let mut t: toml::Table = text.parse().map_err(|e| anyhow::anyhow!("{what}: {e}"))?;
        t.remove("ui");
        Ok(t)
    };
    anyhow::ensure!(
        others(ui, "build/site-ui.toml")?.is_empty()
            && split_ui(ui).1.trim().is_empty()
            && others(&next, "site.toml with the bundle's [ui]")?
                == others(site_toml, "site.toml")?,
        "build/site-ui.toml: only the [ui] tables of site.toml are carried"
    );
    Ok(next)
}

/// A bundle's hand-made redirects, checked as the redirects page checks
/// them, together with the `auto` ones (source, target) that stay here.
fn checked_redirects(
    list: Vec<RedirectRecord>,
    auto: Vec<(String, String)>,
) -> anyhow::Result<BTreeMap<String, RedirectRecord>> {
    let mut out = BTreeMap::new();
    for r in list {
        let input = engine_content::redirects::Input {
            from: r.from.clone(),
            to: r.to,
            status: r.status.to_string(),
            note: r.note,
        };
        let c = input
            .check()
            .map_err(|e| anyhow::anyhow!("redirect {}: {e}", r.from))?;
        let r = RedirectRecord {
            from: c.from.clone(),
            to: c.to,
            status: i32::from(c.status),
            note: c.note,
        };
        anyhow::ensure!(
            out.insert(c.from.clone(), r).is_none(),
            "redirect {}: it is in the bundle twice",
            c.from
        );
    }
    let mut pairs: HashMap<String, String> = auto.into_iter().collect();
    pairs.extend(out.values().map(|r| (r.from.clone(), r.to.clone())));
    for r in out.values() {
        anyhow::ensure!(
            engine_core::redirects::find_loop(&pairs, &r.from, &r.to).is_none(),
            "redirect {}: it makes a loop or too long a chain",
            r.from
        );
    }
    Ok(out)
}

/// A bundle's form definition, checked as the forms page checks one.
fn check_form(name: &str, def: &Json) -> anyhow::Result<()> {
    #[cfg(feature = "forms")]
    engine_forms::FormDef::from_json(name, def)?;
    #[cfg(not(feature = "forms"))]
    let _ = (name, def);
    Ok(())
}

/// Build files under the site folder, by bundle-relative path.
fn build_files(dir: &Path) -> anyhow::Result<BTreeMap<String, Vec<u8>>> {
    let mut out = BTreeMap::new();
    for root in BUILD_DIRS {
        let base = dir.join(root);
        if !base.is_dir() {
            continue;
        }
        let mut stack = vec![base];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d)? {
                let e = e?;
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                let ft = e.file_type()?;
                if ft.is_dir() {
                    stack.push(e.path());
                } else if ft.is_file() {
                    let rel = e
                        .path()
                        .strip_prefix(dir)?
                        .to_string_lossy()
                        .replace('\\', "/");
                    if bundle_zip::safe_path(&rel) && !never_carried(&rel) {
                        out.insert(rel, std::fs::read(e.path())?);
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Field values that mean the same on every site: relations by slug,
/// media files by `sha256:<hash>`; `sensitive` fields left out.
pub(crate) async fn portable(
    store: &Store,
    t: &TypeDef,
    item: &Item,
    media: &mut BTreeMap<i64, Option<String>>,
    public: bool,
) -> anyhow::Result<Map<String, Json>> {
    let mut out = Map::new();
    for (name, v) in item.input_fields(t) {
        let Some(def) = t.fields.iter().find(|f| f.name == name) else {
            continue;
        };
        if def.sensitive {
            continue;
        }
        let v = match (&def.kind, &v) {
            (FieldKind::Relation, Json::Number(n)) => match (def.to.as_deref(), n.as_i64()) {
                (Some(to), Some(id)) => store
                    .get(to, &engine_content::store::Key::Id(id), None)
                    .await?
                    // Another site is not told of what is not published.
                    .filter(|i| !public || i.status == Status::Published)
                    .map_or(Json::Null, |i| Json::String(i.slug)),
                _ => v,
            },
            (FieldKind::Media, Json::Number(n)) => match n.as_i64() {
                Some(id) => {
                    if let std::collections::btree_map::Entry::Vacant(slot) = media.entry(id) {
                        // A file an import brought keeps the source's hash as
                        // its identity (the library re-encodes what it takes,
                        // so its own hash differs from site to site).
                        let sha: Option<String> = engine_db::query(
                            "SELECT COALESCE(substring(upload_id FROM '^bundle:([0-9a-f]{64})$'), sha256)
                             FROM engine_media WHERE id = $1
                               AND NOT ($2 AND (private OR quarantine IS NOT NULL))",
                        )
                        .bind(id)
                        .bind(public)
                        .scalar_opt(store.db())
                        .await?;
                        slot.insert(sha);
                    }
                    media[&id]
                        .as_ref()
                        .map_or(Json::Null, |s| Json::String(format!("sha256:{s}")))
                }
                None => v,
            },
            _ => v,
        };
        out.insert(name, v);
    }
    Ok(out)
}

/// The items `content` names: `type` (every item), `type:a,b` (by slug)
/// or `release:<id>` (its members' drafts). Translations come with their
/// default-language item. Also the release's name, for a release.
async fn chosen(
    store: &Store,
    content: &[String],
    public: bool,
) -> anyhow::Result<(Vec<Item>, Option<String>)> {
    let status = public.then_some(Status::Published);
    let reg = store.registry();
    let mut picked: Vec<(String, i64)> = Vec::new();
    let mut release = None;
    for c in content {
        if let Some(id) = c.strip_prefix("release:") {
            let id: i64 = id
                .parse()
                .map_err(|_| anyhow::anyhow!("`{c}`: release:<number>"))?;
            anyhow::ensure!(
                table_exists(store, "engine_releases").await?,
                "this site has no releases (the workflow feature)"
            );
            let name: Option<String> =
                engine_db::query("SELECT name FROM engine_releases WHERE id = $1")
                    .bind(id)
                    .scalar_opt(store.db())
                    .await?;
            release = Some(name.ok_or_else(|| anyhow::anyhow!("no release #{id}"))?);
            let rows: Vec<(String, i64)> = engine_db::query(
                "SELECT item_type, item_id FROM engine_release_items WHERE release_id = $1 ORDER BY id",
            )
            .bind(id)
            .fetch_all(store.db())
            .await?;
            picked.extend(rows);
            continue;
        }
        let (ty, slugs) = match c.split_once(':') {
            Some((t, s)) => (t, Some(s)),
            None => (c.as_str(), None),
        };
        reg.require(ty)?;
        let q = ListQuery {
            status,
            order: "oldest".into(),
            ..Default::default()
        };
        for i in store.list(ty, &q).await? {
            if slugs.is_none_or(|s| s.split(',').any(|x| x.trim() == i.slug)) {
                picked.push((ty.to_string(), i.id));
            }
        }
    }
    let default = reg.default_locale();
    let mut items: Vec<Item> = Vec::new();
    let mut seen = BTreeSet::new();
    for (ty, id) in picked {
        let Some(i) = store
            .get(&ty, &engine_content::store::Key::Id(id), None)
            .await?
        else {
            continue;
        };
        let t = reg.require(&ty)?;
        let mut group = vec![i.clone()];
        if t.translatable {
            // The whole group: the default-language item and every translation.
            let q = ListQuery {
                status,
                order: "oldest".into(),
                ..Default::default()
            };
            let gid = i.group.unwrap_or(i.id);
            group = store
                .list(&ty, &q)
                .await?
                .into_iter()
                .filter(|x| x.group.unwrap_or(x.id) == gid)
                .collect();
        }
        // Default language first, so a translation's source exists first.
        group.sort_by_key(|x| x.locale.as_deref().is_some_and(|l| l != default));
        for x in group {
            if seen.insert((ty.clone(), x.id)) {
                items.push(x);
            }
        }
    }
    Ok((items, release))
}

/// Export a bundle from `site`.
pub async fn export(site: &Site<'_>, spec: &ExportSpec) -> anyhow::Result<Vec<u8>> {
    let store = site.store;
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut parts = Vec::new();
    if spec.build {
        parts.push("build".to_string());
        for (rel, data) in build_files(site.dir)? {
            files.push((format!("build/files/{rel}"), data));
        }
        let toml = std::fs::read_to_string(site.dir.join("site.toml")).unwrap_or_default();
        let (ui, _) = split_ui(&toml);
        files.push(("build/site-ui.toml".into(), ui.into_bytes()));
        if table_exists(store, "engine_forms").await? {
            let rows: Vec<(String, Json)> =
                engine_db::query("SELECT name, definition FROM engine_forms ORDER BY name")
                    .fetch_all(store.db())
                    .await?;
            let forms: BTreeMap<String, Json> = rows.into_iter().collect();
            files.push(("build/forms.json".into(), json(&forms)?));
        }
    }
    if spec.operate {
        parts.push("config".to_string());
        if table_exists(store, "engine_flags").await? {
            let rows: Vec<(String, bool)> =
                engine_db::query("SELECT name, enabled FROM engine_flags ORDER BY name")
                    .fetch_all(store.db())
                    .await?;
            let flags: BTreeMap<String, bool> = rows.into_iter().collect();
            files.push(("config/flags.json".into(), json(&flags)?));
        }
        if table_exists(store, "engine_redirects").await? {
            let rows: Vec<(String, String, i32, String)> = engine_db::query(
                "SELECT from_path, to_url, status::int, note FROM engine_redirects
                 WHERE NOT auto ORDER BY from_path",
            )
            .fetch_all(store.db())
            .await?;
            let list: Vec<RedirectRecord> = rows
                .into_iter()
                .map(|(from, to, status, note)| RedirectRecord {
                    from,
                    to,
                    status,
                    note,
                })
                .collect();
            files.push(("config/redirects.json".into(), json(&list)?));
        }
        if table_exists(store, "engine_workflow_def").await? {
            files.push((
                "config/workflows.json".into(),
                json(&workflows(store).await?)?,
            ));
        }
    }
    if !spec.content.is_empty() {
        parts.push("content".to_string());
        let (items, release) = chosen(store, &spec.content, spec.public).await?;
        let reg = store.registry();
        let default = reg.default_locale();
        let mut media: BTreeMap<i64, Option<String>> = BTreeMap::new();
        let mut slug_of: HashMap<(String, i64), String> = HashMap::new();
        let mut records = Vec::new();
        for i in &items {
            let t = reg.require(&i.content_type)?;
            if i.locale.as_deref().is_none_or(|l| l == default) {
                slug_of.insert(
                    (i.content_type.clone(), i.group.unwrap_or(i.id)),
                    i.slug.clone(),
                );
            }
            let source = match &i.locale {
                Some(l) if *l != default => slug_of
                    .get(&(i.content_type.clone(), i.group.unwrap_or(i.id)))
                    .cloned(),
                _ => None,
            };
            records.push(ItemRecord {
                ty: i.content_type.clone(),
                slug: i.slug.clone(),
                locale: i.locale.clone(),
                source,
                status: i.status.as_str().to_string(),
                updated_at: i.updated_at.clone(),
                fields: portable(store, t, i, &mut media, spec.public).await?,
            });
        }
        files.push(("content/items.json".into(), json(&records)?));
        if let Some(name) = release {
            files.push((
                "content/release.json".into(),
                json(&serde_json::json!({ "name": name }))?,
            ));
        }
        let ids: Vec<i64> = media.keys().copied().collect();
        // Without media nothing is pushed, and the bundle still carries an
        // empty media.json.
        #[cfg_attr(not(feature = "media"), allow(unused_mut))]
        let mut list: Vec<MediaRecord> = Vec::new();
        #[cfg(feature = "media")]
        if let Some(ms) = site.media {
            for id in ids {
                let Some(m) = ms.get(id).await? else { continue };
                let Some(Some(sha)) = media.get(&id) else {
                    continue;
                };
                let data = ms.read(&m).await?;
                files.push((format!("media/{sha}"), data));
                list.push(MediaRecord {
                    sha256: sha.clone(),
                    name: m.name.clone(),
                    ext: m.ext.clone(),
                    private: m.private,
                    alt: m.alt.clone(),
                    title: m.title.clone(),
                    caption: m.caption.clone(),
                    credit: m.credit.clone(),
                    rights_note: m.rights_note.clone(),
                    rights_expires: m.rights_expires.clone(),
                    keywords: m.keywords.clone(),
                    focal: m.focal(),
                });
            }
        }
        #[cfg(not(feature = "media"))]
        let _ = ids;
        files.push(("content/media.json".into(), json(&list)?));
    }
    anyhow::ensure!(!parts.is_empty(), "choose --config and/or --content");
    // What an import refuses never leaves the site either (D001).
    for (path, data) in &files {
        if (path.starts_with("config/") || path == "build/forms.json")
            && let Some(k) = secret_key(&serde_json::from_slice(data)?)
        {
            anyhow::bail!(
                "{path}: the field `{k}` looks like a secret; secrets are never exported (D001)"
            );
        }
    }
    let source = std::fs::read_to_string(site.dir.join("site.toml"))
        .ok()
        .and_then(|t| t.parse::<toml::Table>().ok())
        .and_then(|t| t.get("site")?.get("name")?.as_str().map(str::to_string))
        .unwrap_or_default();
    let created_at: String = engine_db::query(
        "SELECT to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .scalar(store.db())
    .await?;
    let manifest = Manifest {
        format: FORMAT.into(),
        version: VERSION,
        engine: env!("CARGO_PKG_VERSION").into(),
        created_at,
        source,
        parts,
        migrations: match spec.public {
            true => Vec::new(),
            false => applied_migrations(store).await?,
        },
        entries: files
            .iter()
            .map(|(p, d)| Entry {
                path: p.clone(),
                sha256: sha256_hex(d),
                bytes: d.len() as u64,
            })
            .collect(),
    };
    let mut w = ZipWriter::default();
    w.add("manifest.json", &serde_json::to_vec_pretty(&manifest)?)?;
    for (p, d) in &files {
        w.add(p, d)?;
    }
    w.finish()
}

fn json<T: Serialize + ?Sized>(v: &T) -> anyhow::Result<Vec<u8>> {
    Ok(serde_json::to_vec_pretty(v)?)
}

async fn workflows(store: &Store) -> anyhow::Result<Vec<WorkflowRecord>> {
    let defs: Vec<(i64, String, String, String)> = engine_db::query(
        "SELECT id, item_type, section, name FROM engine_workflow_def ORDER BY item_type, section",
    )
    .fetch_all(store.db())
    .await?;
    let mut out = Vec::new();
    for (id, item_type, section, name) in defs {
        let steps: Vec<(String, Option<String>, bool, i32, i32)> = engine_db::query(
            "SELECT name, role, user_id IS NOT NULL, quorum, due_hours
             FROM engine_workflow_step WHERE def_id = $1 ORDER BY position",
        )
        .bind(id)
        .fetch_all(store.db())
        .await?;
        out.push(WorkflowRecord {
            item_type,
            section,
            name,
            steps: steps
                .into_iter()
                .map(|(name, role, one_user, quorum, due_hours)| StepRecord {
                    name,
                    role,
                    one_user,
                    quorum,
                    due_hours,
                })
                .collect(),
        });
    }
    Ok(out)
}

/// A checked bundle: its manifest and entries, every hash verified.
pub struct Bundle {
    pub manifest: Manifest,
    entries: BTreeMap<String, Vec<u8>>,
}

impl Bundle {
    /// Read and check `zip`: the manifest's format and version, one entry
    /// per manifest line with its SHA-256 and nothing else, only the
    /// bundle's own paths, and nothing that is never carried (D001).
    pub fn read(zip: &[u8], limits: &Limits) -> Result<Bundle, String> {
        if zip.len() > limits.max_bytes {
            return Err(format!(
                "the bundle is over {} MiB, the most this site takes",
                limits.max_bytes / (1024 * 1024)
            ));
        }
        let mut entries: BTreeMap<String, Vec<u8>> =
            bundle_zip::read_all(zip, limits.max_entries, limits.max_total)?
                .into_iter()
                .collect();
        let m = entries
            .remove("manifest.json")
            .ok_or("not a bundle: it has no manifest.json")?;
        let manifest: Manifest =
            serde_json::from_slice(&m).map_err(|e| format!("manifest.json: {e}"))?;
        if manifest.format != FORMAT {
            return Err(format!("not a bundle: format `{}`", manifest.format));
        }
        if manifest.version != VERSION {
            return Err(format!(
                "bundle format version {} (this engine reads version {VERSION})",
                manifest.version
            ));
        }
        let listed: BTreeMap<&str, &Entry> = manifest
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e))
            .collect();
        for (path, data) in &entries {
            let Some(e) = listed.get(path.as_str()) else {
                return Err(format!("{path}: not listed in the manifest"));
            };
            if e.sha256 != sha256_hex(data) || e.bytes != data.len() as u64 {
                return Err(format!("{path}: the SHA-256 does not match the manifest"));
            }
        }
        for e in &manifest.entries {
            if !entries.contains_key(&e.path) {
                return Err(format!("{}: listed in the manifest but missing", e.path));
            }
            if never_carried(&e.path) {
                return Err(format!(
                    "{}: credentials, secrets, sessions, users, the audit log and form \
                     submissions are never imported (D001)",
                    e.path
                ));
            }
            let known = e.path.starts_with("build/files/")
                || e.path.starts_with("media/")
                || [
                    "build/site-ui.toml",
                    "build/forms.json",
                    "config/flags.json",
                    "config/redirects.json",
                    "config/workflows.json",
                    "content/items.json",
                    "content/media.json",
                    "content/release.json",
                ]
                .contains(&e.path.as_str());
            if !known {
                return Err(format!("{}: not a part this engine imports", e.path));
            }
            if let Some(rel) = e.path.strip_prefix("build/files/")
                && !BUILD_DIRS.iter().any(|d| rel.starts_with(&format!("{d}/")))
            {
                return Err(format!(
                    "{}: only {} are carried",
                    e.path,
                    BUILD_DIRS.join(", ")
                ));
            }
            if e.path.starts_with("config/") || e.path == "build/forms.json" {
                let v: Json = serde_json::from_slice(&entries[&e.path])
                    .map_err(|x| format!("{}: {x}", e.path))?;
                if let Some(k) = secret_key(&v) {
                    return Err(format!(
                        "{}: the field `{k}` looks like a secret; secrets are never imported (D001)",
                        e.path
                    ));
                }
            }
        }
        Ok(Bundle { manifest, entries })
    }

    pub(crate) fn json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<Option<T>, String> {
        self.entries
            .get(path)
            .map(|b| serde_json::from_slice(b).map_err(|e| format!("{path}: {e}")))
            .transpose()
    }
}

/// Which part a change belongs to (who may apply it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Part {
    Build,
    Config,
    Content,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Added,
    Changed,
    Removed,
    Conflicting,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Added => "added",
            Kind::Changed => "changed",
            Kind::Removed => "removed",
            Kind::Conflicting => "conflicting",
        }
    }
}

/// One line of the diff.
#[derive(Debug, Clone, Serialize)]
pub struct Change {
    pub part: Part,
    pub kind: Kind,
    pub what: String,
    /// Why it conflicts, or what to do after (a restart).
    pub note: String,
    /// For content: its type, and the item here it would change, if any.
    #[serde(skip)]
    pub item: Option<(String, Option<i64>)>,
}

enum Act {
    File(String, Option<Vec<u8>>),
    SiteUi(String),
    Flag(String, Option<bool>),
    Redirect(String, Option<RedirectRecord>),
    Form(String, Option<Json>),
    Workflow(WorkflowRecord),
    /// Index into `items`; the target's (id, version) when it exists.
    Item(usize, Option<(i64, i32)>),
}

/// What an import would do, for showing and for [`apply`].
#[derive(Default)]
pub struct Plan {
    pub changes: Vec<Change>,
    acts: Vec<Act>,
    pub(crate) items: Vec<ItemRecord>,
    media: Vec<MediaRecord>,
    #[cfg_attr(not(feature = "media"), allow(dead_code))]
    media_bytes: BTreeMap<String, Vec<u8>>,
    release: Option<String>,
    /// The content types it writes.
    pub types: BTreeSet<String>,
    /// The fields it writes: type, field, and whether in a new item.
    pub writes: BTreeSet<(String, String, bool)>,
    /// The part of each type the account applying it is limited to: every
    /// item written is held to it, in the import's transaction.
    pub within: BTreeMap<String, engine_core::scope::Scope>,
    /// The content types its difference names, written or not.
    pub named: BTreeSet<String>,
    /// A library's share (D055): the origin markers to write with it.
    pub(crate) share: Option<crate::sharing::SharePlan>,
}

impl Plan {
    /// Add one item to write: a new one, or over the one at (id, version).
    /// Answers its place in `items`.
    pub(crate) fn push_item(&mut self, rec: ItemRecord, target: Option<(i64, i32)>) -> usize {
        let idx = self.items.len();
        let kind = target.map_or(Kind::Added, |_| Kind::Changed);
        let label = item_label(&rec);
        let here = target.map(|(id, _)| id);
        self.changes
            .push(item_ch(&rec.ty, here, kind, label, "as a draft"));
        self.types.insert(rec.ty.clone());
        self.acts.push(Act::Item(idx, target));
        self.items.push(rec);
        idx
    }

    /// Whether it changes anything in `part`.
    pub fn touches(&self, part: Part) -> bool {
        self.changes
            .iter()
            .any(|c| c.part == part && c.kind != Kind::Conflicting)
    }
    pub fn count(&self, kind: Kind) -> usize {
        self.changes.iter().filter(|c| c.kind == kind).count()
    }
    /// Whether there is anything to apply.
    pub fn acts(&self) -> bool {
        !self.acts.is_empty()
    }
}

/// Check that every migration the source had is applied here.
pub async fn check_migrations(store: &Store, b: &Bundle) -> Result<(), String> {
    let here: BTreeSet<String> = applied_migrations(store)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .collect();
    let missing: Vec<&str> = b
        .manifest
        .migrations
        .iter()
        .filter(|m| !here.contains(*m))
        .map(String::as_str)
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "this site is behind the bundle's source: run `engine migrate` with the same \
             engine first (missing: {})",
            missing.join(", ")
        ))
    }
}

/// [`ch`] for an item: the one here it is about, or none yet.
fn item_ch(ty: &str, here: Option<i64>, kind: Kind, what: String, note: &str) -> Change {
    Change {
        item: Some((ty.to_string(), here)),
        ..ch(Part::Content, kind, what, note)
    }
}

fn ch(part: Part, kind: Kind, what: impl Into<String>, note: impl Into<String>) -> Change {
    Change {
        part,
        kind,
        what: what.into(),
        note: note.into(),
        item: None,
    }
}

/// Plan the import of `b` into `site`. `overwrite`: an item edited here
/// after the source's copy is replaced anyway (a published one only by a staged draft).
pub async fn plan(site: &Site<'_>, b: &Bundle, overwrite: bool) -> Result<Plan, String> {
    check_migrations(site.store, b).await?;
    plan_inner(site, b, overwrite)
        .await
        .map_err(|e| format!("{e:#}"))
}

async fn plan_inner(site: &Site<'_>, b: &Bundle, overwrite: bool) -> anyhow::Result<Plan> {
    let store = site.store;
    let mut p = Plan::default();
    let parts = &b.manifest.parts;
    let err = |e: String| anyhow::anyhow!(e);
    if parts.iter().any(|x| x == "build") {
        let here = build_files(site.dir)?;
        let mut theirs = BTreeMap::new();
        for (path, data) in &b.entries {
            if let Some(rel) = path.strip_prefix("build/files/") {
                theirs.insert(rel.to_string(), data.clone());
            }
        }
        let restart = |rel: &str| {
            if rel.starts_with("types/") || rel.starts_with("forms/") {
                "restart the site to load it"
            } else {
                ""
            }
        };
        for (rel, data) in &theirs {
            match here.get(rel) {
                None => p
                    .changes
                    .push(ch(Part::Build, Kind::Added, rel, restart(rel))),
                Some(d) if d != data => {
                    p.changes
                        .push(ch(Part::Build, Kind::Changed, rel, restart(rel)))
                }
                Some(_) => continue,
            }
            p.acts.push(Act::File(rel.clone(), Some(data.clone())));
        }
        for rel in here.keys().filter(|r| !theirs.contains_key(*r)) {
            p.changes
                .push(ch(Part::Build, Kind::Removed, rel, restart(rel)));
            p.acts.push(Act::File(rel.clone(), None));
        }
        if let Some(ui) = b.entries.get("build/site-ui.toml") {
            let ui = std::str::from_utf8(ui)?.trim().to_string();
            let toml = std::fs::read_to_string(site.dir.join("site.toml")).unwrap_or_default();
            with_ui(&toml, &ui)?;
            if split_ui(&toml).0 != ui {
                p.changes.push(ch(
                    Part::Build,
                    Kind::Changed,
                    "site.toml [ui] (design tokens)",
                    "restart the site to load it",
                ));
                p.acts.push(Act::SiteUi(ui));
            }
        }
        if let Some(forms) = b
            .json::<BTreeMap<String, Json>>("build/forms.json")
            .map_err(err)?
        {
            anyhow::ensure!(
                table_exists(store, "engine_forms").await?,
                "the bundle has forms made in the admin; this site has no forms feature"
            );
            let rows: Vec<(String, Json)> =
                engine_db::query("SELECT name, definition FROM engine_forms")
                    .fetch_all(store.db())
                    .await?;
            let here: BTreeMap<String, Json> = rows.into_iter().collect();
            for (name, def) in &forms {
                check_form(name, def)?;
            }
            diff_map(&mut p, Part::Build, "form", &here, &forms, |n, v| {
                Act::Form(n, v)
            });
        }
    }
    if parts.iter().any(|x| x == "config") {
        if let Some(flags) = b
            .json::<BTreeMap<String, bool>>("config/flags.json")
            .map_err(err)?
        {
            let rows: Vec<(String, bool)> =
                engine_db::query("SELECT name, enabled FROM engine_flags")
                    .fetch_all(store.db())
                    .await?;
            let here: BTreeMap<String, bool> = rows.into_iter().collect();
            diff_map(&mut p, Part::Config, "flag", &here, &flags, Act::Flag);
        }
        if let Some(list) = b
            .json::<Vec<RedirectRecord>>("config/redirects.json")
            .map_err(err)?
        {
            let rows: Vec<(String, String, i32, String)> = engine_db::query(
                "SELECT from_path, to_url, status::int, note FROM engine_redirects WHERE NOT auto",
            )
            .fetch_all(store.db())
            .await?;
            let here: BTreeMap<String, RedirectRecord> = rows
                .into_iter()
                .map(|(from, to, status, note)| {
                    (
                        from.clone(),
                        RedirectRecord {
                            from,
                            to,
                            status,
                            note,
                        },
                    )
                })
                .collect();
            let auto: Vec<(String, String)> =
                engine_db::query("SELECT from_path, to_url FROM engine_redirects WHERE auto")
                    .fetch_all(store.db())
                    .await?;
            let theirs = checked_redirects(list, auto)?;
            diff_map(
                &mut p,
                Part::Config,
                "redirect",
                &here,
                &theirs,
                Act::Redirect,
            );
        }
        if let Some(list) = b
            .json::<Vec<WorkflowRecord>>("config/workflows.json")
            .map_err(err)?
        {
            anyhow::ensure!(
                table_exists(store, "engine_workflow_def").await?,
                "the bundle has workflow definitions; this site has no workflow feature"
            );
            let here = workflows(store).await?;
            let key =
                |w: &WorkflowRecord| format!("{} {}", w.item_type, w.section).trim().to_string();
            for w in &list {
                for s in &w.steps {
                    if let Some(r) = &s.role {
                        anyhow::ensure!(
                            !["developer", "admin", "super_admin"].contains(&r.as_str()),
                            "workflow {}: steps never name {r} (D052)",
                            key(w)
                        );
                    }
                }
                let what = format!("workflow {}", key(w));
                match here
                    .iter()
                    .find(|h| h.item_type == w.item_type && h.section == w.section)
                {
                    None => p.changes.push(ch(Part::Config, Kind::Added, what, "")),
                    Some(h) if h != w => p.changes.push(ch(Part::Config, Kind::Changed, what, "")),
                    Some(_) => continue,
                }
                p.acts.push(Act::Workflow(w.clone()));
            }
            for h in here.iter().filter(|h| {
                !list
                    .iter()
                    .any(|w| w.item_type == h.item_type && w.section == h.section)
            }) {
                p.changes.push(ch(
                    Part::Config,
                    Kind::Conflicting,
                    format!("workflow {}", key(h)),
                    "only on this site; kept (items may be in review under it): remove it in the admin",
                ));
            }
        }
    }
    if parts.iter().any(|x| x == "content") {
        plan_content(site, b, overwrite, &mut p).await?;
    }
    Ok(p)
}

fn diff_map<V: PartialEq + Clone>(
    p: &mut Plan,
    part: Part,
    noun: &str,
    here: &BTreeMap<String, V>,
    theirs: &BTreeMap<String, V>,
    act: impl Fn(String, Option<V>) -> Act,
) {
    for (k, v) in theirs {
        match here.get(k) {
            None => p
                .changes
                .push(ch(part, Kind::Added, format!("{noun} {k}"), "")),
            Some(h) if h != v => p
                .changes
                .push(ch(part, Kind::Changed, format!("{noun} {k}"), "")),
            Some(_) => continue,
        }
        p.acts.push(act(k.clone(), Some(v.clone())));
    }
    for k in here.keys().filter(|k| !theirs.contains_key(*k)) {
        p.changes
            .push(ch(part, Kind::Removed, format!("{noun} {k}"), ""));
        p.acts.push(act(k.clone(), None));
    }
}

pub(crate) fn item_label(rec: &ItemRecord) -> String {
    match &rec.locale {
        Some(l) => format!("{}/{} ({l})", rec.ty, rec.slug),
        None => format!("{}/{}", rec.ty, rec.slug),
    }
}

/// The bundle's media records and files into the plan.
pub(crate) fn plan_media(b: &Bundle, p: &mut Plan) -> anyhow::Result<()> {
    let err = |e: String| anyhow::anyhow!(e);
    p.media = b
        .json("content/media.json")
        .map_err(err)?
        .unwrap_or_default();
    for m in &p.media {
        anyhow::ensure!(
            m.sha256.len() == 64
                && m.sha256
                    .bytes()
                    .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')),
            "content/media.json: `{}` is not a SHA-256",
            m.sha256
        );
        let data = b.entries.get(&format!("media/{}", m.sha256));
        let data = data
            .ok_or_else(|| anyhow::anyhow!("content/media.json: media/{} is missing", m.sha256))?;
        p.media_bytes.insert(m.sha256.clone(), data.clone());
    }
    Ok(())
}

async fn plan_content(
    site: &Site<'_>,
    b: &Bundle,
    overwrite: bool,
    p: &mut Plan,
) -> anyhow::Result<()> {
    let store = site.store;
    let reg = store.registry();
    let default = reg.default_locale();
    let err = |e: String| anyhow::anyhow!(e);
    let items: Vec<ItemRecord> = b
        .json("content/items.json")
        .map_err(err)?
        .unwrap_or_default();
    plan_media(b, p)?;
    p.release = b
        .json::<Json>("content/release.json")
        .map_err(err)?
        .and_then(|v| v.get("name").and_then(Json::as_str).map(str::to_string));
    let mut media_here: BTreeMap<i64, Option<String>> = BTreeMap::new();
    for rec in items {
        let label = item_label(&rec);
        let Some(t) = reg.get(&rec.ty) else {
            p.changes.push(ch(
                Part::Content,
                Kind::Conflicting,
                label,
                "this site has no such type: apply the configuration and restart first",
            ));
            continue;
        };
        p.named.insert(rec.ty.clone());
        for name in rec.fields.keys() {
            match t.fields.iter().find(|f| f.name == *name) {
                Some(f) if f.sensitive => anyhow::bail!(
                    "{label}: the field `{name}` is sensitive here; sensitive values are never \
                     imported (D001)"
                ),
                Some(_) => {}
                None => anyhow::bail!(
                    "{label}: the field `{name}` is not in this site's `{}` type: apply the \
                     configuration first",
                    rec.ty
                ),
            }
        }
        let locale = rec.locale.clone().unwrap_or_else(|| default.clone());
        let here = if t.translatable {
            store.get_in(&rec.ty, &rec.slug, &locale, None).await?
        } else {
            store
                .get(
                    &rec.ty,
                    &engine_content::store::Key::Slug(rec.slug.clone()),
                    None,
                )
                .await?
        };
        let idx = p.items.len();
        match here {
            None => {
                for (name, _) in rec.fields.iter().filter(|(_, v)| !v.is_null()) {
                    p.writes.insert((rec.ty.clone(), name.clone(), true));
                }
                p.changes
                    .push(item_ch(&rec.ty, None, Kind::Added, label, "as a draft"));
                p.acts.push(Act::Item(idx, None));
            }
            Some(h) => {
                if !store.archived(&rec.ty, &[h.id]).await?.is_empty() {
                    p.changes.push(ch(
                        Part::Content,
                        Kind::Conflicting,
                        label,
                        "in this site's archive: left as it is (restore it first)",
                    ));
                    continue;
                }
                // What the import would replace: a published item's staged
                // draft, or (with none) it stages one.
                let live = h.status == Status::Published;
                let h = if live {
                    let key = engine_content::store::Key::Id(h.id);
                    store
                        .working(&rec.ty, &key)
                        .await?
                        .map_or(h, |w| w.draft().clone())
                } else {
                    h
                };
                let mine = portable(store, t, &h, &mut media_here, false).await?;
                if mine == rec.fields {
                    continue;
                }
                if h.updated_at > rec.updated_at && !overwrite {
                    p.changes.push(item_ch(
                        &rec.ty,
                        Some(h.id),
                        Kind::Conflicting,
                        label,
                        "edited here after the bundle's copy: this site's edit wins (overwrite to replace it)",
                    ));
                    continue;
                }
                let how = if live {
                    "as a draft over the published page"
                } else {
                    "as a draft"
                };
                for (name, v) in &rec.fields {
                    if mine.get(name).unwrap_or(&Json::Null) != v {
                        p.writes.insert((rec.ty.clone(), name.clone(), false));
                    }
                }
                p.changes
                    .push(item_ch(&rec.ty, Some(h.id), Kind::Changed, label, how));
                p.acts.push(Act::Item(idx, Some((h.id, h.version))));
            }
        }
        p.types.insert(rec.ty.clone());
        p.items.push(rec);
    }
    Ok(())
}

/// What [`apply`] did.
#[derive(Debug, Default)]
pub struct Applied {
    pub changes: usize,
    /// The new draft release, for a release bundle.
    pub release: Option<i64>,
    /// Files changed that the running site reads only at start.
    pub restart: bool,
}

fn temp_of(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".hw-import");
    PathBuf::from(s)
}

/// Apply `plan` in one transaction, as `actor`, writing one audit row
/// (`what` says which bundle). Site files are written next to their
/// place first and moved in once the transaction is kept.
pub async fn apply(
    site: &Site<'_>,
    plan: Plan,
    actor: &Actor,
    what: &str,
) -> anyhow::Result<Applied> {
    let store = site.store;
    let mut done = Applied::default();
    // Media files first (the library writes its own files and rows; a
    // file whose import fails later is swept as an orphan).
    let mut media_ids: BTreeMap<String, i64> = BTreeMap::new();
    let needs_media = plan.items.iter().any(|r| {
        r.fields
            .values()
            .any(|v| v.as_str().is_some_and(|s| s.starts_with("sha256:")))
    });
    if needs_media {
        for m in &plan.media {
            let id: Option<i64> = engine_db::query(
                "SELECT id FROM engine_media WHERE private = $2
                 AND (upload_id = 'bundle:' || $1 OR sha256 = $1) ORDER BY id LIMIT 1",
            )
            .bind(m.sha256.as_str())
            .bind(m.private)
            .scalar_opt(store.db())
            .await?;
            if let Some(id) = id {
                media_ids.insert(m.sha256.clone(), id);
                continue;
            }
            #[cfg(feature = "media")]
            if let Some(ms) = site.media {
                let bytes = &plan_media_bytes(&plan, m)?;
                let filename = format!("{}.{}", m.name, m.ext);
                let upload_id = format!("bundle:{}", m.sha256);
                let up = engine_media::Upload {
                    bytes,
                    filename: &filename,
                    alt: &m.alt,
                    private: m.private,
                    uploaded_by: None,
                    upload_id: Some(&upload_id),
                };
                let details = engine_media::Details {
                    alt: m.alt.clone(),
                    title: m.title.clone(),
                    caption: m.caption.clone(),
                    credit: m.credit.clone(),
                    rights_note: m.rights_note.clone(),
                    rights_expires: m.rights_expires.clone(),
                    keywords: m.keywords.clone(),
                    focal: m.focal,
                    folder: None,
                };
                let made = ms
                    .upload_with(up, &details)
                    .await
                    .map_err(|e| anyhow::anyhow!("media {}: {e}", m.name))?;
                media_ids.insert(m.sha256.clone(), made.id);
                continue;
            }
            anyhow::bail!("the bundle has media files; this site has no media library");
        }
    }
    let mut staged: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let result = apply_tx(site, &plan, actor, what, &media_ids, &mut staged, &mut done).await;
    match result {
        Ok(()) => {
            for (dest, tmp) in &staged {
                match tmp {
                    Some(t) => std::fs::rename(t, dest)?,
                    None => {
                        if dest.exists() {
                            std::fs::remove_file(dest)?;
                        }
                    }
                }
            }
            Ok(done)
        }
        Err(e) => {
            for (_, tmp) in &staged {
                if let Some(t) = tmp {
                    let _ = std::fs::remove_file(t);
                }
            }
            Err(e)
        }
    }
}

#[cfg(feature = "media")]
fn plan_media_bytes<'p>(plan: &'p Plan, m: &MediaRecord) -> anyhow::Result<&'p [u8]> {
    // Kept by `plan_content` checking each media/<sha> exists.
    plan.media_bytes
        .get(&m.sha256)
        .map(Vec::as_slice)
        .ok_or_else(|| anyhow::anyhow!("media/{} is missing", m.sha256))
}

async fn apply_tx(
    site: &Site<'_>,
    plan: &Plan,
    actor: &Actor,
    what: &str,
    media_ids: &BTreeMap<String, i64>,
    staged: &mut Vec<(PathBuf, Option<PathBuf>)>,
    done: &mut Applied,
) -> anyhow::Result<()> {
    let store = site.store;
    let why = |e| anyhow::anyhow!(crate::contrib::bulk::why(e));
    let mut b = store.batch().await.map_err(why)?;
    if plan.share.is_some() {
        b = b.from_library();
    }
    let default = store.registry().default_locale();
    let mut made: HashMap<(String, String), i64> = match &plan.share {
        Some(s) => s.known.clone(),
        None => HashMap::new(),
    };
    // Where each of the plan's items is now, for the share's markers.
    let mut ids: HashMap<usize, i64> = HashMap::new();
    let mut members: Vec<(String, i64, i32, bool)> = Vec::new();
    for act in &plan.acts {
        done.changes += 1;
        match act {
            Act::File(rel, data) => {
                let dest = site.dir.join(rel);
                if rel.starts_with("types/") || rel.starts_with("forms/") {
                    done.restart = true;
                }
                match data {
                    Some(d) => {
                        if let Some(parent) = dest.parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        let tmp = temp_of(&dest);
                        std::fs::write(&tmp, d)?;
                        staged.push((dest, Some(tmp)));
                    }
                    None => staged.push((dest, None)),
                }
            }
            Act::SiteUi(ui) => {
                let path = site.dir.join("site.toml");
                let toml = std::fs::read_to_string(&path)?;
                let next = with_ui(&toml, ui)?;
                let tmp = temp_of(&path);
                std::fs::write(&tmp, next)?;
                staged.push((path, Some(tmp)));
                done.restart = true;
            }
            Act::Flag(name, v) => {
                let tx = b.tx()?;
                match v {
                    Some(on) => {
                        engine_db::query(
                            "INSERT INTO engine_flags (name, enabled) VALUES ($1, $2)
                             ON CONFLICT (name) DO UPDATE SET enabled = EXCLUDED.enabled, updated_at = now()",
                        )
                        .bind(name.as_str())
                        .bind(*on)
                        .execute(&mut *tx)
                        .await?;
                    }
                    None => {
                        engine_db::query("DELETE FROM engine_flags WHERE name = $1")
                            .bind(name.as_str())
                            .execute(&mut *tx)
                            .await?;
                    }
                }
            }
            Act::Redirect(from, r) => {
                let tx = b.tx()?;
                match r {
                    Some(r) => {
                        engine_db::query(
                            "INSERT INTO engine_redirects (from_path, to_url, status, note)
                             VALUES ($1, $2, CAST($3::bigint AS smallint), $4)
                             ON CONFLICT (from_path) DO UPDATE SET to_url = EXCLUDED.to_url,
                                status = EXCLUDED.status, note = EXCLUDED.note, auto = false,
                                version = engine_redirects.version + 1, updated_at = now()",
                        )
                        .bind(r.from.as_str())
                        .bind(r.to.as_str())
                        .bind(i64::from(r.status))
                        .bind(r.note.as_str())
                        .execute(&mut *tx)
                        .await?;
                    }
                    None => {
                        engine_db::query(
                            "DELETE FROM engine_redirects WHERE from_path = $1 AND NOT auto",
                        )
                        .bind(from.as_str())
                        .execute(&mut *tx)
                        .await?;
                    }
                }
            }
            Act::Form(name, def) => {
                let tx = b.tx()?;
                match def {
                    Some(d) => {
                        engine_db::query(
                            "INSERT INTO engine_forms (name, definition) VALUES ($1, $2)
                             ON CONFLICT (name) DO UPDATE SET definition = EXCLUDED.definition,
                                version = engine_forms.version + 1, updated_at = now()",
                        )
                        .bind(name.as_str())
                        .bind(d)
                        .execute(&mut *tx)
                        .await?;
                    }
                    None => {
                        engine_db::query("DELETE FROM engine_forms WHERE name = $1")
                            .bind(name.as_str())
                            .execute(&mut *tx)
                            .await?;
                    }
                }
            }
            Act::Workflow(w) => {
                let tx = b.tx()?;
                let id: i64 = engine_db::query(
                    "INSERT INTO engine_workflow_def (item_type, section, name) VALUES ($1, $2, $3)
                     ON CONFLICT (item_type, section) DO UPDATE SET name = EXCLUDED.name
                     RETURNING id",
                )
                .bind(w.item_type.as_str())
                .bind(w.section.as_str())
                .bind(w.name.as_str())
                .scalar(&mut *tx)
                .await?;
                // A step that named one account keeps this site's account
                // at that position (accounts are never carried).
                let users: Vec<(i32, Option<i64>)> = engine_db::query(
                    "DELETE FROM engine_workflow_step WHERE def_id = $1 RETURNING position, user_id",
                )
                .bind(id)
                .fetch_all(&mut *tx)
                .await?;
                for (n, s) in w.steps.iter().enumerate() {
                    let pos = n as i32 + 1;
                    let user = s
                        .one_user
                        .then(|| users.iter().find(|(p, _)| *p == pos).and_then(|(_, u)| *u))
                        .flatten();
                    engine_db::query(
                        "INSERT INTO engine_workflow_step (def_id, position, name, role, user_id, quorum, due_hours)
                         VALUES ($1, $2, $3, $4, $5, $6, $7)",
                    )
                    .bind(id)
                    .bind(pos)
                    .bind(s.name.as_str())
                    .bind(if s.one_user { None } else { s.role.as_deref() })
                    .bind(user)
                    .bind(s.quorum)
                    .bind(s.due_hours)
                    .execute(&mut *tx)
                    .await?;
                }
            }
            Act::Item(idx, target) => {
                let rec = &plan.items[*idx];
                let t = store.registry().require(&rec.ty)?;
                let mut fields = Vec::new();
                for (name, v) in &rec.fields {
                    let def = t.fields.iter().find(|f| f.name == *name);
                    let v = match (
                        def.map(|d| &d.kind),
                        v.as_str().and_then(|s| s.strip_prefix("sha256:")),
                    ) {
                        (Some(FieldKind::Media), Some(sha)) => {
                            Json::from(*media_ids.get(sha).ok_or_else(|| {
                                anyhow::anyhow!(
                                    "{}/{}: media {sha} is not in the bundle",
                                    rec.ty,
                                    rec.slug
                                )
                            })?)
                        }
                        _ => v.clone(),
                    };
                    // A library's update may empty a field.
                    if v.is_null() && !(plan.share.is_some() && target.is_some()) {
                        continue;
                    }
                    fields.push((name.clone(), v));
                }
                let locale = rec.locale.clone();
                let mut over_live = false;
                let within = plan.within.get(&rec.ty).cloned();
                let item = match target {
                    Some((id, version)) => {
                        let c = Changes {
                            fields,
                            within,
                            ..Default::default()
                        };
                        let saved = b
                            .save(&rec.ty, *id, *version, &c, actor)
                            .await
                            .map_err(why)?;
                        over_live = saved.is_staged();
                        saved.into_item()
                    }
                    None => match (&locale, &rec.source) {
                        (Some(l), Some(src)) if *l != default => {
                            let source_id = match made.get(&(rec.ty.clone(), src.clone())) {
                                Some(id) => *id,
                                None => store
                                    .get_in(&rec.ty, src, &default, None)
                                    .await?
                                    .map(|i| i.id)
                                    .ok_or_else(|| {
                                        anyhow::anyhow!(
                                            "{}/{} ({l}): its source `{src}` is neither here nor in the bundle",
                                            rec.ty,
                                            rec.slug
                                        )
                                    })?,
                            };
                            // A translation starts as a copy of its source:
                            // one outside the account's limits is not read.
                            if let Some(scope) = &within
                                && !made.values().any(|id| *id == source_id)
                                && store
                                    .covered(&rec.ty, scope, &[source_id])
                                    .await?
                                    .is_empty()
                            {
                                anyhow::bail!(
                                    "{}/{} ({l}): your role does not cover its source",
                                    rec.ty,
                                    rec.slug
                                );
                            }
                            let over = Changes {
                                fields,
                                slug: Some(rec.slug.clone()),
                                within,
                                ..Default::default()
                            };
                            b.create_translation(&rec.ty, source_id, l, over, false, actor)
                                .await
                                .map_err(why)?
                        }
                        _ => {
                            let c = Changes {
                                fields,
                                slug: Some(rec.slug.clone()),
                                status: Some(Status::Draft),
                                locale: locale.clone(),
                                within,
                                ..Default::default()
                            };
                            b.create(&rec.ty, &c, actor).await.map_err(why)?
                        }
                    },
                };
                ids.insert(*idx, item.id);
                if locale.as_deref().is_none_or(|l| l == default) {
                    made.insert((rec.ty.clone(), rec.slug.clone()), item.id);
                }
                // Published still: the import changed nothing of it.
                if item.status == Status::Draft {
                    members.push((rec.ty.clone(), item.id, item.version, over_live));
                }
            }
        }
    }
    if let Some(name) = &plan.release
        && !members.is_empty()
        && table_exists(store, "engine_releases").await?
    {
        let tx = b.tx()?;
        let name: String = format!("{name} (imported)").chars().take(200).collect();
        let id: i64 =
            engine_db::query("INSERT INTO engine_releases (name) VALUES ($1) RETURNING id")
                .bind(name.as_str())
                .scalar(&mut *tx)
                .await?;
        for (ty, item, version, over_live) in &members {
            engine_db::query(
                "INSERT INTO engine_release_items (release_id, item_type, item_id, draft_version, staged, live_version)
                 SELECT $1, $2, $3, $4, $5, (SELECT max(version) FROM engine_revisions
                     WHERE content_type = $2 AND item_id = $3 AND data->>'status' = 'published')
                 ON CONFLICT DO NOTHING",
            )
            .bind(id)
            .bind(ty.as_str())
            .bind(*item)
            .bind(*version)
            .bind(*over_live)
            .execute(&mut *tx)
            .await?;
        }
        done.release = Some(id);
    }
    if let Some(s) = &plan.share {
        s.record(b.tx()?, &ids).await?;
    }
    let note = format!(
        "bundle import ({what}): {} added, {} changed, {} removed, {} conflicting (kept as they are)",
        plan.count(Kind::Added),
        plan.count(Kind::Changed),
        plan.count(Kind::Removed),
        plan.count(Kind::Conflicting),
    );
    let batch = actor
        .batch
        .clone()
        .unwrap_or_else(|| engine_content::lifecycle::random_hex(8));
    let ev = engine_content::lifecycle::Event {
        id: engine_content::lifecycle::random_hex(8),
        source: if plan.share.is_some() {
            "sharing"
        } else {
            "environments"
        },
        object_type: "bundle_import".into(),
        object_id: batch,
        action: engine_content::lifecycle::Action::Create,
        actor: actor.clone(),
        before: None,
        after: None,
        note: Some(note),
        locale: None,
        group: None,
        sensitive: Vec::new(),
    };
    engine_content::lifecycle::audit::write(b.tx()?, &ev).await?;
    b.commit().await.map_err(why)?;
    Ok(())
}

/// The diff as text, one change a line (the command line's dry run).
pub fn diff_text(p: &Plan) -> String {
    let mut out = String::new();
    let mut changes = p.changes.clone();
    changes.sort_by_key(|c| (c.kind, c.part));
    for c in &changes {
        let mark = match c.kind {
            Kind::Added => '+',
            Kind::Changed => '~',
            Kind::Removed => '-',
            Kind::Conflicting => '!',
        };
        let part = match c.part {
            Part::Build => "build",
            Part::Config => "config",
            Part::Content => "content",
        };
        out.push_str(&format!(
            "{mark} {:<11} {part:<7} {}",
            c.kind.as_str(),
            c.what
        ));
        if !c.note.is_empty() {
            out.push_str(&format!("  ({})", c.note));
        }
        out.push('\n');
    }
    out.push_str(&format!(
        "{} added, {} changed, {} removed, {} conflicting\n",
        p.count(Kind::Added),
        p.count(Kind::Changed),
        p.count(Kind::Removed),
        p.count(Kind::Conflicting)
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_tables_are_split_out() {
        let t = "[site]\nname = \"x\"\n\n[ui]\ncss = \"tagbrush\"\n[ui.tokens]\naccent = \"#123\"\n\n[database]\nurl = \"\"\n";
        let (ui, rest) = split_ui(t);
        assert_eq!(
            ui,
            "[ui]\ncss = \"tagbrush\"\n[ui.tokens]\naccent = \"#123\""
        );
        assert!(rest.contains("[site]") && rest.contains("[database]") && !rest.contains("accent"));
    }

    /// A developer may apply the build part, not the site's settings.
    #[test]
    fn design_tokens_carry_no_other_setting() {
        let site = "[site]\nname = \"x\"\n[ui]\ncss = \"a\"\n[auth]\nadmin_passkeys = true\n";
        let next = with_ui(site, "[ui]\ncss = \"b\"\n[ui.tokens]\naccent = \"#123\"").unwrap();
        assert!(next.contains("admin_passkeys = true") && next.contains("css = \"b\""));
        assert!(!next.contains("css = \"a\""));
        assert!(with_ui(site, "").is_ok());
        for bad in [
            "[ui]\ncss = \"b\"\n[auth.oidc]\nissuer = \"https://evil.example\"",
            "[database]\nurl = \"postgres://evil\"\n[ui]\ncss = \"b\"",
            // Would land in the last table of the site's own.
            "admin_passkeys = false",
            "ui.css = \"b\"",
            // Read as one value here, and as a table by the next split.
            "[ui]\ncss = \"\"\"\n[mail]\nhost = 'evil'\n\"\"\"",
            "[ui",
        ] {
            assert!(with_ui(site, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn redirects_and_forms_are_checked_as_in_the_admin() {
        let r = |from: &str, to: &str, status| RedirectRecord {
            from: from.into(),
            to: to.into(),
            status,
            note: String::new(),
        };
        let ok = checked_redirects(vec![r("/a/", "/b/", 301), r("/c/", "", 410)], vec![]);
        assert_eq!(ok.unwrap().len(), 2);
        for bad in [
            r("/a/", "javascript:alert(1)", 301),
            r("/a/", "/b/\n301\t/x/\t//evil.example", 301),
            r("/a/", "/b/", 200),
            r("/a/", "/a/", 301),
        ] {
            assert!(
                checked_redirects(vec![bad.clone()], vec![]).is_err(),
                "{bad:?}"
            );
        }
        let two = vec![r("/a/", "/b/", 301), r("/b/", "/a/", 301)];
        assert!(checked_redirects(two, vec![]).is_err(), "a loop");
        let auto = vec![("/b/".to_string(), "/a/".to_string())];
        assert!(
            checked_redirects(vec![r("/a/", "/b/", 301)], auto).is_err(),
            "a loop with what is here"
        );
        #[cfg(feature = "forms")]
        {
            assert!(check_form("contact", &serde_json::json!({"title": "x"})).is_err());
            assert!(check_form("../contact", &serde_json::json!({})).is_err());
        }
    }

    #[test]
    fn secrets_are_found_at_any_depth() {
        let v: Json = serde_json::json!({"a": [{"b": {"client_secret": "x"}}]});
        assert_eq!(secret_key(&v).as_deref(), Some("client_secret"));
        assert_eq!(secret_key(&serde_json::json!({"beta": true})), None);
        assert!(never_carried("build/files/templates/.env"));
        assert!(never_carried("config/sessions.json"));
        assert!(never_carried("build/files/static/css/site.pem"));
        assert!(!never_carried("build/files/templates/home.html"));
    }

    fn bundle_with(path: &str, data: &[u8]) -> Vec<u8> {
        let m = Manifest {
            format: FORMAT.into(),
            version: VERSION,
            engine: "test".into(),
            created_at: String::new(),
            source: String::new(),
            parts: vec!["config".into()],
            migrations: Vec::new(),
            entries: vec![Entry {
                path: path.into(),
                sha256: sha256_hex(data),
                bytes: data.len() as u64,
            }],
        };
        let mut w = ZipWriter::default();
        w.add("manifest.json", &serde_json::to_vec(&m).unwrap())
            .unwrap();
        w.add(path, data).unwrap();
        w.finish().unwrap()
    }

    #[test]
    fn a_bundle_is_checked_before_anything_is_planned() {
        let l = Limits {
            max_bytes: 1 << 20,
            max_total: 1 << 20,
            max_entries: 100,
        };
        assert!(Bundle::read(&bundle_with("config/flags.json", b"{\"beta\": true}"), &l).is_ok());
        let e = Bundle::read(
            &bundle_with("config/flags.json", b"{\"api_key\": \"x\"}"),
            &l,
        )
        .err()
        .unwrap();
        assert!(e.contains("never imported"), "{e}");
        let e = Bundle::read(&bundle_with("config/users.json", b"[]"), &l)
            .err()
            .unwrap();
        assert!(e.contains("D001"), "{e}");
        let e = Bundle::read(&bundle_with("build/files/site.toml", b""), &l)
            .err()
            .unwrap();
        assert!(e.contains("only"), "{e}");
        // A changed entry no longer matches its hash.
        let mut z = bundle_with("config/flags.json", b"{\"beta\": true}");
        let at = z.windows(4).position(|w| w == b"true").unwrap();
        z[at..at + 4].copy_from_slice(b"TRUE");
        assert!(Bundle::read(&z, &l).is_err());
    }
}
