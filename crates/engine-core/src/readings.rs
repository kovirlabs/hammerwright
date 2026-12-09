//! A site's own readings, as plain data (D032): what the control-room
//! capsule's panel shows for the site (over the control socket) and what
//! the site's read-only `/admin/readings/` page shows (in process, from the
//! same structures). No levers here: anything that changes state lives in
//! the capsule only (D010).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The readings flattened for a page: text by key (`r`), meter values
/// (`m`), lights (`l`) and graph lines (`g`, SVG polyline points on a
/// 300 × 60 box). A page renders from these alone.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct View {
    pub r: BTreeMap<String, String>,
    pub m: BTreeMap<String, f64>,
    pub l: BTreeMap<String, String>,
    pub g: BTreeMap<String, String>,
}

/// One compartment's row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    pub label: String,
    pub priority: String,
    pub state: String,
    pub reason: Option<String>,
    pub manual: bool,
}

/// Everything the site's read-only readings page shows: gauges,
/// compartments with state and reason, flags and the recent graph points.
/// Meter maxima ride along so a gauge needs no second read.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Page {
    pub v: View,
    pub items: Vec<Item>,
    pub flags: Vec<(String, bool)>,
    pub db_max: u32,
    pub mem_total: u64,
    pub disk_total: Option<u64>,
    pub has_jobs: bool,
    pub publishing: Option<bool>,
}

/// Where the site's readings come from: the site's half of the control
/// room, in the same process. Reading them is memory only: no database
/// round trip, no socket.
pub trait Source: Send + Sync {
    fn page(&self) -> Page;
}
