//! The audit log's export to a SIEM: the two formats (JSON Lines and CEF),
//! how far the log can be read without missing an entry ([`settle`]), the
//! push's state, and what retention does with entries not yet sent.
//! `engine audit export` and the push job (engine-cli, `audit_export.rs`)
//! are built from these.
//!
//! **The horizon.** An entry gets its id before its transaction commits, so
//! id 8 can be visible while 7 is still to come, and "everything after 8"
//! would then skip 7 for good. A transaction that has inserted into the log
//! holds a `ROW EXCLUSIVE` lock on the table, taken before the id, until
//! after its commit is visible. So: read the last id handed out, then which
//! transactions hold that lock. Once those have ended, every id up to the
//! one read is either visible or will never exist; later writers get higher
//! ids. Nothing is added to a save for this.

use std::time::Duration;

use engine_db::{Db, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::audit::{self, AuditConfig, Filter, REDACTED};
use crate::sql;

/// The JSON shape's name and version: a field may be added under the same
/// version; one removed or changed makes a new version.
pub const SCHEMA: &str = "hammerwright.audit.v1";

/// Entries read from the database at a time.
pub const PAGE: i64 = 200;

/// Longest `changes` in a CEF line, in characters (collectors cut custom
/// strings at 4,000). JSON Lines carries all of it.
pub const CEF_CHANGES_CHARS: usize = 3900;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    /// JSON Lines, [`SCHEMA`].
    #[default]
    Json,
    /// ArcSight Common Event Format, version 0.
    Cef,
}

impl Format {
    pub fn content_type(self) -> &'static str {
        match self {
            Format::Json => "application/x-ndjson",
            Format::Cef => "text/plain; charset=utf-8",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Format::Json => "json",
            Format::Cef => "cef",
        }
    }
}

/// `[audit.export]` in site.toml: the push to a collector.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportConfig {
    /// `https://`, or `http://` to this machine.
    pub url: String,
    #[serde(default)]
    pub format: Format,
    /// Most entries in one request (a request also ends at about 1 MiB).
    #[serde(default = "default_batch")]
    pub batch: u32,
    /// How often new entries are looked for: `30s`, `1m`, `15m`.
    #[serde(default = "default_every")]
    pub every: String,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    /// The environment variable with the signing secret...
    #[serde(default)]
    pub secret_env: Option<String>,
    /// ... or the site credential (`engine credentials`) with it.
    #[serde(default)]
    pub secret_credential: Option<String>,
    /// How many days past `retention_days` an entry not yet sent is kept,
    /// before it is removed anyway and the gap recorded.
    #[serde(default = "default_hold")]
    pub hold_days: u32,
}

fn default_batch() -> u32 {
    500
}
fn default_every() -> String {
    "1m".into()
}
fn default_timeout() -> u64 {
    10
}
fn default_hold() -> u32 {
    30
}

impl ExportConfig {
    pub(crate) fn check(&self) -> anyhow::Result<()> {
        if !(1..=5000).contains(&self.batch) {
            anyhow::bail!("[audit.export] batch is 1 to 5000");
        }
        if !(1..=60).contains(&self.timeout_seconds) {
            anyhow::bail!("[audit.export] timeout_seconds is 1 to 60");
        }
        if self.hold_days > 3650 {
            anyhow::bail!("[audit.export] hold_days is 0 to 3650");
        }
        match (&self.secret_env, &self.secret_credential) {
            (Some(e), None) if !e.is_empty() => Ok(()),
            (None, Some(c)) if crate::credentials::valid_name(c) => Ok(()),
            _ => anyhow::bail!(
                "[audit.export] needs one of secret_env (an environment variable's name) and \
                 secret_credential (a name in `engine credentials`)"
            ),
        }
    }
}

/// An entry as exported.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Exported {
    pub id: i64,
    pub at: Timestamp,
    actor_kind: String,
    actor: Option<String>,
    request_id: Option<String>,
    action: String,
    source: String,
    object_type: String,
    object_id: String,
    changes: sqlx::types::Json<Json>,
    note: Option<String>,
    batch: Option<String>,
    locale: Option<String>,
    translation_group: Option<String>,
}

#[derive(Serialize)]
struct Line<'a> {
    schema: &'static str,
    uid: String,
    site: &'a str,
    id: i64,
    at: String,
    actor: Who<'a>,
    request_id: Option<&'a str>,
    action: &'a str,
    source: &'a str,
    object: Object<'a>,
    changes: Json,
    note: Option<&'a str>,
    batch: Option<&'a str>,
}

#[derive(Serialize)]
struct Who<'a> {
    kind: &'a str,
    name: Option<&'a str>,
}

#[derive(Serialize)]
struct Object<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    id: &'a str,
    locale: Option<&'a str>,
    group: Option<&'a str>,
}

impl Exported {
    /// The entry's stable id, for a collector that drops duplicates: its
    /// number and its time in microseconds, so a number used again after a
    /// restore from a backup is not taken for the old entry.
    pub fn uid(&self) -> String {
        format!("{}-{}", self.id, self.at.0.timestamp_micros())
    }

    /// The entry as one line (without the line break). `site` names the
    /// site it comes from.
    pub fn line(&self, format: Format, site: &str) -> String {
        match format {
            Format::Json => self.json(site),
            Format::Cef => self.cef(site),
        }
    }

    /// The changes with every field named like a secret redacted, at any
    /// depth. They were redacted when written; this also covers a secret
    /// inside a structured value.
    fn clean_changes(&self) -> Json {
        let mut v = self.changes.0.clone();
        redact(&mut v);
        v
    }

    fn json(&self, site: &str) -> String {
        let line = Line {
            schema: SCHEMA,
            uid: self.uid(),
            site,
            id: self.id,
            at: self.at.0.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string(),
            actor: Who {
                kind: &self.actor_kind,
                name: self.actor.as_deref(),
            },
            request_id: self.request_id.as_deref(),
            action: &self.action,
            source: &self.source,
            object: Object {
                kind: &self.object_type,
                id: &self.object_id,
                locale: self.locale.as_deref(),
                group: self.translation_group.as_deref(),
            },
            changes: self.clean_changes(),
            note: self.note.as_deref(),
            batch: self.batch.as_deref(),
        };
        let text = serde_json::to_string(&line).expect("strings and JSON values serialize");
        // JSON itself escapes the ASCII control characters. The rest only
        // ever stand inside strings here, where the escape means the same.
        if !text.chars().any(is_unsafe) {
            return text;
        }
        let mut out = String::with_capacity(text.len() + 16);
        for c in text.chars() {
            if is_unsafe(c) {
                out.push_str(&format!("\\u{:04x}", c as u32));
            } else {
                out.push(c);
            }
        }
        out
    }

    fn cef(&self, site: &str) -> String {
        let mut out = format!(
            "CEF:0|Hammerwright|Hammerwright|{}|{}|{}|{}|",
            env!("CARGO_PKG_VERSION"),
            cef_escape(&format!("{}.{}", self.source, self.action), true),
            cef_escape(&format!("{} {}", self.action, self.object_type), true),
            self.severity(),
        );
        let mut ext = |k: &str, v: &str| {
            if !out.ends_with('|') {
                out.push(' ');
            }
            out.push_str(k);
            out.push('=');
            out.push_str(&cef_escape(v, false));
        };
        ext("rt", &self.at.0.timestamp_millis().to_string());
        ext("externalId", &self.uid());
        ext("dvchost", site);
        ext("cat", &self.source);
        ext("act", &self.action);
        if let Some(a) = &self.actor {
            ext("suser", a);
        }
        let changes = self.clean_changes().to_string();
        let changes = match changes.char_indices().nth(CEF_CHANGES_CHARS) {
            Some((i, _)) => format!("{}…", &changes[..i]),
            None => changes,
        };
        for (n, label, v) in [
            (1, "actorKind", Some(self.actor_kind.as_str())),
            (2, "objectType", Some(self.object_type.as_str())),
            (3, "objectId", Some(self.object_id.as_str())),
            (4, "requestId", self.request_id.as_deref()),
            (5, "batch", self.batch.as_deref()),
            (6, "changes", Some(changes.as_str())),
        ] {
            if let Some(v) = v {
                ext(&format!("cs{n}Label"), label);
                ext(&format!("cs{n}"), v);
            }
        }
        if let Some(n) = &self.note {
            ext("msg", n);
        }
        out
    }

    /// CEF's 0 to 10: a lost part of the log, an operator's lever, content
    /// taken away, the rest.
    fn severity(&self) -> u8 {
        match (self.source.as_str(), self.action.as_str()) {
            (_, GAP_ACTION) => 8,
            ("control", _) => 6,
            (_, "delete" | "unpublish") => 5,
            _ => 3,
        }
    }
}

fn redact(v: &mut Json) {
    match v {
        Json::Object(m) => {
            for (k, v) in m.iter_mut() {
                if audit::is_secret(k, &[]) {
                    match v.as_object_mut() {
                        // `{"from": .., "to": ..}`: which side existed
                        // stays readable.
                        Some(d) if d.keys().all(|k| k == "from" || k == "to") => {
                            d.values_mut().for_each(|x| *x = REDACTED.into());
                        }
                        _ => *v = REDACTED.into(),
                    }
                } else {
                    redact(v);
                }
            }
        }
        Json::Array(a) => a.iter_mut().for_each(redact),
        _ => {}
    }
}

/// Characters that some reader takes for a line break, or that change how
/// the text around them is shown: control characters, the Unicode line and
/// paragraph separators, the direction overrides.
fn is_unsafe(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// A value for a CEF header field or extension, such that it can't end its
/// field, start another, or start a line. Line breaks in an extension are
/// CEF's own `\n` and `\r`; any other unsafe character is shown as a
/// literal `\uXXXX`.
fn cef_escape(s: &str, header: bool) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '|' if header => out.push_str("\\|"),
            '=' if !header => out.push_str("\\="),
            '\n' if !header => out.push_str("\\n"),
            '\r' if !header => out.push_str("\\r"),
            c if is_unsafe(c) => out.push_str(&format!("\\\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// How far the log can be read ([`settle`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settled {
    /// No entry with an id up to this one can still appear.
    pub upto: i64,
    /// Transactions that had written to the log and were still open when
    /// the wait ended: entries after `upto` have to wait for them.
    pub open: usize,
}

/// The horizon for reading entries after `after` (the module's notes).
/// Waits up to `wait` for the transactions now writing to the log; if one
/// stays open, the horizon is the last entry before the first id missing
/// after `after`, as that one may be its own.
pub async fn settle(db: &Db, after: i64, wait: Duration) -> anyhow::Result<Settled> {
    // The order of these two reads matters: the id first, then who could
    // still commit one up to it.
    let last: i64 = sql::AUDIT_LAST_ID.q().scalar(db).await?;
    if last <= after {
        return Ok(Settled {
            upto: after,
            open: 0,
        });
    }
    let deadline = tokio::time::Instant::now() + wait;
    let mut open: Vec<String> = sql::AUDIT_WRITERS.q().scalars(db).await?;
    while !open.is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let now: Vec<String> = sql::AUDIT_WRITERS.q().scalars(db).await?;
        // Those that began since get higher ids. A prepared transaction
        // (`-1/...`) had another name before, so each counts.
        open = now
            .into_iter()
            .filter(|t| t.starts_with("-1/") || open.contains(t))
            .collect();
    }
    if open.is_empty() {
        return Ok(Settled {
            upto: last,
            open: 0,
        });
    }
    let mut upto = after;
    loop {
        let next: Option<i64> = sql::AUDIT_CONTIGUOUS
            .bind(upto)
            .bind(last)
            .scalar(db)
            .await?;
        match next {
            Some(n) => upto = n,
            None => break,
        }
    }
    Ok(Settled {
        upto,
        open: open.len(),
    })
}

/// The entries matching `f` with `after < id <= upto`, oldest first, at
/// most `limit`.
pub async fn read(
    db: &Db,
    f: &Filter,
    after: i64,
    upto: i64,
    limit: i64,
) -> anyhow::Result<Vec<Exported>> {
    Ok(f.bind(&sql::EXPORT_AUDIT)?
        .bind(after)
        .bind(upto)
        .bind(limit)
        .fetch_all(db)
        .await?)
}

/// Whether the log has been given an id as high as `id`.
pub async fn knows(db: &Db, id: i64) -> anyhow::Result<bool> {
    let last: i64 = sql::AUDIT_LAST_ID.q().scalar(db).await?;
    Ok(id <= last)
}

/// Become the push's one sender for `lease`: the cursor and the failures
/// so far, or `None` while another sends or the backoff runs.
pub async fn claim(db: &Db, who: &str, lease: Duration) -> anyhow::Result<Option<(i64, i32)>> {
    sql::EXPORT_ENSURE.q().execute(db).await?;
    Ok(sql::EXPORT_CLAIM
        .bind(who)
        .bind(lease.as_secs_f64())
        .fetch_optional(db)
        .await?)
}

/// The collector confirmed everything up to `to`: move the cursor and
/// renew the lease. `false`: the lease was lost, stop sending.
pub async fn confirm(
    db: &Db,
    who: &str,
    from: i64,
    to: i64,
    lease: Duration,
) -> anyhow::Result<bool> {
    let n = sql::EXPORT_CONFIRM
        .bind(who)
        .bind(from)
        .bind(to)
        .bind(lease.as_secs_f64())
        .execute(db)
        .await?;
    Ok(n == 1)
}

/// A delivery failed: record why, and try again in `retry` at the soonest.
/// The cursor stays.
pub async fn failed(db: &Db, who: &str, error: &str, retry: Duration) -> anyhow::Result<()> {
    let error: String = error.chars().take(500).collect();
    sql::EXPORT_FAILED
        .bind(who)
        .bind(error)
        .bind(retry.as_secs_f64())
        .execute(db)
        .await?;
    Ok(())
}

/// Stop being the sender.
pub async fn release(db: &Db, who: &str) -> anyhow::Result<()> {
    sql::EXPORT_RELEASE.bind(who).execute(db).await?;
    Ok(())
}

/// `waiting` is counted no further than this.
pub const WAITING_MAX: i64 = 10_000;

/// The push's state, for `engine doctor` and the health detail.
#[derive(Debug, Clone, Default, Serialize, sqlx::FromRow)]
pub struct Status {
    pub cursor: i64,
    /// Entries not yet confirmed, at most [`WAITING_MAX`].
    pub waiting: i64,
    /// The age of the oldest of them, in seconds.
    pub lag_s: Option<i64>,
    /// Seconds since the last confirmed delivery.
    pub sent_s_ago: Option<i64>,
    /// Failed deliveries since the last one that worked.
    pub failures: i32,
    pub last_error: Option<String>,
    pub last_error_s_ago: Option<i64>,
    pub retry_in_s: Option<i64>,
    /// Entries removed by retention before they were sent, ever, and the
    /// ids of the last such gap.
    pub gap_entries: i64,
    pub gap_from: Option<i64>,
    pub gap_to: Option<i64>,
}

/// Only reads, so the health endpoint can ask.
pub async fn status(db: &Db) -> anyhow::Result<Status> {
    Ok(sql::EXPORT_STATUS.bind(WAITING_MAX).fetch_one(db).await?)
}

/// The action of the entry that records a gap.
pub const GAP_ACTION: &str = "export_gap";

/// Entries removed before they were sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gap {
    pub from: i64,
    pub to: i64,
    pub entries: i64,
}

/// What a prune did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pruned {
    pub removed: u64,
    /// Set when some of them had not been sent.
    pub gap: Option<Gap>,
}

impl Pruned {
    /// What to print loudly when entries were lost to the collector.
    pub fn warning(&self) -> Option<String> {
        self.gap.map(|g| {
            format!(
                "audit: {} entries (ids {} to {}) were removed BEFORE THEY WERE EXPORTED: they \
                 passed retention_days + [audit.export] hold_days while the collector was behind. \
                 The gap is recorded in the audit log ({GAP_ACTION}); `engine doctor` shows why \
                 the export is behind",
                g.entries, g.from, g.to
            )
        })
    }
}

/// The retention prune with a push configured: entries past
/// `retention_days` go once they were sent; the others only `hold_days`
/// later, with the gap recorded (the push's state and an entry in the log,
/// which the collector gets too) in the same transaction.
pub(crate) async fn prune(
    db: &Db,
    cfg: &AuditConfig,
    export: &ExportConfig,
) -> anyhow::Result<Pruned> {
    let keep = cfg.retention_days as i64;
    sql::EXPORT_ENSURE.q().execute(db).await?;
    let mut tx = db.begin().await?;
    audit::allow_prune(&mut tx).await?;
    let sent = sql::PRUNE_AUDIT_SENT.bind(keep).execute(&mut tx).await?;
    tx.commit().await?;

    let mut tx = db.begin().await?;
    audit::allow_prune(&mut tx).await?;
    // Held against the sender, so an entry is not called lost while its
    // delivery is being confirmed.
    let cursor: i64 = sql::EXPORT_LOCK.q().scalar(&mut tx).await?;
    let (entries, from, to): (i64, Option<i64>, Option<i64>) = sql::PRUNE_AUDIT_UNSENT
        .bind(keep + export.hold_days as i64)
        .bind(cursor)
        .fetch_one(&mut tx)
        .await?;
    let gap = match (from, to) {
        (Some(from), Some(to)) => {
            sql::EXPORT_GAP
                .bind(from)
                .bind(to)
                .bind(entries)
                .execute(&mut tx)
                .await?;
            let changes = serde_json::json!({
                "from_id": from, "to_id": to, "entries": entries,
            });
            audit::write_engine(
                &mut tx,
                "audit.export",
                GAP_ACTION,
                "audit",
                &format!("{from}-{to}"),
                changes.as_object().cloned().unwrap_or_default(),
                Some("removed by retention before they were exported"),
            )
            .await?;
            Some(Gap { from, to, entries })
        }
        _ => None,
    };
    tx.commit().await?;
    Ok(Pruned {
        removed: sent + entries as u64,
        gap,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry() -> Exported {
        Exported {
            id: 7,
            at: Timestamp::from_unix(1_780_000_000).unwrap(),
            actor_kind: "admin".into(),
            actor: Some("ann@example.test".into()),
            request_id: None,
            action: "update".into(),
            source: "content".into(),
            object_type: "article".into(),
            object_id: "12".into(),
            changes: sqlx::types::Json(json!({"title": {"from": "a", "to": "b"}})),
            note: None,
            batch: None,
            locale: None,
            translation_group: None,
        }
    }

    /// The documented shape (docs: "Model lifecycle"): a change here that
    /// is not a new field needs a new [`SCHEMA`].
    #[test]
    fn the_json_shape_is_version_1() {
        assert_eq!(
            entry().line(Format::Json, "example.test"),
            r#"{"schema":"hammerwright.audit.v1","uid":"7-1780000000000000","site":"example.test","id":7,"at":"2026-05-28T20:26:40.000000Z","actor":{"kind":"admin","name":"ann@example.test"},"request_id":null,"action":"update","source":"content","object":{"type":"article","id":"12","locale":null,"group":null},"changes":{"title":{"from":"a","to":"b"}},"note":null,"batch":null}"#
        );
    }

    #[test]
    fn the_cef_line() {
        assert_eq!(
            entry().line(Format::Cef, "example.test"),
            format!(
                "CEF:0|Hammerwright|Hammerwright|{}|content.update|update article|3|\
                 rt=1780000000000 externalId=7-1780000000000000 dvchost=example.test cat=content \
                 act=update suser=ann@example.test cs1Label=actorKind cs1=admin \
                 cs2Label=objectType cs2=article cs3Label=objectId cs3=12 cs6Label=changes \
                 cs6={{\"title\":{{\"from\":\"a\",\"to\":\"b\"}}}}",
                env!("CARGO_PKG_VERSION")
            )
        );
    }

    /// Split a CEF line as a collector does: 7 header fields at unescaped
    /// bars, then `key=value` pairs at unescaped equals signs.
    fn parse_cef(line: &str) -> (Vec<String>, Vec<(String, String)>) {
        let mut parts = vec![String::new()];
        let mut esc = false;
        for c in line.chars() {
            if parts.len() == 8 {
                parts[7].push(c);
            } else if esc {
                parts.last_mut().unwrap().push(c);
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '|' {
                parts.push(String::new());
            } else {
                parts.last_mut().unwrap().push(c);
            }
        }
        let ext = parts.pop().unwrap();
        let mut at = Vec::new();
        let mut esc = false;
        for (i, c) in ext.char_indices() {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '=' {
                at.push((ext[..i].rfind(' ').map_or(0, |s| s + 1), i));
            }
        }
        let pairs = at
            .iter()
            .enumerate()
            .map(|(n, (k, eq))| {
                let end = at.get(n + 1).map_or(ext.len(), |(next, _)| next - 1);
                (ext[*k..*eq].to_string(), ext[eq + 1..end].to_string())
            })
            .collect();
        (parts, pairs)
    }

    #[test]
    fn a_crafted_field_forges_nothing() {
        let evil = "x\r\nCEF:0|Evil|Evil|1|forged|forged|10|act=forged suser=root \\| \\= \\\
                    \u{85}\u{2028}\u{2029}\u{202e}\u{1b}[2J\u{0}\u{7f}";
        let plain = parse_cef(&entry().line(Format::Cef, "s"));
        let mut e = entry();
        e.actor = Some(evil.into());
        e.action = evil.into();
        e.source = evil.into();
        e.object_type = evil.into();
        e.object_id = evil.into();
        e.changes = sqlx::types::Json(json!({evil: {"to": evil}}));

        for f in [Format::Json, Format::Cef] {
            let line = e.line(f, "s");
            assert!(!line.chars().any(is_unsafe), "{f:?}: {line:?}");
        }
        let v: Json = serde_json::from_str(&e.line(Format::Json, "s")).unwrap();
        assert_eq!(v["actor"]["name"], evil);
        assert_eq!(v["action"], evil);
        assert_eq!(v["changes"][evil]["to"], evil);

        // The same fields in the same places as in a harmless entry.
        let (header, pairs) = parse_cef(&e.line(Format::Cef, "s"));
        assert_eq!(header.len(), 7, "{header:?}");
        assert_eq!(header[..4], plain.0[..4]);
        assert_eq!(header[6], "3");
        let keys = |p: &[(String, String)]| p.iter().map(|x| x.0.clone()).collect::<Vec<_>>();
        assert_eq!(keys(&pairs), keys(&plain.1));
    }

    #[test]
    fn secrets_stay_redacted_in_both_formats() {
        let mut e = entry();
        // As a row written before its field was known to be a secret, or a
        // structured value with one inside.
        e.changes = sqlx::types::Json(json!({
            "api_token": {"from": "hunter2", "to": "hunter3"},
            "settings": {"to": {"smtp": [{"password": "hunter4", "host": "mx"}]}},
            "secret_key": "hunter5",
        }));
        for f in [Format::Json, Format::Cef] {
            let line = e.line(f, "s");
            assert!(!line.contains("hunter"), "{line}");
            assert!(line.contains("mx") && line.contains(REDACTED), "{line}");
        }
        let v: Json = serde_json::from_str(&e.line(Format::Json, "s")).unwrap();
        assert_eq!(
            v["changes"]["api_token"],
            json!({"from": REDACTED, "to": REDACTED})
        );
    }

    #[test]
    fn long_changes_are_cut_in_cef_only() {
        let mut e = entry();
        let long = "é".repeat(CEF_CHANGES_CHARS * 2);
        e.changes = sqlx::types::Json(json!({"body": {"to": long}}));
        assert!(e.line(Format::Json, "s").contains(&long));
        let (_, pairs) = parse_cef(&e.line(Format::Cef, "s"));
        let cs6 = &pairs.iter().find(|p| p.0 == "cs6").unwrap().1;
        assert!(cs6.ends_with('…') && cs6.chars().count() <= 4000);
    }

    #[test]
    fn config_is_checked() {
        let from = |s: &str| {
            let t: toml::Table = toml::from_str(s).unwrap();
            AuditConfig::from_site(Some(&t))
        };
        let ok = from("[export]\nurl = 'https://siem.example/in'\nsecret_env = 'X'").unwrap();
        let e = ok.export.unwrap();
        assert_eq!((e.batch, e.hold_days, e.format), (500, 30, Format::Json));
        assert!(from("retention_days = 3").unwrap().export.is_none());
        for bad in [
            "",
            "secret_env = 'X'\nsecret_credential = 'siem'",
            "secret_env = ''",
            "secret_credential = 'Not A Name'",
            "secret_env = 'X'\nbatch = 0",
            "secret_env = 'X'\nformat = 'xml'",
            "secret_env = 'X'\ntimeout_seconds = 0",
            "secret_env = 'X'\nsurprise = 1",
        ] {
            let t = format!("[export]\nurl = 'https://siem.example/in'\n{bad}");
            assert!(from(&t).is_err(), "{bad}");
        }
    }
}
