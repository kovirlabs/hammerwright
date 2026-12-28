//! The sites on this host, as the control room sees them (D010): each
//! site's own control socket answers with its readings and takes its
//! levers; the room asks them all at once and waits a bounded time, so a
//! starved or stopped site is a line on the panel, never a stuck room.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::control::levers::Lever;
use crate::control::socket::{self, Answer, Op};
use crate::control::view::Panel;

/// How long a site has to answer for its readings.
pub const READ_WAIT: Duration = Duration::from_secs(2);
/// How long a lever may take (revoke-all, a CDN purge).
pub const LEVER_WAIT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteEntry {
    pub name: String,
    /// The site folder (the one holding site.toml and `.engine/`).
    pub path: PathBuf,
    /// The organisation the site belongs to, as the host's operator says:
    /// sites share content only within one (D055), and one without never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organisation: Option<String>,
}

/// An organisation's name: 1 to 100 printable characters, compared as
/// written, with no space at either end.
pub fn organisation_ok(o: &str) -> bool {
    !o.is_empty() && o.trim() == o && o.chars().count() <= 100 && !o.chars().any(char::is_control)
}

/// A site's name: 1 to 40 letters, digits, - or _. It goes into unit
/// names and the sudoers drop-in, so nothing else is ever accepted, from
/// `site add` or from a hand-edited config.
pub fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[derive(Debug, Clone)]
pub enum SiteState {
    /// The site answered: its readings as text and as data.
    Answering { text: String, data: Json },
    /// No server answers on the site's socket.
    Stopped,
    /// It did not answer in time, or refused; why.
    Silent(String),
}

#[derive(Debug, Clone)]
pub struct SiteView {
    pub name: String,
    pub state: SiteState,
}

fn read_one(s: &SiteEntry, who: &str) -> SiteState {
    match socket::ask_within(&s.path, Op::Status, who, READ_WAIT) {
        Ok(None) => SiteState::Stopped,
        Ok(Some(a)) if a.ok => SiteState::Answering {
            text: a.message,
            data: a.data,
        },
        Ok(Some(a)) => SiteState::Silent(a.message),
        Err(e) => SiteState::Silent(format!("{e:#}")),
    }
}

/// Every site's readings, asked in parallel; returns within about
/// [`READ_WAIT`] whatever the sites do.
pub async fn read_all(sites: &[SiteEntry], who: &str) -> Vec<SiteView> {
    let tasks: Vec<_> = sites
        .iter()
        .cloned()
        .map(|s| {
            let who = who.to_string();
            tokio::task::spawn_blocking(move || read_one(&s, &who))
        })
        .collect();
    let mut out = Vec::with_capacity(sites.len());
    for (s, t) in sites.iter().zip(tasks) {
        let state = match tokio::time::timeout(READ_WAIT + Duration::from_millis(500), t).await {
            Ok(Ok(st)) => st,
            Ok(Err(e)) => SiteState::Silent(format!("{e}")),
            Err(_) => SiteState::Silent("no answer in time".into()),
        };
        out.push(SiteView {
            name: s.name.clone(),
            state,
        });
    }
    out
}

/// Ask one site (a lever, an approval, a flag; already re-checked by
/// the room where that is needed). A site that is stopped or does not
/// answer within [`LEVER_WAIT`] is a refusal, never a hang.
pub async fn ask(site: &SiteEntry, op: Op, who: &str) -> Answer {
    let (s, who) = (site.clone(), who.to_string());
    let r = tokio::task::spawn_blocking(move || socket::ask_within(&s.path, op, &who, LEVER_WAIT))
        .await;
    let refused = |message: String| Answer {
        ok: false,
        message,
        data: Json::Null,
    };
    match r {
        Ok(Ok(Some(a))) => a,
        Ok(Ok(None)) => refused("the site is not running; its levers wait for a server".into()),
        Ok(Err(e)) => refused(format!("{e:#}")),
        Err(e) => refused(format!("{e}")),
    }
}

/// Pull a lever on one site, or ask for its preview.
pub async fn pull(site: &SiteEntry, lever: Lever, preview: bool, who: &str) -> Answer {
    ask(site, Op::Lever { lever, preview }, who).await
}

/// Everything the site's panel shows, within [`READ_WAIT`].
pub async fn panel(site: &SiteEntry, who: &str) -> Result<Panel, String> {
    let (s, who) = (site.clone(), who.to_string());
    let t = tokio::task::spawn_blocking(move || {
        socket::ask_within(&s.path, Op::Panel, &who, READ_WAIT)
    });
    match tokio::time::timeout(READ_WAIT + Duration::from_millis(500), t).await {
        Ok(Ok(Ok(Some(a)))) if a.ok => serde_json::from_value(a.data)
            .map_err(|e| format!("the site's panel could not be read: {e}")),
        Ok(Ok(Ok(Some(a)))) => Err(format!("Not answering: {}", a.message)),
        Ok(Ok(Ok(None))) => Err("Not running: no server answers on its socket.".into()),
        Ok(Ok(Err(e))) => Err(format!("Not answering: {e:#}")),
        Ok(Err(e)) => Err(format!("Not answering: {e}")),
        Err(_) => Err("Not answering: no answer in time.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stopped site and a starved one (its socket accepts and never
    /// answers) are both reported within the bound.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stopped_and_starved_sites_do_not_hold_the_room() {
        let t = tempfile::tempdir().unwrap();
        let stopped = t.path().join("stopped");
        let starved = t.path().join("starved");
        for d in [&stopped, &starved] {
            std::fs::create_dir(d).unwrap();
            crate::control::key::HostKey::load_or_create(d).unwrap();
        }
        let l = std::os::unix::net::UnixListener::bind(socket::path(&starved)).unwrap();
        let held = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            std::thread::sleep(Duration::from_secs(4));
            drop(s);
        });
        let sites = vec![
            SiteEntry {
                name: "stopped".into(),
                path: stopped,
                organisation: None,
            },
            SiteEntry {
                name: "starved".into(),
                path: starved,
                organisation: None,
            },
        ];
        let t0 = std::time::Instant::now();
        let v = read_all(&sites, "test").await;
        assert!(t0.elapsed() < READ_WAIT + Duration::from_secs(1));
        assert!(matches!(v[0].state, SiteState::Stopped));
        assert!(
            matches!(v[1].state, SiteState::Silent(_)),
            "{:?}",
            v[1].state
        );
        held.join().unwrap();
    }
}
