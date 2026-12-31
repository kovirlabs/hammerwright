//! The model lifecycle (spec v0.9): validations, hooks, the audit log and
//! outbound events for content items and the app's own models.
//!
//! One path for every save. The content store (`engine_content::Store`,
//! used by the admin, the API, the console, `engine content`, seeds,
//! fixtures and factories) and app models ([`model::Models`]) both:
//!
//! 1. check the field rules ([`rules`]) of the definition;
//! 2. begin a transaction, read the row as it was ([`Event::before`]);
//! 3. run the **before hooks** registered for the type and action, which can
//!    change values or refuse the save with a field error ([`Change`]),
//!    inside that transaction;
//! 4. check the record as a whole: cross-field checks, `unique`, and the
//!    app's validators ([`Lifecycle::validate`]);
//! 5. write the change, its revision (content), its **audit** row
//!    ([`audit`]) and hand the [`Event`] to the **sinks** (outbound
//!    webhooks and job-backed after hooks queue their jobs here), in the
//!    same transaction, then commit;
//! 6. run the **after hooks**, after the commit.
//!
//! The registrations ([`Lifecycle`]) are attached to the site's database
//! pool once ([`attach`]); every store made from that pool sees them. With
//! nothing registered a save costs one atomic load more than before, plus
//! its audit row.

#[cfg(feature = "user-keys")]
pub mod addressindex;
pub mod audit;
pub mod credentials;
pub mod export;
pub mod flags;
pub mod holds;
#[cfg(feature = "user-keys")]
pub mod keysource;
pub mod model;
pub mod privacy_part;
pub mod rules;
pub mod sitekey;
pub mod sql;
#[cfg(feature = "user-keys")]
pub mod userkeys;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use engine_db::{Db, Migration, Tx};
use serde::Serialize;
use serde_json::{Map, Value as Json};

pub use rules::{Check, FieldErrors, Pattern, Rules};

/// This crate's tables: the audit log.
pub fn migrations() -> Vec<Migration> {
    vec![
        Migration::new(
            "lifecycle/0001_audit",
            include_str!("../migrations/0001_audit.sql"),
        ),
        Migration::new(
            "lifecycle/0002_batch",
            include_str!("../migrations/0002_batch.sql"),
        ),
        Migration::new(
            "lifecycle/0003_locale",
            include_str!("../migrations/0003_locale.sql"),
        ),
        Migration::new(
            "lifecycle/0004_ops",
            include_str!("../migrations/0004_ops.sql"),
        ),
        Migration::new(
            "lifecycle/0005_outbox_key",
            include_str!("../migrations/0005_outbox_key.sql"),
        ),
        Migration::new(
            "lifecycle/0006_audit_export",
            include_str!("../migrations/0006_audit_export.sql"),
        ),
        Migration::new(
            "lifecycle/0007_legal_holds",
            include_str!("../migrations/0007_legal_holds.sql"),
        ),
    ]
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What a save does to its object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Create,
    Update,
    Delete,
    /// An update that makes a draft published.
    Publish,
    /// An update that makes a published item a draft.
    Unpublish,
}

impl Action {
    /// Every action that writes a row (all but delete).
    pub const SAVES: &'static [Action] = &[
        Action::Create,
        Action::Update,
        Action::Publish,
        Action::Unpublish,
    ];
    pub const ALL: &'static [Action] = &[
        Action::Create,
        Action::Update,
        Action::Delete,
        Action::Publish,
        Action::Unpublish,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Action::Create => "create",
            Action::Update => "update",
            Action::Delete => "delete",
            Action::Publish => "publish",
            Action::Unpublish => "unpublish",
        }
    }

    pub fn parse(s: &str) -> Option<Action> {
        Action::ALL.iter().copied().find(|a| a.as_str() == s)
    }
}

impl std::fmt::Display for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a change came from, for the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ActorKind {
    /// A signed-in user in the admin.
    Admin,
    /// A request to the JSON API with a token.
    Api,
    /// `engine console`.
    Console,
    /// Another command (`engine content`, seeds, fixtures).
    Cli,
    /// The site crate's own code (handlers, hooks).
    App,
    /// A job.
    Job,
    /// The engine itself (factories in tests, migrations).
    System,
    /// An operator in the control room, or `engine control` and
    /// break-glass from a shell on the host.
    Operator,
}

impl ActorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ActorKind::Admin => "admin",
            ActorKind::Api => "api",
            ActorKind::Console => "console",
            ActorKind::Cli => "cli",
            ActorKind::App => "app",
            ActorKind::Job => "job",
            ActorKind::System => "system",
            ActorKind::Operator => "operator",
        }
    }
    pub const ALL: &'static [ActorKind] = &[
        ActorKind::Admin,
        ActorKind::Api,
        ActorKind::Console,
        ActorKind::Cli,
        ActorKind::App,
        ActorKind::Job,
        ActorKind::System,
        ActorKind::Operator,
    ];
}

/// Who makes a change: recorded in the audit log, and the author of a
/// content revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Actor {
    pub kind: ActorKind,
    /// An account's email, `alice@example.org (API token abc…)`, a job's
    /// kind, the command's user...
    pub name: Option<String>,
    /// The HTTP request it came with (admin and API: the client's
    /// `X-Request-Id` when it is a sane one, else made up).
    pub request_id: Option<String>,
    /// The bulk action or import this change is one item of: each item
    /// is audited and sent to webhooks on its own, and they all share
    /// this id ([`new_batch`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
}

impl Actor {
    pub fn new(kind: ActorKind, name: Option<String>) -> Actor {
        Actor {
            kind,
            name,
            request_id: None,
            batch: None,
        }
    }
    pub fn admin(email: &str, request_id: String) -> Actor {
        Actor::new(ActorKind::Admin, Some(email.to_string())).with_request(request_id)
    }
    pub fn api(who: String, request_id: String) -> Actor {
        Actor::new(ActorKind::Api, Some(who)).with_request(request_id)
    }
    /// The local user running `engine console` (`$USER`).
    pub fn console() -> Actor {
        Actor::new(ActorKind::Console, local_user())
    }
    /// The local user running another command.
    pub fn cli(name: Option<String>) -> Actor {
        Actor::new(ActorKind::Cli, name.or_else(local_user))
    }
    pub fn app(name: &str) -> Actor {
        Actor::new(ActorKind::App, Some(name.to_string()))
    }
    pub fn job(kind: &str) -> Actor {
        Actor::new(ActorKind::Job, Some(kind.to_string()))
    }
    pub fn system(what: &str) -> Actor {
        Actor::new(ActorKind::System, Some(what.to_string()))
    }
    pub fn with_request(mut self, id: String) -> Actor {
        self.request_id = Some(id);
        self
    }
    /// The same actor, as one item of the batch `id` (a bulk action, an
    /// import).
    pub fn with_batch(mut self, id: String) -> Actor {
        self.batch = Some(id);
        self
    }
    /// The name a content revision is attributed to.
    pub fn author(&self) -> String {
        match &self.name {
            Some(n) if self.kind == ActorKind::Admin => n.clone(),
            Some(n) => format!("{n} ({})", self.kind.as_str()),
            None => self.kind.as_str().to_string(),
        }
    }
}

fn local_user() -> Option<String> {
    std::env::var("USER")
        .ok()
        .filter(|u| !u.is_empty() && u.len() <= 64)
}

/// The request id for a request: the client's `X-Request-Id` (or a
/// proxy's) when it is 1 to 64 of `A-Z a-z 0-9 . _ -`, else 16 random hex
/// digits.
pub fn request_id(header: Option<&str>) -> String {
    match header {
        Some(h)
            if (1..=64).contains(&h.len())
                && h.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-')) =>
        {
            h.to_string()
        }
        _ => random_hex(8),
    }
}

/// A new batch id for a bulk action or an import: `b-` and 12 random hex
/// digits.
pub fn new_batch() -> String {
    format!("b-{}", random_hex(6))
}

/// `n` random bytes as hex.
pub fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::getrandom(&mut b).expect("the system's random source");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A change that was saved, handed to sinks (in its transaction) and after
/// hooks (after the commit), and recorded in the audit log.
#[derive(Debug, Clone, Serialize)]
pub struct Event {
    /// Unique per event (webhook receivers use it to drop duplicates).
    pub id: String,
    /// `content` or `model`; `forms` and `legal` in the audit log only.
    pub source: &'static str,
    pub object_type: String,
    pub object_id: String,
    pub action: Action,
    pub actor: Actor,
    /// The row before (update, delete, publish, unpublish).
    pub before: Option<Map<String, Json>>,
    /// The row after (all but delete).
    pub after: Option<Map<String, Json>>,
    /// A remark kept in the audit log: `restored version 3`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The item's language, for a translatable content type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    /// The id its translations share, for a translatable content type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Fields never shown in the log or sent out.
    #[serde(skip)]
    pub sensitive: Vec<String>,
}

impl Event {
    /// `content.article.publish`, `model.signup.create`.
    pub fn name(&self) -> String {
        format!("{}.{}.{}", self.source, self.object_type, self.action)
    }

    /// The fields that changed, `{"field": {"from": .., "to": ..}}`, with
    /// secrets redacted and long values cut.
    pub fn changes(&self) -> Map<String, Json> {
        audit::diff(self.before.as_ref(), self.after.as_ref(), &self.sensitive)
    }

    /// The row (after, or before for a delete), secrets redacted.
    pub fn data(&self) -> Map<String, Json> {
        let row = self.after.as_ref().or(self.before.as_ref());
        row.map(|r| audit::redacted(r, &self.sensitive))
            .unwrap_or_default()
    }

    /// Whether `field` is a secret here (named like one, or declared).
    pub fn is_sensitive(&self, field: &str) -> bool {
        audit::is_secret(field, &self.sensitive)
    }
}

/// A save on its way, for before hooks: its values as they will be
/// written, which a hook may change ([`Change::set`]), and its transaction
/// ([`Change::tx`]). A hook returns the change to go on, or an error to
/// refuse it ([`Change::reject`]: a field error shown in the form).
pub struct Change {
    pub action: Action,
    pub object_type: String,
    /// `None` when creating.
    pub id: Option<i64>,
    pub actor: Actor,
    before: Option<Map<String, Json>>,
    values: Map<String, Json>,
    set: Vec<String>,
    tx: Tx,
}

impl Change {
    pub fn new(
        action: Action,
        object_type: &str,
        id: Option<i64>,
        actor: Actor,
        before: Option<Map<String, Json>>,
        values: Map<String, Json>,
        tx: Tx,
    ) -> Change {
        Change {
            action,
            object_type: object_type.to_string(),
            id,
            actor,
            before,
            values,
            set: Vec::new(),
            tx,
        }
    }

    /// A field's value as it will be saved.
    pub fn get(&self, field: &str) -> Option<&Json> {
        self.values.get(field)
    }

    /// A text field's value.
    pub fn text(&self, field: &str) -> Option<&str> {
        self.values.get(field).and_then(Json::as_str)
    }

    /// Change a field's value (validated again with the field's rules).
    pub fn set(&mut self, field: &str, v: impl Into<Json>) {
        self.values.insert(field.to_string(), v.into());
        if !self.set.iter().any(|f| f == field) {
            self.set.push(field.to_string());
        }
    }

    /// Every value as it will be saved.
    pub fn values(&self) -> &Map<String, Json> {
        &self.values
    }

    /// The row before this change (not when creating).
    pub fn before(&self) -> Option<&Map<String, Json>> {
        self.before.as_ref()
    }

    /// The save's transaction: queries here commit or roll back with it.
    pub fn tx(&mut self) -> &mut Tx {
        &mut self.tx
    }

    /// Refuse the save with an error on `field` (`_`: the whole record).
    pub fn reject(&self, field: &str, message: impl Into<String>) -> HookError {
        let mut e = FieldErrors::default();
        e.push(field, message);
        HookError::Invalid(e)
    }

    /// Back to the store: the transaction, the values and the fields the
    /// hooks set.
    pub fn into_parts(self) -> (Tx, Map<String, Json>, Vec<String>) {
        (self.tx, self.values, self.set)
    }
}

/// Why a before hook stopped a save.
#[derive(Debug, thiserror::Error)]
pub enum HookError {
    /// Shown like any validation error.
    #[error(transparent)]
    Invalid(FieldErrors),
    /// The save fails (logged; the user sees a generic error).
    #[error(transparent)]
    Failed(#[from] anyhow::Error),
}

impl From<sqlx::Error> for HookError {
    fn from(e: sqlx::Error) -> Self {
        HookError::Failed(e.into())
    }
}

/// A record as it will be saved, for validators.
pub struct Record<'a> {
    pub action: Action,
    pub object_type: &'a str,
    pub values: &'a Map<String, Json>,
    pub before: Option<&'a Map<String, Json>>,
}

impl Record<'_> {
    pub fn get(&self, field: &str) -> Option<&Json> {
        self.values.get(field).filter(|v| !rules::is_empty(v))
    }
    pub fn text(&self, field: &str) -> Option<&str> {
        self.get(field).and_then(Json::as_str)
    }
    pub fn is_new(&self) -> bool {
        self.action == Action::Create
    }
}

pub type ValidateFn = Arc<dyn Fn(&Record<'_>, &mut FieldErrors) + Send + Sync>;
pub type BeforeFn =
    Arc<dyn Fn(Change) -> BoxFuture<'static, Result<Change, HookError>> + Send + Sync>;
pub type AfterFn =
    Arc<dyn Fn(Db, Arc<Event>) -> BoxFuture<'static, anyhow::Result<()>> + Send + Sync>;
/// Called in the save's transaction with its event (outbound webhooks and
/// job-backed after hooks queue their jobs here). An error rolls the save
/// back.
pub type SinkFn =
    Arc<dyn for<'a> Fn(&'a mut Tx, &'a Event) -> BoxFuture<'a, anyhow::Result<()>> + Send + Sync>;

/// A change to the draft staged over a published item (content only).
#[derive(Debug, Clone, Copy)]
pub struct DraftChange<'a> {
    pub object_type: &'a str,
    pub object_id: i64,
    /// The draft as it was; none: it is the first one.
    pub before: Option<&'a Map<String, Json>>,
    /// The draft now; none: published, discarded or deleted.
    pub after: Option<&'a Map<String, Json>>,
}

/// Called in the transaction that changes a staged draft. Sinks hear of a
/// draft only once it is published; this is for what the site keeps about
/// its own working state (the media library's "where it is used").
pub type DraftSinkFn = Arc<
    dyn for<'a> Fn(&'a mut Tx, DraftChange<'a>) -> BoxFuture<'a, anyhow::Result<()>> + Send + Sync,
>;

/// `"*"` matches every type.
fn type_matches(pattern: &str, ty: &str) -> bool {
    pattern == "*" || pattern == ty
}

/// The registrations of a site: validators, hooks, sinks and models.
#[derive(Clone, Default)]
pub struct Lifecycle {
    validators: Vec<(String, ValidateFn)>,
    before: Vec<(String, Vec<Action>, BeforeFn)>,
    after: Vec<(String, Vec<Action>, AfterFn)>,
    sinks: Vec<SinkFn>,
    draft_sinks: Vec<DraftSinkFn>,
    models: Vec<Arc<model::Model>>,
}

impl Lifecycle {
    pub fn new() -> Lifecycle {
        Lifecycle::default()
    }

    /// A validator of `ty` (a content type or a model; `*` for all): run on
    /// creates and updates after the field rules and before hooks, with the
    /// record as it will be saved; it adds field errors to refuse it.
    pub fn validate(&mut self, ty: &str, f: ValidateFn) {
        self.validators.push((ty.to_string(), f));
    }

    /// A hook run before `actions` on `ty`, inside the save's transaction,
    /// in registration order.
    pub fn before(&mut self, ty: &str, actions: &[Action], f: BeforeFn) {
        self.before.push((ty.to_string(), actions.to_vec(), f));
    }

    /// A hook run after `actions` on `ty` were committed, in registration
    /// order. An error is logged; the save stands.
    pub fn after(&mut self, ty: &str, actions: &[Action], f: AfterFn) {
        self.after.push((ty.to_string(), actions.to_vec(), f));
    }

    /// A sink called with every event inside its transaction.
    pub fn sink(&mut self, f: SinkFn) {
        self.sinks.push(f);
    }

    /// Called with every change to a staged draft, inside its transaction.
    pub fn draft_sink(&mut self, f: DraftSinkFn) {
        self.draft_sinks.push(f);
    }

    /// An app model ([`model::Model`]).
    pub fn model(&mut self, m: model::Model) {
        self.models.push(Arc::new(m));
    }

    pub fn models(&self) -> &[Arc<model::Model>] {
        &self.models
    }

    pub fn find_model(&self, name: &str) -> Option<&Arc<model::Model>> {
        self.models.iter().find(|m| m.name == name)
    }

    pub fn has_before(&self, ty: &str, action: Action) -> bool {
        self.before
            .iter()
            .any(|(t, a, _)| type_matches(t, ty) && a.contains(&action))
    }

    /// Run the before hooks of (`change.object_type`, `change.action`).
    pub async fn run_before(&self, mut change: Change) -> Result<Change, HookError> {
        let hooks: Vec<BeforeFn> = self
            .before
            .iter()
            .filter(|(t, a, _)| type_matches(t, &change.object_type) && a.contains(&change.action))
            .map(|(_, _, f)| f.clone())
            .collect();
        for h in hooks {
            change = h(change).await?;
        }
        Ok(change)
    }

    /// Run the validators of `r.object_type` into `errs`.
    pub fn run_validators(&self, r: &Record<'_>, errs: &mut FieldErrors) {
        for (t, f) in &self.validators {
            if type_matches(t, r.object_type) {
                f(r, errs);
            }
        }
    }

    pub fn has_validators(&self, ty: &str) -> bool {
        self.validators.iter().any(|(t, _)| type_matches(t, ty))
    }

    /// Hand `ev` to the sinks (in its transaction).
    pub async fn run_sinks(&self, tx: &mut Tx, ev: &Event) -> anyhow::Result<()> {
        for s in &self.sinks {
            s(tx, ev).await?;
        }
        Ok(())
    }

    /// Hand a staged draft's change to the draft sinks (in its transaction).
    pub async fn run_draft_sinks(&self, tx: &mut Tx, ch: DraftChange<'_>) -> anyhow::Result<()> {
        for s in &self.draft_sinks {
            s(tx, ch).await?;
        }
        Ok(())
    }

    /// Run the after hooks of `ev` (after its commit); errors are printed.
    pub async fn run_after(&self, db: &Db, ev: Event) {
        let hooks: Vec<AfterFn> = self
            .after
            .iter()
            .filter(|(t, a, _)| type_matches(t, &ev.object_type) && a.contains(&ev.action))
            .map(|(_, _, f)| f.clone())
            .collect();
        if hooks.is_empty() {
            return;
        }
        let ev = Arc::new(ev);
        for h in hooks {
            if let Err(e) = h(db.clone(), ev.clone()).await {
                eprintln!("after {} hook failed: {e:#}", ev.name());
            }
        }
    }

    pub fn has_after(&self, ty: &str, action: Action) -> bool {
        self.after
            .iter()
            .any(|(t, a, _)| type_matches(t, ty) && a.contains(&action))
    }
}

static EMPTY: std::sync::OnceLock<Lifecycle> = std::sync::OnceLock::new();

/// Attach `life` to the site's pool (see [`Db::attach`]); every store made
/// from it, and its clones, uses it. `false` if one is attached already.
pub fn attach(db: &Db, life: Lifecycle) -> bool {
    db.attach(Arc::new(life))
}

/// The lifecycle attached to `db`, or an empty one.
pub fn of(db: &Db) -> &Lifecycle {
    db.attached()
        .and_then(|a| a.downcast_ref::<Lifecycle>())
        .unwrap_or_else(|| EMPTY.get_or_init(Lifecycle::default))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_ids_and_actor_names() {
        assert_eq!(request_id(Some("abc-123_x.y")), "abc-123_x.y");
        for bad in ["", "a b", "<script>", &"x".repeat(65)] {
            let id = request_id(Some(bad));
            assert_eq!(id.len(), 16, "{bad}");
            assert_ne!(id, bad);
        }
        assert_ne!(request_id(None), request_id(None));
        assert_eq!(
            Actor::admin("a@example.org", "r".into()).author(),
            "a@example.org"
        );
        assert_eq!(Actor::job("notes.sync").author(), "notes.sync (job)");
        assert_eq!(Actor::new(ActorKind::Cli, None).author(), "cli");
        assert_eq!(Action::parse("publish"), Some(Action::Publish));
    }
}
