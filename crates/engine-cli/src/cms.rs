//! Commands for database-backed sites (`content` and `publish` features):
//! `engine migrate`, `engine types`, `engine content`, `engine rebuild`, and
//! the database-aware parts of `build`, `dev` and `serve`.
//!
//! `engine content` goes through the same store (validation, optimistic
//! locking, revisions) as the admin, for scripts and quick edits.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use engine_content::schema::{self, SyncOptions};
use engine_content::store::{
    Actor, ActorKind, Changes, Item, Key, ListQuery, SaveError, Saved, Status, Working,
};
use engine_content::{ContentApp, Registry, site as content_site, value};
use engine_core::builder::{self, BuildOptions, BuildReport};

use crate::SiteArg;
use crate::db::{Conn, connect, migrations_for};

#[derive(Subcommand)]
pub enum TypesCmd {
    /// Generate a migration from changes to types/*.toml.
    Sync {
        #[command(flatten)]
        site: SiteArg,
        /// Only report what would change (exit status 1 if anything would).
        #[arg(long)]
        check: bool,
        /// Allow changes that drop columns or tables (deletes data).
        #[arg(long)]
        allow_drop: bool,
        /// Record the current types as synced without writing a migration
        /// (after a hand-written migration).
        #[arg(long)]
        snapshot_only: bool,
    },
    /// List content types, their fields, blocks and vocabularies.
    List {
        #[command(flatten)]
        site: SiteArg,
    },
}

#[derive(Subcommand)]
pub enum ContentCmd {
    /// List items of a type (published only, unless --all).
    List {
        #[command(flatten)]
        site: SiteArg,
        #[arg(value_name = "TYPE")]
        type_name: String,
        /// Include drafts.
        #[arg(long)]
        all: bool,
        #[arg(long)]
        limit: Option<i64>,
        /// newest, oldest, updated, title, <field> or -<field>.
        #[arg(long, default_value = "newest")]
        order: String,
    },
    /// Show one item (by id or slug) as JSON.
    Show {
        #[command(flatten)]
        site: SiteArg,
        #[arg(value_name = "TYPE")]
        type_name: String,
        /// The draft staged over a published item, if it has one.
        #[arg(long)]
        draft: bool,
        /// Id or slug (omit for a singleton).
        key: Option<String>,
    },
    /// Create an item.
    Create {
        #[command(flatten)]
        site: SiteArg,
        #[arg(value_name = "TYPE")]
        type_name: String,
        /// FIELD=VALUE; VALUE `@file` reads a file, `@@x` is a literal `@x`.
        #[arg(long = "set", value_name = "FIELD=VALUE")]
        set: Vec<String>,
        /// Slug (default: made from the title).
        #[arg(long)]
        slug: Option<String>,
        /// Publish it (default: draft).
        #[arg(long)]
        publish: bool,
        /// Who to record on the revision and in the audit log (default:
        /// the local user).
        #[arg(long)]
        author: Option<String>,
    },
    /// Change an item. Only the given fields change. Over a published item
    /// the change is staged as a draft; `--publish` puts it live at once.
    Set {
        #[command(flatten)]
        site: SiteArg,
        #[arg(value_name = "TYPE")]
        type_name: String,
        /// Id or slug (omit for a singleton; created if missing).
        key: Option<String>,
        #[arg(long = "set", value_name = "FIELD=VALUE")]
        set: Vec<String>,
        #[arg(long)]
        slug: Option<String>,
        #[arg(long, conflicts_with = "unpublish")]
        publish: bool,
        #[arg(long)]
        unpublish: bool,
        /// Fail if the item is no longer at this version (optimistic lock).
        /// Without it, the version read just before saving is used.
        #[arg(long)]
        expect_version: Option<i32>,
        #[arg(long)]
        author: Option<String>,
    },
    /// Publish an item, with the draft staged over it if it has one
    /// (`set TYPE KEY --publish`).
    Publish {
        #[command(flatten)]
        site: SiteArg,
        #[arg(value_name = "TYPE")]
        type_name: String,
        /// Id or slug (omit for a singleton).
        key: Option<String>,
        #[arg(long)]
        author: Option<String>,
    },
    /// Make an item a draft again (`set TYPE KEY --unpublish`).
    Unpublish {
        #[command(flatten)]
        site: SiteArg,
        #[arg(value_name = "TYPE")]
        type_name: String,
        key: Option<String>,
        #[arg(long)]
        author: Option<String>,
    },
    /// Delete an item.
    Delete {
        #[command(flatten)]
        site: SiteArg,
        #[arg(value_name = "TYPE")]
        type_name: String,
        key: String,
        #[arg(long)]
        expect_version: Option<i32>,
        #[arg(long)]
        author: Option<String>,
    },
    /// List an item's revisions, newest first.
    Revisions {
        #[command(flatten)]
        site: SiteArg,
        #[arg(value_name = "TYPE")]
        type_name: String,
        key: Option<String>,
    },
    /// Bring an item back to an earlier revision (`revisions` lists
    /// them): its fields as they were then, saved as a new version (over a
    /// published item, as a staged draft).
    Restore {
        #[command(flatten)]
        site: SiteArg,
        #[arg(value_name = "TYPE")]
        type_name: String,
        /// Id or slug (omit for a singleton).
        key: Option<String>,
        /// The revision's version to restore.
        #[arg(long = "version", value_name = "N")]
        to_version: i32,
        /// Fail if the item is no longer at this version.
        #[arg(long)]
        expect_version: Option<i32>,
        #[arg(long)]
        author: Option<String>,
    },
    /// List the terms of a vocabulary.
    Terms {
        #[command(flatten)]
        site: SiteArg,
        vocabulary: String,
    },
    /// Create items from seed/*.toml (skips items that exist).
    Seed {
        #[command(flatten)]
        site: SiteArg,
        #[arg(long, default_value = "seed")]
        author: String,
    },
    /// Write a type's items as CSV (formula-safe for spreadsheets).
    Export {
        #[command(flatten)]
        site: SiteArg,
        #[arg(value_name = "TYPE")]
        type_name: String,
        /// Only published items.
        #[arg(long)]
        published: bool,
        /// Write to this file (default: standard output).
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
    },
    /// Create or change items from a CSV file (an `id` column updates
    /// that item). Every row is checked first; each is saved through the
    /// store, audited with one batch id.
    Import {
        #[command(flatten)]
        site: SiteArg,
        #[arg(value_name = "TYPE")]
        type_name: String,
        #[arg(value_name = "FILE")]
        file: PathBuf,
        /// Publish changes to published items at once (default: they are
        /// staged as drafts over the live pages).
        #[arg(long, conflicts_with = "dry_run")]
        publish: bool,
        /// Check every row and save nothing.
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        author: Option<String>,
    },
}

impl Conn {
    pub(crate) fn app(&self) -> Result<ContentApp> {
        let migrations = migrations_for(&self.site)?;
        self.rt.block_on(ContentApp::open(
            &self.site,
            self.db.clone(),
            self.rt.handle().clone(),
            &migrations,
        ))
    }
}

pub fn types_cmd(cmd: TypesCmd) -> Result<std::process::ExitCode> {
    match cmd {
        TypesCmd::Sync {
            site,
            check,
            allow_drop,
            snapshot_only,
        } => {
            let site = site.site;
            builder::load_config(&site)?;
            let reg = Registry::load(&site)?;
            let out = schema::sync(
                &site,
                &reg,
                SyncOptions {
                    check,
                    allow_drop,
                    snapshot_only,
                },
            )?;
            if snapshot_only {
                println!("Recorded the current types as synced.");
            } else if out.plan.is_empty() && out.files.is_empty() {
                println!("Types are in sync with migrations.");
            } else {
                for s in &out.plan.summary {
                    println!("  {s}");
                }
                if out.files.is_empty() {
                    println!("(check only: nothing written)");
                    return Ok(std::process::ExitCode::FAILURE);
                }
                for f in &out.files {
                    println!("Wrote {}.", f.display());
                }
                println!("Next: engine migrate");
            }
        }
        TypesCmd::List { site } => print_types(&Registry::load(&site.site)?)?,
    }
    Ok(std::process::ExitCode::SUCCESS)
}

/// `engine types list` (and the console's `\types`).
pub(crate) fn print_types(reg: &Registry) -> Result<()> {
    {
        {
            if reg.is_empty() {
                println!("No content types (add types/<name>.toml).");
            }
            for t in reg.types() {
                println!(
                    "{}{}  ({}, table {})",
                    t.name,
                    if t.singleton { " [singleton]" } else { "" },
                    t.label,
                    t.table()
                );
                for f in &t.fields {
                    let mut extra = Vec::new();
                    if f.required {
                        extra.push("required".to_string());
                    }
                    if let Some(to) = &f.to {
                        extra.push(format!("-> {to}"));
                    }
                    if let Some(v) = &f.vocabulary {
                        extra.push(format!("vocabulary {v}"));
                    }
                    if !f.options.is_empty() {
                        extra.push(f.options.join("|"));
                    }
                    println!(
                        "  {:<20} {:<9} {}",
                        f.name,
                        f.kind.as_str(),
                        extra.join(", ")
                    );
                }
            }
            for b in reg.blocks() {
                let fields: Vec<&str> = b.fields.iter().map(|f| f.name.as_str()).collect();
                println!("block {}: {}", b.name, fields.join(", "));
            }
            let vocabs: Vec<&str> = reg.vocabularies().collect();
            if !vocabs.is_empty() {
                println!("vocabularies: {}", vocabs.join(", "));
            }
        }
    }
    Ok(())
}

fn parse_sets(
    reg: &Registry,
    type_name: &str,
    sets: &[String],
) -> Result<Vec<(String, serde_json::Value)>> {
    let t = reg.require(type_name)?;
    let mut out = Vec::new();
    for s in sets {
        let (field, raw) = s
            .split_once('=')
            .with_context(|| format!("--set `{s}`: write FIELD=VALUE"))?;
        let def = t
            .field(field)
            .with_context(|| format!("--set: `{type_name}` has no field `{field}`"))?;
        let text = if let Some(lit) = raw.strip_prefix("@@") {
            format!("@{lit}")
        } else if let Some(path) = raw.strip_prefix('@') {
            std::fs::read_to_string(path)
                .with_context(|| format!("--set {field}: reading {path}"))?
        } else {
            raw.to_string()
        };
        let v = value::from_text(def, &text).map_err(|e| anyhow::anyhow!("--set {field}: {e}"))?;
        out.push((field.to_string(), v));
    }
    Ok(out)
}

fn find(app: &ContentApp, type_name: &str, key: Option<&str>) -> Result<Item> {
    let t = app.store.registry().require(type_name)?;
    let item = match key {
        Some(k) => app
            .rt
            .block_on(app.store.get(type_name, &Key::parse(k), None))?,
        None if t.singleton => app.rt.block_on(app.store.singleton(type_name))?,
        None => bail!("give the id or slug of the {type_name} to use"),
    };
    item.with_context(|| match key {
        Some(k) => format!("no {type_name} {}", Key::parse(k)),
        None => format!("the {type_name} singleton does not exist yet"),
    })
}

/// The draft a change to `item` is based on: the one staged over it when it
/// is published, else the item.
fn draft_of(app: &ContentApp, item: &Item) -> Result<Working> {
    app.rt
        .block_on(app.store.working(&item.content_type, &Key::Id(item.id)))?
        .with_context(|| format!("{} #{} was deleted meanwhile", item.content_type, item.id))
}

/// Say what a save did, and whether the live page changed.
fn report(app: &ContentApp, verb: &str, done: &Saved) {
    if done.is_staged() {
        saved(app, &format!("{verb} as a staged draft:"), done.item());
        println!(
            "the live page is unchanged; publish with: engine content publish {} {}",
            done.item().content_type,
            done.item().id
        );
    } else {
        saved(app, verb, done.item());
    }
}

fn title_of(app: &ContentApp, i: &Item) -> String {
    app.store
        .registry()
        .get(&i.content_type)
        .and_then(|t| t.title_field.as_ref())
        .and_then(|f| i.fields.get(f))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn saved(app: &ContentApp, verb: &str, i: &Item) {
    println!(
        "{verb} {} #{} `{}` ({}, version {}): {}",
        i.content_type,
        i.id,
        i.slug,
        i.status.as_str(),
        i.version,
        title_of(app, i)
    );
}

fn save_error(e: SaveError) -> anyhow::Error {
    anyhow::Error::new(e)
}

impl ContentCmd {
    fn site(&self) -> &Path {
        match self {
            ContentCmd::List { site, .. }
            | ContentCmd::Show { site, .. }
            | ContentCmd::Create { site, .. }
            | ContentCmd::Set { site, .. }
            | ContentCmd::Publish { site, .. }
            | ContentCmd::Unpublish { site, .. }
            | ContentCmd::Delete { site, .. }
            | ContentCmd::Revisions { site, .. }
            | ContentCmd::Restore { site, .. }
            | ContentCmd::Terms { site, .. }
            | ContentCmd::Export { site, .. }
            | ContentCmd::Import { site, .. }
            | ContentCmd::Seed { site, .. } => &site.site,
        }
    }

    /// Record changes as `who` unless the command names its own author
    /// (the console's `--as`).
    #[cfg(feature = "roles")]
    pub(crate) fn act_as(&mut self, who: &str) {
        match self {
            ContentCmd::Create { author, .. }
            | ContentCmd::Set { author, .. }
            | ContentCmd::Publish { author, .. }
            | ContentCmd::Unpublish { author, .. }
            | ContentCmd::Delete { author, .. }
            | ContentCmd::Restore { author, .. }
            | ContentCmd::Import { author, .. } => {
                *author = Some(who.to_string());
            }
            _ => {}
        }
    }

    /// Whether the command changes content (refused by `console --read-only`).
    pub(crate) fn writes(&self) -> bool {
        matches!(
            self,
            ContentCmd::Create { .. }
                | ContentCmd::Set { .. }
                | ContentCmd::Publish { .. }
                | ContentCmd::Unpublish { .. }
                | ContentCmd::Delete { .. }
                | ContentCmd::Restore { .. }
                | ContentCmd::Seed { .. }
        ) || matches!(self, ContentCmd::Import { dry_run: false, .. })
    }
}

/// The console's `\content ARGS`: the arguments of `engine content`.
#[derive(clap::Parser)]
#[command(
    name = "\\content",
    no_binary_name = true,
    disable_help_subcommand = true
)]
struct ConsoleContent {
    #[command(subcommand)]
    cmd: ContentCmd,
}

pub(crate) fn parse_content_args(args: &[String]) -> Result<ContentCmd> {
    use clap::Parser as _;
    ConsoleContent::try_parse_from(args)
        .map(|c| c.cmd)
        .map_err(|e| anyhow::anyhow!("{}", e.render().to_string().trim_end()))
}

pub fn content_cmd(cmd: ContentCmd) -> Result<()> {
    let conn = connect(cmd.site())?;
    let app = conn.app()?;
    content_with(&app, cmd, ActorKind::Cli)
}

/// Run a content command on an open site (the command line, `kind` cli,
/// and the console): the store the admin uses.
pub(crate) fn content_with(app: &ContentApp, cmd: ContentCmd, kind: ActorKind) -> Result<()> {
    let actor = |author: Option<String>| match kind {
        ActorKind::Console if author.is_none() => Actor::console(),
        ActorKind::Cli if author.is_none() => Actor::cli(None),
        k => Actor::new(k, author),
    };
    let rt = &app.rt;
    let store = &app.store;
    let site = app.dir.clone();
    let publish_kind = matches!(cmd, ContentCmd::Publish { .. });
    match cmd {
        ContentCmd::List {
            type_name,
            all,
            limit,
            order,
            ..
        } => {
            let items = rt.block_on(store.list(
                &type_name,
                &ListQuery {
                    status: (!all).then_some(Status::Published),
                    limit,
                    order,
                    ..Default::default()
                },
            ))?;
            println!(
                "{:>5}  {:<32} {:<9} {:>3}  title",
                "id", "slug", "status", "v"
            );
            for i in &items {
                println!(
                    "{:>5}  {:<32} {:<9} {:>3}  {}",
                    i.id,
                    i.slug,
                    i.status.as_str(),
                    i.version,
                    title_of(app, i)
                );
            }
            println!(
                "({} item{})",
                items.len(),
                if items.len() == 1 { "" } else { "s" }
            );
        }
        ContentCmd::Show {
            type_name,
            key,
            draft,
            ..
        } => {
            let mut item = find(app, &type_name, key.as_deref())?;
            if draft {
                item = draft_of(app, &item)?.draft().clone();
            }
            println!("{}", serde_json::to_string_pretty(&item)?);
        }
        ContentCmd::Create {
            type_name,
            set,
            slug,
            publish,
            author,
            ..
        } => {
            let changes = Changes {
                fields: parse_sets(store.registry(), &type_name, &set)?,
                slug,
                status: Some(if publish {
                    Status::Published
                } else {
                    Status::Draft
                }),
                ..Default::default()
            };
            let item = rt
                .block_on(store.create(&type_name, &changes, &actor(author.clone())))
                .map_err(save_error)?;
            saved(app, "created", &item);
        }
        ContentCmd::Set {
            type_name,
            key,
            set,
            slug,
            publish,
            unpublish,
            expect_version,
            author,
            ..
        } => {
            let t = store.registry().require(&type_name)?.clone();
            let changes = Changes {
                fields: parse_sets(store.registry(), &type_name, &set)?,
                slug,
                status: if publish {
                    Some(Status::Published)
                } else if unpublish {
                    Some(Status::Draft)
                } else {
                    None
                },
                ..Default::default()
            };
            let existing = if key.is_none() && t.singleton {
                rt.block_on(store.singleton(&type_name))?
            } else {
                Some(find(app, &type_name, key.as_deref())?)
            };
            match existing {
                Some(cur) => {
                    let version = match expect_version {
                        Some(v) => v,
                        None => draft_of(app, &cur)?.draft().version,
                    };
                    let done = rt
                        .block_on(store.save(&type_name, cur.id, version, &changes, &actor(author)))
                        .map_err(save_error)?;
                    report(app, "saved", &done);
                }
                None => {
                    let item = rt
                        .block_on(store.create(&type_name, &changes, &actor(author)))
                        .map_err(save_error)?;
                    saved(app, "saved", &item);
                }
            }
        }
        ContentCmd::Publish {
            type_name,
            key,
            author,
            ..
        }
        | ContentCmd::Unpublish {
            type_name,
            key,
            author,
            ..
        } => {
            let publish = publish_kind;
            let cur = find(app, &type_name, key.as_deref())?;
            let w = draft_of(app, &cur)?;
            let (version, had_draft) = (w.draft().version, w.is_staged());
            let changes = Changes {
                status: Some(if publish {
                    Status::Published
                } else {
                    Status::Draft
                }),
                ..Default::default()
            };
            let done = rt
                .block_on(store.save(&type_name, cur.id, version, &changes, &actor(author)))
                .map_err(save_error)?;
            saved(
                app,
                if publish { "published" } else { "unpublished" },
                done.item(),
            );
            if had_draft {
                println!(
                    "{}",
                    if publish {
                        "with the draft staged over it"
                    } else {
                        "the draft staged over it is now the item's draft"
                    }
                );
            }
        }
        ContentCmd::Delete {
            type_name,
            key,
            expect_version,
            author,
            ..
        } => {
            let cur = find(app, &type_name, Some(&key))?;
            let staged = draft_of(app, &cur)?.staged.is_some();
            rt.block_on(store.delete(&type_name, cur.id, expect_version, &actor(author)))
                .map_err(save_error)?;
            println!(
                "deleted {type_name} #{} `{}`{}",
                cur.id,
                cur.slug,
                if staged {
                    " and the draft staged over it"
                } else {
                    ""
                }
            );
        }
        ContentCmd::Revisions { type_name, key, .. } => {
            let cur = find(app, &type_name, key.as_deref())?;
            for r in rt.block_on(store.revisions(&type_name, cur.id))? {
                println!(
                    "v{:<4} {:<7} {}  by {}",
                    r.version,
                    r.op,
                    r.created_at,
                    r.author.as_deref().unwrap_or("-")
                );
            }
        }
        ContentCmd::Restore {
            type_name,
            key,
            to_version,
            expect_version,
            author,
            ..
        } => {
            let cur = find(app, &type_name, key.as_deref())?;
            let version = match expect_version {
                Some(v) => v,
                None => draft_of(app, &cur)?.draft().version,
            };
            let done = rt
                .block_on(store.restore(
                    &type_name,
                    cur.id,
                    to_version,
                    version,
                    |_| true,
                    &actor(author),
                ))
                .map_err(save_error)?;
            report(app, &format!("restored version {to_version} as"), &done);
        }
        ContentCmd::Terms { vocabulary, .. } => {
            for t in rt.block_on(store.terms(&vocabulary))? {
                println!("{:>5}  {:<24} {}", t.id, t.slug, t.name);
            }
        }
        ContentCmd::Export {
            type_name,
            published,
            out,
            ..
        } => crate::contrib::export_content(app, &type_name, published, out.as_deref())?,
        ContentCmd::Import {
            type_name,
            file,
            dry_run,
            publish,
            author,
            ..
        } => crate::contrib::import_content(
            app,
            &type_name,
            &file,
            dry_run,
            publish,
            &actor(author),
        )?,
        ContentCmd::Seed { author, .. } => {
            let report = rt.block_on(engine_content::seed::seed_dir(
                store,
                &site,
                &Actor::new(kind, Some(author)),
            ))?;
            for (t, s) in &report.created {
                println!("created {t} `{s}`");
            }
            println!(
                "Seeded {} item(s); {} already existed.",
                report.created.len(),
                report.skipped.len()
            );
        }
    }
    Ok(())
}

/// `engine build` for a site with database content. `Ok(None)` if the site
/// has none (the plain build applies).
pub fn build(site: &Path, opts: &BuildOptions) -> Result<Option<BuildReport>> {
    let (cfg, _) = builder::load_config(site)?;
    if !content_site::uses_content(site, &cfg) {
        return Ok(None);
    }
    use engine_core::timings::time;
    let conn = time("connect", || connect(site))?;
    let report = build_on(site, opts, &cfg, &conn.db, conn.rt.handle())?;
    // Every page was written again: the CDN's copies go too.
    #[cfg(all(feature = "jobs", feature = "publish"))]
    conn.rt.block_on(crate::jobs::queue_purge(
        &conn.db,
        &cfg.cache.cdn,
        &[],
        true,
    ));
    time("close database", move || drop(conn));
    Ok(Some(report))
}

/// [`build`] of a content site on a database already connected (the test
/// client builds on its own test database). Blocks on `rt`.
pub(crate) fn build_on(
    site: &Path,
    opts: &BuildOptions,
    cfg: &engine_core::config::SiteConfig,
    db: &engine_db::Db,
    rt: &tokio::runtime::Handle,
) -> Result<BuildReport> {
    use engine_core::timings::time;
    let mut extra = time("extensions", || {
        crate::wiring::extras(site, cfg, Some(db), rt)
    })?
    .list;
    #[cfg(feature = "publish")]
    let report = {
        let cms = time("open site", || {
            rt.block_on(engine_publish::CmsSite::open(site, db.clone(), rt.clone()))
        })?;
        extra.extend(time("extensions", || {
            crate::wiring::content_extras(cfg, db, rt, &cms.content)
        })?);
        time("search index", || reindex(cfg, db, rt, &cms.content))?;
        let cms = cms.with_extensions(extra);
        cms.build(opts)?
    };
    #[cfg(not(feature = "publish"))]
    let report = {
        let migrations = migrations_for(site)?;
        let mut app = rt.block_on(ContentApp::open(site, db.clone(), rt.clone(), &migrations))?;
        extra.extend(crate::wiring::content_extras(cfg, db, rt, &app.content)?);
        reindex(cfg, db, rt, &app.content)?;
        app.extra = extra;
        builder::build_site_with(site, opts, Some(app.extension()))?
    };
    Ok(report)
}

/// Rebuild the search index (`search` feature) before pages that show
/// results are rendered.
#[allow(unused_variables)]
fn reindex(
    cfg: &engine_core::config::SiteConfig,
    db: &engine_db::Db,
    rt: &tokio::runtime::Handle,
    content: &engine_content::ContentSite,
) -> Result<()> {
    #[cfg(feature = "search")]
    {
        let idx = crate::wiring::search_index(cfg, db, content)?;
        let n = rt.block_on(idx.reindex_all())?;
        println!("Search index: {n} document(s).");
    }
    Ok(())
}

/// A build function for `engine dev` that keeps one connection open.
pub type DevBuild = Box<dyn Fn(&Path, &BuildOptions) -> Result<BuildReport> + Send + Sync>;

pub fn dev_builder(site: &Path) -> Result<Option<DevBuild>> {
    let (cfg, _) = builder::load_config(site)?;
    if !content_site::uses_content(site, &cfg) {
        return Ok(None);
    }
    let conn = connect(site)?;
    Ok(Some(Box::new(move |site: &Path, opts: &BuildOptions| {
        // Reopen per build so edited type files and templates are picked up.
        let (cfg, _) = builder::load_config(site)?;
        let mut extra = crate::wiring::extras(site, &cfg, Some(&conn.db), conn.rt.handle())?.list;
        #[cfg(feature = "publish")]
        {
            let cms = conn.rt.block_on(engine_publish::CmsSite::open(
                site,
                conn.db.clone(),
                conn.rt.handle().clone(),
            ))?;
            extra.extend(crate::wiring::content_extras(
                &cfg,
                &conn.db,
                conn.rt.handle(),
                &cms.content,
            )?);
            reindex(&cfg, &conn.db, conn.rt.handle(), &cms.content)?;
            cms.with_extensions(extra).build(opts)
        }
        #[cfg(not(feature = "publish"))]
        {
            let mut app = conn.app()?;
            extra.extend(crate::wiring::content_extras(
                &cfg,
                &conn.db,
                conn.rt.handle(),
                &app.content,
            )?);
            reindex(&cfg, &conn.db, conn.rt.handle(), &app.content)?;
            app.extra = extra;
            builder::build_site_with(site, opts, Some(app.extension()))
        }
    })))
}

/// The site's publisher: to the output folder, or with `[publish] target =
/// "s3"` to the bucket (`s3` feature). Blocks; call off the runtime.
#[cfg(feature = "publish")]
#[allow(unused_variables)]
pub fn publisher(
    cms: &engine_publish::CmsSite,
    site: &Path,
    cfg: &engine_core::config::SiteConfig,
    rt: &tokio::runtime::Handle,
) -> Result<engine_publish::Publisher> {
    #[cfg(feature = "s3")]
    if let Some(s3) = crate::s3::open(site, cfg)? {
        println!(
            "Publishing to {}. No render-on-miss with a bucket: `engine build` renders every \
             page ahead.",
            s3.describe()
        );
        return cms.publisher_with(crate::s3::target(s3, cms, rt)?);
    }
    cms.publisher()
}

#[cfg(feature = "publish")]
/// The publish lock for a command run by hand, or a refusal naming the
/// node that leads (DECISIONS.md, "Published output in generations").
fn take_publish_lock(conn: &Conn) -> Result<engine_db::leader::Held> {
    use engine_db::leader::{PUBLISH_KEY, holder, try_take};
    conn.rt.block_on(async {
        match try_take(&conn.db, PUBLISH_KEY).await? {
            Some(held) => Ok(held),
            None => {
                let who = holder(&conn.db, PUBLISH_KEY)
                    .await
                    .ok()
                    .and_then(|(w, _)| w)
                    .unwrap_or_else(|| "another process".to_string());
                bail!(
                    "{who} holds the publish lock: a serving node leads and publishes, and two \
                     builds would race. Not rebuilding here; use the Site maintenance page, \
                     which queues the rebuild for the leader, or run this when no node serves"
                )
            }
        }
    })
}

/// `engine rebuild [--tag T]...`.
#[cfg(feature = "publish")]
pub fn rebuild(site: &Path, tags: &[String]) -> Result<()> {
    use engine_core::tags::CacheTag;
    let tags: Vec<CacheTag> = tags
        .iter()
        .map(|t| t.parse::<CacheTag>().map_err(anyhow::Error::from))
        .collect::<Result<_>>()?;
    let conn = connect(site)?;
    // One publisher at a time: a serving node that leads builds too, and two
    // builds would race over the generation folder. Held until this returns.
    let _lock = take_publish_lock(&conn)?;
    let (cfg, _) = builder::load_config(site)?;
    let mut extra = crate::wiring::extras(site, &cfg, Some(&conn.db), conn.rt.handle())?.list;
    let cms = conn.rt.block_on(engine_publish::CmsSite::open(
        site,
        conn.db.clone(),
        conn.rt.handle().clone(),
    ))?;
    extra.extend(crate::wiring::content_extras(
        &cfg,
        &conn.db,
        conn.rt.handle(),
        &cms.content,
    )?);
    if tags.is_empty() {
        reindex(&cfg, &conn.db, conn.rt.handle(), &cms.content)?;
    }
    let cms = cms.with_extensions(extra);
    let publisher = publisher(&cms, site, &cfg, conn.rt.handle())?;
    let report = if tags.is_empty() {
        publisher.rebuild_all()?
    } else {
        publisher.rebuild_tags(&tags)?
    };
    println!("{}", report.summary());
    // The CDN's copies of what was re-rendered (`[cache.cdn] purge`).
    #[cfg(feature = "jobs")]
    conn.rt.block_on(crate::jobs::queue_purge(
        &conn.db,
        &cfg.cache.cdn,
        &report.tags,
        tags.is_empty(),
    ));
    if !report.errors.is_empty() {
        bail!("{} page(s) failed to render", report.errors.len());
    }
    Ok(())
}

#[cfg(feature = "search")]
#[derive(clap::Subcommand)]
pub enum SearchCmd {
    /// Rebuild the whole index from the published content.
    Reindex {
        #[command(flatten)]
        site: SiteArg,
    },
    /// Run a query and print the results, the correction when a typo was
    /// corrected, why each result ranks where it does, and the facets.
    Query {
        #[command(flatten)]
        site: SiteArg,
        /// What to look for.
        query: String,
        /// Only this content type.
        #[arg(long = "type")]
        content_type: Option<String>,
        #[arg(long, default_value_t = 10)]
        limit: i64,
        /// Only results with this facet value, as `name=value` (one per
        /// facet).
        #[arg(long = "filter", value_name = "NAME=VALUE")]
        filters: Vec<String>,
        /// Search as a page in this language does (a multilingual site).
        #[arg(long)]
        locale: Option<String>,
    },
}

#[cfg(feature = "search")]
pub fn search_cmd(cmd: SearchCmd) -> Result<()> {
    let site = match &cmd {
        SearchCmd::Reindex { site } | SearchCmd::Query { site, .. } => site.site.clone(),
    };
    let (cfg, _) = builder::load_config(&site)?;
    let conn = connect(&site)?;
    let app = conn.app()?;
    let idx = crate::wiring::search_index(&cfg, &conn.db, &app.content)?;
    match cmd {
        SearchCmd::Reindex { .. } => {
            let n = conn.rt.block_on(idx.reindex_all())?;
            println!("Search index: {n} document(s).");
        }
        SearchCmd::Query {
            query,
            content_type,
            limit,
            filters,
            locale,
            ..
        } => {
            let filters = filters
                .iter()
                .map(|f| match f.split_once('=') {
                    Some((n, v)) if idx.config().facets.iter().any(|x| x == n) => {
                        Ok((n.to_string(), v.to_string()))
                    }
                    _ => bail!("--filter {f}: give a facet of `[search] facets` as name=value"),
                })
                .collect::<Result<Vec<_>>>()?;
            if let Some(l) = &locale
                && idx.locales().is_none_or(|ls| ls.get(l).is_none())
            {
                bail!("--locale {l}: this site has no such language to search in");
            }
            let req = engine_search::Request {
                q: &query,
                type_name: content_type.as_deref(),
                limit,
                page: 1,
                locale: locale.as_deref(),
                filters: &filters,
                exact: false,
            };
            let r = conn.rt.block_on(idx.find(&req))?;
            // Why the hits of the query that found them rank as they do.
            let ran = engine_search::Request {
                q: &r.query,
                ..req.clone()
            };
            let why = conn.rt.block_on(idx.why(&ran, &r.hits))?;
            if let Some(typed) = &r.typed {
                println!("nothing for {typed:?}; corrected to {:?}", r.query);
            }
            println!("{} result(s) for {:?}", r.total, r.query);
            if let Some(w) = why.first() {
                println!("searched for: {}", w.query);
            }
            for h in &r.hits {
                println!(
                    "{:>8.3}  {} #{}  {}  {}",
                    h.rank,
                    h.content_type,
                    h.id,
                    h.url.as_deref().unwrap_or_default(),
                    h.title
                );
                if let Some(w) = why
                    .iter()
                    .find(|w| w.item_id == h.id && w.content_type == h.content_type)
                {
                    println!(
                        "          words {:.3} (title alone {:.3}, text alone {:.3}) \
                         x type {:.2} x newer {:.2}",
                        w.words, w.title, w.body, w.type_boost, w.newer
                    );
                }
            }
            for f in &r.facets {
                println!("{} ({}):", f.label, f.name);
                for v in &f.values {
                    println!(
                        "{:>8}  {}{}{}",
                        v.count,
                        v.value,
                        if v.label == v.value {
                            String::new()
                        } else {
                            format!("  {}", v.label)
                        },
                        if v.selected { "  (chosen)" } else { "" }
                    );
                }
            }
        }
    }
    Ok(())
}
