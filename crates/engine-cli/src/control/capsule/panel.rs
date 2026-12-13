//! The room's instrument panel (D010): one card per site on the home
//! page, and each site's full panel (gauges, graphs, compartments, flags,
//! approvals, every lever) at `/site/{name}/`, all read from the site's
//! control socket ([`super::sites`]) and rendered here, on the server.
//!
//! Phone first (D005): one column at 360 px, cards that lay out by their
//! own width (container queries), icons always beside a text label, every
//! control a visible button or field (nothing on hover), 44 px targets.
//! A lever that cuts service is previewed by its site, then needs a fresh
//! passkey assertion from the room's own store (or, in a break-glass
//! session, the code printed beside the link). Restoring levers need no
//! re-check: undoing must never be harder than breaking.

use std::fmt::Write as _;

use axum::extract::{Form, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use serde_json::Value as Json;

use super::Room;
use super::sites::{self, SiteEntry, SiteState};
use super::web::{PASSKEY_FIELDS, Purpose, S, Session, assert, esc, page, refused, who};
use crate::control::key;
use crate::control::levers::Lever;
use crate::control::view::Panel;
use engine_core::supervisor;

// ----- icons --------------------------------------------------------------------------

/// A small inline icon; always decorative, always next to a text label.
fn icon(name: &str) -> &'static str {
    match name {
        "off" => {
            "<svg class=\"i\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path d=\"M12 3v9M6.3 6.3a8 8 0 1 0 11.4 0\"/></svg>"
        }
        "on" => {
            "<svg class=\"i\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path d=\"M5 12l5 5 9-10\"/></svg>"
        }
        "pause" => {
            "<svg class=\"i\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path d=\"M8 5v14M16 5v14\"/></svg>"
        }
        "shield" => {
            "<svg class=\"i\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path d=\"M12 3l8 3v6c0 5-4 8-8 9-4-1-8-4-8-9V6z\"/></svg>"
        }
        "gauge" => {
            "<svg class=\"i\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path d=\"M4 16a8 8 0 1 1 16 0M12 16l4-5\"/></svg>"
        }
        "eye" => {
            "<svg class=\"i\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path d=\"M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12z\"/><circle cx=\"12\" cy=\"12\" r=\"3\"/></svg>"
        }
        "key" => {
            "<svg class=\"i\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><circle cx=\"8\" cy=\"15\" r=\"4\"/><path d=\"M11 12l9-9M17 6l3 3\"/></svg>"
        }
        _ => {
            "<svg class=\"i\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path d=\"M5 12h14M13 6l6 6-6 6\"/></svg>"
        }
    }
}

// ----- forms --------------------------------------------------------------------------

fn hidden(k: &str, v: &str) -> String {
    format!(
        "<input type=\"hidden\" name=\"{}\" value=\"{}\">",
        esc(k),
        esc(v)
    )
}

/// A one-button lever. Restoring levers apply at once; the rest open the
/// site's preview first.
fn button(site: &str, lever: &str, fields: &[(&str, &str)], label: &str, ic: &str) -> String {
    let mut f = format!(
        "<form method=\"post\" action=\"/lever/\" class=\"lever\">{}{}",
        hidden("site", site),
        hidden("lever", lever)
    );
    for (k, v) in fields {
        f.push_str(&hidden(k, v));
    }
    let restores = Lever::from_fields(|k| match k {
        "lever" => Some(lever.to_string()),
        k => fields
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| v.to_string()),
    })
    .is_ok_and(|l| l.restores());
    let go = if restores { "apply" } else { "preview" };
    let _ = write!(
        f,
        "<button type=\"submit\" name=\"go\" value=\"{go}\">{}<span>{}</span></button></form>",
        icon(ic),
        esc(label)
    );
    f
}

/// A lever with a field to fill in (always previewed).
fn with_input(site: &str, lever: &str, input: &str, label: &str) -> String {
    format!(
        "<form method=\"post\" action=\"/lever/\" class=\"lever\">{}{}{input}\
         <button type=\"submit\" name=\"go\" value=\"preview\">{}<span>{}</span></button></form>",
        hidden("site", site),
        hidden("lever", lever),
        icon("eye"),
        esc(label)
    )
}

/// The re-check: a passkey for an operator, the printed code for a
/// break-glass session.
fn recheck_fields(s: &Session, id: &str) -> (String, &'static str) {
    if s.break_glass.is_some() {
        (
            format!(
                "<p><label for=\"{id}\">Confirmation code (printed beside the break-glass link)</label>\
                 <input id=\"{id}\" name=\"code\" inputmode=\"numeric\" autocomplete=\"off\" required></p>"
            ),
            "",
        )
    } else {
        (
            PASSKEY_FIELDS.to_string(),
            " data-passkey=\"confirm\" data-passkey-options=\"/passkey/\"",
        )
    }
}

// ----- the home page: one card per site -----------------------------------------------

fn s(j: &Json, path: &[&str]) -> Option<String> {
    let mut v = j;
    for p in path {
        v = v.get(*p)?;
    }
    match v {
        Json::String(s) => Some(s.clone()),
        Json::Null => None,
        v => Some(v.to_string()),
    }
}

pub(super) async fn cards(room: &Room, sess: &Session) -> String {
    let views = sites::read_all(&room.sites(), &who(sess)).await;
    if views.is_empty() {
        return "<p>No sites on this host yet. Add one from a shell: \
                <code>engine control-room site add NAME /path/to/site</code>.</p>"
            .into();
    }
    let mut o = String::from("<ul class=\"cards\" role=\"list\">");
    for v in &views {
        let name = esc(&v.name);
        let _ = write!(o, "<li class=\"card\"><h2>{name}</h2>");
        match &v.state {
            SiteState::Answering { data, .. } => {
                let mode = s(data, &["gate", "mode"]).unwrap_or_default();
                let db = if data["db"]["up"] == Json::Bool(true) {
                    "up"
                } else {
                    "down"
                };
                let shed = s(data, &["shedding", "level"]).unwrap_or_default();
                let down = data["compartments"]
                    .as_array()
                    .map(|a| a.iter().filter(|c| c["state"] != "up").count())
                    .unwrap_or(0);
                let _ = write!(
                    o,
                    "<p class=\"state ok\">{}<span>Answering</span></p><dl class=\"kv\">\
                     <dt>Mode</dt><dd>{}</dd><dt>Database</dt><dd>{db}</dd>\
                     <dt>Shedding</dt><dd>{} of 4</dd><dt>Compartments not up</dt><dd>{down}</dd></dl>",
                    icon("on"),
                    esc(&mode),
                    esc(&shed)
                );
            }
            SiteState::Stopped => {
                let _ = write!(
                    o,
                    "<p class=\"state bad\">{}<span>Not running: no server answers on its socket.</span></p>",
                    icon("off")
                );
            }
            SiteState::Silent(why) => {
                let _ = write!(
                    o,
                    "<p class=\"state bad\" role=\"alert\">{}<span>Not answering: {}</span></p>",
                    icon("off"),
                    esc(why)
                );
            }
        }
        let _ = write!(
            o,
            "<p><a class=\"go\" href=\"/site/{}/\">{}<span>Open {name}'s panel</span></a></p></li>",
            urlenc(&v.name),
            icon("gauge")
        );
    }
    o.push_str("</ul>");
    o
}

fn urlenc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

// ----- one site's panel ---------------------------------------------------------------

fn find(room: &Room, name: &str) -> Option<SiteEntry> {
    room.sites().into_iter().find(|x| x.name == name)
}

pub(super) async fn site_page(
    State(room): S,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    let Some(sess) = room.door.session(&headers, room.secure()) else {
        return Redirect::to("/").into_response();
    };
    let Some(site) = find(&room, &name) else {
        return refused(StatusCode::NOT_FOUND, "No such site on this host.");
    };
    match sites::panel(&site, &who(&sess)).await {
        Ok(p) => page(&format!("{} · panel", site.name), &render(&site.name, &p, &sess)).into_response(),
        Err(why) => (
            StatusCode::SERVICE_UNAVAILABLE,
            page(
                &site.name,
                &format!(
                    "<p role=\"alert\">{}<span>{}</span></p><p><a href=\"/\">Back to every site</a></p>",
                    icon("off"),
                    esc(&why)
                ),
            ),
        )
            .into_response(),
    }
}

fn reading(p: &Panel, k: &str) -> String {
    esc(p.v.r.get(k).map(String::as_str).unwrap_or(""))
}

fn meter(id: &str, max: f64, value: Option<f64>) -> String {
    match value {
        Some(v) if max > 0.0 => format!(
            "<meter min=\"0\" max=\"{max}\" value=\"{v}\" aria-labelledby=\"{id}\"></meter>"
        ),
        _ => String::new(),
    }
}

/// A state older than this means the supervisor is not running.
const SUPERVISOR_STALE: u64 = 120;

/// The card for the PSI supervisor's state of `site` (D011): nominal or
/// held back, and why. All text from the catalogue's `control-*` keys
/// (D045).
fn share_card(site: &str, state: Option<&supervisor::State>, now: u64) -> String {
    use engine_core::i18n::{fluent::Arg, t};
    let mut o = format!(
        "<section class=\"card\" aria-labelledby=\"h-share\"><h2 id=\"h-share\">{}{}</h2>",
        icon("gauge"),
        esc(&t("control-supervisor", &[]))
    );
    let Some((st, s)) = state
        .filter(|st| now.saturating_sub(st.at) <= SUPERVISOR_STALE)
        .and_then(|st| Some((st, st.sites.get(site)?)))
    else {
        let _ = write!(
            o,
            "<p>{}</p></section>",
            esc(&t("control-supervisor-off", &[]))
        );
        return o;
    };
    let num = |n: u64| Arg::Num(n as f64);
    let res = |r: supervisor::Resource| {
        t(
            match r {
                supervisor::Resource::Memory => "control-supervisor-memory",
                supervisor::Resource::Cpu => "control-supervisor-cpu",
                supervisor::Resource::Io => "control-supervisor-io",
            },
            &[],
        )
    };
    let state_text = if s.tightened.is_empty() {
        t("control-supervisor-nominal", &[])
    } else {
        let list: Vec<String> = s.tightened.iter().map(|r| res(*r)).collect();
        t(
            "control-supervisor-tightened",
            &[("resources", Arg::Str(list.join(", ")))],
        )
    };
    let high = match s.share.memory_high {
        Some(h) => t("control-supervisor-mib", &[("mib", num(h >> 20))]),
        None => t(
            "control-supervisor-not-held",
            &[("ceiling", num(st.ceiling >> 20))],
        ),
    };
    let reason = match &s.reason {
        supervisor::Reason::Nominal { sites } => t(
            "control-supervisor-reason-nominal",
            &[("sites", num(*sites as u64))],
        ),
        supervisor::Reason::Tightened {
            resource,
            pressure,
            neighbour,
        } => t(
            "control-supervisor-reason-tightened",
            &[
                ("resource", Arg::Str(res(*resource))),
                ("pressure", Arg::Num((pressure * 10.0).round() / 10.0)),
                ("neighbour", Arg::Str(neighbour.clone())),
            ],
        ),
        supervisor::Reason::Loosened {
            resource,
            quiet_seconds,
        } => t(
            "control-supervisor-reason-loosened",
            &[
                ("resource", Arg::Str(res(*resource))),
                ("seconds", num(*quiet_seconds)),
            ],
        ),
    };
    let _ = write!(
        o,
        "<dl class=\"kv\"><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd>{} / {}</dd><dt>{}</dt><dd>{}</dd></dl></section>",
        esc(&t("control-supervisor-state", &[])),
        esc(&state_text),
        esc(&t("control-supervisor-memory-low", &[])),
        esc(&t(
            "control-supervisor-mib",
            &[("mib", num(s.share.memory_low >> 20))]
        )),
        esc(&t("control-supervisor-memory-high", &[])),
        esc(&high),
        esc(&t("control-supervisor-weights", &[])),
        s.share.cpu_weight,
        s.share.io_weight,
        esc(&t("control-supervisor-reason", &[])),
        esc(&t(
            "control-supervisor-why",
            &[
                ("reason", Arg::Str(reason)),
                ("seconds", num(now.saturating_sub(s.since))),
            ]
        )),
    );
    o
}

fn render(site: &str, p: &Panel, sess: &Session) -> String {
    let mut o = String::new();
    let _ = write!(
        o,
        "<p><a href=\"/\">Every site</a> · Readings as of {} · <a href=\"/site/{}/\">Refresh</a></p>",
        reading(p, "at"),
        urlenc(site)
    );
    if sess.break_glass.is_some() {
        o.push_str(
            "<p role=\"note\">Break-glass session: each lever that cuts service asks for the \
             confirmation code printed beside the link.</p>",
        );
    }
    o.push_str("<div class=\"cards\">");

    // The site: mode, blocks, rate limit, the check.
    let _ = write!(
        o,
        "<section class=\"card\" aria-labelledby=\"h-site\"><h2 id=\"h-site\">{}The site</h2><dl class=\"kv\">\
         <dt>Mode</dt><dd>{}</dd><dt>Turned away so far</dt><dd>{}</dd>\
         <dt>Rate limit</dt><dd>{}</dd><dt>\"Under attack\" check</dt><dd>{}</dd></dl>",
        icon("shield"),
        reading(p, "mode"),
        reading(p, "turned"),
        reading(p, "rate"),
        reading(p, "challenge")
    );
    let mut opts = String::new();
    for m in ["normal", "read-only", "files-only"] {
        let _ = write!(
            opts,
            "<option value=\"{m}\"{}>{m}</option>",
            if p.mode == m { " selected" } else { "" }
        );
    }
    o.push_str(&with_input(
        site,
        "mode",
        &format!("<label for=\"mode\">Change the mode to</label><select id=\"mode\" name=\"mode\">{opts}</select>"),
        "Preview the mode",
    ));
    if p.blocks.is_empty() {
        o.push_str("<p>Blocked: nothing.</p>");
    } else {
        o.push_str("<p>Blocked:</p><ul>");
        for b in &p.blocks {
            let _ = write!(
                o,
                "<li>{} {}</li>",
                esc(b),
                button(
                    site,
                    "unblock",
                    &[("net", b)],
                    &format!("Unblock {b}"),
                    "on"
                )
            );
        }
        o.push_str("</ul>");
    }
    o.push_str(&with_input(
        site,
        "block",
        "<label for=\"net\">Block an address or network</label>\
         <input id=\"net\" name=\"net\" required placeholder=\"203.0.113.0/24\" autocomplete=\"off\">",
        "Preview the block",
    ));
    o.push_str(&with_input(
        site,
        "rate-limit",
        &format!(
            "<label for=\"per-second\">Requests a second per address</label>\
             <input id=\"per-second\" name=\"per_second\" type=\"number\" min=\"0\" inputmode=\"numeric\" value=\"{}\">",
            if p.rate == 0 { 20 } else { p.rate }
        ),
        "Preview the limit",
    ));
    if p.rate > 0 {
        o.push_str(&button(
            site,
            "rate-limit",
            &[("per_second", "0")],
            "Remove the limit",
            "on",
        ));
    }
    o.push_str(&if p.challenge {
        button(
            site,
            "challenge",
            &[("on", "off")],
            "Turn the check off",
            "on",
        )
    } else {
        button(
            site,
            "challenge",
            &[("on", "on")],
            "Check every visitor",
            "shield",
        )
    });
    o.push_str("</section>");

    // Compartments and the hold.
    o.push_str(
        "<section class=\"card\" aria-labelledby=\"h-comp\"><h2 id=\"h-comp\">Compartments</h2><ul class=\"rows\">",
    );
    for c in &p.items {
        let up = c.state == "up";
        let _ = write!(
            o,
            "<li><p><strong>{}</strong> <small>({}, priority {})</small>: <span class=\"{}\">{}{}</span>{}</p>{}</li>",
            esc(&c.label),
            esc(&c.name),
            esc(&c.priority),
            if up { "ok" } else { "bad" },
            icon(if up { "on" } else { "off" }),
            esc(&c.state),
            c.reason
                .as_deref()
                .filter(|r| !r.is_empty())
                .map(|r| format!(" ({})", esc(r)))
                .unwrap_or_default(),
            if up {
                button(
                    site,
                    "switch-off",
                    &[("compartment", &c.name)],
                    &format!("Switch {} off", c.name),
                    "off",
                )
            } else {
                button(
                    site,
                    "bring-back",
                    &[("compartment", &c.name)],
                    &format!("Bring {} back", c.name),
                    "on",
                )
            }
        );
    }
    let _ = write!(
        o,
        "</ul><p>Automatic recovery hold: {}.</p>",
        reading(p, "hold")
    );
    o.push_str(&if p.hold {
        button(site, "hold", &[("on", "off")], "Release the hold", "on")
    } else {
        button(
            site,
            "hold",
            &[("on", "on")],
            "Hold automatic recovery",
            "pause",
        )
    });
    o.push_str("</section>");

    // Gauges.
    let _ = write!(
        o,
        "<section class=\"card\" aria-labelledby=\"h-gauges\"><h2 id=\"h-gauges\">{}Gauges</h2><dl class=\"kv\">\
         <dt id=\"g-db\">Database</dt><dd>{}{}; {}</dd>\
         <dt id=\"g-mem\">Memory</dt><dd>{}{}</dd>\
         <dt id=\"g-disk\">Disk</dt><dd>{}{}</dd>\
         <dt id=\"g-shed\">Shedding</dt><dd>{}level {} ({})</dd>",
        icon("gauge"),
        meter("g-db", f64::from(p.db_max), p.v.m.get("db").copied()),
        reading(p, "db.state"),
        reading(p, "db.use"),
        meter("g-mem", p.mem_total as f64, p.v.m.get("mem").copied()),
        reading(p, "mem"),
        meter(
            "g-disk",
            p.disk_total.unwrap_or(0) as f64,
            p.v.m.get("disk").copied()
        ),
        reading(p, "disk"),
        meter("g-shed", 4.0, p.v.m.get("shed").copied()),
        reading(p, "shed"),
        reading(p, "queue"),
    );
    if p.has_jobs {
        let _ = write!(o, "<dt>Job queue</dt><dd>{}</dd>", reading(p, "jobs"));
    }
    if p.publishing.is_some() {
        let _ = write!(
            o,
            "<dt>Publishing</dt><dd>{}</dd>",
            reading(p, "publishing")
        );
    }
    o.push_str("</dl>");
    let mut levels = String::new();
    for n in 0..=4u8 {
        let _ = write!(
            levels,
            "<option value=\"{n}\"{}>{n}</option>",
            if n == p.shed_floor { " selected" } else { "" }
        );
    }
    o.push_str(&with_input(
        site,
        "shed",
        &format!("<label for=\"shed\">Shedding set by hand (0 lets the engine decide)</label><select id=\"shed\" name=\"level\">{levels}</select>"),
        "Preview the level",
    ));
    if p.has_jobs {
        o.push_str(&button(
            site,
            "pause",
            &[("what", "jobs")],
            "Pause the job queues",
            "pause",
        ));
        o.push_str(&button(
            site,
            "resume",
            &[("what", "jobs")],
            "Resume the job queues",
            "on",
        ));
    }
    match p.publishing {
        Some(true) => o.push_str(&button(
            site,
            "resume",
            &[("what", "publishing")],
            "Resume publishing",
            "on",
        )),
        Some(false) => o.push_str(&button(
            site,
            "pause",
            &[("what", "publishing")],
            "Pause publishing",
            "pause",
        )),
        None => {}
    }
    if p.has_editing {
        o.push_str(&button(
            site,
            "pause",
            &[("what", "editing")],
            "Pause editing",
            "pause",
        ));
        o.push_str(&button(
            site,
            "resume",
            &[("what", "editing")],
            "Resume editing",
            "on",
        ));
    }
    o.push_str("<details><summary>Each compartment's share of the pool</summary><ul>");
    for c in &p.items {
        let _ = write!(
            o,
            "<li>{}: {}</li>",
            esc(&c.name),
            reading(p, &format!("share.{}", c.name))
        );
    }
    o.push_str("</ul></details></section>");

    // The supervisor's share of the host (D011): read-only, no lever.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let state = supervisor::read_state(&supervisor::state_path());
    o.push_str(&share_card(site, state.as_ref(), now));

    // Traffic graphs.
    let _ = write!(
        o,
        "<section class=\"card\" aria-labelledby=\"h-traffic\"><h2 id=\"h-traffic\">Traffic</h2>\
         <p>The last five minutes, one point a second (slowest request now: {}).</p>",
        reading(p, "lat.max")
    );
    for (k, label) in [("rps", "Requests"), ("lat", "Latency"), ("eps", "Errors")] {
        let _ = write!(
            o,
            "<figure><figcaption id=\"graph-{k}\">{label}: {}</figcaption>\
             <svg class=\"graph\" viewBox=\"0 0 300 60\" preserveAspectRatio=\"none\" role=\"img\" aria-labelledby=\"graph-{k}\">\
             <polyline points=\"{}\"/></svg></figure>",
            reading(p, &format!("g.{k}")),
            esc(p.v.g.get(k).map(String::as_str).unwrap_or(""))
        );
    }
    o.push_str("</section>");

    // Feature flags (the site's own switches: audited, no re-check).
    o.push_str(
        "<section class=\"card\" aria-labelledby=\"h-flags\"><h2 id=\"h-flags\">Feature flags</h2>",
    );
    if p.flags.is_empty() {
        o.push_str("<p>No flags yet.</p>");
    } else {
        o.push_str("<ul class=\"rows\">");
        for (name, on) in &p.flags {
            let _ = write!(
                o,
                "<li><p><strong>{}</strong>: {}</p><form method=\"post\" action=\"/flag/\" class=\"lever\">{}{}{}\
                 <button type=\"submit\">{}<span>{}</span></button></form></li>",
                esc(name),
                if *on { "on" } else { "off" },
                hidden("site", site),
                hidden("name", name),
                hidden("on", if *on { "off" } else { "on" }),
                icon(if *on { "off" } else { "on" }),
                if *on { "Turn off" } else { "Turn on" }
            );
        }
        o.push_str("</ul>");
    }
    let _ = write!(
        o,
        "<form method=\"post\" action=\"/flag/\" class=\"lever\">{}{}\
         <label for=\"flag-name\">New flag</label>\
         <input id=\"flag-name\" name=\"name\" required maxlength=\"64\" pattern=\"[a-z0-9][a-z0-9_.\\-]{{0,63}}\" autocomplete=\"off\">\
         <button type=\"submit\">{}<span>Turn on</span></button></form></section>",
        hidden("site", site),
        hidden("on", "on"),
        icon("on")
    );

    // Other levers.
    let _ = write!(
        o,
        "<section class=\"card\" aria-labelledby=\"h-more\"><h2 id=\"h-more\">{}Other levers</h2>",
        icon("key")
    );
    o.push_str(&button(
        site,
        "revoke-all",
        &[],
        "Revoke every session and token",
        "off",
    ));
    if p.two_person {
        o.push_str("<p><small>Revoking needs a second operator.</small></p>");
    }
    o.push_str(&button(
        site,
        "rotate-secrets",
        &[],
        "Rotate the engine's secrets",
        "key",
    ));
    if p.purge_ok {
        o.push_str(&button(site, "purge-cdn", &[], "Purge the CDN", "off"));
    } else {
        let _ = write!(o, "<p>Purge the CDN: {}</p>", esc(&p.purge_why));
    }
    let _ = write!(
        o,
        "<p>Roll back to the previous release: {}</p></section>",
        esc(&p.rollback_why)
    );

    // Approvals.
    if !p.approvals.is_empty() {
        o.push_str(
            "<section class=\"card\" aria-labelledby=\"h-approvals\"><h2 id=\"h-approvals\">Waiting for a second operator</h2><ul class=\"rows\">",
        );
        for a in &p.approvals {
            let _ = write!(
                o,
                "<li><p>{}, asked by {}</p>",
                esc(&a.what),
                esc(&a.asked_by)
            );
            if sess.break_glass.is_some() {
                o.push_str(
                    "<p>A break-glass session cannot approve: sign in with a passkey.</p></li>",
                );
                continue;
            }
            let (fields, attrs) = recheck_fields(sess, &format!("approve-{}", a.id));
            let _ = write!(
                o,
                "<form method=\"post\" action=\"/approve/\" class=\"lever\"{attrs}>{}{}{fields}\
                 <button type=\"submit\">{}<span>Approve with your passkey</span></button></form></li>",
                hidden("site", site),
                hidden("id", &a.id),
                icon("key")
            );
        }
        o.push_str("</ul></section>");
    }
    o.push_str("</div>");
    o
}

// ----- levers: preview, re-check, pull ------------------------------------------------

type Fields = Vec<(String, String)>;

fn field<'a>(f: &'a Fields, k: &str) -> Option<&'a str> {
    f.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

#[derive(Debug, Deserialize)]
struct Preview {
    lever: String,
    effect: String,
    reverse: Option<String>,
    #[serde(default)]
    warnings: Vec<String>,
    available: bool,
}

/// The site's preview of `l` and the form that applies it.
async fn preview_page(
    sess: &Session,
    site: &SiteEntry,
    l: &Lever,
    f: &Fields,
    error: Option<&str>,
) -> Response {
    let a = sites::pull(site, l.clone(), true, &who(sess)).await;
    let p: Option<Preview> = serde_json::from_value(a.data.clone()).ok();
    let back = format!(
        "<p><a href=\"/site/{}/\">Back to {}'s panel</a></p>",
        urlenc(&site.name),
        esc(&site.name)
    );
    let Some(p) = p else {
        return (
            StatusCode::CONFLICT,
            page(
                "No preview",
                &format!("<p role=\"alert\">{}</p>{back}", esc(&a.message)),
            ),
        )
            .into_response();
    };
    let mut o = String::new();
    if let Some(e) = error {
        let _ = write!(
            o,
            "<p role=\"alert\"><strong>Not done: {}.</strong></p>",
            esc(e)
        );
    }
    let _ = write!(
        o,
        "<section class=\"card\"><h2>What it does</h2><p>{}</p>",
        esc(&p.effect)
    );
    if let Some(r) = &p.reverse {
        let _ = write!(o, "<p><strong>To undo:</strong> {}</p>", esc(r));
    }
    for w in &p.warnings {
        let _ = write!(
            o,
            "<p role=\"alert\"><strong>Warning:</strong> {}</p>",
            esc(w)
        );
    }
    o.push_str("</section>");
    if p.available {
        let mut keep = String::new();
        for (k, v) in f {
            if !matches!(k.as_str(), "go" | "credential" | "code" | "_csrf") {
                keep.push_str(&hidden(k, v));
            }
        }
        let (fields, attrs) = if l.restores() {
            (String::new(), "")
        } else {
            recheck_fields(sess, "code")
        };
        let what = if l.restores() {
            "Apply".to_string()
        } else if sess.break_glass.is_some() {
            "Apply (with the code)".into()
        } else {
            "Apply (confirm with your passkey)".into()
        };
        let _ = write!(
            o,
            "<form method=\"post\" action=\"/lever/\" class=\"lever\"{attrs}>{keep}{}{fields}\
             <button type=\"submit\">{}<span>{}</span></button></form>",
            hidden("go", "apply"),
            icon("key"),
            esc(&what)
        );
    }
    o.push_str(&back);
    let status = if error.is_some() {
        StatusCode::FORBIDDEN
    } else {
        StatusCode::OK
    };
    (status, page(&format!("Preview: {}", p.lever), &o)).into_response()
}

/// Check the operator again: a fresh passkey assertion bound to this
/// operator (from the room's own store), or the break-glass code.
fn recheck(room: &Room, sess: &Session, f: &Fields) -> Result<(), String> {
    match &sess.break_glass {
        Some(nonce) => {
            if key::same(
                field(f, "code").unwrap_or("").trim(),
                &room.key.confirm_code(nonce),
            ) {
                Ok(())
            } else {
                Err("the confirmation code does not match".into())
            }
        }
        None => {
            let cred = field(f, "credential").unwrap_or("");
            if cred.is_empty() {
                return Err("this needs a fresh passkey assertion".into());
            }
            assert(room, cred, Purpose::Confirm, sess.operator.as_deref()).map(|_| ())
        }
    }
}

fn done(site: &SiteEntry, what: &str, a: &super::super::socket::Answer) -> Response {
    let body = format!(
        "<p role=\"status\">{}<span>{}: {}</span></p><pre>{}</pre>\
         <p><a href=\"/site/{}/\">Back to {}'s panel</a></p>",
        icon(if a.ok { "on" } else { "off" }),
        esc(&site.name),
        esc(what),
        esc(&a.message),
        urlenc(&site.name),
        esc(&site.name)
    );
    let status = if a.ok {
        StatusCode::OK
    } else {
        StatusCode::CONFLICT
    };
    (status, page(if a.ok { "Done" } else { "Not done" }, &body)).into_response()
}

pub(super) async fn lever(State(room): S, headers: HeaderMap, Form(f): Form<Fields>) -> Response {
    let Some(sess) = room.door.session(&headers, room.secure()) else {
        return refused(StatusCode::FORBIDDEN, "Sign in first.");
    };
    let Some(site) = find(&room, field(&f, "site").unwrap_or("")) else {
        return refused(StatusCode::NOT_FOUND, "No such site on this host.");
    };
    let l = match Lever::from_fields(|k| field(&f, k).map(str::to_string))
        .and_then(|l| l.validate().map(|()| l))
    {
        Ok(l) => l,
        Err(e) => return refused(StatusCode::BAD_REQUEST, &format!("Not a lever: {e}.")),
    };
    // The preview comes first, unless a restoring lever is applied at once.
    if field(&f, "go") != Some("apply") {
        return preview_page(&sess, &site, &l, &f, None).await;
    }
    if !l.restores()
        && let Err(why) = recheck(&room, &sess, &f)
    {
        room.store.audit_or_alert(
            &sess.name,
            "lever refused",
            &format!("{}: {}: {why}", site.name, l.describe()),
        );
        return preview_page(&sess, &site, &l, &f, Some(&why)).await;
    }
    let a = sites::pull(&site, l.clone(), false, &who(&sess)).await;
    room.store.audit_or_alert(
        &sess.name,
        "lever",
        &format!(
            "{}: {}: {}{}",
            site.name,
            l.describe(),
            if a.ok { "" } else { "refused: " },
            a.message
        ),
    );
    done(&site, &l.describe(), &a)
}

pub(super) async fn approve(State(room): S, headers: HeaderMap, Form(f): Form<Fields>) -> Response {
    let Some(sess) = room.door.session(&headers, room.secure()) else {
        return refused(StatusCode::FORBIDDEN, "Sign in first.");
    };
    let Some(site) = find(&room, field(&f, "site").unwrap_or("")) else {
        return refused(StatusCode::NOT_FOUND, "No such site on this host.");
    };
    if sess.break_glass.is_some() {
        return refused(
            StatusCode::FORBIDDEN,
            "A break-glass session cannot approve: sign in with a passkey.",
        );
    }
    let id = field(&f, "id").unwrap_or("").to_string();
    if let Err(why) = recheck(&room, &sess, &f) {
        room.store.audit_or_alert(
            &sess.name,
            "approval refused",
            &format!("{}: {id}: {why}", site.name),
        );
        return refused(StatusCode::FORBIDDEN, &format!("Not approved: {why}."));
    }
    let a = sites::ask(
        &site,
        crate::control::socket::Op::Approve { id: id.clone() },
        &who(&sess),
    )
    .await;
    room.store.audit_or_alert(
        &sess.name,
        "approval",
        &format!(
            "{}: {id}: {}{}",
            site.name,
            if a.ok { "" } else { "refused: " },
            a.message
        ),
    );
    done(&site, "approval", &a)
}

pub(super) async fn flag(State(room): S, headers: HeaderMap, Form(f): Form<Fields>) -> Response {
    let Some(sess) = room.door.session(&headers, room.secure()) else {
        return refused(StatusCode::FORBIDDEN, "Sign in first.");
    };
    let Some(site) = find(&room, field(&f, "site").unwrap_or("")) else {
        return refused(StatusCode::NOT_FOUND, "No such site on this host.");
    };
    let name = field(&f, "name").unwrap_or("").trim().to_string();
    let on = field(&f, "on") == Some("on");
    let a = sites::ask(
        &site,
        crate::control::socket::Op::Flag {
            name: name.clone(),
            on,
        },
        &who(&sess),
    )
    .await;
    room.store.audit_or_alert(
        &sess.name,
        "flag",
        &format!(
            "{}: {name} {}: {}",
            site.name,
            if on { "on" } else { "off" },
            a.message
        ),
    );
    done(&site, &format!("flag {name}"), &a)
}

// ----- host scans ----------------------------------------------------------------------

const SCANS_INTRO: &str = "<p><a class=\"back\" href=\"/\">Every site</a></p>\
    <p>Reads this host's disks (SMART), filesystems (space, inodes, errors in the kernel log) \
    and the room's own files against their signed manifest. Nothing is changed; each run is \
    written to the room's audit log.</p>";

const SCANS_FORM: &str = "<form method=\"post\" action=\"/scans/\">\
    <button type=\"submit\">Run the scans</button></form>";

pub(super) async fn scans_page(State(room): S, headers: HeaderMap) -> Response {
    if room.door.session(&headers, room.secure()).is_none() {
        return Redirect::to("/").into_response();
    }
    page("Host scans", &format!("{SCANS_INTRO}{SCANS_FORM}")).into_response()
}

pub(super) async fn scans_run(State(room): S, headers: HeaderMap) -> Response {
    let Some(sess) = room.door.session(&headers, room.secure()) else {
        return refused(StatusCode::FORBIDDEN, "Sign in first.");
    };
    let r = room.clone();
    let actor = sess.name.clone();
    let cards =
        match tokio::task::spawn_blocking(move || super::scan::all(&r.store, &r.key, &actor)).await
        {
            Ok(c) => c,
            Err(e) => {
                return refused(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("The scans stopped: {e}"),
                );
            }
        };
    let mut o = String::from(SCANS_INTRO);
    o.push_str(&scan_cards(&cards));
    o.push_str(SCANS_FORM);
    page("Host scans", &o).into_response()
}

/// The scans as cards (D005): a heading, the state in words beside an
/// icon, then what was read.
fn scan_cards(cards: &[super::scan::Card]) -> String {
    use super::scan::Health;
    let mut o = String::new();
    for (kind, heading) in [
        ("smart", "Disks"),
        ("fs", "Filesystems"),
        ("integrity", "The room's files"),
    ] {
        let _ = write!(o, "<h2>{heading}</h2><ul class=\"cards\" role=\"list\">");
        for (i, c) in cards.iter().filter(|c| c.kind == kind).enumerate() {
            let (class, ic) = match c.health {
                Health::Good => ("ok", "on"),
                Health::Warning => ("warn", "eye"),
                Health::Failing => ("bad", "off"),
                Health::Unavailable => ("", "pause"),
            };
            let _ = write!(
                o,
                "<li class=\"card\" aria-labelledby=\"s-{kind}-{i}\"><h3 id=\"s-{kind}-{i}\">{}</h3>\
                 <p class=\"state {class}\">{}{}</p>",
                esc(&c.title),
                icon(ic),
                c.health.label()
            );
            if !c.note.is_empty() {
                let _ = write!(o, "<p>{}</p>", esc(&c.note));
            }
            if !c.rows.is_empty() {
                o.push_str("<dl class=\"kv\">");
                for (k, v) in &c.rows {
                    let _ = write!(o, "<dt>{}</dt><dd>{}</dd>", esc(k), esc(v));
                }
                o.push_str("</dl>");
            }
            o.push_str("</li>");
        }
        o.push_str("</ul>");
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::supervisor::{Reason, Resource, Share, SiteState, State};

    fn state(at: u64) -> State {
        let site = |high, tightened, reason| SiteState {
            share: Share {
                memory_low: 1024 << 20,
                memory_high: high,
                cpu_weight: 25,
                io_weight: 100,
            },
            tightened,
            reason,
            since: at - 40,
        };
        State {
            at,
            ceiling: 3072 << 20,
            cpu_weight: 100,
            io_weight: 100,
            sites: [
                (
                    "big".to_string(),
                    site(
                        Some(1876 << 20),
                        vec![Resource::Memory, Resource::Cpu],
                        Reason::Tightened {
                            resource: Resource::Memory,
                            pressure: 23.46,
                            neighbour: "<small>".into(),
                        },
                    ),
                ),
                (
                    "small".to_string(),
                    site(None, vec![], Reason::Nominal { sites: 2 }),
                ),
            ]
            .into(),
        }
    }

    #[test]
    fn the_share_card_shows_the_supervisors_state_read_only() {
        let st = state(1_000);
        let big = share_card("big", Some(&st), 1_010);
        for want in [
            "Share of the host",
            "Held back: memory, CPU",
            "1,024 MiB",
            "1,876 MiB",
            "25 / 100",
            "memory pressure 23.5% on &lt;small&gt; while this site used the most (50 s ago)",
        ] {
            assert!(big.contains(want), "{want} in {big}");
        }
        assert!(!big.contains("<form") && !big.contains("<button"));
        let small = share_card("small", Some(&st), 1_010);
        assert!(small.contains("Nominal share"), "{small}");
        assert!(small.contains("not held (ceiling 3,072 MiB)"), "{small}");
        assert!(
            small.contains("Nominal share of 2 running sites"),
            "{small}"
        );
        // No supervisor, an old state, or a site it doesn't see.
        for (st, site) in [(None, "big"), (Some(&st), "other")] {
            assert!(share_card(site, st, 1_010).contains("No supervisor state"));
        }
        assert!(share_card("big", Some(&st), 5_000).contains("No supervisor state"));
    }
}
