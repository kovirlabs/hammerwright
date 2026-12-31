//! Reading and writing content items.
//!
//! Every item row has a `version`. Updates name the version they edited and
//! fail with [`SaveError::Conflict`] if the row moved on since (optimistic
//! locking). Each create, update and delete writes its revision row in the
//! same transaction as the change, so there is never a save without a
//! revision or a revision without a save.
//!
//! Queries on the engine's fixed tables (`engine_revisions`, `engine_terms`,
//! `engine_item_terms`) are statements in [`crate::sql`], checked by the
//! catalogue test. Queries on `content_<type>` tables are built at run time
//! from the type files: their table and column names are only known per
//! site. Names are validated identifiers and all values are bound
//! parameters.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use engine_db::Db;
pub use engine_lifecycle::{Action, Actor, ActorKind};

use crate::scope::{Scope, covers};
use crate::slug;
use crate::types::{FieldDef, FieldKind, Registry, TypeDef};
use crate::value::{self, RelRef, ValidationErrors, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Draft,
    Published,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Draft => "draft",
            Status::Published => "published",
        }
    }
    pub fn parse(s: &str) -> Option<Status> {
        match s {
            "draft" => Some(Status::Draft),
            "published" => Some(Status::Published),
            _ => None,
        }
    }
}

/// One stored item, with raw field values (Markdown unrendered). `terms`
/// fields hold `[{id, slug, name}]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    #[serde(rename = "type")]
    pub content_type: String,
    pub id: i64,
    pub slug: String,
    pub status: Status,
    pub version: i32,
    pub created_at: String,
    pub updated_at: String,
    pub published_at: Option<String>,
    pub fields: Map<String, Json>,
    /// The item's language (translatable types only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    /// The id its translations share (translatable types only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<i64>,
    /// The version of the default language's item this translation was
    /// last brought up to date with (translatable types only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_version: Option<i32>,
    /// The other items of its group, read with it (translatable types
    /// only; never stored in revisions).
    #[serde(skip)]
    pub translations: Vec<Translation>,
}

/// Another language's item of the same group.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Translation {
    pub id: i64,
    pub locale: String,
    pub slug: String,
    pub status: Status,
    pub version: i32,
    pub updated_at: String,
}

/// Whether a translation is behind its source: it was last marked up to
/// date with an older version of the default language's item (`own`, its
/// `source_version`), or never. The default language's item is never
/// behind. [`TRANSLATION_STATE_SQL`] is the same rule in SQL.
pub fn out_of_date(locale: &str, default: &str, own: Option<i32>, source: Option<i32>) -> bool {
    locale != default && source.is_some_and(|s| own.is_none_or(|o| o < s))
}

/// `within` as a condition on a source item `s` and its translation `tr`
/// (which may be missing), its parameters numbered after the first `used`.
fn pairs_within(t: &TypeDef, within: Option<&Scope>, used: usize) -> (String, Vec<String>) {
    let mut binds: Vec<String> = Vec::new();
    let Some(scope) = within else {
        return (String::new(), binds);
    };
    let cond = crate::scope::condition(scope, t, |v| {
        binds.push(v);
        format!("${}", used + binds.len())
    });
    let ids = format!("(SELECT id FROM {} WHERE {cond})", t.table());
    let sql = format!(" AND s.id IN {ids} AND (tr.id IS NULL OR tr.id IN {ids})");
    (sql, binds)
}

/// A source item's state in one language (the translations page).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslationState {
    /// No translation in the language.
    Missing,
    /// A translation not published yet.
    Draft,
    /// Published, but its source changed since it was marked up to date.
    OutOfDate,
    /// Published and up to date with its source.
    UpToDate,
}

impl TranslationState {
    pub const ALL: [TranslationState; 4] = [
        TranslationState::Missing,
        TranslationState::Draft,
        TranslationState::OutOfDate,
        TranslationState::UpToDate,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            TranslationState::Missing => "missing",
            TranslationState::Draft => "draft",
            TranslationState::OutOfDate => "out_of_date",
            TranslationState::UpToDate => "up_to_date",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|x| x.as_str() == s)
    }
}

/// [`TranslationState`] of translation `tr` of source `s` in SQL: a draft
/// first, then [`out_of_date`]'s rule.
pub const TRANSLATION_STATE_SQL: &str = "CASE WHEN tr.id IS NULL THEN 'missing' \
     WHEN tr.status <> 'published' THEN 'draft' \
     WHEN tr.source_version IS NULL OR tr.source_version < s.version THEN 'out_of_date' \
     ELSE 'up_to_date' END";

/// One source item and its state in one language (the translations page).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TranslationRow {
    /// The default language's item.
    pub id: i64,
    pub slug: String,
    pub title: Option<String>,
    pub locale: String,
    pub state: TranslationState,
    /// The translation, when there is one.
    pub translation: Option<i64>,
}

/// A default-language item and its translation in one language
/// ([`Store::translation_pairs`]).
#[derive(Debug, Clone, PartialEq)]
pub struct TranslationPair {
    pub id: i64,
    pub version: i32,
    /// The source's row (column name to value).
    pub source: Json,
    /// The translation's id and version (of the draft staged over it, when
    /// there is one: the version a save names).
    pub translation: Option<(i64, i32)>,
    /// The translation's row, with the staged draft's values over it. The
    /// state is the live version's.
    pub target: Option<Json>,
    pub state: TranslationState,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Term {
    pub id: i64,
    pub vocabulary: String,
    pub slug: String,
    pub name: String,
    pub version: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Revision {
    pub id: i64,
    pub version: i32,
    pub op: String,
    pub author: Option<String>,
    pub created_at: String,
    pub data: Json,
}

/// The draft staged over a published item's live version (at most one).
/// Public reads never see it; publishing it is a normal save of the item.
#[derive(Debug, Clone)]
pub struct Staged {
    /// The item as it would be with the draft published: the live row with
    /// the draft's values and slug over it. Its `status` is draft and its
    /// `version` is the draft's own, not the live row's.
    pub item: Item,
    /// The live version it was made from.
    pub base: i32,
    pub author: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// An item with its staged draft, if it has one.
#[derive(Debug, Clone)]
pub struct Working {
    pub live: Item,
    pub staged: Option<Staged>,
}

impl Working {
    /// The draft that stands to be published next: the one staged over a
    /// published item, else the item's own row (which may be published,
    /// with no draft at all).
    pub fn draft(&self) -> &Item {
        match &self.staged {
            Some(s) if self.live.status == Status::Published => &s.item,
            _ => &self.live,
        }
    }

    /// Whether [`Self::draft`] is a staged one.
    pub fn is_staged(&self) -> bool {
        self.staged.is_some() && self.live.status == Status::Published
    }

    /// The live version moved on since the staged draft was made from it:
    /// it cannot be published until it is saved again over the new one.
    pub fn moved(&self) -> bool {
        self.staged
            .as_ref()
            .is_some_and(|s| s.base != self.live.version)
    }
}

/// Versions of staged drafts are above this, those of items below it: one
/// number says which of the two a writer read (`content/0009`).
pub const STAGED_VERSIONS: i32 = 1_000_000_000;

/// A version as people see it: a staged draft's own small number.
pub fn shown_version(v: i32) -> i32 {
    if v > STAGED_VERSIONS {
        v - STAGED_VERSIONS
    } else {
        v
    }
}

/// What [`Store::save`] did.
#[derive(Debug, Clone)]
pub enum Saved {
    /// The item's own row: a draft saved, or a page published, unpublished
    /// or (when the save changed nothing) left as it was.
    Row(Item),
    /// A draft staged over the published item, which serves as before.
    Staged(Staged),
}

impl Saved {
    /// The draft or item as saved, with the version to base the next save
    /// on.
    pub fn item(&self) -> &Item {
        match self {
            Saved::Row(i) => i,
            Saved::Staged(s) => &s.item,
        }
    }
    pub fn into_item(self) -> Item {
        match self {
            Saved::Row(i) => i,
            Saved::Staged(s) => s.item,
        }
    }
    /// Whether the live page still waits for a publish to change.
    pub fn is_staged(&self) -> bool {
        matches!(self, Saved::Staged(_))
    }
}

/// How to find an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Id(i64),
    Slug(String),
}

impl Key {
    /// Digits are an id, anything else a slug.
    pub fn parse(s: &str) -> Key {
        match s.parse::<i64>() {
            Ok(i) => Key::Id(i),
            Err(_) => Key::Slug(s.to_string()),
        }
    }
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Key::Id(i) => write!(f, "#{i}"),
            Key::Slug(s) => write!(f, "`{s}`"),
        }
    }
}

/// Changes to save: field values (raw input, validated by the store), and
/// optionally a new slug or status.
#[derive(Debug, Clone, Default)]
pub struct Changes {
    pub fields: Vec<(String, Json)>,
    pub slug: Option<String>,
    pub status: Option<Status>,
    /// A new item's language (translatable types; default: the site's).
    pub locale: Option<String>,
    /// A new item's translation group: it is a translation of the items
    /// of this group (translatable types; default: a group of its own).
    pub group: Option<i64>,
    /// Mark a translation up to date with this version of its source.
    pub source_version: Option<i32>,
    /// The live version the author has checked a staged draft against,
    /// when the page moved on since the draft was made ([`Store::save`];
    /// default: the one it was made from).
    pub rebase: Option<i32>,
    /// The part of the type the writer is limited to (their role's): a
    /// new item must be in it, and no save takes an item into or out of
    /// it. Checked on the values as saved, after hooks, in the save's
    /// transaction.
    pub within: Option<Scope>,
}

impl Changes {
    pub fn set(mut self, field: &str, v: impl Into<Json>) -> Self {
        self.fields.push((field.to_string(), v.into()));
        self
    }
    pub fn status(mut self, s: Status) -> Self {
        self.status = Some(s);
        self
    }
}

/// What [`Store::list`] returns.
#[derive(Debug, Clone)]
pub struct ListQuery {
    /// `None`: any status.
    pub status: Option<Status>,
    pub limit: Option<i64>,
    pub offset: i64,
    /// `newest` (default), `oldest`, `updated`, `title`, `<field>` or
    /// `-<field>` (descending).
    pub order: String,
    /// Only items with this term: `rust`, or `topics/rust` when the type has
    /// several terms fields.
    pub term: Option<String>,
    /// Only items whose title (or slug) contains this text, ignoring case.
    pub search: Option<String>,
    /// Only items whose fields match ([`FieldFilter`]).
    pub filters: Vec<FieldFilter>,
    /// Only items created by this author (their first revision's author:
    /// an account's email for the admin).
    pub author: Option<String>,
    /// Only these items.
    pub ids: Option<Vec<i64>>,
    /// Only items an object grant (`roles`: `engine_object_grants`) lets
    /// this account see: for an account whose roles do not let it see the
    /// whole type. Filtered in SQL, so a list costs no query per item.
    pub granted: Option<Granted>,
    /// Only items in this language (translatable types; ignored by
    /// others).
    pub locale: Option<String>,
    /// Whether archived items are listed ([`Store::archive`]); they are
    /// drafts, so a list of published items never has any.
    pub archived: Archived,
}

/// Archived items in a list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Archived {
    /// Left out.
    #[default]
    No,
    /// Only those.
    Only,
    /// Listed with the others.
    Any,
}

/// When and by whom an item was archived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArchivedAt {
    pub at: String,
    pub by: Option<String>,
}

/// A staged draft that was replaced, published or discarded while its item
/// was under a legal hold ([`Store::held_draft_list`]).
#[derive(Debug, Clone)]
pub struct HeldDraft {
    pub draft: Staged,
    pub kept_at: String,
}

/// One field condition of a list: text fields contain the value (ignoring
/// case), every other kind equals it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldFilter {
    pub field: String,
    pub value: String,
}

/// Who an object-grant filter is for: the account and its roles, and the
/// action (`view`, `edit`, `publish`, `delete`) the grant must give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Granted {
    pub user_id: i64,
    pub roles: Vec<String>,
    pub action: &'static str,
    /// Also every item in this part of the type: what the account's role
    /// allows `action` on.
    pub within: Option<Scope>,
}

impl Default for ListQuery {
    fn default() -> Self {
        ListQuery {
            status: Some(Status::Published),
            limit: None,
            offset: 0,
            order: "newest".into(),
            term: None,
            search: None,
            filters: Vec::new(),
            author: None,
            ids: None,
            granted: None,
            locale: None,
            archived: Archived::No,
        }
    }
}

impl Item {
    /// The item's values as save input (what a form or `Changes` holds):
    /// terms as names, relations as ids. Used to restore a revision.
    pub fn input_fields(&self, t: &TypeDef) -> Vec<(String, Json)> {
        t.fields
            .iter()
            .map(|f| {
                let raw = self.fields.get(&f.name).cloned().unwrap_or(Json::Null);
                let v = match f.kind {
                    FieldKind::Terms => Json::Array(
                        raw.as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|t| match t {
                                Json::String(s) => Some(Json::String(s.clone())),
                                other => other.get("name").cloned(),
                            })
                            .collect(),
                    ),
                    _ => raw,
                };
                (f.name.clone(), v)
            })
            .collect()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error(transparent)]
    Invalid(#[from] ValidationErrors),
    #[error(
        "{content_type} #{id} was changed by someone else: you edited version {expected}, but \
         it is now at version {current}. Reload it and apply your change again"
    )]
    Conflict {
        content_type: String,
        id: i64,
        expected: i32,
        current: i32,
    },
    #[error("no {content_type} {key}")]
    NotFound { content_type: String, key: String },
    /// A legal hold stands on the item (`engine_lifecycle::holds`): the
    /// database refused the delete.
    #[error("{0}")]
    Held(String),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Saving adds rows (the item, its revision, the audit log): refused once
/// the storage floor is reached. Deleting is not.
fn admit_data() -> Result<(), SaveError> {
    // With a context, so the cause stays in the chain: a transparent error
    // shows only what is below its own.
    engine_core::storage::admit_data()
        .map_err(|e| SaveError::Other(anyhow::Error::from(e).context("not saved")))
}

impl From<sqlx::Error> for SaveError {
    fn from(e: sqlx::Error) -> Self {
        if let Some(why) = engine_lifecycle::holds::refusal(&e) {
            return SaveError::Held(why);
        }
        // The triggers of content/0012_archive.
        let code = e.as_database_error().and_then(|d| d.code());
        if code.as_deref() == Some("HW002") {
            return status_error("the item is in the archive: restore it first");
        }
        SaveError::Other(e.into())
    }
}

fn status_error(why: impl Into<String>) -> SaveError {
    let mut e = ValidationErrors::default();
    e.push("status", why);
    e.into()
}

impl From<engine_lifecycle::FieldErrors> for ValidationErrors {
    fn from(e: engine_lifecycle::FieldErrors) -> Self {
        ValidationErrors(e.0)
    }
}

impl From<engine_lifecycle::HookError> for SaveError {
    fn from(e: engine_lifecycle::HookError) -> Self {
        match e {
            engine_lifecycle::HookError::Invalid(f) => SaveError::Invalid(f.into()),
            engine_lifecycle::HookError::Failed(e) => SaveError::Other(e),
        }
    }
}

/// Access to a site's content.
#[derive(Clone)]
pub struct Store {
    db: Db,
    reg: Arc<Registry>,
}

/// Saves that are kept together ([`Store::batch`]): each is the same
/// versioned save as [`Store::update`] (hooks, checks, revision, audit
/// row, sinks), in one transaction. Nothing is kept unless
/// [`Batch::commit`] is reached; the after-hooks run once it is.
pub struct Batch<'s> {
    store: &'s Store,
    tx: Option<engine_db::Tx>,
    events: Vec<engine_lifecycle::Event>,
    /// The batch brings a library's values ([`Batch::from_library`]).
    library: bool,
}

impl Batch<'_> {
    /// This batch writes what a library shared with this site (D055), so
    /// its saves may change the fields that come from there. Only the
    /// share import and "use the library's value" call it.
    pub fn from_library(mut self) -> Self {
        self.library = true;
        self
    }

    /// [`Store::save`], in the batch. After an error the batch is spent:
    /// drop it (nothing is kept).
    pub async fn save(
        &mut self,
        type_name: &str,
        id: i64,
        version: i32,
        ch: &Changes,
        actor: &Actor,
    ) -> Result<Saved, SaveError> {
        self.save_noted(type_name, id, version, ch, None, actor)
            .await
    }

    async fn save_noted(
        &mut self,
        type_name: &str,
        id: i64,
        version: i32,
        ch: &Changes,
        note: Option<String>,
        actor: &Actor,
    ) -> Result<Saved, SaveError> {
        let t = self.store.reg.require(type_name)?;
        let w = self.working(type_name, id).await?;
        let now = w.draft().version;
        if version != now {
            return Err(SaveError::Conflict {
                content_type: type_name.to_string(),
                id,
                expected: version,
                current: now,
            });
        }
        // A local copy of a library's item: the fields not overridden here
        // are read-only. Checked on the saved values, so a form that sends
        // every field back unchanged passes; an error drops the batch.
        let held = match self.library {
            true => None,
            false => crate::shared::held(self.tx()?, type_name, id).await?,
        };
        let before = held.map(|h| (h, w.draft().input_fields(t)));
        let saved = self.save_working(t, w, ch, note, actor).await?;
        if let Some((h, before)) = before {
            h.check(&before, &saved.item().input_fields(t))?;
        }
        Ok(saved)
    }

    /// Save over `w`, the item as it is now, its row locked.
    async fn save_working(
        &mut self,
        t: &TypeDef,
        w: Working,
        ch: &Changes,
        note: Option<String>,
        actor: &Actor,
    ) -> Result<Saved, SaveError> {
        let st = self.store;
        if w.live.status != Status::Published {
            let target = imp::Target {
                id: w.live.id,
                expected: w.draft().version,
                note,
                staged: false,
            };
            return Ok(Saved::Row(self.update_target(t, target, ch, actor).await?));
        }
        if ch.status.is_some() {
            return Ok(Saved::Row(self.settle(t, w, ch, note, actor).await?));
        }
        let v = st.validate(t, ch, false)?;
        let old = w.staged.as_ref();
        let base = ch
            .rebase
            .unwrap_or_else(|| old.map_or(w.live.version, |s| s.base));
        let expected = old.map(|s| s.item.version);
        let life = engine_lifecycle::of(&st.db);
        let s = imp::stage(
            self.tx()?,
            life,
            &st.reg,
            t,
            w,
            base,
            expected,
            ch,
            v,
            note,
            true,
            actor,
        )
        .await?;
        Ok(s)
    }

    /// Save published item `w` with a status: publish the draft staged over
    /// it, if any, with `ch` over that, in one versioned save; or unpublish
    /// the item, which then is that draft. The staged row is gone either
    /// way. Publishing is refused while an embargo holds the item, and when
    /// the live version is not the one the draft was made from.
    async fn settle(
        &mut self,
        t: &TypeDef,
        w: Working,
        ch: &Changes,
        note: Option<String>,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let Working { live, staged } = w;
        let publish = ch.status == Some(Status::Published);
        let mut all = ch.clone();
        let mut what = None;
        if let Some(s) = &staged {
            let base = ch.rebase.unwrap_or(s.base);
            if publish && base != live.version {
                return Err(SaveError::Conflict {
                    content_type: t.name.clone(),
                    id: live.id,
                    expected: base,
                    current: live.version,
                });
            }
            // What differs from the live version, under the new values.
            let now = live.input_fields(t);
            all.fields = s
                .item
                .input_fields(t)
                .into_iter()
                .filter(|f| !now.contains(f) && !ch.fields.iter().any(|(n, _)| *n == f.0))
                .collect();
            all.fields.extend(ch.fields.iter().cloned());
            all.slug = ch
                .slug
                .clone()
                .or_else(|| Some(s.item.slug.clone()))
                .filter(|x| *x != live.slug);
            all.source_version = ch
                .source_version
                .or(s.item.source_version)
                .filter(|v| live.source_version != Some(*v));
            what = Some(if publish {
                format!("published the draft staged over version {}", s.base)
            } else {
                format!(
                    "unpublished; the draft staged over version {} is now the item's draft",
                    s.base
                )
            });
        }
        let target = imp::Target {
            id: live.id,
            expected: live.version,
            note: note.or(what),
            staged: publish,
        };
        let item = self.update_target(t, target, &all, actor).await?;
        if let Some(s) = &staged {
            let life = engine_lifecycle::of(&self.store.db);
            imp::drop_staged(self.tx()?, life, t, s).await?;
        }
        Ok(item)
    }

    /// [`Store::archive`], in the batch. After an error the batch is spent.
    pub async fn archive(
        &mut self,
        type_name: &str,
        id: i64,
        expected: i32,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let t = self.store.reg.require(type_name)?;
        if t.singleton {
            return Err(status_error(
                "cannot be archived: it is the only item of its type; unpublish it instead",
            ));
        }
        let w = self.working(type_name, id).await?;
        let current = w.draft().version;
        if current != expected {
            return Err(SaveError::Conflict {
                content_type: type_name.to_string(),
                id,
                expected,
                current,
            });
        }
        let blocked: Option<String> = crate::sql::ARCHIVE_BLOCKED
            .bind(type_name)
            .bind(id)
            .scalar(self.tx()?)
            .await?;
        if let Some(why) = blocked {
            return Err(status_error(why));
        }
        let ch = Changes::default();
        let item = if w.live.status == Status::Published {
            let note = match &w.staged {
                Some(s) => format!(
                    "archived; the draft staged over version {} is now the item's draft",
                    s.base
                ),
                None => "archived".to_string(),
            };
            let ch = ch.status(Status::Draft);
            self.settle(t, w, &ch, Some(note), actor).await?
        } else {
            let target = imp::Target {
                id,
                expected,
                note: Some("archived".into()),
                staged: false,
            };
            self.update_target(t, target, &ch, actor).await?
        };
        let tx = self.tx()?;
        crate::sql::ARCHIVE_UNSCHEDULE
            .bind(type_name)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        // Last: from here on the triggers refuse every save.
        crate::sql::ARCHIVE_MARK
            .bind(type_name)
            .bind(id)
            .bind(actor.author())
            .execute(&mut *tx)
            .await?;
        Ok(item)
    }

    /// [`Store::unarchive`], in the batch. After an error the batch is
    /// spent.
    pub async fn unarchive(
        &mut self,
        type_name: &str,
        id: i64,
        expected: i32,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let t = self.store.reg.require(type_name)?;
        // The row's lock first, as every writer takes it.
        self.working(type_name, id).await?;
        let n = crate::sql::ARCHIVE_UNMARK
            .bind(type_name)
            .bind(id)
            .execute(self.tx()?)
            .await?;
        if n == 0 {
            return Err(status_error("the item is not in the archive"));
        }
        let target = imp::Target {
            id,
            expected,
            note: Some("restored from the archive".into()),
            staged: false,
        };
        self.update_target(t, target, &Changes::default(), actor)
            .await
    }

    /// The versioned save of an item's own row. An error spends the batch.
    async fn update_target(
        &mut self,
        t: &TypeDef,
        target: imp::Target,
        ch: &Changes,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let st = self.store;
        let v = st.validate(t, ch, false)?;
        let tx = self
            .tx
            .take()
            .ok_or_else(|| SaveError::Other(anyhow::anyhow!("the batch failed earlier")))?;
        let life = engine_lifecycle::of(&st.db);
        let (tx, item, ev) = imp::update_in(tx, life, &st.reg, t, target, ch, v, actor).await?;
        self.tx = Some(tx);
        self.events.push(ev);
        Ok(item)
    }

    /// [`Store::update`], in the batch. After an error the batch is spent.
    pub async fn update(
        &mut self,
        type_name: &str,
        id: i64,
        expected_version: i32,
        ch: &Changes,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let t = self.store.reg.require(type_name)?;
        let target = imp::Target {
            id,
            expected: expected_version,
            note: None,
            staged: false,
        };
        self.update_target(t, target, ch, actor).await
    }

    /// [`Store::create`], in the batch. After an error the batch is spent.
    pub async fn create(
        &mut self,
        type_name: &str,
        ch: &Changes,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let st = self.store;
        let t = st.reg.require(type_name)?;
        let v = st.validate(t, ch, true)?;
        let tx = self
            .tx
            .take()
            .ok_or_else(|| SaveError::Other(anyhow::anyhow!("the batch failed earlier")))?;
        let life = engine_lifecycle::of(&st.db);
        let (tx, item, ev) = imp::create_in(tx, life, &st.reg, t, ch, v, actor).await?;
        self.tx = Some(tx);
        self.events.push(ev);
        Ok(item)
    }

    /// [`Store::create_translation`], in the batch, with `over`'s fields in
    /// place of the source's values for those fields, its slug, if it has
    /// one, in place of the source's, and held to its `within`; not marked
    /// up to date unless `up_to_date`.
    pub async fn create_translation(
        &mut self,
        type_name: &str,
        id: i64,
        locale: &str,
        over: Changes,
        up_to_date: bool,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let st = self.store;
        let t = st.reg.require(type_name)?;
        let Some(source) = self.get(type_name, id).await? else {
            return Err(SaveError::NotFound {
                content_type: type_name.to_string(),
                key: format!("#{id}"),
            });
        };
        let mut ch = translation_changes(t, &source, locale, &st.reg.default_locale());
        ch.within = over.within;
        if over.slug.is_some() {
            ch.slug = over.slug;
        }
        for (name, v) in over.fields {
            match ch.fields.iter_mut().find(|(n, _)| *n == name) {
                Some(slot) => slot.1 = v,
                None => ch.fields.push((name, v)),
            }
        }
        if !up_to_date {
            ch.source_version = None;
        }
        self.create(type_name, &ch, actor).await
    }

    /// Item `id` as stored now, its row locked until the batch ends.
    pub async fn get(&mut self, type_name: &str, id: i64) -> Result<Option<Item>, SaveError> {
        let t = self.store.reg.require(type_name)?;
        let tx = self.tx()?;
        Ok(imp::fetch(tx, t, &Key::Id(id), true).await?)
    }

    /// [`Store::restore`] in the batch, every field and the slug, with
    /// `status`: item
    /// `id` at `expected_version` gets the values of its revision
    /// `version` (a new version; nothing is lost), recorded with `note`.
    #[allow(clippy::too_many_arguments)]
    pub async fn restore(
        &mut self,
        type_name: &str,
        id: i64,
        version: i32,
        expected_version: i32,
        status: Status,
        note: String,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let t = self.store.reg.require(type_name)?;
        let tx = self.tx()?;
        let rev = imp::revision_in(tx, type_name, id, version).await?;
        let mut ch = revision_changes(t, id, version, rev, |_| true)?;
        ch.status = Some(status);
        // The address too, if it moved since.
        let now = self.get(type_name, id).await?;
        ch.slug = ch.slug.filter(|s| now.is_none_or(|n| n.slug != *s));
        let target = imp::Target {
            id,
            expected: expected_version,
            note: Some(note),
            staged: false,
        };
        self.update_target(t, target, &ch, actor).await
    }

    /// [`Store::stage`], in the batch. After an error the batch is spent.
    #[allow(clippy::too_many_arguments)]
    pub async fn stage(
        &mut self,
        type_name: &str,
        id: i64,
        base: i32,
        expected: Option<i32>,
        ch: &Changes,
        actor: &Actor,
    ) -> Result<Staged, SaveError> {
        let st = self.store;
        let t = st.reg.require(type_name)?;
        let v = st.validate(t, ch, false)?;
        let life = engine_lifecycle::of(&st.db);
        let w = self.working(type_name, id).await?;
        let tx = self.tx()?;
        match imp::stage(
            tx, life, &st.reg, t, w, base, expected, ch, v, None, false, actor,
        )
        .await?
        {
            Saved::Staged(s) => Ok(s),
            Saved::Row(_) => Err(SaveError::Other(anyhow::anyhow!("nothing was staged"))),
        }
    }

    /// Stage the values and slug of item `id`'s revision `version` as a
    /// draft over its live version `base` (there must be no staged draft).
    pub async fn stage_revision(
        &mut self,
        type_name: &str,
        id: i64,
        version: i32,
        base: i32,
        actor: &Actor,
    ) -> Result<Staged, SaveError> {
        let t = self.store.reg.require(type_name)?;
        let rev = imp::revision_in(self.tx()?, type_name, id, version).await?;
        let ch = revision_changes(t, id, version, rev, |_| true)?;
        self.stage(type_name, id, base, None, &ch, actor).await
    }

    /// An item with its staged draft, as stored now, its row locked until
    /// the batch ends (which keeps the draft as it is too).
    pub async fn working(&mut self, type_name: &str, id: i64) -> Result<Working, SaveError> {
        let t = self.store.reg.require(type_name)?;
        imp::working_locked(self.tx()?, t, id).await
    }

    /// [`Store::discard_staged`], in the batch.
    pub async fn discard_staged(
        &mut self,
        type_name: &str,
        id: i64,
        expected: i32,
        actor: &Actor,
    ) -> Result<(), SaveError> {
        let t = self.store.reg.require(type_name)?;
        {
            let life = engine_lifecycle::of(&self.store.db);
            imp::discard_staged(self.tx()?, life, t, id, expected, actor).await
        }
    }

    /// [`Store::publish_staged`], in the batch. After an error the batch is
    /// spent.
    pub async fn publish_staged(
        &mut self,
        type_name: &str,
        id: i64,
        expected: i32,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let t = self.store.reg.require(type_name)?;
        let w = self.working(type_name, id).await?;
        let current = w.staged.as_ref().map(|s| s.item.version);
        if current != Some(expected) {
            return Err(SaveError::Conflict {
                content_type: type_name.to_string(),
                id,
                expected,
                current: current.unwrap_or(w.live.version),
            });
        }
        let ch = Changes::default().status(Status::Published);
        self.settle(t, w, &ch, None, actor).await
    }

    /// The batch's transaction, for the caller's own statements.
    pub fn tx(&mut self) -> anyhow::Result<&mut engine_db::Tx> {
        self.tx
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("the batch failed earlier"))
    }

    /// Keep everything, then run the after-hooks of each save.
    pub async fn commit(mut self) -> Result<(), SaveError> {
        let tx = self
            .tx
            .take()
            .ok_or_else(|| SaveError::Other(anyhow::anyhow!("the batch failed earlier")))?;
        tx.commit().await?;
        let life = engine_lifecycle::of(&self.store.db);
        for ev in self.events.drain(..) {
            life.run_after(&self.store.db, ev).await;
        }
        Ok(())
    }
}

/// The save input of a new translation of `source` into `locale`: a draft
/// in the same group, with the source's field values and slug, up to date
/// with the default language's item when there is one, else with the item
/// it was made from.
fn translation_changes(t: &TypeDef, source: &Item, locale: &str, default: &str) -> Changes {
    Changes {
        fields: source.input_fields(t),
        slug: Some(source.slug.clone()),
        status: Some(Status::Draft),
        locale: Some(locale.to_string()),
        group: source.group,
        source_version: Some(
            source
                .translations
                .iter()
                .find(|x| x.locale == default)
                .map_or(source.version, |x| x.version),
        ),
        rebase: None,
        within: None,
    }
}

/// The save input that brings item `id` back to its revision `version`
/// (`(op, data)`; `None` when there is none): its fields for which `keep`
/// says yes, and its slug (the caller decides whether to keep it). The
/// status is left as it is.
fn revision_changes(
    t: &TypeDef,
    id: i64,
    version: i32,
    rev: Option<(String, Json)>,
    keep: impl Fn(&str) -> bool,
) -> Result<Changes, SaveError> {
    let Some((op, data)) = rev else {
        return Err(SaveError::NotFound {
            content_type: t.name.clone(),
            key: format!("#{id} version {version}"),
        });
    };
    if op == "delete" {
        return Err(SaveError::Other(anyhow::anyhow!(
            "version {version} records the deletion; restore an earlier one"
        )));
    }
    let old: Item = serde_json::from_value(data)
        .map_err(|e| anyhow::anyhow!("revision data does not match the item format: {e}"))?;
    let mut ch = Changes {
        slug: Some(old.slug.clone()),
        ..Default::default()
    };
    for (name, v) in old.input_fields(t) {
        if keep(&name) {
            ch.fields.push((name, v));
        }
    }
    Ok(ch)
}

/// Validated field values of one save, with relations resolved later.
struct Validated {
    values: Vec<(FieldDef, Value)>,
}

impl Store {
    pub fn new(db: Db, reg: Arc<Registry>) -> Self {
        Store { db, reg }
    }

    pub fn registry(&self) -> &Registry {
        &self.reg
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    fn validate(
        &self,
        t: &TypeDef,
        ch: &Changes,
        creating: bool,
    ) -> Result<Validated, ValidationErrors> {
        let mut errs = ValidationErrors::default();
        let mut values = Vec::new();
        for (name, _) in &ch.fields {
            if t.field(name).is_none() {
                errs.push(name, format!("is not a field of `{}`", t.name));
            }
            if ch.fields.iter().filter(|(n, _)| n == name).count() > 1 {
                errs.push(name, "is given twice");
            }
        }
        for f in &t.fields {
            let given = ch.fields.iter().find(|(n, _)| n == &f.name).map(|(_, v)| v);
            let input = match (given, creating) {
                (Some(v), _) => v,
                (None, true) => &Json::Null,
                (None, false) => continue,
            };
            match value::validate(&self.reg, f, input) {
                Ok(v) => values.push((f.clone(), v)),
                Err(m) => errs.push(&f.name, m),
            }
        }
        if let Some(l) = &ch.locale {
            if !t.translatable {
                errs.push("locale", format!("`{}` is not translatable", t.name));
            } else if self.reg.locales().get(l).is_none() {
                errs.push(
                    "locale",
                    format!("`{l}` is not one of the site's languages"),
                );
            }
        }
        if ch.group.is_some() && !t.translatable {
            errs.push("group", format!("`{}` is not translatable", t.name));
        }
        if let Some(s) = &ch.slug
            && !slug::is_valid(s)
        {
            errs.push(
                "slug",
                "must be lowercase letters and digits in words joined by `-` (at most 80)",
            );
        }
        if errs.is_empty() {
            errs.0.dedup();
            Ok(Validated { values })
        } else {
            errs.0.dedup();
            Err(errs)
        }
    }

    /// `ch`'s field values exactly as [`Self::update`] would store them
    /// (validated and normalised: block ids assigned, unknown keys refused),
    /// without saving anything. For previews of unsaved edits, which must
    /// go through the same checks as a save and then the same rendering.
    pub fn validate_changes(
        &self,
        type_name: &str,
        ch: &Changes,
    ) -> Result<Vec<(String, Json)>, SaveError> {
        let t = self
            .reg
            .get(type_name)
            .ok_or_else(|| SaveError::Other(anyhow::anyhow!("unknown type `{type_name}`")))?;
        let v = self.validate(t, ch, false)?;
        Ok(v.values
            .iter()
            .map(|(f, val)| (f.name.clone(), value::to_json(val)))
            .collect())
    }

    /// List items of a type.
    pub async fn list(&self, type_name: &str, q: &ListQuery) -> anyhow::Result<Vec<Item>> {
        let t = self.reg.require(type_name)?;
        imp::list(&self.db, t, q).await
    }

    /// How many items [`Store::list`] would return without limit/offset.
    pub async fn count(&self, type_name: &str, q: &ListQuery) -> anyhow::Result<i64> {
        let t = self.reg.require(type_name)?;
        imp::count(&self.db, t, q).await
    }

    /// The revision of an item at `version`, if it exists.
    pub async fn revision(
        &self,
        type_name: &str,
        id: i64,
        version: i32,
    ) -> anyhow::Result<Option<Revision>> {
        Ok(self
            .revisions(type_name, id)
            .await?
            .into_iter()
            .find(|r| r.version == version))
    }

    /// Rename a taxonomy term the caller read at `expected_version`. Its
    /// slug (and URL) stays.
    pub async fn rename_term(
        &self,
        vocabulary: &str,
        id: i64,
        expected_version: i32,
        name: &str,
    ) -> Result<Term, SaveError> {
        let name = name.trim();
        let mut errs = ValidationErrors::default();
        if name.is_empty() {
            errs.push("name", "is required");
        } else if name.chars().count() > 100 {
            errs.push("name", "is longer than 100 characters");
        }
        if !errs.is_empty() {
            return Err(errs.into());
        }
        let t = imp::rename_term(&self.db, vocabulary, id, expected_version, name).await?;
        Ok(t)
    }

    /// Delete a taxonomy term (and its assignments) if it is unchanged.
    pub async fn delete_term(
        &self,
        vocabulary: &str,
        id: i64,
        expected_version: i32,
    ) -> Result<(), SaveError> {
        imp::delete_term(&self.db, vocabulary, id, expected_version).await?;
        Ok(())
    }

    /// One item by id or slug; `status: None` finds drafts too.
    pub async fn get(
        &self,
        type_name: &str,
        key: &Key,
        status: Option<Status>,
    ) -> anyhow::Result<Option<Item>> {
        let t = self.reg.require(type_name)?;
        let mut conn = self.db.acquire().await?;
        let item = imp::fetch(&mut conn, t, key, false).await?;
        Ok(item.filter(|i| status.is_none_or(|s| i.status == s)))
    }

    /// The single item of a singleton type, if it exists (a translatable
    /// one's in the default language).
    pub async fn singleton(&self, type_name: &str) -> anyhow::Result<Option<Item>> {
        self.singleton_in(type_name, None).await
    }

    /// The single item of a singleton type in `locale` (translatable; the
    /// default language's when `None`).
    pub async fn singleton_in(
        &self,
        type_name: &str,
        locale: Option<&str>,
    ) -> anyhow::Result<Option<Item>> {
        let t = self.reg.require(type_name)?;
        if !t.singleton {
            anyhow::bail!("`{type_name}` is not a singleton type");
        }
        let locale = t
            .translatable
            .then(|| locale.map_or_else(|| self.reg.default_locale(), str::to_string));
        Ok(self
            .list(
                type_name,
                &ListQuery {
                    status: None,
                    limit: Some(1),
                    locale,
                    ..Default::default()
                },
            )
            .await?
            .into_iter()
            .next())
    }

    /// The translations page's counts for a translatable type: per
    /// language of `locales` and [`TranslationState`], how many of the
    /// default language's items are in it. One statement for every
    /// language (the default language's items joined to each language's
    /// translation by group).
    /// Only pairs `within` covers are counted.
    pub async fn translation_counts(
        &self,
        type_name: &str,
        locales: &[String],
        within: Option<&Scope>,
    ) -> anyhow::Result<Vec<(String, TranslationState, i64)>> {
        let t = self.reg.require(type_name)?;
        if !t.translatable || locales.is_empty() {
            return Ok(Vec::new());
        }
        let (pairs, binds) = pairs_within(t, within, 2);
        let sql = format!(
            "SELECT l.tag AS locale, {TRANSLATION_STATE_SQL} AS state, count(*) AS n \
             FROM {table} s CROSS JOIN unnest($2::text[]) AS l(tag) \
             LEFT JOIN {table} tr ON tr.translation_group = s.translation_group \
               AND tr.locale = l.tag \
             WHERE s.locale = $1 AND {live}{pairs} GROUP BY 1, 2",
            table = t.table(),
            live = archived_sql(t, "s", false)
        );
        let mut q = engine_db::query(sql)
            .bind(self.reg.default_locale())
            .bind(locales.to_vec());
        for b in binds {
            q.push(b);
        }
        let rows = q.rows(&self.db).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let state: String = r.get("state")?;
            out.push((
                r.get("locale")?,
                TranslationState::parse(&state).unwrap_or(TranslationState::Missing),
                r.get("n")?,
            ));
        }
        Ok(out)
    }

    /// The translations page's list for a translatable type: the default
    /// language's items with their state in each of `locales`, only
    /// `state` when given, newest change first, `limit` rows from
    /// `offset`. One statement.
    pub async fn translation_rows(
        &self,
        type_name: &str,
        locales: &[String],
        state: Option<TranslationState>,
        within: Option<&Scope>,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Vec<TranslationRow>> {
        let t = self.reg.require(type_name)?;
        if !t.translatable || locales.is_empty() {
            return Ok(Vec::new());
        }
        let title = t
            .title_field
            .as_ref()
            .filter(|f| {
                t.columns()
                    .any(|c| c.name == **f && c.kind != FieldKind::Blocks)
            })
            .map_or_else(|| "NULL::text".to_string(), |f| format!("s.\"{f}\"::text"));
        let (pairs, binds) = pairs_within(t, within, 5);
        let sql = format!(
            "SELECT * FROM (SELECT s.id, s.slug, {title} AS title, l.tag AS locale, \
               {TRANSLATION_STATE_SQL} AS state, tr.id AS translation, \
               s.updated_at AS changed, l.n AS ln \
             FROM {table} s CROSS JOIN unnest($2::text[]) WITH ORDINALITY AS l(tag, n) \
             LEFT JOIN {table} tr ON tr.translation_group = s.translation_group \
               AND tr.locale = l.tag \
             WHERE s.locale = $1 AND {live}{pairs}) x \
             WHERE $3::text IS NULL OR x.state = $3 \
             ORDER BY x.changed DESC, x.id DESC, x.ln LIMIT $4 OFFSET $5",
            table = t.table(),
            live = archived_sql(t, "s", false)
        );
        let mut q = engine_db::query(sql)
            .bind(self.reg.default_locale())
            .bind(locales.to_vec())
            .bind(state.map(|s| s.as_str()))
            .bind(limit)
            .bind(offset);
        for b in binds {
            q.push(b);
        }
        let rows = q.rows(&self.db).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let st: String = r.get("state")?;
            out.push(TranslationRow {
                id: r.get("id")?,
                slug: r.get("slug")?,
                title: r.get("title")?,
                locale: r.get("locale")?,
                state: TranslationState::parse(&st).unwrap_or(TranslationState::Missing),
                translation: r.get("translation")?,
            });
        }
        Ok(out)
    }

    /// The translation workflow's export and import (`xliff`): the default
    /// language's items of a translatable type with their translation in
    /// `locale`, each row as JSON (`to_jsonb`, so every field), in id order,
    /// at most `limit`. `states` keeps only those states (all when empty);
    /// `groups_of`, when given, only the groups of those items (any
    /// language's). One statement.
    pub async fn translation_pairs(
        &self,
        type_name: &str,
        locale: &str,
        states: &[TranslationState],
        groups_of: Option<&[i64]>,
        within: Option<&Scope>,
        limit: i64,
    ) -> anyhow::Result<Vec<TranslationPair>> {
        let t = self.reg.require(type_name)?;
        if !t.translatable || groups_of.is_some_and(|g| g.is_empty()) {
            return Ok(Vec::new());
        }
        let (pairs, binds) = pairs_within(t, within, 7);
        let sql = format!(
            "SELECT * FROM (SELECT s.id, s.version, to_jsonb(s) AS src, tr.id AS tr_id, \
               COALESCE(d.version, tr.version) AS tr_version, \
               to_jsonb(tr) || COALESCE(d.fields, '{{}}') AS trg, {TRANSLATION_STATE_SQL} AS state \
             FROM {table} s LEFT JOIN {table} tr ON tr.translation_group = s.translation_group \
               AND tr.locale = $2 \
             LEFT JOIN engine_staged_drafts d ON d.item_type = $7 AND d.item_id = tr.id \
               AND tr.status = 'published' \
             WHERE s.locale = $1 AND {live} AND (tr.id IS NULL OR {tr_live}) AND (NOT $4 OR s.translation_group IN \
               (SELECT g.translation_group FROM {table} g WHERE g.id = ANY($5))){pairs}) x \
             WHERE cardinality($3::text[]) = 0 OR x.state = ANY($3) \
             ORDER BY x.id LIMIT $6",
            table = t.table(),
            live = archived_sql(t, "s", false),
            tr_live = archived_sql(t, "tr", false)
        );
        let mut q = engine_db::query(sql)
            .bind(self.reg.default_locale())
            .bind(locale)
            .bind(
                states
                    .iter()
                    .map(|s| s.as_str().to_string())
                    .collect::<Vec<_>>(),
            )
            .bind(groups_of.is_some())
            .bind(groups_of.unwrap_or_default().to_vec())
            .bind(limit)
            .bind(t.name.as_str());
        for b in binds {
            q.push(b);
        }
        let rows = q.rows(&self.db).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let st: String = r.get("state")?;
            let tr_id: Option<i64> = r.get("tr_id")?;
            let tr_version: Option<i32> = r.get("tr_version")?;
            out.push(TranslationPair {
                id: r.get("id")?,
                version: r.get("version")?,
                source: r.get("src")?,
                translation: tr_id.zip(tr_version),
                target: r.get::<Option<Json>>("trg")?.filter(|j| !j.is_null()),
                state: TranslationState::parse(&st).unwrap_or(TranslationState::Missing),
            });
        }
        Ok(out)
    }

    /// One item by slug in a language (translatable types: slugs are
    /// unique per language), any language for other types.
    pub async fn get_in(
        &self,
        type_name: &str,
        slug: &str,
        locale: &str,
        status: Option<Status>,
    ) -> anyhow::Result<Option<Item>> {
        let t = self.reg.require(type_name)?;
        if !t.translatable {
            return self.get(type_name, &Key::Slug(slug.into()), status).await;
        }
        let mut conn = self.db.acquire().await?;
        let item = imp::fetch_in(&mut conn, t, slug, locale).await?;
        Ok(item.filter(|i| status.is_none_or(|s| i.status == s)))
    }

    /// Make a translation of item `id` into `locale`: a draft in the same
    /// group, with the source's field values and slug, up to date with its
    /// version. The translator then translates and publishes it.
    pub async fn create_translation(
        &self,
        type_name: &str,
        id: i64,
        locale: &str,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let mut b = self.batch().await?;
        let item = b
            .create_translation(type_name, id, locale, Changes::default(), true, actor)
            .await?;
        b.commit().await?;
        Ok(item)
    }

    /// Create an item (version 1) and its first revision, as `actor` (the
    /// audit log's who; the revision's author).
    pub async fn create(
        &self,
        type_name: &str,
        ch: &Changes,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let t = self.reg.require(type_name)?;
        let v = self.validate(t, ch, true)?;
        let item = imp::create(&self.db, &self.reg, t, ch, v, actor).await?;
        Ok(item)
    }

    /// Save an item as a person or a client does: every writer's path (the
    /// admin, the API, the command line, imports). A draft is saved in
    /// place; over a published item the change is staged as a draft, and
    /// the live page stays as it is ([`Self::stage`]). Only a status in
    /// `ch` reaches the live page: `published` publishes the change, with
    /// the draft staged already, in the same transaction; `draft`
    /// unpublishes, and the staged draft becomes the item's own.
    ///
    /// `version` is the one the writer read: [`Working::draft`]'s. The
    /// versions of staged drafts and of items never coincide, so a save
    /// based on the live page is a conflict once a draft is staged. A save
    /// that changes nothing stages nothing.
    ///
    /// Who may publish is the caller's check.
    pub async fn save(
        &self,
        type_name: &str,
        id: i64,
        version: i32,
        ch: &Changes,
        actor: &Actor,
    ) -> Result<Saved, SaveError> {
        let mut b = self.batch().await?;
        let s = b.save(type_name, id, version, ch, actor).await?;
        b.commit().await?;
        Ok(s)
    }

    /// Update an item's own row **in place**, published or not, that the
    /// caller read at `expected_version`. Only the given fields change. A
    /// change of status is a publish or unpublish (for hooks, the audit log
    /// and webhooks). For the engine's publishing steps (workflows,
    /// releases) and a site's own code; writers use [`Self::save`].
    pub async fn update(
        &self,
        type_name: &str,
        id: i64,
        expected_version: i32,
        ch: &Changes,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let t = self.reg.require(type_name)?;
        let v = self.validate(t, ch, false)?;
        let item = imp::update(
            &self.db,
            &self.reg,
            t,
            imp::Target {
                id,
                expected: expected_version,
                note: None,
                staged: false,
            },
            ch,
            v,
            actor,
        )
        .await?;
        Ok(item)
    }

    /// Several saves in one transaction ([`Batch`]): all of them are kept,
    /// or none.
    pub async fn batch(&self) -> Result<Batch<'_>, SaveError> {
        admit_data()?;
        let tx = self.db.begin().await?;
        Ok(Batch {
            store: self,
            tx: Some(tx),
            events: Vec::new(),
            library: false,
        })
    }

    /// An item with the draft staged over it, if any. For the admin: public
    /// reads use [`Self::get`] and never see a staged draft.
    pub async fn working(&self, type_name: &str, key: &Key) -> anyhow::Result<Option<Working>> {
        let t = self.reg.require(type_name)?;
        let mut c = self.db.acquire().await?;
        let Some(live) = imp::fetch(&mut c, t, key, false).await? else {
            return Ok(None);
        };
        let staged = imp::staged(&mut c, t, &live).await?;
        Ok(Some(Working { live, staged }))
    }

    /// [`Self::working`] for many items, in a fixed number of queries and
    /// no order; those that do not exist are left out.
    pub async fn workings(&self, type_name: &str, ids: &[i64]) -> anyhow::Result<Vec<Working>> {
        imp::workings(&self.db, self.reg.require(type_name)?, ids.to_vec()).await
    }

    /// Which of the items `ids` the scope covers, as they are live and as
    /// the drafts staged over them would make them
    /// ([`crate::scope::covers_working`]). A fixed number of queries.
    pub async fn covered(
        &self,
        type_name: &str,
        scope: &Scope,
        ids: &[i64],
    ) -> anyhow::Result<std::collections::HashSet<i64>> {
        let t = self.reg.require(type_name)?;
        if ids.is_empty() {
            return Ok(Default::default());
        }
        imp::covered(&self.db, t, scope, ids).await
    }

    /// Stage `ch` as a draft over published item `id`, whose live version
    /// keeps serving until [`Self::publish_staged`]. With `expected` the
    /// draft staged already is replaced, if it is still at that version
    /// (`ch` applies over its values); with `None` there must be none yet.
    /// `base` is the live version it is made from: the current one, or the
    /// one the draft has already. Validated like a save (fields, checks,
    /// relations, slug); hooks run when it is published. Audited, but no
    /// sink hears of it. A status in `ch` means nothing here.
    pub async fn stage(
        &self,
        type_name: &str,
        id: i64,
        base: i32,
        expected: Option<i32>,
        ch: &Changes,
        actor: &Actor,
    ) -> Result<Staged, SaveError> {
        let mut b = self.batch().await?;
        let s = b.stage(type_name, id, base, expected, ch, actor).await?;
        b.commit().await?;
        Ok(s)
    }

    /// Drop the staged draft at version `expected`; the live version stays.
    pub async fn discard_staged(
        &self,
        type_name: &str,
        id: i64,
        expected: i32,
        actor: &Actor,
    ) -> Result<(), SaveError> {
        // Frees space, so it is not refused at the storage floor.
        let mut b = Batch {
            store: self,
            tx: Some(self.db.begin().await?),
            events: Vec::new(),
            library: false,
        };
        b.discard_staged(type_name, id, expected, actor).await?;
        b.commit().await
    }

    /// Publish the staged draft at version `expected`: the same versioned
    /// save as [`Self::update`] (hooks, checks, slug, revision, audit row,
    /// sinks), refused while an embargo holds the item, and with a conflict
    /// when the live version moved since the draft was made from it.
    pub async fn publish_staged(
        &self,
        type_name: &str,
        id: i64,
        expected: i32,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let mut b = self.batch().await?;
        let item = b.publish_staged(type_name, id, expected, actor).await?;
        b.commit().await?;
        Ok(item)
    }

    /// Bring an item back to the values of its revision `version` (a new
    /// version; nothing is lost), if its draft is still at
    /// `expected_version`: a [`Self::save`], so over a published item they
    /// are staged. Only fields for which `keep` says yes are restored (the
    /// admin keeps those the user may not write); slug and status stay.
    /// Recorded as an update, with a note, in the audit log.
    #[allow(clippy::too_many_arguments)]
    pub async fn restore(
        &self,
        type_name: &str,
        id: i64,
        version: i32,
        expected_version: i32,
        keep: impl Fn(&str) -> bool,
        within: Option<Scope>,
        actor: &Actor,
    ) -> Result<Saved, SaveError> {
        let t = self.reg.require(type_name)?;
        let rev = self
            .revision(type_name, id, version)
            .await?
            .map(|r| (r.op, r.data));
        let mut ch = revision_changes(t, id, version, rev, keep)?;
        ch.slug = None;
        ch.within = within;
        let note = Some(format!("restored version {version}"));
        let mut b = self.batch().await?;
        let s = b
            .save_noted(type_name, id, expected_version, &ch, note, actor)
            .await?;
        b.commit().await?;
        Ok(s)
    }

    /// The versions of the drafts staged over the items `ids`, by item, of
    /// those that have one (one query; for lists).
    pub async fn staged_versions(
        &self,
        type_name: &str,
        ids: &[i64],
    ) -> anyhow::Result<std::collections::HashMap<i64, i32>> {
        if ids.is_empty() {
            return Ok(Default::default());
        }
        let found: Vec<(i64, i32)> = crate::sql::STAGED_VERSIONS
            .bind(type_name)
            .bind(ids.to_vec())
            .fetch_all(&self.db)
            .await?;
        Ok(found.into_iter().collect())
    }

    /// Put an item in the archive: it becomes a draft (a published one is
    /// unpublished as by any save, a draft staged over it becomes the
    /// item's own) that no list shows and nothing changes until it is
    /// restored. Its address stays taken. `expected` is
    /// [`Working::draft`]'s version. Refused ([`SaveError::Invalid`]) for a
    /// singleton, and while the item is in an open release or in review; a
    /// time set to unpublish it is dropped, an embargo stays.
    pub async fn archive(
        &self,
        type_name: &str,
        id: i64,
        expected: i32,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let mut b = self.batch().await?;
        let item = b.archive(type_name, id, expected, actor).await?;
        b.commit().await?;
        Ok(item)
    }

    /// Take an item out of the archive: it is a draft, also when it was
    /// published before.
    pub async fn unarchive(
        &self,
        type_name: &str,
        id: i64,
        expected: i32,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        let mut b = self.batch().await?;
        let item = b.unarchive(type_name, id, expected, actor).await?;
        b.commit().await?;
        Ok(item)
    }

    /// Which of the items `ids` are archived (one query).
    pub async fn archived(
        &self,
        type_name: &str,
        ids: &[i64],
    ) -> anyhow::Result<std::collections::HashMap<i64, ArchivedAt>> {
        if ids.is_empty() {
            return Ok(Default::default());
        }
        let found: Vec<(i64, engine_db::Timestamp, Option<String>)> = crate::sql::ARCHIVED
            .bind(type_name)
            .bind(ids.to_vec())
            .fetch_all(&self.db)
            .await?;
        Ok(found
            .into_iter()
            .map(|(id, at, by)| (id, ArchivedAt { at: at.iso(), by }))
            .collect())
    }

    /// Delete an item, and the draft staged over it. With
    /// `expected_version` ([`Working::draft`]'s), only if it is unchanged:
    /// a draft staged since is not lost unseen.
    pub async fn delete(
        &self,
        type_name: &str,
        id: i64,
        expected_version: Option<i32>,
        actor: &Actor,
    ) -> Result<(), SaveError> {
        let t = self.reg.require(type_name)?;
        imp::delete(&self.db, t, id, expected_version, actor).await?;
        Ok(())
    }

    /// Set a legal hold on an item (`engine_lifecycle::holds`). The caller
    /// has checked who may.
    pub async fn hold(
        &self,
        type_name: &str,
        id: i64,
        name: &str,
        reason: &str,
        actor: &Actor,
    ) -> Result<engine_lifecycle::holds::Hold, engine_lifecycle::holds::HoldError> {
        use engine_lifecycle::holds::{self, HoldError, Target};
        let t = self.reg.get(type_name).ok_or(HoldError::NoTarget)?;
        let mut tx = self.db.begin().await?;
        let target = Target::Item(t.name.clone(), id);
        let h = holds::set(&mut tx, &target, name, reason, actor).await?;
        let there: bool = engine_db::query(format!(
            "SELECT EXISTS (SELECT 1 FROM {} WHERE id = $1)",
            t.table()
        ))
        .bind(id)
        .scalar(&mut tx)
        .await?;
        if !there {
            return Err(HoldError::NoTarget);
        }
        tx.commit().await?;
        Ok(h)
    }

    /// How many replaced drafts of an item its legal hold kept
    /// (`engine_held_drafts`).
    pub async fn held_drafts(&self, type_name: &str, id: i64) -> anyhow::Result<i64> {
        Ok(crate::sql::HELD_DRAFTS
            .bind(type_name)
            .bind(id)
            .scalar(&self.db)
            .await?)
    }

    /// The drafts of [`Self::held_drafts`], newest first (at most 500): of
    /// `item`, or only the one of that `version`.
    pub async fn held_draft_list(
        &self,
        item: &Item,
        version: Option<i32>,
    ) -> anyhow::Result<Vec<HeldDraft>> {
        let t = self.reg.require(&item.content_type)?;
        imp::held_drafts(&self.db, t, item, version).await
    }

    /// Who created items of a type (their first revisions' authors), by
    /// name, at most 200: the choices of a list's author filter.
    pub async fn creators(&self, type_name: &str) -> anyhow::Result<Vec<String>> {
        self.reg.require(type_name)?;
        Ok(crate::sql::CREATORS
            .bind(type_name)
            .scalars(&self.db)
            .await?)
    }

    /// Revisions of an item, newest first.
    pub async fn revisions(&self, type_name: &str, id: i64) -> anyhow::Result<Vec<Revision>> {
        self.reg.require(type_name)?;
        imp::revisions(&self.db, type_name, id).await
    }

    /// Terms of a vocabulary, by name.
    pub async fn terms(&self, vocabulary: &str) -> anyhow::Result<Vec<Term>> {
        if !self.reg.is_vocabulary(vocabulary) {
            anyhow::bail!(
                "no vocabulary `{vocabulary}` (vocabularies are named by `terms` fields)"
            );
        }
        imp::terms(&self.db, vocabulary).await
    }

    /// Terms of a vocabulary with the number of *published* items carrying
    /// each (terms used only by drafts are left out), by name.
    pub async fn term_counts(&self, vocabulary: &str) -> anyhow::Result<Vec<(Term, i64)>> {
        if !self.reg.is_vocabulary(vocabulary) {
            anyhow::bail!("no vocabulary `{vocabulary}`");
        }
        let types: Vec<&TypeDef> = self
            .reg
            .types()
            .filter(|t| {
                t.fields.iter().any(|f| {
                    f.kind == FieldKind::Terms && f.vocabulary.as_deref() == Some(vocabulary)
                })
            })
            .collect();
        if types.is_empty() {
            return Ok(Vec::new());
        }
        // Type names are validated identifiers (table names); bound too.
        let mut parts = Vec::new();
        for (i, t) in types.iter().enumerate() {
            parts.push(format!(
                "SELECT it.term_id FROM engine_item_terms it JOIN {} c ON c.id = it.item_id \
                 WHERE it.content_type = ${} AND c.status = 'published'",
                t.table(),
                i + 2
            ));
        }
        let sql = format!(
            "SELECT t.id, t.vocabulary, t.slug, t.name, t.version, count(*) AS n \
             FROM engine_terms t JOIN ({}) x ON x.term_id = t.id \
             WHERE t.vocabulary = $1 \
             GROUP BY t.id, t.vocabulary, t.slug, t.name, t.version ORDER BY t.name, t.id",
            parts.join(" UNION ALL ")
        );
        let mut q = engine_db::query(sql).bind(vocabulary);
        for t in &types {
            q.push(t.name.as_str());
        }
        let rows: Vec<(i64, String, String, String, i32, i64)> = q.fetch_all(&self.db).await?;
        Ok(rows
            .into_iter()
            .map(|(id, vocabulary, slug, name, version, n)| {
                (
                    Term {
                        id,
                        vocabulary,
                        slug,
                        name,
                        version,
                    },
                    n,
                )
            })
            .collect())
    }

    /// Published items of the same type sharing the most terms with item
    /// `id` (then newest first), at most `limit`.
    pub async fn related(&self, type_name: &str, id: i64, limit: i64) -> anyhow::Result<Vec<Item>> {
        let t = self.reg.require(type_name)?;
        let limit = limit.clamp(1, 50);
        imp::related(&self.db, t, id, limit).await
    }

    pub async fn term(&self, vocabulary: &str, key: &Key) -> anyhow::Result<Option<Term>> {
        Ok(self
            .terms(vocabulary)
            .await?
            .into_iter()
            .find(|t| match key {
                Key::Id(i) => t.id == *i,
                Key::Slug(s) => &t.slug == s,
            }))
    }
}

/// The condition that the item of row `alias` is, or is not, archived.
/// The type's name is a checked identifier (`types::valid_name`).
pub(crate) fn archived_sql(t: &TypeDef, alias: &str, yes: bool) -> String {
    format!(
        "{}EXISTS (SELECT 1 FROM engine_archived_items ar \
         WHERE ar.item_type = '{}' AND ar.item_id = {alias}.id)",
        if yes { "" } else { "NOT " },
        t.name
    )
}

mod imp {
    use std::collections::{HashMap, HashSet};

    use super::*;
    use crate::sql;
    use anyhow::{Context, Result, bail};
    use engine_db::{Arg, Exec, Row, Timestamp, Tx, query};

    fn select_list(t: &TypeDef) -> String {
        let mut cols = vec![
            "id".to_string(),
            "slug".into(),
            "status".into(),
            "version".into(),
            "created_at".into(),
            "updated_at".into(),
            "published_at".into(),
        ];
        for f in t.columns() {
            if f.kind == FieldKind::Date {
                cols.push(format!("\"{0}\"::text AS \"{0}\"", f.name));
            } else {
                cols.push(format!("\"{}\"", f.name));
            }
        }
        if t.translatable {
            // The item's language and group, and its translations read in
            // the same statement (an item's page names them for
            // `hreflang`): no second round trip.
            let table = t.table();
            cols.push("locale".into());
            cols.push("translation_group".into());
            cols.push("source_version".into());
            cols.push(format!(
                "(SELECT json_agg(json_build_array(o.id, o.locale, o.slug, o.status, o.version, \
                 o.updated_at) ORDER BY o.locale) FROM {table} o \
                 WHERE o.translation_group = {table}.translation_group AND o.id <> {table}.id) \
                 AS \"__translations\""
            ));
        }
        cols.join(", ")
    }

    /// An item's translations from its `__translations` column.
    fn translations_from(row: &Row) -> Result<Vec<Translation>> {
        type T = (i64, String, String, String, i32, String);
        let list = row
            .get::<Option<sqlx::types::Json<Vec<T>>>>("__translations")?
            .map(|j| j.0)
            .unwrap_or_default();
        Ok(list
            .into_iter()
            .filter_map(|(id, locale, slug, status, version, updated)| {
                Some(Translation {
                    id,
                    locale,
                    slug,
                    status: Status::parse(&status)?,
                    version,
                    updated_at: engine_db::Timestamp::parse(&updated).map_or(updated, |t| t.iso()),
                })
            })
            .collect())
    }

    fn row_to_item(t: &TypeDef, row: &Row) -> Result<Item> {
        let mut fields = Map::new();
        for f in t.columns() {
            let n = f.name.as_str();
            let v = match f.kind {
                FieldKind::Integer | FieldKind::Relation | FieldKind::Media => {
                    row.get::<Option<i64>>(n)?.map(Json::from)
                }
                FieldKind::Boolean => row.get::<Option<bool>>(n)?.map(Json::Bool),
                FieldKind::Blocks => row.get::<Option<sqlx::types::Json<Json>>>(n)?.map(|j| j.0),
                _ => row.get::<Option<String>>(n)?.map(Json::String),
            };
            fields.insert(f.name.clone(), v.unwrap_or(Json::Null));
        }
        let status: String = row.get("status")?;
        let (locale, group, source_version, translations) = if t.translatable {
            (
                Some(row.get::<String>("locale")?),
                Some(row.get::<i64>("translation_group")?),
                row.get::<Option<i32>>("source_version")?,
                translations_from(row)?,
            )
        } else {
            (None, None, None, Vec::new())
        };
        Ok(Item {
            content_type: t.name.clone(),
            id: row.get("id")?,
            slug: row.get("slug")?,
            status: Status::parse(&status).context("bad status in database")?,
            version: row.get("version")?,
            created_at: row.get::<Timestamp>("created_at")?.iso(),
            updated_at: row.get::<Timestamp>("updated_at")?.iso(),
            published_at: row
                .get::<Option<Timestamp>>("published_at")?
                .map(|t| t.iso()),
            fields,
            locale,
            group,
            source_version,
            translations,
        })
    }

    #[derive(sqlx::FromRow)]
    struct TermRow {
        item_id: i64,
        id: i64,
        vocabulary: String,
        slug: String,
        name: String,
    }

    /// Fill `terms` fields of `items`.
    async fn attach_terms(ex: impl Exec, t: &TypeDef, items: &mut [Item]) -> Result<()> {
        let term_fields: Vec<&FieldDef> = t
            .fields
            .iter()
            .filter(|f| f.kind == FieldKind::Terms)
            .collect();
        if term_fields.is_empty() || items.is_empty() {
            return Ok(());
        }
        let ids: Vec<i64> = items.iter().map(|i| i.id).collect();
        let rows: Vec<TermRow> = sql::ITEM_TERMS
            .bind(&t.name)
            .bind(ids)
            .fetch_all(ex)
            .await?;
        // Grouped once: a list of 1000 items has thousands of term rows.
        let mut by_item: std::collections::HashMap<i64, Vec<&TermRow>> =
            std::collections::HashMap::new();
        for r in &rows {
            by_item.entry(r.item_id).or_default().push(r);
        }
        for item in items.iter_mut() {
            let mine = by_item.get(&item.id).map(Vec::as_slice).unwrap_or(&[]);
            for f in &term_fields {
                let vocab = f.vocabulary.as_deref().unwrap_or("");
                let list: Vec<Json> = mine
                    .iter()
                    .filter(|r| r.vocabulary == vocab)
                    .map(|r| serde_json::json!({ "id": r.id, "slug": r.slug, "name": r.name }))
                    .collect();
                item.fields.insert(f.name.clone(), Json::Array(list));
            }
        }
        Ok(())
    }

    fn order_sql(t: &TypeDef, order: &str) -> Result<String> {
        Ok(match order {
            "" | "newest" => "COALESCE(published_at, created_at) DESC, id DESC".into(),
            "oldest" => "COALESCE(published_at, created_at) ASC, id ASC".into(),
            "updated" => "updated_at DESC, id DESC".into(),
            "title" => match &t.title_field {
                Some(f) => format!("\"{f}\" ASC NULLS LAST, id ASC"),
                None => "slug ASC".into(),
            },
            "slug" => "slug ASC".into(),
            other => {
                let (name, desc) = match other.strip_prefix('-') {
                    Some(n) => (n, true),
                    None => (other, false),
                };
                match t.field(name) {
                    Some(f) if f.kind.has_column() && f.kind != FieldKind::Blocks => {
                        if desc {
                            format!("\"{name}\" DESC NULLS LAST, id DESC")
                        } else {
                            format!("\"{name}\" ASC NULLS LAST, id ASC")
                        }
                    }
                    _ => bail!(
                        "cannot order `{}` by `{other}`: use newest, oldest, updated, title, \
                         slug, or a field name (prefix `-` for descending)",
                        t.name
                    ),
                }
            }
        })
    }

    /// `WHERE` conditions of a list query, with their text parameters.
    fn filter(t: &TypeDef, q: &ListQuery) -> Result<(String, Vec<String>)> {
        let mut sql = String::from(" WHERE 1 = 1");
        let mut binds: Vec<String> = Vec::new();
        let param = |binds: &mut Vec<String>, v: String| {
            binds.push(v);
            format!("${}", binds.len())
        };
        if t.translatable
            && let Some(l) = &q.locale
        {
            let p = param(&mut binds, l.clone());
            sql.push_str(&format!(" AND locale = {p}"));
        }
        if let Some(s) = q.status {
            // A literal, not a parameter: one of two fixed words from an
            // enum, and a literal lets Postgres use the partial
            // `..._published_newest` index in a cached (generic) plan too.
            let lit = match s {
                Status::Draft => "'draft'",
                Status::Published => "'published'",
            };
            sql.push_str(&format!(" AND status = {lit}"));
        }
        match q.archived {
            // Archived items are drafts: the public lists ask nothing more.
            Archived::No if q.status == Some(Status::Published) => {}
            Archived::Any => {}
            a => {
                sql.push_str(" AND ");
                sql.push_str(&archived_sql(t, &t.table(), a == Archived::Only));
            }
        }
        if let Some(term) = &q.term {
            let term_fields: Vec<&FieldDef> = t
                .fields
                .iter()
                .filter(|f| f.kind == FieldKind::Terms)
                .collect();
            let (vocab, slug) = match term.split_once('/') {
                Some((v, s)) => (v.to_string(), s.to_string()),
                None => match term_fields.as_slice() {
                    [f] => (f.vocabulary.clone().unwrap_or_default(), term.clone()),
                    [] => bail!("`{}` has no terms field to filter by", t.name),
                    _ => bail!(
                        "`{}` has several terms fields; write the term as \
                         `<vocabulary>/<slug>`",
                        t.name
                    ),
                },
            };
            let a = param(&mut binds, t.name.clone());
            let b = param(&mut binds, vocab);
            let c = param(&mut binds, slug);
            sql.push_str(&format!(
                " AND id IN (SELECT it.item_id FROM engine_item_terms it JOIN engine_terms tt \
                 ON tt.id = it.term_id WHERE it.content_type = {a} AND tt.vocabulary = {b} \
                 AND tt.slug = {c})"
            ));
        }
        if let Some(text) = q.search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let pattern = format!(
                "%{}%",
                text.to_lowercase()
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            );
            let p = param(&mut binds, pattern);
            // The pattern is lower-cased and escaped; slugs are lower-case
            // already.
            match &t.title_field {
                Some(f) => sql.push_str(&format!(
                    " AND (lower(\"{f}\") LIKE {p} ESCAPE '\\' OR slug LIKE {p} ESCAPE '\\')"
                )),
                None => sql.push_str(&format!(" AND slug LIKE {p} ESCAPE '\\'")),
            }
        }
        for ff in &q.filters {
            let Some(f) = t.field(&ff.field).filter(|f| {
                f.kind.has_column() && !matches!(f.kind, FieldKind::Blocks | FieldKind::Terms)
            }) else {
                bail!("`{}` has no field `{}` to filter by", t.name, ff.field);
            };
            let name = &f.name;
            let v = ff.value.trim().to_string();
            match f.kind {
                FieldKind::Text | FieldKind::Markdown | FieldKind::Url => {
                    let pattern = format!(
                        "%{}%",
                        v.to_lowercase()
                            .replace('\\', "\\\\")
                            .replace('%', "\\%")
                            .replace('_', "\\_")
                    );
                    let p = param(&mut binds, pattern);
                    sql.push_str(&format!(" AND lower(\"{name}\") LIKE {p} ESCAPE '\\'"));
                }
                FieldKind::Integer | FieldKind::Relation | FieldKind::Media => {
                    let n: i64 = v
                        .trim_start_matches('#')
                        .parse()
                        .map_err(|_| anyhow::anyhow!("`{name}` is filtered by a number"))?;
                    let p = param(&mut binds, n.to_string());
                    sql.push_str(&format!(" AND \"{name}\" = {p}::bigint"));
                }
                FieldKind::Boolean => {
                    let b = match v.to_ascii_lowercase().as_str() {
                        "true" | "yes" | "1" | "on" => "true",
                        "false" | "no" | "0" | "off" => "false",
                        _ => bail!("`{name}` is filtered by true or false"),
                    };
                    sql.push_str(&format!(" AND \"{name}\" IS {b}"));
                }
                FieldKind::Date => {
                    if !crate::value::valid_date(&v) {
                        bail!("`{name}` is filtered by a date like 2026-11-20");
                    }
                    let p = param(&mut binds, v);
                    sql.push_str(&format!(" AND \"{name}\" = {p}::date"));
                }
                _ => {
                    let p = param(&mut binds, v);
                    sql.push_str(&format!(" AND \"{name}\" = {p}"));
                }
            }
        }
        if let Some(author) = q.author.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
            let a = param(&mut binds, t.name.clone());
            let b = param(&mut binds, author.to_string());
            // The first revision names who created the item (one index
            // lookup per row checked: (content_type, item_id, version)).
            sql.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM engine_revisions r WHERE r.content_type = {a} \
                 AND r.item_id = {}.id AND r.version = 1 AND r.author = {b})",
                t.table()
            ));
        }
        if let Some(ids) = &q.ids {
            let list = format!(
                "{{{}}}",
                ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
            );
            let p = param(&mut binds, list);
            sql.push_str(&format!(" AND id = ANY({p}::bigint[])"));
        }
        if let Some(g) = &q.granted {
            let action = match g.action {
                "view" | "edit" | "publish" | "delete" => g.action,
                other => bail!("no object grant action `{other}`"),
            };
            let a = param(&mut binds, t.name.clone());
            let u = param(&mut binds, g.user_id.to_string());
            // Role names are `[a-z][a-z0-9_]*` (checked when made), so the
            // array literal needs no quoting.
            let roles: Vec<&str> = g
                .roles
                .iter()
                .map(String::as_str)
                .filter(|r| {
                    r.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                })
                .collect();
            let r = param(&mut binds, format!("{{{}}}", roles.join(",")));
            let within = match &g.within {
                Some(w) => format!(
                    " OR ({})",
                    crate::scope::condition(w, t, |v| param(&mut binds, v))
                ),
                None => String::new(),
            };
            sql.push_str(&format!(
                " AND (id IN (SELECT g.item_id FROM engine_object_grants g \
                 WHERE g.content_type = {a} AND g.can_{action} \
                 AND (g.user_id = {u}::bigint OR g.role = ANY({r}::text[]))){within})"
            ));
        }
        Ok((sql, binds))
    }

    pub async fn count(db: &engine_db::Db, t: &TypeDef, q: &ListQuery) -> Result<i64> {
        let (filter, binds) = filter(t, q)?;
        let sql = format!("SELECT count(*) FROM {}{filter}", t.table());
        let mut query = query(sql);
        for b in binds {
            query.push(b);
        }
        Ok(query.scalar(db).await?)
    }

    pub async fn list(db: &engine_db::Db, t: &TypeDef, q: &ListQuery) -> Result<Vec<Item>> {
        let (filter, binds) = filter(t, q)?;
        let (lim, off) = (binds.len() + 1, binds.len() + 2);
        let sql = format!(
            "SELECT {} FROM {}{filter} ORDER BY {} LIMIT ${lim} OFFSET ${off}",
            select_list(t),
            t.table(),
            order_sql(t, &q.order)?
        );
        let mut query = query(sql);
        for b in binds {
            query.push(b);
        }
        query.push(q.limit.unwrap_or(i64::MAX).max(0));
        query.push(q.offset.max(0));
        let mut conn = db.acquire().await?;
        let rows = query.rows(&mut conn).await?;
        let mut items = rows
            .iter()
            .map(|r| row_to_item(t, r))
            .collect::<Result<Vec<_>>>()?;
        attach_terms(&mut conn, t, &mut items).await?;
        Ok(items)
    }

    /// One item, with its terms. `E` is a held connection or a transaction
    /// (both are needed: the row, then its terms).
    pub async fn fetch<E>(ex: &mut E, t: &TypeDef, key: &Key, lock: bool) -> Result<Option<Item>>
    where
        for<'a> &'a mut E: Exec,
    {
        let col = match key {
            Key::Id(_) => "id",
            Key::Slug(_) => "slug",
        };
        let terms = terms_column(t);
        // A translatable type's slug is unique per language: by slug alone,
        // the default language's item first.
        let pick = match key {
            Key::Slug(_) if t.translatable => " ORDER BY (locale = $2) DESC, id LIMIT 1",
            _ => "",
        };
        let sql = format!(
            "SELECT {}{} FROM {table} WHERE {col} = $1{pick}{}",
            select_list(t),
            terms.as_deref().unwrap_or(""),
            if lock {
                format!(" FOR UPDATE OF {}", t.table())
            } else {
                String::new()
            },
            table = t.table()
        );
        let q = match key {
            Key::Id(i) => query(sql).bind(*i),
            Key::Slug(s) if t.translatable => query(sql).bind(s.as_str()).bind(default_locale(t)),
            Key::Slug(s) => query(sql).bind(s.as_str()),
        };
        let Some(row) = q.row_opt(&mut *ex).await? else {
            return Ok(None);
        };
        let mut item = row_to_item(t, &row)?;
        if terms.is_some() {
            terms_from_row(t, &row, &mut item)?;
        } else {
            attach_terms(&mut *ex, t, std::slice::from_mut(&mut item)).await?;
        }
        Ok(Some(item))
    }

    /// One item of a translatable type by its slug in `locale`.
    pub async fn fetch_in<E>(
        ex: &mut E,
        t: &TypeDef,
        slug: &str,
        locale: &str,
    ) -> Result<Option<Item>>
    where
        for<'a> &'a mut E: Exec,
    {
        let terms = terms_column(t);
        let sql = format!(
            "SELECT {}{} FROM {table} WHERE slug = $1 AND locale = $2",
            select_list(t),
            terms.as_deref().unwrap_or(""),
            table = t.table()
        );
        let Some(row) = query(sql).bind(slug).bind(locale).row_opt(&mut *ex).await? else {
            return Ok(None);
        };
        let mut item = row_to_item(t, &row)?;
        if terms.is_some() {
            terms_from_row(t, &row, &mut item)?;
        } else {
            attach_terms(&mut *ex, t, std::slice::from_mut(&mut item)).await?;
        }
        Ok(Some(item))
    }

    /// An item's terms as one more column of its own row (a JSON array of
    /// `[id, vocabulary, slug, name]`, in [`sql::ITEM_TERMS`]'s order), so
    /// reading an item is one statement, not two. `None` for a type without
    /// `terms` fields.
    fn terms_column(t: &TypeDef) -> Option<String> {
        if !t.fields.iter().any(|f| f.kind == FieldKind::Terms) {
            return None;
        }
        // Type names are checked identifiers (`types::valid_name`).
        Some(format!(
            ", (SELECT json_agg(json_build_array(t.id, t.vocabulary, t.slug, t.name)
                    ORDER BY t.name, t.id)
                FROM engine_item_terms it JOIN engine_terms t ON t.id = it.term_id
                WHERE it.content_type = '{name}' AND it.item_id = {table}.id) AS \"__terms\"",
            name = t.name,
            table = t.table()
        ))
    }

    /// Fill `terms` fields from [`terms_column`], as [`attach_terms`] does.
    fn terms_from_row(t: &TypeDef, row: &Row, item: &mut Item) -> Result<()> {
        let list = row
            .get::<Option<sqlx::types::Json<Vec<(i64, String, String, String)>>>>("__terms")?
            .map(|j| j.0)
            .unwrap_or_default();
        for f in t.fields.iter().filter(|f| f.kind == FieldKind::Terms) {
            let vocab = f.vocabulary.as_deref().unwrap_or("");
            let terms: Vec<Json> = list
                .iter()
                .filter(|(_, v, _, _)| v == vocab)
                .map(|(id, _, slug, name)| serde_json::json!({ "id": id, "slug": slug, "name": name }))
                .collect();
            item.fields.insert(f.name.clone(), Json::Array(terms));
        }
        Ok(())
    }

    /// Published items sharing the most terms with item `id` (ties: newest
    /// id first): of the first `limit * 4` candidates of any status, the
    /// published ones up to `limit`, with their terms. Two statements
    /// whatever the limit (it was two plus two per item read): the
    /// candidates are ranked by indexed lookups in `engine_item_terms` and
    /// only those few rows are joined to the content table.
    pub async fn related(
        db: &engine_db::Db,
        t: &TypeDef,
        id: i64,
        limit: i64,
    ) -> Result<Vec<Item>> {
        let table = t.table();
        let terms = terms_column(t);
        let sql = format!(
            "SELECT {cols}{terms} FROM (
                SELECT item_id, count(*) AS shared FROM engine_item_terms
                WHERE content_type = $1 AND item_id <> $2 AND term_id IN (
                    SELECT term_id FROM engine_item_terms WHERE content_type = $1 AND item_id = $2)
                GROUP BY item_id ORDER BY shared DESC, item_id DESC LIMIT $3
             ) r JOIN {table} ON {table}.id = r.item_id
             WHERE {table}.status = 'published'
             ORDER BY r.shared DESC, r.item_id DESC LIMIT $4",
            cols = select_list(t),
            terms = terms.as_deref().unwrap_or(""),
        );
        let mut conn = db.acquire().await?;
        let rows = query(sql)
            .bind(t.name.as_str())
            .bind(id)
            .bind(limit * 4)
            .bind(limit)
            .rows(&mut conn)
            .await?;
        let mut items = Vec::with_capacity(rows.len());
        for r in &rows {
            let mut item = row_to_item(t, r)?;
            if terms.is_some() {
                terms_from_row(t, r, &mut item)?;
            }
            items.push(item);
        }
        if terms.is_none() {
            attach_terms(&mut conn, t, &mut items).await?;
        }
        Ok(items)
    }

    /// The SQL placeholder for a field value: `date` columns are cast from
    /// the bound text.
    fn placeholder(kind: FieldKind, n: usize) -> String {
        if kind == FieldKind::Date {
            format!("${n}::date")
        } else {
            format!("${n}")
        }
    }

    /// Column assignments for validated values (relations resolved here).
    async fn column_values(
        tx: &mut Tx,
        reg: &Registry,
        v: &Validated,
    ) -> Result<Vec<(String, FieldKind, Arg)>, SaveError> {
        let mut out = Vec::new();
        let mut errs = ValidationErrors::default();
        for (f, val) in &v.values {
            if !f.kind.has_column() {
                continue;
            }
            let b = match (f.kind, val) {
                (FieldKind::Integer | FieldKind::Media, Value::Int(i)) => Arg::I64(Some(*i)),
                (FieldKind::Integer | FieldKind::Relation | FieldKind::Media, Value::Null) => {
                    Arg::I64(None)
                }
                (FieldKind::Boolean, Value::Bool(b)) => Arg::Bool(Some(*b)),
                (FieldKind::Boolean, Value::Null) => Arg::Bool(None),
                (FieldKind::Blocks, Value::Blocks(j)) => Arg::Json(Some(j.clone())),
                (FieldKind::Blocks, Value::Null) => Arg::Json(None),
                (FieldKind::Relation, Value::Relation(r)) => {
                    let to = reg.require(f.to.as_deref().unwrap_or(""))?;
                    let q = match r {
                        RelRef::Id(i) => {
                            query(format!("SELECT id FROM {} WHERE id = $1", to.table())).bind(*i)
                        }
                        RelRef::Slug(s) => {
                            query(format!("SELECT id FROM {} WHERE slug = $1", to.table()))
                                .bind(s.as_str())
                        }
                    };
                    match q.scalar_opt::<i64>(&mut *tx).await? {
                        Some(id) => Arg::I64(Some(id)),
                        None => {
                            let shown = match r {
                                RelRef::Id(i) => format!("#{i}"),
                                RelRef::Slug(s) => format!("`{s}`"),
                            };
                            errs.push(&f.name, format!("refers to no {} {shown}", to.name));
                            continue;
                        }
                    }
                }
                (_, Value::Text(s) | Value::Date(s)) => Arg::Text(Some(s.clone())),
                (_, Value::Null) => Arg::Text(None),
                (k, other) => {
                    return Err(SaveError::Other(anyhow::anyhow!(
                        "internal: {} value {other:?} for a {} field",
                        f.name,
                        k.as_str()
                    )));
                }
            };
            out.push((f.name.clone(), f.kind, b));
        }
        if !errs.is_empty() {
            return Err(errs.into());
        }
        Ok(out)
    }

    /// Slugs in use like `base` (in `locale`, for a translatable type).
    async fn taken_slugs(
        tx: &mut Tx,
        t: &TypeDef,
        base: &str,
        locale: Option<&str>,
    ) -> Result<Vec<String>> {
        if let (true, Some(l)) = (t.translatable, locale) {
            let sql = format!(
                "SELECT slug FROM {} WHERE (slug = $1 OR slug LIKE $2) AND locale = $3",
                t.table()
            );
            return Ok(query(sql)
                .bind(base)
                .bind(format!("{base}-%"))
                .bind(l)
                .scalars(&mut *tx)
                .await?);
        }
        let sql = format!(
            "SELECT slug FROM {} WHERE slug = $1 OR slug LIKE $2",
            t.table()
        );
        Ok(query(sql)
            .bind(base)
            .bind(format!("{base}-%"))
            .scalars(&mut *tx)
            .await?)
    }

    /// The site's default language.
    fn default_locale(t: &TypeDef) -> &str {
        &t.default_locale
    }

    async fn set_terms(
        tx: &mut Tx,
        t: &TypeDef,
        item_id: i64,
        vocab: &str,
        names: &[String],
    ) -> Result<()> {
        sql::CLEAR_ITEM_TERMS
            .bind(&t.name)
            .bind(item_id)
            .bind(vocab)
            .execute(&mut *tx)
            .await?;
        for name in names {
            let s = slug::slugify(name).context("term without letters or digits")?;
            sql::INSERT_TERM
                .bind(vocab)
                .bind(&s)
                .bind(name)
                .execute(&mut *tx)
                .await?;
            let term_id: i64 = sql::TERM_ID.bind(vocab).bind(&s).scalar(&mut *tx).await?;
            sql::INSERT_ITEM_TERM
                .bind(&t.name)
                .bind(item_id)
                .bind(term_id)
                .execute(&mut *tx)
                .await?;
        }
        Ok(())
    }

    async fn write_terms(tx: &mut Tx, t: &TypeDef, id: i64, v: &Validated) -> Result<()> {
        for (f, val) in &v.values {
            if let (FieldKind::Terms, Value::Terms(names)) = (f.kind, val) {
                set_terms(tx, t, id, f.vocabulary.as_deref().unwrap_or(""), names).await?;
            }
        }
        Ok(())
    }

    async fn revision(
        tx: &mut Tx,
        item: &Item,
        version: i32,
        op: &str,
        actor: &Actor,
    ) -> Result<()> {
        let data = serde_json::to_value(item)?;
        sql::INSERT_REVISION
            .bind(&item.content_type)
            .bind(item.id)
            .bind(version)
            .bind(op)
            .bind(data)
            .bind(actor.author())
            .execute(&mut *tx)
            .await?;
        Ok(())
    }

    /// A revision's `(op, data)`, read in `tx`.
    pub async fn revision_in(
        tx: &mut Tx,
        type_name: &str,
        id: i64,
        version: i32,
    ) -> Result<Option<(String, Json)>> {
        let row: Option<(String, sqlx::types::Json<Json>)> = sql::REVISION_DATA
            .bind(type_name)
            .bind(id)
            .bind(version)
            .fetch_optional(&mut *tx)
            .await?;
        Ok(row.map(|(op, d)| (op, d.0)))
    }

    /// Which item an update is for, and the audit note.
    pub struct Target {
        pub id: i64,
        pub expected: i32,
        pub note: Option<String>,
        /// The save publishes a staged draft, so an embargo holds it even
        /// though the item is published already.
        pub staged: bool,
    }

    /// An item as hooks, checks, the audit log and webhooks see it: its
    /// fields as save input (terms as names), its slug and status.
    fn as_record(t: &TypeDef, item: &Item) -> Map<String, Json> {
        let mut m: Map<String, Json> = item.input_fields(t).into_iter().collect();
        m.insert("slug".into(), Json::String(item.slug.clone()));
        m.insert("status".into(), Json::String(item.status.as_str().into()));
        if let Some(l) = &item.locale {
            m.insert("locale".into(), Json::String(l.clone()));
        }
        m
    }

    /// The record a save will write: `before` (if any) with the validated
    /// changes over it.
    fn prospective(
        before: Option<&Map<String, Json>>,
        ch: &Changes,
        v: &Validated,
    ) -> Map<String, Json> {
        let mut m = before.cloned().unwrap_or_default();
        for (f, val) in &v.values {
            m.insert(f.name.clone(), value::to_json(val));
        }
        if let Some(sl) = &ch.slug {
            m.insert("slug".into(), Json::String(sl.clone()));
        }
        if let Some(st) = ch.status {
            m.insert("status".into(), Json::String(st.as_str().into()));
        } else if before.is_none() {
            m.insert("status".into(), Json::String("draft".into()));
        }
        m
    }

    /// Run the before hooks of `action` (only when some are registered):
    /// values a hook set are validated again with their field's rules and
    /// become part of the change (`slug` and `status` too).
    #[allow(clippy::too_many_arguments)]
    async fn before_hooks(
        life: &engine_lifecycle::Lifecycle,
        reg: &Registry,
        t: &TypeDef,
        action: Action,
        id: Option<i64>,
        actor: &Actor,
        before: Option<&Map<String, Json>>,
        tx: Tx,
        ch: &mut Changes,
        v: &mut Validated,
    ) -> Result<Tx, SaveError> {
        let values = prospective(before, ch, v);
        let change = engine_lifecycle::Change::new(
            action,
            &t.name,
            id,
            actor.clone(),
            before.cloned(),
            values,
            tx,
        );
        let (tx, values, set) = life.run_before(change).await?.into_parts();
        let mut errs = ValidationErrors::default();
        for name in set {
            let val = values.get(&name).cloned().unwrap_or(Json::Null);
            match name.as_str() {
                "slug" => match val.as_str() {
                    Some(sl) if slug::is_valid(sl) => ch.slug = Some(sl.to_string()),
                    _ => errs.push(
                        "slug",
                        "must be lowercase letters and digits in words joined by `-`",
                    ),
                },
                "status" => match val.as_str().and_then(Status::parse) {
                    Some(st) => ch.status = Some(st),
                    None => errs.push("status", "must be draft or published"),
                },
                _ => match t.field(&name) {
                    None => errs.push(&name, format!("is not a field of `{}`", t.name)),
                    Some(f) => match value::validate(reg, f, &val) {
                        Ok(parsed) => {
                            ch.fields.retain(|(n, _)| n != &name);
                            ch.fields.push((name.clone(), val));
                            v.values.retain(|(fd, _)| fd.name != name);
                            v.values.push((f.clone(), parsed));
                        }
                        Err(m) => errs.push(&name, m),
                    },
                },
            }
        }
        if !errs.is_empty() {
            return Err(errs.into());
        }
        Ok(tx)
    }

    /// Checks of the record as a whole: `[[checks]]`, `unique`, the app's
    /// validators.
    #[allow(clippy::too_many_arguments)]
    async fn record_checks(
        tx: &mut Tx,
        life: &engine_lifecycle::Lifecycle,
        t: &TypeDef,
        action: Action,
        id: Option<i64>,
        before: Option<&Map<String, Json>>,
        record: &Map<String, Json>,
        v: &Validated,
    ) -> Result<(), SaveError> {
        let mut errs = engine_lifecycle::FieldErrors::default();
        for c in &t.checks {
            if let Some(m) = c.run(record) {
                errs.push(&c.field, m);
            }
        }
        for (f, val) in &v.values {
            if !f.unique {
                continue;
            }
            let arg = match val {
                Value::Null => continue,
                Value::Int(i) => engine_db::Arg::I64(Some(*i)),
                Value::Text(s) | Value::Date(s) => engine_db::Arg::Text(Some(s.clone())),
                _ => continue,
            };
            let sql = format!(
                "SELECT EXISTS (SELECT 1 FROM {} WHERE \"{}\" = {} AND id IS DISTINCT FROM $2)",
                t.table(),
                f.name,
                placeholder(f.kind, 1)
            );
            let taken: bool = query(sql).bind(arg).bind(id).scalar(&mut *tx).await?;
            if taken {
                errs.push(&f.name, format!("is already used by another {}", t.name));
            }
        }
        life.run_validators(
            &engine_lifecycle::Record {
                action,
                object_type: &t.name,
                values: record,
                before,
            },
            &mut errs,
        );
        if errs.is_empty() {
            Ok(())
        } else {
            Err(SaveError::Invalid(errs.into()))
        }
    }

    /// The fields never shown in the log or sent out.
    fn sensitive(t: &TypeDef) -> Vec<String> {
        t.fields
            .iter()
            .filter(|f| f.sensitive)
            .map(|f| f.name.clone())
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn event(
        t: &TypeDef,
        item: &Item,
        action: Action,
        actor: &Actor,
        before: Option<Map<String, Json>>,
        after: Option<Map<String, Json>>,
        note: Option<String>,
    ) -> engine_lifecycle::Event {
        let id = item.id;
        engine_lifecycle::Event {
            locale: item.locale.clone(),
            group: item.group.map(|g| g.to_string()),
            id: engine_lifecycle::random_hex(16),
            source: "content",
            object_type: t.name.clone(),
            object_id: id.to_string(),
            action,
            actor: actor.clone(),
            before,
            after,
            note,
            sensitive: sensitive(t),
        }
    }

    /// The audit row and the sinks, in the save's transaction.
    async fn record_event(
        tx: &mut Tx,
        life: &engine_lifecycle::Lifecycle,
        ev: &engine_lifecycle::Event,
    ) -> Result<()> {
        engine_lifecycle::audit::write(tx, ev).await?;
        life.run_sinks(tx, ev).await?;
        Ok(())
    }

    /// A unique index's refusal as the field's error (two saves at once).
    fn unique_refusal(e: sqlx::Error, t: &TypeDef) -> SaveError {
        if let sqlx::Error::Database(d) = &e
            && d.code().as_deref() == Some("23505")
            && let Some(f) = d.constraint().and_then(|c| {
                t.fields
                    .iter()
                    .find(|f| c == format!("{}_{}_unique", t.table(), f.name))
            })
        {
            let mut errs = ValidationErrors::default();
            errs.push(&f.name, format!("is already used by another {}", t.name));
            return errs.into();
        }
        e.into()
    }

    pub async fn create(
        db: &engine_db::Db,
        reg: &Registry,
        t: &TypeDef,
        ch: &Changes,
        v: Validated,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        admit_data()?;
        let life = engine_lifecycle::of(db);
        let tx = db.begin().await?;
        let (tx, item, ev) = create_in(tx, life, reg, t, ch, v, actor).await?;
        tx.commit().await?;
        life.run_after(db, ev).await;
        Ok(item)
    }

    /// [`create`] in the caller's transaction, which it hands back with the
    /// item and its event (for the after-hooks, once committed). On an
    /// error the transaction is dropped: nothing of it is kept.
    pub async fn create_in(
        mut tx: Tx,
        life: &engine_lifecycle::Lifecycle,
        reg: &Registry,
        t: &TypeDef,
        ch: &Changes,
        mut v: Validated,
        actor: &Actor,
    ) -> Result<(Tx, Item, engine_lifecycle::Event), SaveError> {
        // Only cloned when a hook may change it.
        let mut owned;
        let ch = if life.has_before(&t.name, Action::Create) {
            owned = ch.clone();
            tx = before_hooks(
                life,
                reg,
                t,
                Action::Create,
                None,
                actor,
                None,
                tx,
                &mut owned,
                &mut v,
            )
            .await?;
            &owned
        } else {
            ch
        };
        let record = prospective(None, ch, &v);
        record_checks(&mut tx, life, t, Action::Create, None, None, &record, &v).await?;
        let cols = column_values(&mut tx, reg, &v).await?;

        // A translatable item's language and group.
        let locale = t.translatable.then(|| {
            ch.locale
                .clone()
                .unwrap_or_else(|| t.default_locale.clone())
        });
        let group: Option<i64> = match (t.translatable, ch.group) {
            (false, _) => None,
            (true, Some(g)) => {
                let sql = format!(
                    "SELECT EXISTS (SELECT 1 FROM {} WHERE translation_group = $1) AS e, \
                     EXISTS (SELECT 1 FROM {} WHERE translation_group = $1 AND locale = $2) AS t",
                    t.table(),
                    t.table()
                );
                let row = query(sql)
                    .bind(g)
                    .bind(locale.as_deref().unwrap_or(""))
                    .row_opt(&mut tx)
                    .await?
                    .context("no answer")?;
                let (exists, taken): (bool, bool) = (row.get("e")?, row.get("t")?);
                let mut e = ValidationErrors::default();
                if !exists {
                    e.push("group", format!("no {} has translation group {g}", t.name));
                } else if taken {
                    e.push(
                        "locale",
                        format!(
                            "this {} already has a translation in `{}`",
                            t.name,
                            locale.as_deref().unwrap_or("")
                        ),
                    );
                }
                if !e.is_empty() {
                    return Err(e.into());
                }
                Some(g)
            }
            // A group of its own: the new item's id, taken before the row.
            (true, None) => Some(
                query(format!(
                    "SELECT nextval(pg_get_serial_sequence('{}', 'id'))",
                    t.table()
                ))
                .scalar(&mut tx)
                .await?,
            ),
        };
        if t.singleton {
            let n: i64 = match &locale {
                Some(l) => {
                    query(format!(
                        "SELECT count(*) FROM {} WHERE locale = $1",
                        t.table()
                    ))
                    .bind(l.as_str())
                    .scalar(&mut tx)
                    .await?
                }
                None => {
                    query(format!("SELECT count(*) FROM {}", t.table()))
                        .scalar(&mut tx)
                        .await?
                }
            };
            if n > 0 {
                return Err(SaveError::Other(anyhow::anyhow!(
                    "`{}` is a singleton and already exists; change it with `set`",
                    t.name
                )));
            }
        }
        let slug = match (&ch.slug, t.singleton) {
            (Some(s), _) => {
                if !taken_slugs(&mut tx, t, s, locale.as_deref())
                    .await?
                    .iter()
                    .any(|x| x == s)
                {
                    s.clone()
                } else {
                    let mut e = ValidationErrors::default();
                    e.push(
                        "slug",
                        format!("`{s}` is already used by another {}", t.name),
                    );
                    return Err(e.into());
                }
            }
            (None, true) => t.name.replace('_', "-"),
            (None, false) => {
                let from = t.slug_from.as_deref().unwrap_or("");
                let text = v
                    .values
                    .iter()
                    .find(|(f, _)| f.name == from)
                    .and_then(|(_, val)| match val {
                        Value::Text(s) => Some(s.as_str()),
                        _ => None,
                    })
                    .unwrap_or("");
                let base = slug::slugify(text).unwrap_or_else(|| t.name.replace('_', "-"));
                slug::unique(
                    &base,
                    &taken_slugs(&mut tx, t, &base, locale.as_deref()).await?,
                )
            }
        };
        let status = ch.status.unwrap_or(Status::Draft);
        let now = Timestamp::now();

        let mut names = vec![
            "slug".to_string(),
            "status".into(),
            "created_at".into(),
            "updated_at".into(),
            "published_at".into(),
        ];
        let mut params = vec![
            "$1".to_string(),
            "$2".into(),
            "$3".into(),
            "$3".into(),
            "CASE WHEN $2 = 'published' THEN $3 END".into(),
        ];
        for (i, (name, kind, _)) in cols.iter().enumerate() {
            names.push(format!("\"{name}\""));
            params.push(placeholder(*kind, i + 4));
        }
        let mut n = cols.len() + 3;
        let mut next = || {
            n += 1;
            format!("${n}")
        };
        let mut extra: Vec<engine_db::Arg> = Vec::new();
        if let (Some(l), Some(g)) = (&locale, group) {
            names.push("locale".into());
            params.push(next());
            extra.push(engine_db::Arg::Text(Some(l.clone())));
            names.push("translation_group".into());
            params.push(next());
            extra.push(engine_db::Arg::I64(Some(g)));
            if ch.group.is_none() {
                // The group is the item's own id (taken above).
                names.push("id".into());
                params.push(next());
                extra.push(engine_db::Arg::I64(Some(g)));
            }
            if let Some(v) = ch.source_version {
                names.push("source_version".into());
                params.push(next());
                extra.push(engine_db::Arg::I32(Some(v)));
            }
        }
        let sql = format!(
            "INSERT INTO {} ({}) VALUES ({}) RETURNING id",
            t.table(),
            names.join(", "),
            params.join(", ")
        );
        let mut q = query(sql).bind(slug).bind(status.as_str()).bind(now);
        for (_, _, b) in cols {
            q.push(b);
        }
        for b in extra {
            q.push(b);
        }
        let id: i64 = q.scalar(&mut tx).await.map_err(|e| unique_refusal(e, t))?;
        write_terms(&mut tx, t, id, &v).await?;
        let item = fetch(&mut tx, t, &Key::Id(id), false)
            .await?
            .context("created item vanished")?;
        if let Some(sc) = &ch.within {
            crate::scope::hold(sc, t, true, covers(sc, t, &item), &item)?;
        }
        revision(&mut tx, &item, item.version, "create", actor).await?;
        let ev = event(
            t,
            &item,
            Action::Create,
            actor,
            None,
            Some(as_record(t, &item)),
            None,
        );
        record_event(&mut tx, life, &ev).await?;
        Ok((tx, item, ev))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update(
        db: &engine_db::Db,
        reg: &Registry,
        t: &TypeDef,
        target: Target,
        ch: &Changes,
        v: Validated,
        actor: &Actor,
    ) -> Result<Item, SaveError> {
        admit_data()?;
        let life = engine_lifecycle::of(db);
        let tx = db.begin().await?;
        let (tx, item, ev) = update_in(tx, life, reg, t, target, ch, v, actor).await?;
        tx.commit().await?;
        life.run_after(db, ev).await;
        Ok(item)
    }

    /// Refuses publishing an item held by an embargo (content/0005_holds)
    /// whose time has not come, by the transaction's clock; removes the
    /// ended holds of one that may be published. Every save that
    /// publishes passes here, whatever asked for it.
    pub(super) async fn embargo_check(tx: &mut Tx, t: &TypeDef, id: i64) -> Result<(), SaveError> {
        let until: Option<Timestamp> = sql::HELD_UNTIL
            .bind(t.name.as_str())
            .bind(id)
            .scalar(&mut *tx)
            .await?;
        if let Some(until) = until {
            let mut e = ValidationErrors::default();
            e.push(
                "status",
                format!(
                    "embargoed until {}: it cannot be published before then",
                    until.iso()
                ),
            );
            return Err(e.into());
        }
        sql::HOLDS_ENDED
            .bind(t.name.as_str())
            .bind(id)
            .execute(&mut *tx)
            .await?;
        Ok(())
    }

    /// Refuses slug `s` for item `id` when another item (of its language)
    /// has it.
    async fn slug_free(
        tx: &mut Tx,
        t: &TypeDef,
        id: i64,
        locale: Option<&str>,
        s: &str,
    ) -> Result<(), SaveError> {
        let other: Option<i64> = match locale {
            Some(l) => {
                let sql = format!(
                    "SELECT id FROM {} WHERE slug = $1 AND id <> $2 AND locale = $3",
                    t.table()
                );
                query(sql).bind(s).bind(id).bind(l).scalar_opt(tx).await?
            }
            None => {
                let sql = format!("SELECT id FROM {} WHERE slug = $1 AND id <> $2", t.table());
                query(sql).bind(s).bind(id).scalar_opt(tx).await?
            }
        };
        if other.is_some() {
            let mut e = ValidationErrors::default();
            e.push(
                "slug",
                format!("`{s}` is already used by another {}", t.name),
            );
            return Err(e.into());
        }
        Ok(())
    }

    #[derive(sqlx::FromRow)]
    struct StagedRow {
        item_id: i64,
        version: i32,
        base_version: i32,
        slug: String,
        fields: sqlx::types::Json<Map<String, Json>>,
        source_version: Option<i32>,
        author: Option<String>,
        created_at: Timestamp,
        updated_at: Timestamp,
    }

    /// The draft staged over `live`, if any.
    pub async fn staged<E>(ex: &mut E, t: &TypeDef, live: &Item) -> Result<Option<Staged>>
    where
        for<'a> &'a mut E: Exec,
    {
        Ok(staged_over(ex, t, std::slice::from_ref(live))
            .await?
            .remove(&live.id))
    }

    /// The drafts staged over `lives`, by item: one query, and one more per
    /// terms field that some draft fills.
    pub async fn staged_over<E>(
        ex: &mut E,
        t: &TypeDef,
        lives: &[Item],
    ) -> Result<HashMap<i64, Staged>>
    where
        for<'a> &'a mut E: Exec,
    {
        let ids: Vec<i64> = lives.iter().map(|i| i.id).collect();
        let rows: Vec<StagedRow> = sql::STAGED
            .bind(t.name.as_str())
            .bind(ids)
            .fetch_all(&mut *ex)
            .await?;
        Ok(staged_from(ex, t, lives, rows).await?.into_iter().collect())
    }

    #[derive(sqlx::FromRow)]
    struct HeldRow {
        #[sqlx(flatten)]
        draft: StagedRow,
        kept_at: Timestamp,
    }

    /// See [`super::Store::held_draft_list`].
    pub async fn held_drafts(
        db: &engine_db::Db,
        t: &TypeDef,
        item: &Item,
        version: Option<i32>,
    ) -> Result<Vec<HeldDraft>> {
        let mut conn = db.acquire().await?;
        let ty = t.name.as_str();
        let rows: Vec<HeldRow> = match version {
            Some(v) => {
                let q = sql::HELD_DRAFT.bind(ty).bind(item.id).bind(v);
                q.fetch_all(&mut conn).await?
            }
            None => {
                let q = sql::HELD_DRAFT_LIST.bind(ty).bind(item.id);
                q.fetch_all(&mut conn).await?
            }
        };
        let (drafts, kept): (Vec<_>, Vec<_>) =
            rows.into_iter().map(|r| (r.draft, r.kept_at)).unzip();
        let drafts = staged_from(&mut conn, t, std::slice::from_ref(item), drafts).await?;
        Ok(drafts
            .into_iter()
            .zip(kept)
            .map(|((_, draft), at)| HeldDraft {
                draft,
                kept_at: at.iso(),
            })
            .collect())
    }

    /// The items that stored drafts make of their live ones (`lives`), in
    /// the order of `rows`.
    async fn staged_from<E>(
        ex: &mut E,
        t: &TypeDef,
        lives: &[Item],
        mut rows: Vec<StagedRow>,
    ) -> Result<Vec<(i64, Staged)>>
    where
        for<'a> &'a mut E: Exec,
    {
        // Terms are stored as names; shown as terms ("id" 0: a new one,
        // made when the draft is published).
        for f in t.fields.iter().filter(|f| f.kind == FieldKind::Terms) {
            let names = |r: &StagedRow| -> Option<Vec<(String, String)>> {
                let mut terms: Vec<(String, String)> = r
                    .fields
                    .0
                    .get(&f.name)?
                    .as_array()?
                    .iter()
                    .filter_map(Json::as_str)
                    .filter_map(|n| Some((slug::slugify(n)?, n.to_string())))
                    .collect();
                terms.sort_by(|a, b| a.1.cmp(&b.1));
                Some(terms)
            };
            let slugs: Vec<String> = rows
                .iter()
                .filter_map(names)
                .flatten()
                .map(|(s, _)| s)
                .collect();
            let known: HashMap<String, (i64, String)> = match slugs.is_empty() {
                true => HashMap::new(),
                false => sql::STAGED_TERMS
                    .bind(f.vocabulary.as_deref().unwrap_or(""))
                    .bind(slugs)
                    .fetch_all::<(String, i64, String)>(&mut *ex)
                    .await?
                    .into_iter()
                    .map(|(s, id, n)| (s, (id, n)))
                    .collect(),
            };
            for r in &mut rows {
                let Some(terms) = names(r) else { continue };
                let v = terms
                    .into_iter()
                    .map(|(s, n)| match known.get(&s) {
                        Some((id, n)) => serde_json::json!({"id": id, "slug": s, "name": n}),
                        None => serde_json::json!({"id": 0, "slug": s, "name": n}),
                    })
                    .collect();
                r.fields.0.insert(f.name.clone(), v);
            }
        }
        let mut out = Vec::with_capacity(rows.len());
        for mut row in rows {
            let Some(live) = lives.iter().find(|i| i.id == row.item_id) else {
                continue;
            };
            let mut item = live.clone();
            item.version = row.version;
            item.status = Status::Draft;
            item.slug = row.slug;
            item.updated_at = row.updated_at.iso();
            if row.source_version.is_some() {
                item.source_version = row.source_version;
            }
            for f in &t.fields {
                // A field added to the type since keeps the live value.
                if let Some(v) = row.fields.0.remove(&f.name) {
                    item.fields.insert(f.name.clone(), v);
                }
            }
            out.push((
                live.id,
                Staged {
                    item,
                    base: row.base_version,
                    author: row.author,
                    created_at: row.created_at.iso(),
                    updated_at: row.updated_at.iso(),
                },
            ));
        }
        Ok(out)
    }

    /// See [`super::Store::covered`].
    pub async fn covered(
        db: &engine_db::Db,
        t: &TypeDef,
        scope: &Scope,
        ids: &[i64],
    ) -> Result<HashSet<i64>> {
        let bind = |binds: &mut Vec<String>, v: String| {
            binds.push(v);
            format!("${}", binds.len())
        };
        let mut binds: Vec<String> = Vec::new();
        let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let ty = bind(&mut binds, t.name.clone());
        let list = bind(&mut binds, format!("{{{list}}}"));
        let cond = crate::scope::condition(scope, t, |v| bind(&mut binds, v));
        let sql = format!(
            "SELECT id, EXISTS (SELECT 1 FROM engine_staged_drafts d \
               WHERE d.item_type = {ty} AND d.item_id = {table}.id) AS staged \
             FROM {table} WHERE id = ANY({list}::bigint[]) AND ({cond})",
            table = t.table()
        );
        let mut q = query(sql);
        for b in binds {
            q.push(b);
        }
        let (mut out, mut drafts) = (HashSet::new(), Vec::new());
        for r in q.rows(db).await? {
            let id: i64 = r.get("id")?;
            match r.get("staged")? {
                true => drafts.push(id),
                false => {
                    out.insert(id);
                }
            }
        }
        // Few items have a draft staged: only those are read whole.
        for w in workings(db, t, drafts).await? {
            if crate::scope::covers_working(scope, t, &w) {
                out.insert(w.live.id);
            }
        }
        Ok(out)
    }

    /// See [`super::Store::workings`].
    pub async fn workings(db: &engine_db::Db, t: &TypeDef, ids: Vec<i64>) -> Result<Vec<Working>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let q = ListQuery {
            status: None,
            ids: Some(ids),
            archived: Archived::Any,
            ..Default::default()
        };
        let lives = list(db, t, &q).await?;
        let mut c = db.acquire().await?;
        let mut staged = staged_over(&mut c, t, &lives).await?;
        Ok(lives
            .into_iter()
            .map(|live| Working {
                staged: staged.remove(&live.id),
                live,
            })
            .collect())
    }

    /// An item, its row locked, with its staged draft.
    pub async fn working_locked(tx: &mut Tx, t: &TypeDef, id: i64) -> Result<Working, SaveError> {
        let Some(live) = fetch(tx, t, &Key::Id(id), true).await? else {
            return Err(SaveError::NotFound {
                content_type: t.name.clone(),
                key: format!("#{id}"),
            });
        };
        let staged = staged(tx, t, &live).await?;
        Ok(Working { live, staged })
    }

    /// Only the audit row: a staged draft is nobody else's business yet, so
    /// no sink hears of it (no rebuild, no search, no webhook).
    async fn staged_audit(
        tx: &mut Tx,
        t: &TypeDef,
        live: &Item,
        actor: &Actor,
        note: String,
    ) -> Result<()> {
        let ev = event(t, live, Action::Update, actor, None, None, Some(note));
        engine_lifecycle::audit::write(tx, &ev).await
    }

    /// See [`Batch::stage`]: `w` is the item, locked. With `skip_same`, a
    /// change that changes nothing is not staged: what is there comes back.
    #[allow(clippy::too_many_arguments)]
    pub async fn stage(
        tx: &mut Tx,
        life: &engine_lifecycle::Lifecycle,
        reg: &Registry,
        t: &TypeDef,
        w: Working,
        base: i32,
        expected: Option<i32>,
        ch: &Changes,
        v: Validated,
        note: Option<String>,
        skip_same: bool,
        actor: &Actor,
    ) -> Result<Saved, SaveError> {
        let Working { live, staged: old } = w;
        let id = live.id;
        let conflict = |expected: i32, current: i32| SaveError::Conflict {
            content_type: t.name.clone(),
            id,
            expected,
            current,
        };
        match (&old, expected) {
            (Some(o), e) if e != Some(o.item.version) => {
                return Err(conflict(e.unwrap_or(0), o.item.version));
            }
            // It was published or discarded meanwhile.
            (None, Some(e)) => return Err(conflict(e, live.version)),
            (None, None) if live.status != Status::Published => {
                let mut e = ValidationErrors::default();
                e.push(
                    "status",
                    "is draft: edit the draft itself, there is no live version to stage over",
                );
                return Err(e.into());
            }
            _ => {}
        }
        // A new base is the live version the author saw; the one the draft
        // already has may stay (publishing then asks about it).
        if base != live.version && old.as_ref().is_none_or(|o| o.base != base) {
            return Err(conflict(base, live.version));
        }
        let from = old.as_ref().map_or(&live, |o| &o.item);
        let before = as_record(t, from);
        let mut record = prospective(Some(&before), ch, &v);
        record_checks(
            tx,
            life,
            t,
            Action::Update,
            Some(id),
            Some(&before),
            &record,
            &v,
        )
        .await?;
        for (name, kind, arg) in column_values(tx, reg, &v).await? {
            if let (FieldKind::Relation, Arg::I64(Some(to))) = (kind, arg) {
                record.insert(name, to.into());
            }
        }
        let new_slug = ch.slug.as_deref().unwrap_or(&from.slug);
        if new_slug != live.slug {
            slug_free(tx, t, id, live.locale.as_deref(), new_slug).await?;
        }
        record.retain(|k, _| t.field(k).is_some());
        let source_version = ch
            .source_version
            .filter(|_| t.translatable)
            .or(from.source_version);
        if skip_same
            && old.as_ref().is_none_or(|o| o.base == base)
            && new_slug == from.slug
            && source_version == from.source_version
            && record.iter().all(|(k, v)| before.get(k) == Some(v))
        {
            return Ok(match old {
                Some(o) => Saved::Staged(o),
                None => Saved::Row(live),
            });
        }
        let was = old.as_ref().map(|_| &before);
        let change = engine_lifecycle::DraftChange {
            object_type: &t.name,
            object_id: id,
            before: was,
            after: Some(&record),
        };
        life.run_draft_sinks(tx, change).await?;
        sql::STAGED_SAVE
            .bind(t.name.as_str())
            .bind(id)
            .bind(base)
            .bind(new_slug)
            .bind(Json::Object(record))
            .bind(source_version)
            .bind(actor.author())
            .execute(&mut *tx)
            .await?;
        let staged_note = format!("draft staged over live version {base}");
        let note = match note {
            Some(n) => format!("{n}: {staged_note}"),
            None => staged_note,
        };
        staged_audit(tx, t, &live, actor, note).await?;
        let s = staged(tx, t, &live)
            .await?
            .context("staged draft vanished")?;
        if let Some(sc) = &ch.within {
            let on = covers(sc, t, &live);
            let before = on && old.as_ref().is_none_or(|o| covers(sc, t, &o.item));
            crate::scope::hold(sc, t, before, on && covers(sc, t, &s.item), &s.item)?;
        }
        Ok(Saved::Staged(s))
    }

    /// Remove the staged draft `s`: it was published, discarded or deleted.
    pub async fn drop_staged(
        tx: &mut Tx,
        life: &engine_lifecycle::Lifecycle,
        t: &TypeDef,
        s: &Staged,
    ) -> Result<()> {
        sql::STAGED_DELETE
            .bind(t.name.as_str())
            .bind(s.item.id)
            .execute(&mut *tx)
            .await?;
        let gone = engine_lifecycle::DraftChange {
            object_type: &t.name,
            object_id: s.item.id,
            before: Some(&as_record(t, &s.item)),
            after: None,
        };
        life.run_draft_sinks(tx, gone).await
    }

    /// See [`Batch::discard_staged`].
    pub async fn discard_staged(
        tx: &mut Tx,
        life: &engine_lifecycle::Lifecycle,
        t: &TypeDef,
        id: i64,
        expected: i32,
        actor: &Actor,
    ) -> Result<(), SaveError> {
        let w = working_locked(tx, t, id).await?;
        let current = w.staged.as_ref().map(|s| s.item.version);
        if current != Some(expected) {
            return Err(SaveError::Conflict {
                content_type: t.name.clone(),
                id,
                expected,
                current: current.unwrap_or(w.live.version),
            });
        }
        if let Some(s) = &w.staged {
            drop_staged(tx, life, t, s).await?;
        }
        if w.live.status == Status::Published {
            // The item's own embargo was about this draft.
            super::holds::set(tx, &t.name, id, super::holds::ITEM, None).await?;
        }
        staged_audit(tx, t, &w.live, actor, "staged draft discarded".into()).await?;
        Ok(())
    }

    /// [`update`] in the caller's transaction, which it hands back with the
    /// item and its event (for the after-hooks, once committed). On an
    /// error the transaction is dropped: nothing of it is kept.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_in(
        mut tx: Tx,
        life: &engine_lifecycle::Lifecycle,
        reg: &Registry,
        t: &TypeDef,
        target: Target,
        ch: &Changes,
        mut v: Validated,
        actor: &Actor,
    ) -> Result<(Tx, Item, engine_lifecycle::Event), SaveError> {
        let Target {
            id,
            expected,
            note,
            staged,
        } = target;
        // The row as it is, locked: the version check, the action, the
        // audit log's "from".
        let Some(current) = fetch(&mut tx, t, &Key::Id(id), true).await? else {
            return Err(SaveError::NotFound {
                content_type: t.name.clone(),
                key: format!("#{id}"),
            });
        };
        if current.version != expected {
            return Err(SaveError::Conflict {
                content_type: t.name.clone(),
                id,
                expected,
                current: current.version,
            });
        }
        let action = |st: Option<Status>| match (current.status, st) {
            (Status::Draft, Some(Status::Published)) => Action::Publish,
            (Status::Published, Some(Status::Draft)) => Action::Unpublish,
            _ => Action::Update,
        };
        let before = as_record(t, &current);
        let mut owned;
        let ch = if life.has_before(&t.name, action(ch.status)) {
            owned = ch.clone();
            tx = before_hooks(
                life,
                reg,
                t,
                action(ch.status),
                Some(id),
                actor,
                Some(&before),
                tx,
                &mut owned,
                &mut v,
            )
            .await?;
            &owned
        } else {
            ch
        };
        let act = action(ch.status);
        if act == Action::Publish || staged {
            embargo_check(&mut tx, t, id).await?;
        }
        let record = prospective(Some(&before), ch, &v);
        record_checks(&mut tx, life, t, act, Some(id), Some(&before), &record, &v).await?;
        let cols = column_values(&mut tx, reg, &v).await?;
        if let Some(s) = &ch.slug {
            slug_free(&mut tx, t, id, current.locale.as_deref(), s).await?;
        }

        // $1 = id, $2 = expected version, $3 = now
        let mut sets = vec![
            "version = version + 1".to_string(),
            "updated_at = $3".to_string(),
        ];
        let mut n = 3;
        for (name, kind, _) in &cols {
            n += 1;
            sets.push(format!("\"{name}\" = {}", placeholder(*kind, n)));
        }
        let slug_param = ch.slug.as_ref().map(|_| {
            n += 1;
            n
        });
        if let Some(p) = slug_param {
            sets.push(format!("slug = ${p}"));
        }
        let status_param = ch.status.map(|_| {
            n += 1;
            n
        });
        if let Some(p) = status_param {
            sets.push(format!("status = ${p}"));
            sets.push(format!(
                "published_at = CASE WHEN ${p} = 'published' THEN COALESCE(published_at, $3) \
                 ELSE published_at END"
            ));
        }
        let source_param = ch.source_version.filter(|_| t.translatable).map(|_| {
            n += 1;
            n
        });
        if let Some(p) = source_param {
            sets.push(format!("source_version = ${p}"));
        }
        let sql = format!(
            "UPDATE {} SET {} WHERE id = $1 AND version = $2 RETURNING version",
            t.table(),
            sets.join(", ")
        );
        let mut q = query(sql).bind(id).bind(expected).bind(Timestamp::now());
        for (_, _, b) in cols {
            q.push(b);
        }
        if let Some(s) = &ch.slug {
            q.push(s.clone());
        }
        if let Some(s) = ch.status {
            q.push(s.as_str());
        }
        if let (Some(_), Some(v)) = (source_param, ch.source_version) {
            q.push(engine_db::Arg::I32(Some(v)));
        }
        let updated: Option<i32> = q
            .scalar_opt(&mut tx)
            .await
            .map_err(|e| unique_refusal(e, t))?;
        if updated.is_none() {
            // The row is locked: only a hook that changed it gets here.
            return Err(SaveError::Other(anyhow::anyhow!(
                "{} #{id} changed during its own save",
                t.name
            )));
        }
        write_terms(&mut tx, t, id, &v).await?;
        let item = fetch(&mut tx, t, &Key::Id(id), false)
            .await?
            .context("updated item vanished")?;
        if let Some(sc) = &ch.within {
            crate::scope::hold(sc, t, covers(sc, t, &current), covers(sc, t, &item), &item)?;
        }
        revision(&mut tx, &item, item.version, "update", actor).await?;
        let ev = event(
            t,
            &item,
            act,
            actor,
            Some(before),
            Some(as_record(t, &item)),
            note,
        );
        record_event(&mut tx, life, &ev).await?;
        Ok((tx, item, ev))
    }

    pub async fn delete(
        db: &engine_db::Db,
        t: &TypeDef,
        id: i64,
        expected: Option<i32>,
        actor: &Actor,
    ) -> Result<(), SaveError> {
        let life = engine_lifecycle::of(db);
        // The row lock is taken first, so the version read here is the one
        // deleted.
        let mut tx = db.begin().await?;
        let Some(item) = fetch(&mut tx, t, &Key::Id(id), true).await? else {
            return Err(SaveError::NotFound {
                content_type: t.name.clone(),
                key: format!("#{id}"),
            });
        };
        let staged = staged(&mut tx, t, &item).await?;
        let w = Working { live: item, staged };
        if let Some(e) = expected
            && e != w.draft().version
        {
            return Err(SaveError::Conflict {
                content_type: t.name.clone(),
                id,
                expected: e,
                current: w.draft().version,
            });
        }
        let item = w.live;
        let before = as_record(t, &item);
        if life.has_before(&t.name, Action::Delete) {
            let change = engine_lifecycle::Change::new(
                Action::Delete,
                &t.name,
                Some(id),
                actor.clone(),
                Some(before.clone()),
                before.clone(),
                tx,
            );
            tx = life.run_before(change).await?.into_parts().0;
        }
        sql::DELETE_ITEM_TERMS
            .bind(&t.name)
            .bind(id)
            .execute(&mut tx)
            .await?;
        if let Some(s) = &w.staged {
            drop_staged(&mut tx, life, t, s).await?;
        }
        query(format!("DELETE FROM {} WHERE id = $1", t.table()))
            .bind(id)
            .execute(&mut tx)
            .await?;
        revision(&mut tx, &item, item.version + 1, "delete", actor).await?;
        let ev = event(t, &item, Action::Delete, actor, Some(before), None, None);
        record_event(&mut tx, life, &ev).await?;
        tx.commit().await?;
        life.run_after(db, ev).await;
        Ok(())
    }

    #[derive(sqlx::FromRow)]
    struct RevisionRow {
        id: i64,
        version: i32,
        op: String,
        author: Option<String>,
        data: sqlx::types::Json<Json>,
        created_at: Timestamp,
    }

    pub async fn revisions(db: &engine_db::Db, type_name: &str, id: i64) -> Result<Vec<Revision>> {
        let rows: Vec<RevisionRow> = sql::REVISIONS
            .bind(type_name)
            .bind(id)
            .fetch_all(db)
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| Revision {
                id: r.id,
                version: r.version,
                op: r.op,
                author: r.author,
                created_at: r.created_at.iso(),
                data: r.data.0,
            })
            .collect())
    }

    #[derive(sqlx::FromRow)]
    struct TermOnly {
        id: i64,
        vocabulary: String,
        slug: String,
        name: String,
        version: i32,
    }

    impl From<TermOnly> for Term {
        fn from(r: TermOnly) -> Term {
            Term {
                id: r.id,
                vocabulary: r.vocabulary,
                slug: r.slug,
                name: r.name,
                version: r.version,
            }
        }
    }

    pub async fn rename_term(
        db: &engine_db::Db,
        vocabulary: &str,
        id: i64,
        expected: i32,
        name: &str,
    ) -> Result<Term, SaveError> {
        let updated: Option<TermOnly> = sql::RENAME_TERM
            .bind(vocabulary)
            .bind(id)
            .bind(expected)
            .bind(name)
            .bind(Timestamp::now())
            .fetch_optional(db)
            .await?;
        match updated {
            Some(t) => Ok(t.into()),
            None => Err(term_conflict(db, vocabulary, id, expected).await?),
        }
    }

    pub async fn delete_term(
        db: &engine_db::Db,
        vocabulary: &str,
        id: i64,
        expected: i32,
    ) -> Result<(), SaveError> {
        let deleted = sql::DELETE_TERM
            .bind(vocabulary)
            .bind(id)
            .bind(expected)
            .execute(db)
            .await?;
        if deleted == 1 {
            Ok(())
        } else {
            Err(term_conflict(db, vocabulary, id, expected).await?)
        }
    }

    async fn term_conflict(
        db: &engine_db::Db,
        vocabulary: &str,
        id: i64,
        expected: i32,
    ) -> Result<SaveError> {
        let current: Option<i32> = sql::TERM_VERSION
            .bind(vocabulary)
            .bind(id)
            .scalar_opt(db)
            .await?;
        Ok(match current {
            Some(current) => SaveError::Conflict {
                content_type: vocabulary.to_string(),
                id,
                expected,
                current,
            },
            None => SaveError::NotFound {
                content_type: vocabulary.to_string(),
                key: format!("#{id}"),
            },
        })
    }

    pub async fn terms(db: &engine_db::Db, vocabulary: &str) -> Result<Vec<Term>> {
        let rows: Vec<TermOnly> = sql::TERMS.bind(vocabulary).fetch_all(db).await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }
}

/// Embargo holds (content/0005_holds): an item is never published before
/// a hold on it ends; the store checks this on every save that publishes.
/// `source` is `item` for the item's own embargo, `release:<id>` for a
/// release's.
pub mod holds {
    use crate::sql;
    use engine_db::{Timestamp, Tx};

    /// The source name of an item's own embargo.
    pub const ITEM: &str = "item";

    /// The source name of release `id`'s embargo.
    pub fn release(id: i64) -> String {
        format!("release:{id}")
    }

    /// Set (or, with `None`, lift) `source`'s hold on an item.
    pub async fn set(
        tx: &mut Tx,
        item_type: &str,
        item_id: i64,
        source: &str,
        until: Option<Timestamp>,
    ) -> anyhow::Result<()> {
        match until {
            Some(u) => {
                sql::HOLD_SET
                    .bind(item_type)
                    .bind(item_id)
                    .bind(source)
                    .bind(u)
                    .execute(&mut *tx)
                    .await?
            }
            None => {
                sql::HOLD_CLEAR
                    .bind(item_type)
                    .bind(item_id)
                    .bind(source)
                    .execute(&mut *tx)
                    .await?
            }
        };
        Ok(())
    }

    /// Lift every hold `source` set.
    pub async fn clear_source(tx: &mut Tx, source: &str) -> anyhow::Result<()> {
        sql::HOLDS_OF_SOURCE_CLEAR
            .bind(source)
            .execute(&mut *tx)
            .await?;
        Ok(())
    }

    /// When `source`'s hold on an item ends, if it has one.
    pub async fn of(
        db: &engine_db::Db,
        item_type: &str,
        item_id: i64,
        source: &str,
    ) -> anyhow::Result<Option<Timestamp>> {
        Ok(sql::HOLD_OF
            .bind(item_type)
            .bind(item_id)
            .bind(source)
            .scalar_opt(db)
            .await?)
    }
}
