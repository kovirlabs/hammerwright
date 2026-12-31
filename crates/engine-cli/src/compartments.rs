//! The compartments of `engine serve` (and of the test client):
//! `engine_core::compartments` wired to this site (DECISIONS.md,
//! "Compartments: the core").
//!
//! Each state change is written to the audit log (`engine` / `compartment`)
//! and to `.engine/compartments.json`, the last state `engine doctor`
//! shows.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use engine_core::compartments::{Compartment, Registry, Starter, Status};
use engine_db::Db;
use serde_json::{Value as Json, json};

/// Where a running server records its compartments' states.
pub fn state_file(site: &Path) -> PathBuf {
    site.join(".engine/compartments.json")
}

/// A registry for a server on `db`: shares sized from the pool and the
/// machine, every state change audited and recorded in the state file.
pub(crate) fn registry(
    db: &Db,
    site: &Path,
    rt: &tokio::runtime::Handle,
    quiet: bool,
) -> Arc<Registry> {
    let reg = Registry::for_machine(db.max_connections());
    let weak = Arc::downgrade(&reg);
    let (db, file, rt) = (db.clone(), state_file(site), rt.clone());
    reg.on_change(move |ch| {
        let Some(reg) = weak.upgrade() else { return };
        let snapshot = reg.snapshot();
        let (db, file) = (db.clone(), file.clone());
        let mut changes = serde_json::Map::new();
        changes.insert(
            "state".into(),
            json!({ "from": ch.from.name(), "to": ch.to.name() }),
        );
        let action = match ch.to {
            engine_core::compartments::State::Up => "recover",
            engine_core::compartments::State::Degraded => "degrade",
            engine_core::compartments::State::Off => "switch_off",
        };
        let (name, reason, manual) = (ch.compartment.name(), ch.reason.clone(), ch.manual);
        if manual {
            changes.insert("manual".into(), json!(true));
        }
        // Off the request's path: the database may be what is failing.
        rt.spawn(async move {
            if let Err(e) = write_state(&file, &snapshot) {
                eprintln!("compartments: writing {}: {e:#}", file.display());
            }
            if let Err(e) = engine_lifecycle::audit::record_engine(
                &db,
                "compartments",
                action,
                "compartment",
                name,
                changes,
                Some(&reason),
            )
            .await
            {
                eprintln!("compartments: recording {name}'s change in the audit log: {e:#}");
            }
        });
    });
    if !quiet {
        let _ = std::fs::remove_file(state_file(site));
    }
    reg
}

fn write_state(file: &Path, snapshot: &[Status]) -> anyhow::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let body = json!({
        "pid": std::process::id(),
        "at_unix": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        "compartments": snapshot,
    });
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&body)?)?;
    std::fs::rename(&tmp, file)?;
    Ok(())
}

/// Record the state now (start-up; later changes rewrite it).
pub(crate) fn record_state(reg: &Registry, site: &Path) {
    if let Err(e) = write_state(&state_file(site), &reg.snapshot()) {
        eprintln!("compartments: writing the state file: {e:#}");
    }
}

/// The compartment that owns a migration and can run without it: a
/// feature at the edge of the site. The engine's core tables (content,
/// accounts, publishing, jobs, media, the audit log) and the site's own
/// are not: without them nothing starts, as before.
pub(crate) fn migration_owner(id: &str) -> Option<Compartment> {
    let source = id.split('/').next()?;
    Some(match source {
        "forms" => Compartment::Forms,
        "payments" => Compartment::Payments,
        "search" => Compartment::Search,
        "api" | "oauth" => Compartment::Api,
        "webhooks" => Compartment::Webhooks,
        "mail" => Compartment::Mail,
        _ => return None,
    })
}

/// The pending migrations of features that can start without them, by
/// feature.
pub(crate) fn split_pending(
    pending: &[String],
) -> (Vec<String>, BTreeMap<Compartment, Vec<String>>) {
    let mut core = Vec::new();
    let mut by = BTreeMap::<Compartment, Vec<String>>::new();
    for id in pending {
        match migration_owner(id) {
            Some(c) => by.entry(c).or_default().push(id.clone()),
            None => core.push(id.clone()),
        }
    }
    (core, by)
}

/// Why `c` is off: its migrations are not applied.
pub(crate) fn pending_reason(ids: &[String]) -> String {
    format!(
        "{} migration(s) not applied ({}): run `engine migrate`",
        ids.len(),
        ids.join(", ")
    )
}

/// Tries `c` again: up once none of its migrations is pending.
pub(crate) fn migration_starter(db: &engine_db::Pools, site: &Path, c: Compartment) -> Starter {
    let (db, site) = (db.clone(), site.to_path_buf());
    Arc::new(move || {
        let (db, site) = (db.clone(), site.clone());
        Box::pin(async move {
            let all = crate::db::migrations_for(&site).map_err(|e| format!("{e:#}"))?;
            let pending = db
                .pending(&all)
                .await
                .map_err(|e| format!("checking its migrations: {e:#}"))?;
            let mine: Vec<String> = pending
                .into_iter()
                .filter(|id| migration_owner(id) == Some(c))
                .collect();
            if mine.is_empty() {
                Ok(())
            } else {
                Err(pending_reason(&mine))
            }
        })
    })
}

/// The compartments in the health endpoint, for a caller allowed the
/// detail (local, or with the health token): each one's state, reason and
/// shares, and the shedding readings. Anyone else gets the status alone.
pub(crate) fn health(reg: &Registry) -> (Json, bool) {
    let snapshot = reg.snapshot();
    let all_up = snapshot
        .iter()
        .all(|s| s.state == engine_core::compartments::State::Up);
    let mut compartments = serde_json::to_value(&snapshot).unwrap_or_default();
    // No secrets in the report: a reason quoting a connection URL shows it
    // without its password.
    if let Some(list) = compartments.as_array_mut() {
        for c in list {
            if let Some(r) = c.get_mut("reason")
                && let Some(text) = r.as_str()
                && let std::borrow::Cow::Owned(clean) = engine_core::log::scrub(text)
            {
                *r = Json::String(clean);
            }
        }
    }
    let body = json!({
        "compartments": compartments,
        "shedding": reg.pressure(),
    });
    (body, all_up)
}

/// The health report as plain text (`/_engine/health?format=text`): one
/// line per compartment, for a terminal or a screen reader. Without the
/// detail (not local, no token) only the status line.
pub(crate) fn health_text(reg: &Registry, db_up: bool, detail: bool) -> String {
    let mut out = format!("status: {}\n", if db_up { "ok" } else { "degraded" });
    if !detail {
        return out;
    }
    out.push_str(&format!(
        "database: {}\n",
        if db_up { "up" } else { "unavailable" }
    ));
    let p = reg.pressure();
    out.push_str(&format!("shedding level: {} of 4\n", p.level));
    for s in reg.snapshot() {
        out.push_str(&format!("{}: {}", s.name, s.state.name()));
        if let Some(r) = &s.reason {
            out.push_str(&format!(" ({})", engine_core::log::scrub(r)));
        }
        out.push('\n');
    }
    out
}

/// The `Compartments` section of `engine doctor`: each compiled
/// compartment's priority and shares on this machine, and the states the
/// running server last recorded.
pub fn doctor_report(site: &Path, pool: u32) -> String {
    let l = engine_core::limits::current();
    let requests = engine_core::compartments::requests_in_flight(engine_core::resources::get());
    let mut out = String::from(
        "\nCompartments (features that fail alone; DECISIONS.md, \"Compartments: the core\")\n",
    );
    out.push_str(&format!(
        "  shares of a pool of {pool} connection(s), {requests} request(s) in flight (one per \
         256 KiB of memory) and {} job worker(s)\n",
        l.job_workers
    ));
    let recorded: Option<Json> = std::fs::read(state_file(site))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    let running = recorded.as_ref().and_then(|r| {
        let pid = r["pid"].as_u64()?;
        Path::new(&format!("/proc/{pid}")).exists().then_some(r)
    });
    for c in compiled() {
        let work = if c.priority() == engine_core::compartments::Priority::Background {
            format!("{} worker(s)", c.work_share(l.job_workers))
        } else {
            format!("{} request(s)", c.work_share(requests))
        };
        let state = running
            .and_then(|r| {
                r["compartments"]
                    .as_array()?
                    .iter()
                    .find(|s| s["name"] == c.name())
                    .map(|s| {
                        let st = s["state"].as_str().unwrap_or("?").to_string();
                        match s["reason"].as_str() {
                            Some(r) => format!("{st}: {r}"),
                            None => st,
                        }
                    })
            })
            .unwrap_or_else(|| "not running".into());
        out.push_str(&format!(
            "  {:<9} priority {:<10} pool {:>2}  {:<14} deadline {:>3} s  {state}\n",
            c.name(),
            c.priority().name(),
            c.pool_share(pool),
            work,
            c.deadline().as_secs(),
        ));
    }
    if running.is_none() {
        out.push_str(
            "  (no engine serve running for this site: states are shown while one runs)\n",
        );
    }
    out
}

/// The compartments this binary has.
pub fn compiled() -> Vec<Compartment> {
    #[allow(unused_mut)]
    let mut v = vec![Compartment::Health, Compartment::Pages];
    #[cfg(feature = "auth")]
    v.push(Compartment::SignIn);
    #[cfg(feature = "publish")]
    v.extend([Compartment::Publish, Compartment::Sharing]);
    #[cfg(feature = "forms")]
    v.push(Compartment::Forms);
    #[cfg(feature = "payments")]
    v.push(Compartment::Payments);
    #[cfg(feature = "search")]
    v.push(Compartment::Search);
    #[cfg(feature = "realtime")]
    v.push(Compartment::Realtime);
    #[cfg(feature = "api")]
    v.push(Compartment::Api);
    v.push(Compartment::App);
    #[cfg(feature = "admin")]
    v.push(Compartment::Editing);
    #[cfg(feature = "jobs")]
    v.extend([Compartment::Jobs, Compartment::Webhooks]);
    #[cfg(feature = "mail")]
    v.push(Compartment::Mail);
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_edge_features_start_without_their_migrations() {
        let (core, by) = split_pending(&[
            "content/0003_x".into(),
            "forms/0002_y".into(),
            "payments/0004_z".into(),
            "site/0001_a".into(),
        ]);
        assert_eq!(core, vec!["content/0003_x", "site/0001_a"]);
        assert_eq!(by[&Compartment::Forms], vec!["forms/0002_y"]);
        assert_eq!(by[&Compartment::Payments], vec!["payments/0004_z"]);
        assert!(pending_reason(&by[&Compartment::Forms]).contains("engine migrate"));
    }
}
