//! The operator alert stream: what site administrators must know about.
//!
//! One stream, one stable shape ([`Alert`], `v` 1): failed jobs,
//! certificates near expiry, break-glass use, the password policy turned
//! on (D012) and accounts whose owner pressed "not me". Each alert is a
//! row of `engine_alerts` (its `id` is the subscribers' cursor,
//! [`Auth::alerts_after`]), a `pg_notify` on [`CHANNEL`] for live
//! listeners (the D010 control room through its per-site socket), and a
//! notice to every site administrator through the notification layer
//! (category `operator`: their preferences, the email limits, the
//! suppression list). The same `key` within an hour is recorded but not
//! sent again.

use engine_db::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::notify::{Category, LIMIT_WINDOW_MINUTES, Notice};
use crate::{Auth, sql};

/// The `LISTEN` channel; the payload is the alert's id.
pub const CHANNEL: &str = "hammerwright_alerts";
/// The shape's version.
pub const VERSION: u32 = 1;
/// Alerts older than this are pruned.
pub const KEEP_DAYS: i64 = 90;

/// The kinds (stable strings).
pub mod kind {
    /// A job used up its attempts (`detail`: `job_id`, `job_kind`, `error`).
    pub const JOB_FAILED: &str = "job_failed";
    /// A certificate expires soon (`detail`: `name`, `expires_at`, `days`).
    pub const CERTIFICATE_EXPIRING: &str = "certificate_expiring";
    /// Break-glass access was used from the host shell (`detail`: `what`).
    pub const BREAK_GLASS: &str = "break_glass";
    /// The site's password policy was turned on (D012; `detail`: `by`).
    pub const PASSWORDS_ON: &str = "passwords_on";
    /// An account's owner reported a sign-in as not theirs (`user_id`).
    pub const ACCOUNT_REPORTED: &str = "account_reported";
    /// An upgraded account chose its one role (R14, D039; `detail`:
    /// `user_id`, `role`, `from`).
    pub const ROLE_CHOSEN: &str = "role_chosen";
    /// A provider or SCIM client asked for something it may not do to a
    /// privileged role or an account that holds one (`detail`: `source`,
    /// `what`, `user_id`).
    pub const PROVISIONING_REFUSED: &str = "provisioning_refused";
    /// The storage floor was reached: site writes are refused (D033;
    /// `detail`: `free_mib`, `floor_mib`).
    pub const STORAGE_FULL: &str = "storage_full";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Critical => "critical",
        }
    }
}

/// One alert as subscribers see it. Fields are only ever added.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    pub v: u32,
    pub id: i64,
    /// RFC 3339, UTC.
    pub at: String,
    pub kind: String,
    pub severity: String,
    /// One line for people.
    pub subject: String,
    /// Per kind (see [`kind`]); never a secret or a full IP address.
    pub detail: Json,
}

/// An alert to raise.
#[derive(Debug, Clone)]
pub struct Raise {
    pub kind: &'static str,
    pub severity: Severity,
    pub subject: String,
    pub detail: Json,
    /// Repeats of the same key within an hour are recorded, not sent.
    pub key: String,
}

impl Auth {
    /// Record `r` in the stream and tell the site's administrators.
    /// Returns its id; errors are logged (an alert never fails the action
    /// that raised it).
    pub async fn raise_alert(&self, r: Raise) -> Option<i64> {
        match self.try_raise_alert(&r).await {
            Ok(id) => Some(id),
            Err(e) => {
                eprintln!("alert: could not raise `{}` ({}): {e:#}", r.kind, r.subject);
                None
            }
        }
    }

    async fn try_raise_alert(&self, r: &Raise) -> anyhow::Result<i64> {
        let now = Timestamp::now();
        let repeat = !r.key.is_empty()
            && sql::ALERT_SEEN
                .bind(r.key.as_str())
                .bind(now.minus_minutes(LIMIT_WINDOW_MINUTES))
                .scalar::<i64>(self.db())
                .await?
                > 0;
        let id: i64 = sql::INSERT_ALERT
            .bind(now)
            .bind(r.kind)
            .bind(r.severity.as_str())
            .bind(r.subject.as_str())
            .bind(&r.detail)
            .bind(r.key.as_str())
            .scalar(self.db())
            .await?;
        sql::NOTIFY_ALERT
            .bind(id.to_string())
            .execute(self.db())
            .await?;
        engine_core::log::info(&format!("alert {id} {}: {}", r.kind, r.subject));
        if crate::secret::random_bytes(1)[0] == 0 {
            sql::PRUNE_ALERTS
                .bind(now.minus_days(KEEP_DAYS))
                .execute(self.db())
                .await?;
        }
        if repeat {
            return Ok(id);
        }
        // Without the `roles` feature every account is an administrator.
        let admins: Vec<(i64,)> = if cfg!(feature = "roles") {
            sql::ACTIVE_ADMIN_USERS.q().fetch_all(self.db()).await?
        } else {
            sql::ACTIVE_USERS_FIRST.q().fetch_all(self.db()).await?
        };
        let data = json!({
            "alert_id": id,
            "kind": r.kind,
            "severity": r.severity.as_str(),
            "subject": r.subject,
            "at": now.iso(),
            "admin_link": format!(
                "{}/admin/",
                self.config()
                    .admin_url
                    .as_deref()
                    .unwrap_or(self.public_url())
                    .trim_end_matches('/')
            ),
        });
        for (uid,) in admins {
            let Some(user) = self.user(uid).await? else {
                continue;
            };
            self.notify(
                &user,
                Notice {
                    category: Category::Operator,
                    kind: "operator_alert".into(),
                    key: r.key.clone(),
                    data: data.clone(),
                },
            )
            .await?;
        }
        Ok(id)
    }

    /// The stream after cursor `after` (0: from the oldest kept), oldest
    /// first.
    pub async fn alerts_after(&self, after: i64, limit: i64) -> anyhow::Result<Vec<Alert>> {
        type Row = (i64, Timestamp, String, String, String, Json);
        let rows: Vec<Row> = sql::ALERTS_AFTER
            .bind(after)
            .bind(limit.clamp(1, 500))
            .fetch_all(self.db())
            .await?;
        Ok(rows
            .into_iter()
            .map(|(id, at, kind, severity, subject, detail)| Alert {
                v: VERSION,
                id,
                at: at.iso(),
                kind,
                severity,
                subject,
                detail,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shape_is_stable() {
        let a = Alert {
            v: VERSION,
            id: 7,
            at: "2026-12-07T10:00:00Z".into(),
            kind: kind::JOB_FAILED.into(),
            severity: Severity::Warning.as_str().into(),
            subject: "Job 3 (mail.send) failed".into(),
            detail: json!({"job_id": 3}),
        };
        assert_eq!(
            serde_json::to_string(&a).unwrap(),
            r#"{"v":1,"id":7,"at":"2026-12-07T10:00:00Z","kind":"job_failed","severity":"warning","subject":"Job 3 (mail.send) failed","detail":{"job_id":3}}"#
        );
    }
}
