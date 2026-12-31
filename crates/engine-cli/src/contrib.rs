//! The contrib set on the command line (DECISIONS.md, "Contrib set and
//! SEO"): `engine content export|import`, `engine redirects`, and the
//! console's `--as EMAIL`, which checks every content command against one
//! account's roles and object grants.

use std::path::Path;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use engine_content::ContentApp;
use engine_content::redirects::{Input, Redirects};
use engine_content::scope::Scope;
use engine_content::store::{Actor, ListQuery, Status};

use crate::SiteArg;

/// `engine content export`.
pub(crate) fn export_content(
    app: &ContentApp,
    type_name: &str,
    published: bool,
    out: Option<&Path>,
    granted: Option<engine_content::store::Granted>,
) -> Result<()> {
    let t = app.store.registry().require(type_name)?.clone();
    let max = engine_content::csv::Limits::for_machine().max_rows;
    let mut items = Vec::new();
    loop {
        let page = app.rt.block_on(app.store.list(
            type_name,
            &ListQuery {
                status: published.then_some(Status::Published),
                order: "oldest".into(),
                limit: Some(1000),
                offset: items.len() as i64,
                granted: granted.clone(),
                ..Default::default()
            },
        ))?;
        let n = page.len();
        items.extend(page);
        if n < 1000 || items.len() >= max {
            break;
        }
    }
    items.truncate(max);
    let cols = engine_content::exchange::columns(&t, |_| true);
    let csv = engine_content::exchange::to_csv(&t, &items, &cols);
    match out {
        Some(p) => {
            std::fs::write(p, csv).with_context(|| format!("writing {}", p.display()))?;
            eprintln!(
                "{} {type_name} item(s) written to {}",
                items.len(),
                p.display()
            );
        }
        None => print!("{csv}"),
    }
    Ok(())
}

/// `engine content import`.
pub(crate) fn import_content(
    app: &ContentApp,
    type_name: &str,
    file: &Path,
    dry_run: bool,
    publish: bool,
    within: Option<Scope>,
    actor: &Actor,
) -> Result<()> {
    let t = app.store.registry().require(type_name)?.clone();
    let text = read_limited(file)?;
    let table = engine_content::csv::parse(&text, &engine_content::csv::Limits::for_machine())
        .map_err(anyhow::Error::msg)?;
    let mut rows = engine_content::exchange::check(&app.store, &t, &table, |_| true)
        .map_err(anyhow::Error::msg)?;
    if let Some(scope) = &within {
        let ids: Vec<i64> = rows.iter().filter_map(|r| r.id).collect();
        let covered = app.rt.block_on(app.store.covered(type_name, scope, &ids))?;
        for r in &mut rows {
            r.changes.within = within.clone();
            if r.id.is_some_and(|id| !covered.contains(&id)) {
                let why = "is outside the account's role's limits (or does not exist)";
                r.errors.push(("id".into(), why.into()));
            }
        }
    }
    let batch = engine_content::lifecycle::new_batch();
    let actor = actor.clone().with_batch(batch.clone());
    let (mut saved, mut failed, mut staged) = (0usize, 0usize, 0usize);
    for r in &rows {
        if !r.errors.is_empty() {
            failed += 1;
            println!("line {}: {}: {}", r.line, r.label, errors_text(&r.errors));
            continue;
        }
        if dry_run {
            continue;
        }
        let res = app.rt.block_on(engine_content::exchange::save_row(
            &app.store, type_name, r, publish, &actor,
        ));
        match res {
            Ok(d) => {
                saved += 1;
                staged += usize::from(d.is_staged());
            }
            Err(e) => {
                failed += 1;
                println!("line {}: {}: {e}", r.line, r.label);
            }
        }
    }
    if dry_run {
        println!(
            "Dry run: {} row(s) checked, {} with errors. Nothing was saved.",
            rows.len(),
            failed
        );
    } else {
        println!("{saved} row(s) saved, {failed} failed (batch {batch}).");
        if staged > 0 {
            println!(
                "{staged} of them staged as drafts over published items; the live pages are \
                 unchanged (--publish puts them live)."
            );
        }
    }
    if failed > 0 {
        bail!("{failed} row(s) were not imported");
    }
    Ok(())
}

fn read_limited(file: &Path) -> Result<String> {
    let limit = engine_content::csv::Limits::for_machine().max_bytes as u64;
    let len = std::fs::metadata(file)
        .with_context(|| format!("reading {}", file.display()))?
        .len();
    if len > limit {
        bail!(
            "{} is {} KiB; this machine takes up to {} KiB per import ([limits] csv_import_mb)",
            file.display(),
            len / 1024,
            limit / 1024
        );
    }
    std::fs::read_to_string(file)
        .with_context(|| format!("reading {} as UTF-8 text", file.display()))
}

fn errors_text(e: &[(String, String)]) -> String {
    e.iter()
        .map(|(f, m)| {
            if f == "_" {
                m.clone()
            } else {
                format!("{f}: {m}")
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// `engine redirects`.
#[derive(Subcommand)]
pub enum RedirectsCmd {
    /// List the redirects.
    List {
        #[command(flatten)]
        site: SiteArg,
    },
    /// Add or change the redirect from FROM.
    Set {
        #[command(flatten)]
        site: SiteArg,
        from: String,
        /// Where to (empty with --status 410).
        #[arg(default_value = "")]
        to: String,
        /// 301 (default), 302 or 410.
        #[arg(long, default_value = "301")]
        status: String,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Remove the redirect from FROM.
    Remove {
        #[command(flatten)]
        site: SiteArg,
        from: String,
    },
    /// Write the redirects as CSV to standard output.
    Export {
        #[command(flatten)]
        site: SiteArg,
    },
    /// Add or change redirects from a CSV file (`from,to,status,note`).
    Import {
        #[command(flatten)]
        site: SiteArg,
        file: std::path::PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
}

pub fn redirects_cmd(cmd: RedirectsCmd) -> Result<()> {
    let site = match &cmd {
        RedirectsCmd::List { site }
        | RedirectsCmd::Set { site, .. }
        | RedirectsCmd::Remove { site, .. }
        | RedirectsCmd::Export { site }
        | RedirectsCmd::Import { site, .. } => site.site.clone(),
    };
    let conn = crate::db::connect(&site)?;
    conn.ensure_migrated()?;
    let r = Redirects::new(conn.db.clone());
    let rt = &conn.rt;
    let actor = Actor::cli(None);
    match cmd {
        RedirectsCmd::List { .. } => {
            let rows = rt.block_on(r.all())?;
            for x in &rows {
                println!(
                    "{}  {:<40} {}{}",
                    x.status,
                    x.from,
                    x.to,
                    if x.auto { "  (slug change)" } else { "" }
                );
            }
            println!(
                "({} redirect{})",
                rows.len(),
                if rows.len() == 1 { "" } else { "s" }
            );
        }
        RedirectsCmd::Set {
            from,
            to,
            status,
            note,
            ..
        } => {
            let input = Input {
                from,
                to,
                status,
                note,
            };
            let from = input.from.trim().to_string();
            let existing = rt.block_on(r.all())?.into_iter().find(|x| x.from == from);
            let saved = rt
                .block_on(r.save(existing.as_ref().map(|x| x.id), None, &input, &actor))
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!("{}  {} {}", saved.status, saved.from, saved.to);
        }
        RedirectsCmd::Remove { from, .. } => {
            let Some(x) = rt
                .block_on(r.all())?
                .into_iter()
                .find(|x| x.from == from.trim())
            else {
                bail!("there is no redirect from {from}");
            };
            rt.block_on(r.delete(x.id, x.version, &actor))
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!("removed the redirect from {}", x.from);
        }
        RedirectsCmd::Export { .. } => {
            print!(
                "{}",
                engine_content::redirects::to_csv(&rt.block_on(r.all())?)
            );
        }
        RedirectsCmd::Import { file, dry_run, .. } => {
            let text = read_limited(&file)?;
            let rows = engine_content::redirects::from_csv(&text).map_err(anyhow::Error::msg)?;
            let batch = engine_content::lifecycle::new_batch();
            let results =
                rt.block_on(r.import(&rows, dry_run, &actor.with_batch(batch.clone())))?;
            let failed: Vec<_> = results.iter().filter(|x| x.outcome == "failed").collect();
            for f in &failed {
                println!("line {}: {}: {}", f.line, f.from, errors_text(&f.errors));
            }
            println!(
                "{} row(s) {}, {} failed{}.",
                results.len() - failed.len(),
                if dry_run { "would be saved" } else { "saved" },
                failed.len(),
                if dry_run {
                    " (dry run: nothing was saved)".to_string()
                } else {
                    format!(" (batch {batch})")
                }
            );
            if !failed.is_empty() {
                bail!("{} row(s) were not imported", failed.len());
            }
        }
    }
    // A running server rewrites the redirect file from the change feed;
    // without one, write it now so the next `engine serve` has it.
    let (cfg, _) = engine_core::builder::load_config(&site)?;
    let out = engine_core::builder::output_dir(&site, &cfg, &Default::default());
    if out.is_dir() {
        rt.block_on(r.write_file(&out))?;
    }
    Ok(())
}

/// What a content command may reach when it runs as an account; everything
/// by default (the command line itself).
#[derive(Default)]
pub(crate) struct Reach {
    /// The items a list or an export holds.
    pub granted: Option<engine_content::store::Granted>,
    /// The part of the type a save is held to.
    pub within: Option<Scope>,
}

/// Who console commands act as (`engine console --as EMAIL`): each content
/// command is checked against that account's roles and object grants.
#[cfg(feature = "roles")]
pub(crate) struct ActingAs {
    pub email: String,
    pub access: engine_auth::Access,
}

#[cfg(feature = "roles")]
impl ActingAs {
    /// The active account `email`'s rights.
    pub(crate) fn load(
        auth: &engine_auth::Auth,
        rt: &tokio::runtime::Runtime,
        email: &str,
    ) -> Result<ActingAs> {
        let access = rt
            .block_on(engine_auth::objects::access_of(auth, email))?
            .with_context(|| format!("there is no active account `{email}`"))?;
        Ok(ActingAs {
            email: engine_auth::normalize_email(email),
            access,
        })
    }

    /// The rights on one item.
    fn on_item(&self, app: &ContentApp, ty: &str, id: i64) -> Result<engine_auth::Access> {
        let g = app.rt.block_on(engine_auth::objects::actions_on_one(
            app.store.db(),
            &self.access,
            ty,
            id,
        ))?;
        let covered = match self.access.limit(ty) {
            Some(scope) => !app
                .rt
                .block_on(app.store.covered(ty, scope, &[id]))?
                .is_empty(),
            None => true,
        };
        Ok(self.access.for_item(ty, g, |_| covered))
    }

    /// Refuse `cmd` unless the account may run it; else what it may reach.
    pub(crate) fn check(&self, app: &ContentApp, cmd: &crate::cms::ContentCmd) -> Result<Reach> {
        use crate::cms::ContentCmd as C;
        use engine_auth::{Action, FieldAccess};
        use engine_content::store::Key;
        let deny =
            |what: &str| -> anyhow::Error { anyhow::anyhow!("{} may not {what}", self.email) };
        let item = |ty: &str, key: Option<&str>| -> Result<(i64, engine_auth::Access)> {
            let t = app.store.registry().require(ty)?;
            let found = match key {
                Some(k) => app.rt.block_on(app.store.get(ty, &Key::parse(k), None))?,
                None if t.singleton => app.rt.block_on(app.store.singleton(ty))?,
                None => bail!("give the id or slug of the {ty} to use"),
            };
            let Some(i) = found else {
                bail!("no {ty} {}", key.unwrap_or(""));
            };
            let acc = self.on_item(app, ty, i.id)?;
            if !acc.can(ty, Action::View) {
                bail!("no {ty} {}", key.unwrap_or(""));
            }
            Ok((i.id, acc))
        };
        let fields_ok =
            |acc: &engine_auth::Access, ty: &str, sets: &[String], a: Action| -> Result<()> {
                for s in sets {
                    let f = s.split_once('=').map_or(s.as_str(), |(f, _)| f);
                    if acc.field(ty, f, a) != FieldAccess::Write {
                        return Err(deny(&format!("change `{f}` of {ty} items")));
                    }
                }
                Ok(())
            };
        let held = |ty: &str| Reach {
            granted: None,
            within: self.access.limit(ty).cloned(),
        };
        match cmd {
            C::List { type_name, .. } | C::Export { type_name, .. } => {
                if !self.access.can_some(type_name, Action::View) {
                    return Err(deny(&format!("see {type_name} items")));
                }
                // Ordering by a field it may not read would leak it; an
                // export holds every field.
                let t = app.store.registry().require(type_name)?;
                let hidden: Vec<&str> = t
                    .fields
                    .iter()
                    .filter(|f| {
                        self.access.field(type_name, &f.name, Action::View) == FieldAccess::None
                    })
                    .map(|f| f.name.as_str())
                    .collect();
                if let C::List { order, .. } = cmd {
                    let name = order.strip_prefix('-').unwrap_or(order);
                    let name = if name == "title" {
                        t.title_field.as_deref().unwrap_or("")
                    } else {
                        name
                    };
                    if hidden.contains(&name) {
                        return Err(deny(&format!("order {type_name} items by `{name}`")));
                    }
                }
                if matches!(cmd, C::Export { .. }) && !hidden.is_empty() {
                    return Err(deny(&format!(
                        "export {type_name} items (it may not read {})",
                        hidden.join(", ")
                    )));
                }
                if self.access.needs_item_filter(type_name) {
                    if matches!(cmd, C::Export { .. })
                        && !self.access.role_can(type_name, Action::View)
                    {
                        return Err(deny(&format!(
                            "export {type_name} items (their roles do not open the whole type)"
                        )));
                    }
                    let granted = engine_content::store::Granted {
                        user_id: self.access.user_id.unwrap_or(0),
                        roles: self.access.roles.clone(),
                        action: "view",
                        within: self.access.limit(type_name).cloned(),
                    };
                    return Ok(Reach {
                        granted: Some(granted),
                        within: None,
                    });
                }
            }
            C::Show { type_name, key, .. } | C::Revisions { type_name, key, .. } => {
                item(type_name, key.as_deref())?;
            }
            C::Create {
                type_name,
                set,
                publish,
                ..
            } => {
                let acc = self.access.for_new(type_name);
                if !acc.can(type_name, Action::Create) {
                    return Err(deny(&format!("create {type_name} items")));
                }
                if *publish && !acc.can(type_name, Action::Publish) {
                    return Err(deny(&format!("publish {type_name} items")));
                }
                fields_ok(&acc, type_name, set, Action::Create)?;
                return Ok(held(type_name));
            }
            C::Set {
                type_name,
                key,
                set,
                publish,
                unpublish,
                ..
            } => {
                let (_, acc) = item(type_name, key.as_deref())?;
                if !acc.can(type_name, Action::Edit) {
                    return Err(deny(&format!("change this {type_name}")));
                }
                if (*publish || *unpublish) && !acc.can(type_name, Action::Publish) {
                    return Err(deny(&format!("publish or unpublish this {type_name}")));
                }
                fields_ok(&acc, type_name, set, Action::Edit)?;
                return Ok(held(type_name));
            }
            C::Publish { type_name, key, .. } | C::Unpublish { type_name, key, .. } => {
                let (_, acc) = item(type_name, key.as_deref())?;
                if !acc.can(type_name, Action::Publish) {
                    return Err(deny(&format!("publish or unpublish this {type_name}")));
                }
                return Ok(held(type_name));
            }
            C::Archive { type_name, key, .. } | C::Unarchive { type_name, key, .. } => {
                let (_, acc) = item(type_name, Some(key))?;
                if !acc.can(type_name, Action::Publish) {
                    return Err(deny(&format!("archive or unarchive this {type_name}")));
                }
            }
            C::Delete { type_name, key, .. } => {
                let (_, acc) = item(type_name, Some(key))?;
                if !acc.can(type_name, Action::Delete) {
                    return Err(deny(&format!("delete this {type_name}")));
                }
            }
            C::Restore { type_name, key, .. } => {
                let (_, acc) = item(type_name, key.as_deref())?;
                if !acc.can(type_name, Action::Edit) {
                    return Err(deny(&format!("change this {type_name}")));
                }
                return Ok(held(type_name));
            }
            C::Terms { .. } => {}
            // Content work (R14: privileged roles have none). An import
            // creates, changes and may publish items of its type; a seed
            // creates and publishes items of any type.
            C::Import { type_name, .. } => {
                if ![Action::Create, Action::Edit, Action::Publish]
                    .into_iter()
                    .all(|a| self.access.role_can(type_name, a))
                {
                    return Err(deny(&format!(
                        "import {type_name} items (it needs to create, edit and publish them)"
                    )));
                }
                return Ok(held(type_name));
            }
            C::Seed { .. } => {
                let reg = app.store.registry();
                if let Some(t) = reg.types().find(|t| {
                    !(self.access.can(&t.name, Action::Create)
                        && self.access.can(&t.name, Action::Publish))
                }) {
                    return Err(deny(&format!(
                        "seed content (it needs to create and publish {} items)",
                        t.name
                    )));
                }
            }
        }
        Ok(Reach::default())
    }
}

/// A list for an account that only object grants open: the items it may
/// see.
#[cfg(feature = "roles")]
pub(crate) fn list_granted(
    app: &ContentApp,
    cmd: &crate::cms::ContentCmd,
    granted: engine_content::store::Granted,
) -> Result<()> {
    let crate::cms::ContentCmd::List {
        type_name,
        all,
        limit,
        order,
        ..
    } = cmd
    else {
        return Ok(());
    };
    let items = app.rt.block_on(app.store.list(
        type_name,
        &ListQuery {
            status: (!all).then_some(Status::Published),
            limit: *limit,
            order: order.clone(),
            granted: Some(granted),
            ..Default::default()
        },
    ))?;
    println!("{:>5}  {:<32} {:<9} {:>3}", "id", "slug", "status", "v");
    for i in &items {
        println!(
            "{:>5}  {:<32} {:<9} {:>3}",
            i.id,
            i.slug,
            i.status.as_str(),
            i.version
        );
    }
    println!(
        "({} item{})",
        items.len(),
        if items.len() == 1 { "" } else { "s" }
    );
    Ok(())
}
