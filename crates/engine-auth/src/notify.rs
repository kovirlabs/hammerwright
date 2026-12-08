//! How account messages reach people.
//!
//! The engine asks an [`AccountNotifier`] to deliver a [`Message`]: a
//! template name (`password_reset`, `welcome`, `workflow_review`, ...) plus
//! its data. With the `mail` feature the notifier renders
//! `templates/mail/<template>.txt` / `.html` and queues the email
//! (`engine_mail::MailNotifier`). Without it, [`LogNotifier`] writes the
//! message to the server's log (stderr) for an operator to pass on.
//!
//! The log line of a password reset contains a live secret (the link):
//! treat the server log accordingly until mail is configured.

use std::future::Future;
use std::pin::Pin;

use serde_json::Value as Json;

/// One message to one person.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub to: String,
    pub to_name: String,
    /// Mail template name (`templates/mail/<template>.txt`).
    pub template: String,
    /// Template data.
    pub data: Json,
}

pub type SendFuture<'a> = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>>;

/// Delivers account messages. Implementations should not block for long:
/// queue the message (the mail notifier enqueues a job) instead of sending
/// it while the visitor waits.
pub trait AccountNotifier: Send + Sync {
    fn send(&self, msg: Message) -> SendFuture<'_>;

    /// Whether messages really reach people (mail is configured), as
    /// opposed to the server log.
    fn delivers(&self) -> bool {
        false
    }
}

/// Writes messages to stderr.
#[derive(Debug, Default, Clone, Copy)]
pub struct LogNotifier;

impl AccountNotifier for LogNotifier {
    fn send(&self, msg: Message) -> SendFuture<'_> {
        Box::pin(async move {
            if msg.template == "password_reset" {
                eprintln!(
                    "auth: password reset requested for {}. No mail in this build (or no SMTP \
                     server configured); pass this link on (valid {} minutes, single use): {}",
                    msg.to,
                    msg.data["valid_minutes"],
                    msg.data["link"].as_str().unwrap_or("")
                );
            } else {
                eprintln!(
                    "notify: `{}` message for {} (no mail configured): {}",
                    msg.template, msg.to, msg.data
                );
            }
            Ok(())
        })
    }
}

/// Keeps messages in memory (tests).
#[derive(Debug, Default)]
pub struct MemoryNotifier {
    pub sent: std::sync::Mutex<Vec<Message>>,
}

impl AccountNotifier for MemoryNotifier {
    fn send(&self, msg: Message) -> SendFuture<'_> {
        self.sent
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(msg);
        Box::pin(async { Ok(()) })
    }
}

// ----- the notification layer -------------------------------------------------

/// What a notice is about. Preferences and email limits are per category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    /// Sign-ins from a new device, passkeys added or removed, recovery
    /// codes made: always emailed (the person cannot turn email off).
    Security,
    /// Review requests and decisions.
    Workflow,
    /// Operator alerts, for site administrators ([`crate::alerts`]).
    Operator,
}

impl Category {
    pub const ALL: [Category; 3] = [Category::Security, Category::Workflow, Category::Operator];

    pub fn as_str(self) -> &'static str {
        match self {
            Category::Security => "security",
            Category::Workflow => "workflow",
            Category::Operator => "operator",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == s)
    }

    /// Emails of one kind to one person per [`LIMIT_WINDOW_MINUTES`]; more
    /// only show in the admin.
    pub fn email_limit(self) -> i64 {
        match self {
            Category::Security => 5,
            Category::Workflow => 30,
            Category::Operator => 20,
        }
    }

    /// Whether the person may turn this category's email off.
    pub fn email_optional(self) -> bool {
        self != Category::Security
    }
}

/// The window the email limits count in.
pub const LIMIT_WINDOW_MINUTES: i64 = 60;
/// Notices older than this are pruned.
pub const KEEP_DAYS: i64 = 90;

/// One person's choice for one category. No stored row: both on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Prefs {
    pub email: bool,
    /// The in-admin channel (`/account/notices/`, the admin's badge).
    pub admin: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            email: true,
            admin: true,
        }
    }
}

/// A notice for one account: `kind` is the mail template's name.
#[derive(Debug, Clone)]
pub struct Notice {
    pub category: Category,
    pub kind: String,
    /// Same non-empty key: emailed at most once per window (an operator
    /// alert repeating, a job failing again and again).
    pub key: String,
    /// Template data. Keys ending in `link` go in the email only, never in
    /// the stored notice.
    pub data: Json,
}

/// Where a notice went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Channels {
    pub email: bool,
    pub admin: bool,
}

/// The channels for a notice: `sent_kind` emails of the same kind and
/// `sent_key` of the same key went to this person in the window.
/// A notice held back by a limit still shows in the admin, so nothing is
/// lost; security email cannot be turned off.
pub fn channels(category: Category, prefs: Prefs, sent_kind: i64, sent_key: i64) -> Channels {
    let wanted = prefs.email || !category.email_optional();
    let under = sent_kind < category.email_limit() && sent_key == 0;
    Channels {
        email: wanted && under,
        admin: prefs.admin || (wanted && !under),
    }
}

/// `data` without the keys that must not be stored (links: a "not me" or
/// sign-in link is a bearer secret).
pub fn storable(data: &Json) -> Json {
    match data {
        Json::Object(m) => Json::Object(
            m.iter()
                .filter(|(k, _)| !k.ends_with("link"))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// A stored notice, as the in-admin channel lists it.
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize)]
pub struct StoredNotice {
    pub id: i64,
    pub category: String,
    pub kind: String,
    pub data: Json,
    pub created_at: engine_db::Timestamp,
    pub read_at: Option<engine_db::Timestamp>,
}

impl crate::Auth {
    /// The one way the engine notifies an account: preferences, the
    /// email limits, the in-admin channel and (with mail) the suppression
    /// list, in that order. Errors sending the email are logged, not
    /// returned: a notice never fails the action that caused it.
    pub async fn notify(&self, user: &crate::User, notice: Notice) -> anyhow::Result<Channels> {
        use engine_db::Timestamp;
        let now = Timestamp::now();
        let prefs = self.notify_pref(user.id, notice.category).await?;
        let (sent_kind, sent_key): (i64, i64) = crate::sql::NOTICES_EMAILED
            .bind(user.id)
            .bind(notice.kind.as_str())
            .bind(now.minus_minutes(LIMIT_WINDOW_MINUTES))
            .bind(notice.key.as_str())
            .fetch_optional(self.db())
            .await?
            .unwrap_or((0, 0));
        let mut ch = channels(notice.category, prefs, sent_kind, sent_key);
        ch.email &= user.active;
        if ch.email {
            let mut data = notice.data.clone();
            if let Json::Object(m) = &mut data
                && !m.contains_key("locale")
                && let Ok((Some(locale), _)) = self.preferences(user.id).await
            {
                m.insert("locale".into(), Json::String(locale));
            }
            let msg = Message {
                to: user.email.clone(),
                to_name: user.name.clone(),
                template: notice.kind.clone(),
                data,
            };
            if let Err(e) = self.notifier().send(msg).await {
                eprintln!("notify: could not send `{}`: {e:#}", notice.kind);
                ch.email = false;
            }
        }
        crate::sql::INSERT_NOTICE
            .bind(user.id)
            .bind(notice.category.as_str())
            .bind(notice.kind.as_str())
            .bind(notice.key.as_str())
            .bind(ch.email)
            .bind(ch.admin)
            .bind(storable(&notice.data))
            .bind(now)
            .execute(self.db())
            .await?;
        if crate::secret::random_bytes(1)[0] == 0 {
            crate::sql::PRUNE_NOTICES
                .bind(now.minus_days(KEEP_DAYS))
                .execute(self.db())
                .await?;
        }
        Ok(ch)
    }

    /// `user_id`'s choice for `category`.
    pub async fn notify_pref(&self, user_id: i64, category: Category) -> anyhow::Result<Prefs> {
        let row: Option<(bool, bool)> = crate::sql::NOTIFY_PREF
            .bind(user_id)
            .bind(category.as_str())
            .fetch_optional(self.db())
            .await?;
        Ok(row
            .map(|(email, admin)| Prefs { email, admin })
            .unwrap_or_default())
    }

    /// Every category with `user_id`'s choice.
    pub async fn notify_prefs(&self, user_id: i64) -> anyhow::Result<Vec<(Category, Prefs)>> {
        let rows: Vec<(String, bool, bool)> = crate::sql::NOTIFY_PREFS
            .bind(user_id)
            .fetch_all(self.db())
            .await?;
        Ok(Category::ALL
            .into_iter()
            .map(|c| {
                let p = rows
                    .iter()
                    .find(|r| r.0 == c.as_str())
                    .map(|r| Prefs {
                        email: r.1,
                        admin: r.2,
                    })
                    .unwrap_or_default();
                (c, p)
            })
            .collect())
    }

    /// Store `user_id`'s choice. Security email stays on.
    pub async fn set_notify_pref(
        &self,
        user_id: i64,
        category: Category,
        prefs: Prefs,
    ) -> anyhow::Result<()> {
        crate::sql::SET_NOTIFY_PREF
            .bind(user_id)
            .bind(category.as_str())
            .bind(prefs.email || !category.email_optional())
            .bind(prefs.admin)
            .execute(self.db())
            .await?;
        Ok(())
    }

    /// The in-admin channel: `user_id`'s newest notices.
    pub async fn notices(&self, user_id: i64, limit: i64) -> anyhow::Result<Vec<StoredNotice>> {
        Ok(crate::sql::NOTICES
            .bind(user_id)
            .bind(limit.clamp(1, 200))
            .fetch_all(self.db())
            .await?)
    }

    /// Unread notices (the admin's badge).
    pub async fn unread_notices(&self, user_id: i64) -> anyhow::Result<i64> {
        Ok(crate::sql::UNREAD_NOTICES
            .bind(user_id)
            .scalar(self.db())
            .await?)
    }

    pub async fn mark_notices_read(&self, user_id: i64) -> anyhow::Result<()> {
        crate::sql::READ_NOTICES
            .bind(user_id)
            .bind(engine_db::Timestamp::now())
            .execute(self.db())
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_choose_the_channels() {
        let off = Prefs {
            email: false,
            admin: true,
        };
        let w = channels(Category::Workflow, off, 0, 0);
        assert_eq!(
            w,
            Channels {
                email: false,
                admin: true
            }
        );
        // Security email cannot be turned off.
        assert!(channels(Category::Security, off, 0, 0).email);
        let none = Prefs {
            email: false,
            admin: false,
        };
        assert_eq!(
            channels(Category::Operator, none, 0, 0),
            Channels::default()
        );
        assert!(channels(Category::Operator, Prefs::default(), 0, 0).email);
    }

    #[test]
    fn limits_hold_back_email_but_keep_the_notice() {
        let quiet = Prefs {
            email: true,
            admin: false,
        };
        let lim = Category::Security.email_limit();
        assert!(channels(Category::Security, quiet, lim - 1, 0).email);
        let held = channels(Category::Security, quiet, lim, 0);
        assert!(!held.email);
        assert!(held.admin, "a held-back notice still shows in the admin");
        // A repeated key is emailed once per window.
        let rep = channels(Category::Operator, quiet, 0, 1);
        assert!(!rep.email && rep.admin);
        // Email off and over the limit: nothing to keep for it either.
        let off = Prefs {
            email: false,
            admin: false,
        };
        assert_eq!(
            channels(Category::Workflow, off, 99, 0),
            Channels::default()
        );
    }

    #[test]
    fn links_are_never_stored() {
        let d =
            serde_json::json!({"device": "Firefox on Android", "link": "x", "not_me_link": "y"});
        assert_eq!(
            storable(&d),
            serde_json::json!({"device": "Firefox on Android"})
        );
        assert_eq!(Category::parse("operator"), Some(Category::Operator));
        assert_eq!(Category::parse("nope"), None);
    }
}
