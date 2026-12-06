//! The black-hole door's records (`engine_core::door` checks the proof):
//! one-time enrolment links and enrolled devices. DECISIONS.md, "Separate
//! admin origin and the black-hole door".
//!
//! A link is made by the first administrator's setup link, by an
//! administrator adding a device (with confirmation and an audit entry,
//! in the admin), or in the host shell (`engine door enrol`). Opening it on
//! the admin origin uses it up, records the device and sets the door
//! cookie; the device then still needs a passkey to sign in.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::Response;
use axum::routing::get;
use engine_core::door::{self as core_door, DeviceId, Door};
use engine_db::Timestamp;

use crate::web::{Web, see_other};
use crate::{Auth, secret, sql};

/// A row of `engine_door_devices` as read.
type DeviceRow = (
    Vec<u8>,
    String,
    String,
    Option<i64>,
    Timestamp,
    Option<Timestamp>,
);

/// How a device came through the door.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    SetupLink,
    Admin,
    BreakGlass,
}

impl Via {
    pub fn name(self) -> &'static str {
        match self {
            Via::SetupLink => "setup-link",
            Via::Admin => "admin",
            Via::BreakGlass => "break-glass",
        }
    }
}

/// An enrolled device, as the admin and `engine door list` show it.
#[derive(Debug, Clone)]
pub struct Device {
    pub id: String,
    pub label: String,
    pub via: String,
    pub created_by: Option<i64>,
    pub created_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
}

/// The door cookie's lifetime: browsers keep a cookie 400 days at most.
const COOKIE_SECONDS: u64 = 400 * 24 * 3600;

impl Auth {
    /// The door, when `[auth] admin_url` is set.
    pub fn door(&self) -> Option<&Arc<Door>> {
        self.inner.door.as_ref()
    }

    /// Whether the admin origin asks for door proof.
    pub fn door_needs_proof(&self) -> bool {
        self.door().is_some() && self.config().door
    }

    /// Where the admin is: the admin origin when set, else the public one.
    pub fn admin_base(&self) -> &str {
        self.config()
            .admin_url
            .as_deref()
            .map(|u| u.trim_end_matches('/'))
            .unwrap_or_else(|| self.public_url())
    }

    /// A one-time enrolment link that leads on to `next` (a path on the
    /// admin origin). `by`: the administrator who asked (none from the
    /// host shell or for the first administrator's setup link).
    pub async fn door_link(&self, next: &str, via: Via, by: Option<i64>) -> anyhow::Result<String> {
        let door = self.door().filter(|_| self.config().door).ok_or_else(|| {
            anyhow::anyhow!("the black-hole door is off ([auth] admin_url, door)")
        })?;
        let mut id = [0u8; 16];
        id.copy_from_slice(&secret::random_bytes(16));
        let now = Timestamp::now();
        let expires = now.unix() as u64 + core_door::LINK_SECONDS;
        sql::INSERT_DOOR_LINK
            .bind(id.to_vec())
            .bind(next)
            .bind(via.name())
            .bind(by)
            .bind(now)
            .bind(Timestamp::from_unix(expires as i64).unwrap_or(now))
            .execute(self.db())
            .await?;
        Ok(format!(
            "{}{}{}",
            self.admin_base(),
            core_door::ENROL_PATH,
            door.link_token(&id, expires)
        ))
    }

    /// Uses up the link `id` and enrols a device: its id and where to go.
    async fn door_enrol(
        &self,
        id: &DeviceId,
        label: &str,
    ) -> anyhow::Result<Option<(DeviceId, String)>> {
        let mut tx = self.db().begin().await?;
        let now = Timestamp::now();
        let link: Option<(String, String, Option<i64>)> = sql::USE_DOOR_LINK
            .bind(id.to_vec())
            .bind(now)
            .fetch_optional(&mut tx)
            .await?;
        let Some((next, via, by)) = link else {
            return Ok(None);
        };
        let mut device = [0u8; 16];
        device.copy_from_slice(&secret::random_bytes(16));
        sql::INSERT_DOOR_DEVICE
            .bind(device.to_vec())
            .bind(label)
            .bind(&via)
            .bind(by)
            .bind(now)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        self.door_reload().await?;
        Ok(Some((device, next)))
    }

    /// Loads the live devices into the door (at start, after a change, and
    /// on a timer for changes made by other processes).
    pub async fn door_reload(&self) -> anyhow::Result<()> {
        let Some(door) = self.door() else {
            return Ok(());
        };
        let rows: Vec<(Vec<u8>,)> = sql::LIVE_DOOR_DEVICES.q().fetch_all(self.db()).await?;
        door.set_devices(rows.into_iter().filter_map(|(v,)| v.try_into().ok()));
        Ok(())
    }

    /// Every device, newest first.
    pub async fn door_devices(&self) -> anyhow::Result<Vec<Device>> {
        let rows: Vec<DeviceRow> = sql::DOOR_DEVICES.q().fetch_all(self.db()).await?;
        Ok(rows
            .into_iter()
            .map(
                |(id, label, via, created_by, created_at, revoked_at)| Device {
                    id: id.iter().map(|b| format!("{b:02x}")).collect(),
                    label,
                    via,
                    created_by,
                    created_at,
                    revoked_at,
                },
            )
            .collect())
    }

    /// Revokes a device (its cookie stops opening the door at once here,
    /// within a minute in other processes). Whether it was live.
    pub async fn door_revoke(&self, id_hex: &str, by: Option<i64>) -> anyhow::Result<bool> {
        let Some(id) = core_door::parse_id(id_hex) else {
            return Ok(false);
        };
        let n = sql::REVOKE_DOOR_DEVICE
            .bind(id.to_vec())
            .bind(Timestamp::now())
            .bind(by)
            .execute(self.db())
            .await?;
        self.door_reload().await?;
        Ok(n > 0)
    }
}

/// `GET /_engine/door/<token>`: the door layer let it through, so the
/// token's MAC and expiry hold; here it is used up once.
async fn enrol(State(web): State<Web>, headers: HeaderMap, Path(token): Path<String>) -> Response {
    let (Some(door), true) = (web.auth.door(), web.auth.config().door) else {
        return core_door::hole();
    };
    let Some(link) = door.link_id(token.trim_end_matches('/')) else {
        return core_door::hole();
    };
    let label: String = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("unknown browser")
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect();
    match web.auth.door_enrol(&link, &label).await {
        Ok(Some((device, next))) => {
            let next = if next.starts_with('/') && !next.starts_with("//") {
                next
            } else {
                "/admin/".to_string()
            };
            let mut r = see_other(&next);
            let secure = if web.auth.config().cookie_secure {
                "; Secure"
            } else {
                ""
            };
            let c = format!(
                "{}={}; Path=/; Max-Age={COOKIE_SECONDS}; HttpOnly; SameSite=Strict{secure}",
                door.cookie(),
                door.device_token(&device),
            );
            if let Ok(v) = HeaderValue::from_str(&c) {
                r.headers_mut().append(header::SET_COOKIE, v);
            }
            engine_core::log::info("door: a device was enrolled");
            r
        }
        // Used, expired in the database, or unknown: nothing there.
        Ok(None) => core_door::hole(),
        Err(e) => {
            engine_core::log::error(&format!("door: enrolment failed: {e:#}"));
            core_door::hole()
        }
    }
}

pub(crate) fn routes() -> Router<Web> {
    Router::new().route("/_engine/door/{token}", get(enrol))
}
