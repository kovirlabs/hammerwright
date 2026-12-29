//! New-device sign-in alerts and the "not me" link.
//!
//! * **Devices.** A browser that signs in gets a long-lived random cookie
//!   ([`DEVICE_COOKIE`]); the account keeps its SHA-256 with a coarse name
//!   ("Firefox on Android"). A full sign-in (passkey, provider, emailed
//!   code, password) from a browser the account does not know, on an
//!   account that already knows one, emails its owner: the time, the
//!   approximate place (the network `Trust::client` resolved, never the
//!   full address), the device's name and a "not me" link. An account's
//!   first browser is learnt silently.
//! * **Credential changes.** A passkey added or removed and a new set of
//!   recovery codes send the same kind of alert (D008).
//! * **Not me.** The link (single use, [`NOT_ME_DAYS`]) ends every session
//!   of the account, voids pending emailed sign-ins and other "not me"
//!   links, forgets the known devices, raises an operator alert and emails
//!   the recovery steps. It is not a credential: it signs nobody in, and
//!   its page asks for a button press first (mail scanners open links).

use std::net::IpAddr;

use engine_db::Timestamp;
use engine_lifecycle::userkeys;
use serde_json::json;

use crate::notify::{Category, Notice};
use crate::{Auth, User, secret, sql};

/// The device cookie's name (one per browser, shared by its accounts).
pub fn device_cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-hammerwright_device"
    } else {
        "hammerwright_device"
    }
}
/// For docs and tests: the plain name.
pub const DEVICE_COOKIE: &str = "hammerwright_device";
/// The device cookie's lifetime (the browsers' cap).
pub const DEVICE_DAYS: u64 = 400;
/// How long a "not me" link works.
pub const NOT_ME_DAYS: i64 = 7;

/// A coarse, human name for a `User-Agent`: browser and system only.
pub fn device_name(user_agent: &str) -> String {
    let ua = user_agent;
    let browser = if ua.contains("Edg/") {
        "Edge"
    } else if ua.contains("OPR/") || ua.contains("Opera") {
        "Opera"
    } else if ua.contains("SamsungBrowser") {
        "Samsung Internet"
    } else if ua.contains("Firefox/") || ua.contains("FxiOS") {
        "Firefox"
    } else if ua.contains("Chrome/") || ua.contains("CriOS") {
        "Chrome"
    } else if ua.contains("Safari/") {
        "Safari"
    } else {
        ""
    };
    let system = if ua.contains("Android") {
        "Android"
    } else if ua.contains("iPhone") || ua.contains("iPad") || ua.contains("iOS") {
        "iOS"
    } else if ua.contains("Windows") {
        "Windows"
    } else if ua.contains("Mac OS X") || ua.contains("Macintosh") {
        "macOS"
    } else if ua.contains("CrOS") {
        "ChromeOS"
    } else if ua.contains("Linux") {
        "Linux"
    } else {
        ""
    };
    match (browser, system) {
        ("", "") => "Unknown device".to_string(),
        (b, "") => b.to_string(),
        ("", s) => format!("A browser on {s}"),
        (b, s) => format!("{b} on {s}"),
    }
}

/// The approximate place: the client's network, never its full address
/// (IPv4 by its /24, IPv6 by its /48).
pub fn place(addr: Option<IpAddr>) -> String {
    match addr {
        Some(IpAddr::V4(v4)) => {
            let o = v4.octets();
            format!("{}.{}.{}.0/24", o[0], o[1], o[2])
        }
        Some(IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => place(Some(IpAddr::V4(v4))),
            None => {
                let s = v6.segments();
                format!("{:x}:{:x}:{:x}::/48", s[0], s[1], s[2])
            }
        },
        None => "unknown".to_string(),
    }
}

/// `2026-12-07 14:03 UTC`.
fn when(t: Timestamp) -> String {
    let iso = t.iso();
    format!("{} UTC", iso.get(..16).unwrap_or(&iso).replace('T', " "))
}

impl Auth {
    /// After a full sign-in by `method` (`passkey`, `provider`, `email`,
    /// `password`, `recovery`): remember this browser and alert the owner
    /// when it is new. Returns a new device token to set as the cookie
    /// (`None`: the browser's cookie stands). Errors are logged; a sign-in
    /// never fails because of its alert.
    pub async fn note_device(
        &self,
        user: &User,
        method: &str,
        device_token: Option<&str>,
        user_agent: &str,
        addr: Option<IpAddr>,
    ) -> Option<String> {
        match self
            .try_note_device(user, method, device_token, user_agent, addr)
            .await
        {
            Ok(t) => t,
            Err(e) => {
                eprintln!("auth: could not check the sign-in's device: {e:#}");
                None
            }
        }
    }

    async fn try_note_device(
        &self,
        user: &User,
        method: &str,
        device_token: Option<&str>,
        user_agent: &str,
        addr: Option<IpAddr>,
    ) -> anyhow::Result<Option<String>> {
        let now = Timestamp::now();
        let token = device_token.filter(|t| secret::is_token(t));
        if let Some(t) = token
            && sql::DEVICE_KNOWN
                .bind(user.id)
                .bind(secret::hash_token(t))
                .bind(now)
                .execute(self.db())
                .await?
                == 1
        {
            return Ok(None);
        }
        let known_before = sql::DEVICE_COUNT
            .bind(user.id)
            .scalar::<i64>(self.db())
            .await?
            > 0;
        // A browser another account already marked keeps its token.
        let (t, fresh) = match token {
            Some(t) => (t.to_string(), false),
            None => (secret::token(), true),
        };
        let name = device_name(user_agent);
        let [stored] = self
            .to_store(user.id, [(userkeys::DEVICE_NAME, name.as_str())])
            .await;
        sql::INSERT_DEVICE
            .bind(user.id)
            .bind(secret::hash_token(&t))
            .bind(stored.unwrap_or_default())
            .bind(now)
            .execute(self.db())
            .await?;
        if known_before {
            self.security_alert(
                user,
                "new_device",
                json!({
                    "device": name,
                    "place": place(addr),
                    "at": when(now),
                    "method": method,
                }),
            )
            .await?;
        }
        Ok(fresh.then_some(t))
    }

    /// Email `user` a security alert `kind` (a mail template) with a "not
    /// me" link. Logged, never fails the caller's action.
    pub async fn security_alert(
        &self,
        user: &User,
        kind: &str,
        mut data: serde_json::Value,
    ) -> anyhow::Result<()> {
        let now = Timestamp::now();
        let token = secret::token();
        sql::INSERT_NOT_ME
            .bind(secret::hash_token(&token))
            .bind(user.id)
            .bind(now.plus_minutes(NOT_ME_DAYS * 24 * 60))
            .execute(self.db())
            .await?;
        if let Some(m) = data.as_object_mut() {
            m.entry("at").or_insert_with(|| json!(when(now)));
            m.insert(
                "not_me_link".into(),
                json!(format!(
                    "{}/account/not-me/?token={token}",
                    self.public_url()
                )),
            );
            m.insert("days".into(), json!(NOT_ME_DAYS));
        }
        self.notify(
            user,
            Notice {
                category: Category::Security,
                kind: kind.to_string(),
                key: String::new(),
                data,
            },
        )
        .await?;
        Ok(())
    }

    /// [`Auth::security_alert`] that only logs a failure (credential
    /// changes call it after their change committed).
    pub(crate) async fn security_alert_logged(
        &self,
        user: &User,
        kind: &str,
        data: serde_json::Value,
    ) {
        if let Err(e) = self.security_alert(user, kind, data).await {
            eprintln!("auth: could not send the `{kind}` alert: {e:#}");
        }
    }

    /// Whether `token` is a live "not me" link (the confirmation page).
    pub async fn not_me_valid(&self, token: &str) -> anyhow::Result<bool> {
        if !secret::is_token(token) {
            return Ok(false);
        }
        Ok(sql::NOT_ME_VALID
            .bind(secret::hash_token(token))
            .bind(Timestamp::now())
            .scalar_opt::<i64>(self.db())
            .await?
            .is_some())
    }

    /// Use a "not me" link: sign the account out everywhere and start its
    /// recovery. Returns whether the link was live. Signs nobody in.
    pub async fn not_me(&self, token: &str) -> anyhow::Result<bool> {
        if !secret::is_token(token) {
            return Ok(false);
        }
        let now = Timestamp::now();
        let Some(user_id) = sql::USE_NOT_ME
            .bind(secret::hash_token(token))
            .bind(now)
            .scalar_opt::<i64>(self.db())
            .await?
        else {
            return Ok(false);
        };
        self.end_all_sessions(user_id).await?;
        sql::END_EMAIL_SIGNINS
            .bind(user_id)
            .execute(self.db())
            .await?;
        sql::FORGET_DEVICES.bind(user_id).execute(self.db()).await?;
        sql::CLEAR_NOT_ME
            .bind(user_id)
            .bind(now)
            .execute(self.db())
            .await?;
        eprintln!("auth: account {user_id} reported a sign-in as not theirs; every session ended");
        self.raise_alert(crate::alerts::Raise {
            kind: crate::alerts::kind::ACCOUNT_REPORTED,
            severity: crate::alerts::Severity::Warning,
            subject: format!("Account {user_id} reported a sign-in that was not theirs"),
            detail: json!({ "user_id": user_id }),
            key: format!("account_reported:{user_id}"),
        })
        .await;
        if let Some(user) = self.user(user_id).await? {
            let data = json!({
                "link": format!("{}/account/login/?next=/account/passkeys/", self.public_url()),
                "at": when(now),
            });
            if let Err(e) = self
                .notify(
                    &user,
                    Notice {
                        category: Category::Security,
                        kind: "not_me_done".into(),
                        key: String::new(),
                        data,
                    },
                )
                .await
            {
                eprintln!("auth: could not send the recovery steps: {e:#}");
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names_are_coarse() {
        let pixel = "Mozilla/5.0 (Linux; Android 14; Pixel 7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Mobile Safari/537.36";
        assert_eq!(device_name(pixel), "Chrome on Android");
        let iphone = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";
        assert_eq!(device_name(iphone), "Safari on iOS");
        assert_eq!(
            device_name("Mozilla/5.0 (X11; Linux x86_64; rv:121.0) Gecko/20100101 Firefox/121.0"),
            "Firefox on Linux"
        );
        assert_eq!(device_name("curl/8.0"), "Unknown device");
    }

    #[test]
    fn place_never_shows_the_full_address() {
        assert_eq!(
            place(Some("203.0.113.77".parse().unwrap())),
            "203.0.113.0/24"
        );
        assert_eq!(
            place(Some("2001:db8:1234:5678::9".parse().unwrap())),
            "2001:db8:1234::/48"
        );
        assert_eq!(
            place(Some("::ffff:198.51.100.9".parse().unwrap())),
            "198.51.100.0/24"
        );
        assert_eq!(place(None), "unknown");
        assert_eq!(
            when(Timestamp::parse("2026-12-07T14:03:59Z").unwrap()),
            "2026-12-07 14:03 UTC"
        );
    }
}
