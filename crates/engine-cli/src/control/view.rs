//! What a site sends the control room for its panel ([`super::socket`]'s
//! `panel` answer): the readings flattened to text by key (`r`), meter
//! values (`m`), lights (`l`) and graph lines (`g`), and what each lever
//! row needs (compartments, flags, which levers this build has). The room
//! renders its pages from this alone, so a site never renders the room's
//! HTML and the room never reads a site's database. The same readings,
//! without the levers' data, feed the site's own read-only page
//! (`/admin/readings/`, D032) through [`engine_core::readings::Source`].

use engine_core::compartments::Compartment;
pub use engine_core::readings::{Item, View};
use serde::{Deserialize, Serialize};

use super::levers::Lever;
use super::{ControlRoom, Readings, Sample};

fn mib(b: u64) -> String {
    if b >= 10 << 30 {
        format!("{:.0} GiB", b as f64 / (1u64 << 30) as f64)
    } else if b >= 1 << 30 {
        format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.0} MiB", b as f64 / (1u64 << 20) as f64)
    }
}

/// Graph width (one sample a unit) and height.
const GW: f64 = 300.0;
const GH: f64 = 60.0;

fn line(values: &[f64]) -> (String, f64) {
    let max = values.iter().copied().fold(0.0f64, f64::max);
    let top = if max <= 0.0 { 1.0 } else { max };
    let n = values.len();
    let pts = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = GW - (n - 1 - i) as f64 * (GW / (super::SAMPLES - 1) as f64);
            let y = (GH - 2.0) - (v / top) * (GH - 4.0);
            format!("{x:.1},{y:.1}")
        })
        .collect::<Vec<_>>()
        .join(" ");
    (pts, max)
}

pub fn view(rd: &Readings, samples: &[Sample]) -> View {
    let mut v = View::default();
    let r = &mut v.r;
    r.insert(
        "at".into(),
        format!(
            "{} UTC",
            engine_db::Timestamp::from_unix(rd.at_unix as i64)
                .map(|t| t.iso().get(11..19).unwrap_or("").to_string())
                .unwrap_or_default()
        ),
    );
    r.insert("mode".into(), rd.gate.mode.name().into());
    r.insert(
        "db.state".into(),
        if rd.db.up {
            "up".into()
        } else if rd.db.asleep {
            "asleep".into()
        } else {
            match rd.db.down_for_s {
                Some(s) => format!("down for {s:.0} s"),
                None => "down".into(),
            }
        },
    );
    r.insert(
        "db.use".into(),
        format!(
            "{} of {} connection(s) in use ({} open); {} more held for the control room",
            rd.db.in_use, rd.db.max, rd.db.open, rd.db.reserved
        ),
    );
    v.m.insert("db".into(), f64::from(rd.db.in_use));
    for s in &rd.db.shares {
        r.insert(
            format!("share.{}", s.name),
            format!("{} of {} free", s.available, s.share),
        );
    }
    match rd.memory.resident {
        Some(res) => {
            r.insert(
                "mem".into(),
                format!(
                    "{} of {} in use by the engine",
                    mib(res),
                    mib(rd.memory.total)
                ),
            );
            v.m.insert("mem".into(), res as f64);
        }
        None => {
            r.insert("mem".into(), "not measured on this system".into());
        }
    }
    match &rd.disk {
        Some(d) => {
            r.insert(
                "disk".into(),
                format!("{} free of {}", mib(d.free), mib(d.total)),
            );
            v.m.insert("disk".into(), d.total.saturating_sub(d.free) as f64);
        }
        None => {
            r.insert("disk".into(), "not measured on this system".into());
        }
    }
    r.insert(
        "jobs".into(),
        match &rd.jobs {
            Some(j) => format!(
                "{} queued, {} running, {} dead",
                j.queued, j.running, j.dead
            ),
            None => "not read yet".into(),
        },
    );
    r.insert(
        "shed".into(),
        format!(
            "{} of 4{}",
            rd.shedding.level,
            if rd.shedding.floor > 0 {
                format!(" (set by hand: at least {})", rd.shedding.floor)
            } else {
                String::new()
            }
        ),
    );
    v.m.insert("shed".into(), f64::from(rd.shedding.level));
    r.insert(
        "queue".into(),
        format!(
            "shortest wait {:.0} ms, runtime late {:.0} ms",
            rd.shedding.queue_ms, rd.shedding.lag_ms
        ),
    );
    r.insert(
        "publishing".into(),
        match rd.publishing_paused {
            Some(true) => "paused".into(),
            Some(false) => "running".into(),
            None => "not in this server".into(),
        },
    );
    r.insert("hold".into(), if rd.hold { "on" } else { "off" }.into());
    r.insert(
        "rate".into(),
        if rd.gate.rate == 0 {
            "no limit".into()
        } else {
            format!("{} a second per address", rd.gate.rate)
        },
    );
    r.insert(
        "challenge".into(),
        if rd.gate.challenge { "on" } else { "off" }.into(),
    );
    let c = &rd.gate.counts;
    r.insert(
        "turned".into(),
        format!(
            "{} blocked, {} checked, {} over the rate limit, {} refused by the mode",
            c.blocked, c.challenged, c.limited, c.refused
        ),
    );
    for s in &rd.compartments {
        v.l.insert(s.name.to_string(), s.state.name().into());
        r.insert(format!("c.{}.state", s.name), s.state.name().into());
        r.insert(
            format!("c.{}.reason", s.name),
            s.reason.clone().unwrap_or_default(),
        );
    }
    let take = |f: fn(&Sample) -> f64| samples.iter().map(f).collect::<Vec<f64>>();
    let last = samples.last().copied().unwrap_or_default();
    for (k, vals, now, unit) in [
        ("rps", take(|s| s.rps), last.rps, "requests a second"),
        ("lat", take(|s| s.avg_ms), last.avg_ms, "ms average"),
        ("eps", take(|s| s.eps), last.eps, "errors a second"),
    ] {
        let (pts, max) = line(&vals);
        v.g.insert(k.into(), pts);
        r.insert(
            format!("g.{k}"),
            format!(
                "{now:.1} {unit} now; highest {max:.1} over the last {} s",
                vals.len()
            ),
        );
    }
    r.insert("lat.max".into(), format!("{:.1} ms", last.max_ms));
    v
}

/// Everything the room's page for one site shows.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Panel {
    pub site: String,
    pub v: View,
    pub items: Vec<Item>,
    pub mode: String,
    pub blocks: Vec<String>,
    pub rate: u32,
    pub challenge: bool,
    pub hold: bool,
    pub shed_floor: u8,
    pub db_max: u32,
    pub mem_total: u64,
    pub disk_total: Option<u64>,
    pub has_jobs: bool,
    pub has_editing: bool,
    pub publishing: Option<bool>,
    pub approvals: Vec<PanelApproval>,
    pub two_person: bool,
    pub purge_ok: bool,
    pub purge_why: String,
    pub rollback_why: String,
    pub flags: Vec<(String, bool)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PanelApproval {
    pub id: String,
    pub what: String,
    pub asked_by: String,
}

fn items(rd: &Readings) -> Vec<Item> {
    rd.compartments
        .iter()
        .map(|x| Item {
            name: x.name.into(),
            label: x.compartment.label().into(),
            priority: x.priority.to_string(),
            state: x.state.name().into(),
            reason: x.reason.clone(),
            manual: x.manual,
        })
        .collect()
}

impl ControlRoom {
    fn flag_list(&self) -> Vec<(String, bool)> {
        let mut flags: Vec<(String, bool)> = self
            .flags
            .snapshot()
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        flags.sort();
        flags
    }

    /// The panel's data for the room.
    pub fn panel(&self) -> Panel {
        let rd = self.readings();
        let v = view(&rd, &self.samples());
        let items = items(&rd);
        let flags = self.flag_list();
        let purge = self.preview(&Lever::PurgeCdn, None);
        let rollback = self.preview(&Lever::Rollback, None);
        Panel {
            site: self.site_name.clone(),
            v,
            items,
            mode: rd.gate.mode.name().into(),
            blocks: rd.gate.blocks,
            rate: rd.gate.rate,
            challenge: rd.gate.challenge,
            hold: rd.hold,
            shed_floor: rd.shedding.floor,
            db_max: rd.db.max,
            mem_total: rd.memory.total,
            disk_total: rd.disk.as_ref().map(|d| d.total),
            has_jobs: self.reg.present(Compartment::Jobs),
            has_editing: self.reg.present(Compartment::Editing),
            publishing: rd.publishing_paused,
            approvals: rd
                .approvals
                .iter()
                .map(|a| PanelApproval {
                    id: a.id.clone(),
                    what: a.what.clone(),
                    asked_by: a.asked_by.clone(),
                })
                .collect(),
            two_person: rd.two_person,
            purge_ok: purge.available,
            purge_why: purge.effect,
            rollback_why: rollback.effect,
            flags,
        }
    }
}

/// The site's read-only readings page (D032): the same readings as the
/// room's panel, without anything a lever needs.
impl engine_core::readings::Source for ControlRoom {
    fn page(&self) -> engine_core::readings::Page {
        let rd = self.readings();
        engine_core::readings::Page {
            v: view(&rd, &self.samples()),
            items: items(&rd),
            flags: self.flag_list(),
            db_max: rd.db.max,
            mem_total: rd.memory.total,
            disk_total: rd.disk.as_ref().map(|d| d.total),
            has_jobs: self.reg.present(Compartment::Jobs),
            publishing: rd.publishing_paused,
        }
    }
}
