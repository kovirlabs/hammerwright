//! Content shared between the sites of one install (spec v1.2, D055;
//! DECISIONS.md, "Content shared between sites"): this site's half, as a
//! library and as a subscriber.
//!
//! A library's admins choose what it offers; [`Sharing::status`] keeps a
//! share bundle of it (the environments format, [`crate::environments`];
//! published items only) ready in this site's own database. The control
//! room's process asks for it over this site's control socket, signs it
//! with this cell's key (D017) and, for each site of the same organisation
//! whose admins subscribed, hands it over on that site's own socket:
//! [`Sharing::receive`]. No site reads another's database, files or
//! socket (D012).
//!
//! A subscriber checks the signature (with the key pinned when an admin
//! subscribed), the library, the organisation, the sequence and the hash
//! before it reads the bundle; a bundle that fails any of them changes
//! nothing. What arrives lands as drafts through [`environments::apply`],
//! in one transaction, with an origin marker per copy
//! (`engine_share_items`). A copy's fields are read-only
//! (`engine_content::shared`) until someone overrides them; an update from
//! the library fills the fields that are not overridden and flags the
//! overridden ones it changed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use engine_content::lifecycle::{self, Action as Did};
use engine_content::store::{Actor, Changes, Key, Store};
use engine_content::types::{FieldKind, TypeDef};
use engine_db::share_format::ShareEnvelope;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use crate::environments::{self, Bundle, ExportSpec, ItemRecord, Limits, Plan, Site};

/// Notes kept from one import, for the admin.
const MAX_NOTES: usize = 100;

// ----- what the control room and a site say to each other --------------------

/// A library as the control room announces it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Library {
    pub cell: String,
    pub name: String,
    /// Its cell's Ed25519 public key, hex.
    pub public_key: String,
}

/// What the control room tells a site.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Announce {
    /// The site's organisation; `None`: it is in none, so it shares with
    /// nobody.
    pub organisation: Option<String>,
    /// The site's own cell key's public half, once one is made.
    pub public_key: Option<String>,
    /// The other libraries of the organisation.
    pub libraries: Vec<Library>,
}

/// The bundle a library has ready.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ready {
    pub sha256: String,
    pub bytes: u64,
}

/// What a site tells the control room.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SiteShare {
    pub cell: String,
    pub offering: bool,
    pub ready: Option<Ready>,
}

/// A subscriber wants this library's bundle if it is newer than `seq`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Want {
    pub library: String,
    pub seq: i64,
}

// ----- the site's half -------------------------------------------------------

/// Sharing on this site, for the control socket and the admin.
#[derive(Clone)]
pub struct Sharing {
    store: Store,
    dir: PathBuf,
    #[cfg(feature = "media")]
    media: Option<engine_media::MediaStore>,
    /// One import at a time.
    one: Arc<tokio::sync::Mutex<()>>,
}

impl std::fmt::Debug for Sharing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sharing").field("dir", &self.dir).finish()
    }
}

/// What the site offers changed, or a published item did, since `seen`
/// was read: one cheap look, so an idle library answers without reading
/// its content. The hour is in it because revision ids can commit out of
/// order: one missed that way is found within the hour.
const SEEN: &str = "SELECT (SELECT COALESCE(max(id), 0) FROM engine_revisions)::text || ' ' ||
    (SELECT COALESCE(md5(string_agg(item_type || ':' || slug, ',' ORDER BY item_type, slug)), '')
     FROM engine_share_offers) || ' ' || to_char(now(), 'YYYYMMDDHH24')";

impl Sharing {
    pub fn new(store: Store, dir: PathBuf) -> Sharing {
        Sharing {
            store,
            dir,
            #[cfg(feature = "media")]
            media: None,
            one: Arc::default(),
        }
    }

    #[cfg(feature = "media")]
    pub fn with_media(mut self, m: Option<engine_media::MediaStore>) -> Sharing {
        self.media = m;
        self
    }

    fn site(&self) -> Site<'_> {
        Site {
            store: &self.store,
            dir: &self.dir,
            #[cfg(feature = "media")]
            media: self.media.as_ref(),
        }
    }

    /// This site for the control room; as a library, with its bundle made
    /// again first if what it offers changed.
    pub async fn status(&self) -> anyhow::Result<SiteShare> {
        let db = self.store.db();
        let cell = engine_db::records::cell(db).await?.id.to_string();
        let offering: bool = engine_db::query("SELECT offering FROM engine_share_site")
            .scalar(db)
            .await?;
        if offering {
            self.refresh().await?;
        }
        let ready: Option<(String, i64)> = engine_db::query(
            "SELECT bundle_sha256, octet_length(bundle)::bigint FROM engine_share_site
             WHERE offering AND bundle IS NOT NULL",
        )
        .fetch_optional(db)
        .await?;
        Ok(SiteShare {
            cell,
            offering,
            ready: ready.map(|(sha256, n)| Ready {
                sha256,
                bytes: n as u64,
            }),
        })
    }

    async fn refresh(&self) -> anyhow::Result<()> {
        let db = self.store.db();
        let now: String = engine_db::query(SEEN).scalar(db).await?;
        let (seen, digest): (String, String) =
            engine_db::query("SELECT seen, digest FROM engine_share_site")
                .fetch_one(db)
                .await?;
        if now == seen {
            return Ok(());
        }
        let offers: Vec<(String, String)> = engine_db::query(
            "SELECT item_type, slug FROM engine_share_offers ORDER BY item_type, slug",
        )
        .fetch_all(db)
        .await?;
        let mut whole = BTreeSet::new();
        let mut some: BTreeMap<String, Vec<String>> = BTreeMap::new();
        // The versions of the types' published items, and the offers.
        let mut versions = String::new();
        for (ty, slug) in offers {
            // A type taken out of the site since: nothing to offer.
            let Some(t) = self.store.registry().get(&ty) else {
                continue;
            };
            if !whole.contains(&ty) && !some.contains_key(&ty) {
                let v: Option<String> = engine_db::query(format!(
                    "SELECT md5(string_agg(id::text || ':' || version::text, ',' ORDER BY id))
                     FROM {} WHERE status = 'published'",
                    t.table()
                ))
                .scalar(db)
                .await?;
                versions.push_str(&v.unwrap_or_default());
            }
            versions.push_str(&format!("|{ty}:{slug}|"));
            match slug.is_empty() {
                true => {
                    whole.insert(ty);
                }
                false => some.entry(ty).or_default().push(slug),
            }
        }
        let versions = environments::sha256_hex(versions.as_bytes());
        let (had_versions, had_content) = digest.split_once(' ').unwrap_or_default();
        if versions == had_versions {
            engine_db::query("UPDATE engine_share_site SET seen = $1")
                .bind(now)
                .execute(db)
                .await?;
            return Ok(());
        }
        let content: Vec<String> = whole
            .iter()
            .cloned()
            .chain(
                some.iter()
                    .filter(|(t, _)| !whole.contains(*t))
                    .map(|(t, slugs)| format!("{t}:{}", slugs.join(","))),
            )
            .collect();
        if content.is_empty() {
            engine_db::query(
                "UPDATE engine_share_site SET seen = $1, digest = $2, bundle = NULL,
                    bundle_sha256 = NULL, bundle_at = NULL",
            )
            .bind(now)
            .bind(format!("{versions} "))
            .execute(db)
            .await?;
            return Ok(());
        }
        let spec = ExportSpec {
            content,
            public: true,
            ..Default::default()
        };
        let zip = environments::export(&self.site(), &spec).await?;
        let limits = Limits::for_machine();
        // Read back with the subscriber's own checks: what none would take
        // (too big, a secret by its name) is an error here, on the library.
        let b =
            Bundle::read(&zip, &limits).map_err(|e| anyhow::anyhow!("the share bundle: {e}"))?;
        let entries: String = b
            .manifest
            .entries
            .iter()
            .map(|e| format!("{} {}\n", e.sha256, e.path))
            .collect();
        let entries = environments::sha256_hex(entries.as_bytes());
        let digest = format!("{versions} {entries}");
        if entries == had_content {
            // Something else of the type changed, nothing that is offered.
            engine_db::query("UPDATE engine_share_site SET seen = $1, digest = $2")
                .bind(now)
                .bind(digest)
                .execute(db)
                .await?;
            return Ok(());
        }
        engine_db::query(
            "UPDATE engine_share_site SET seen = $1, digest = $2, bundle = $3,
                bundle_sha256 = $4, bundle_at = now()",
        )
        .bind(now)
        .bind(digest)
        .bind(&zip)
        .bind(environments::sha256_hex(&zip))
        .execute(db)
        .await?;
        Ok(())
    }

    /// The bundle ready with this hash, for the control room to sign.
    pub async fn bundle(&self, sha256: &str) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(engine_db::query(
            "SELECT bundle FROM engine_share_site
             WHERE offering AND bundle IS NOT NULL AND bundle_sha256 = $1",
        )
        .bind(sha256)
        .scalar_opt(self.store.db())
        .await?)
    }

    /// Keep what the control room says, and answer with what this site
    /// wants: the libraries its admins subscribed to that are still
    /// offered, with the key and organisation they agreed to.
    pub async fn announced(&self, a: &Announce) -> anyhow::Result<Vec<Want>> {
        let mut tx = self.store.db().begin().await?;
        engine_db::query(
            "UPDATE engine_share_site SET organisation = $1, public_key = COALESCE($2, public_key)
             WHERE organisation IS DISTINCT FROM $1
                OR ($2 IS NOT NULL AND public_key IS DISTINCT FROM $2)",
        )
        .bind(a.organisation.as_deref())
        .bind(a.public_key.as_deref())
        .execute(&mut tx)
        .await?;
        for l in &a.libraries {
            engine_db::query(
                "INSERT INTO engine_share_libraries (cell, name, offered_key)
                 VALUES (CAST($1::text AS uuid), $2, $3)
                 ON CONFLICT (cell) DO UPDATE
                    SET name = EXCLUDED.name, offered_key = EXCLUDED.offered_key, offered = true
                    WHERE (engine_share_libraries.name, engine_share_libraries.offered_key,
                           engine_share_libraries.offered)
                          IS DISTINCT FROM (EXCLUDED.name, EXCLUDED.offered_key, true)",
            )
            .bind(l.cell.as_str())
            .bind(l.name.as_str())
            .bind(l.public_key.as_str())
            .execute(&mut tx)
            .await?;
        }
        let cells: Vec<String> = a.libraries.iter().map(|l| l.cell.clone()).collect();
        engine_db::query(
            "UPDATE engine_share_libraries SET offered = false
             WHERE offered AND cell::text <> ALL ($1)",
        )
        .bind(cells)
        .execute(&mut tx)
        .await?;
        let wants: Vec<(String, i64)> = engine_db::query(
            "SELECT l.cell::text,
                    GREATEST(CASE WHEN l.again THEN l.seq - 1 ELSE l.seq END, l.failed_seq)
             FROM engine_share_libraries l JOIN engine_share_site s
                  ON s.organisation = l.organisation
             WHERE l.subscribed_at IS NOT NULL AND l.offered AND l.public_key = l.offered_key
             ORDER BY l.cell",
        )
        .fetch_all(&mut tx)
        .await?;
        tx.commit().await?;
        Ok(wants
            .into_iter()
            .map(|(library, seq)| Want { library, seq })
            .collect())
    }

    /// Whether a bundle with this envelope would be taken: before its body
    /// is read from the socket, and again before it is imported. `Err`
    /// says why not; nothing is changed.
    pub async fn check(&self, e: &ShareEnvelope) -> anyhow::Result<()> {
        type Row = (Option<String>, Option<String>, Option<String>, i64, bool);
        let row: Option<Row> = engine_db::query(
            "SELECT l.public_key, l.organisation, s.organisation, l.seq, l.again
             FROM engine_share_libraries l CROSS JOIN engine_share_site s
             WHERE l.cell::text = $1 AND l.subscribed_at IS NOT NULL",
        )
        .bind(e.library.as_str())
        .fetch_optional(self.store.db())
        .await?;
        let Some((Some(key), agreed, mine, seq, again)) = row else {
            anyhow::bail!("refused: this site is not subscribed to that library");
        };
        e.verify(&key)
            .map_err(|x| anyhow::anyhow!("refused: {x:#}"))?;
        let org = Some(e.organisation.as_str());
        anyhow::ensure!(
            mine.as_deref() == org && agreed.as_deref() == org,
            "refused: the bundle is for another organisation"
        );
        anyhow::ensure!(
            e.seq > seq || (again && e.seq == seq),
            "refused: bundle {} is not newer than the one already here ({seq})",
            e.seq
        );
        let max = Limits::for_machine().max_bytes as u64;
        anyhow::ensure!(
            e.bytes <= max,
            "refused: the bundle is over {} MiB, the most this site takes",
            max / (1024 * 1024)
        );
        Ok(())
    }

    /// Import a bundle the control room brought: all of it, or nothing.
    /// Answers with what it did.
    pub async fn receive(&self, e: &ShareEnvelope, zip: &[u8]) -> anyhow::Result<String> {
        let _one = self.one.lock().await;
        self.check(e).await?;
        anyhow::ensure!(
            zip.len() as u64 == e.bytes && environments::sha256_hex(zip) == e.sha256,
            "refused: the bundle does not match its signed envelope"
        );
        let done = self.import(e, zip).await;
        if let Err(x) = &done
            && !engine_db::health::is_unavailable_any(x)
        {
            // Genuine, but it does not fit here: said on the page, and not
            // brought again until the library changes or an admin asks.
            engine_db::query(
                "UPDATE engine_share_libraries SET failed_seq = $2, again = false, error = $3
                 WHERE cell::text = $1",
            )
            .bind(e.library.as_str())
            .bind(e.seq)
            .bind(format!("{x:#}"))
            .execute(self.store.db())
            .await?;
        }
        done
    }

    async fn import(&self, e: &ShareEnvelope, zip: &[u8]) -> anyhow::Result<String> {
        let b = Bundle::read(zip, &Limits::for_machine()).map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            b.manifest.parts == ["content"]
                && b.manifest
                    .entries
                    .iter()
                    .all(|x| x.path.starts_with("content/") || x.path.starts_with("media/")),
            "a share bundle carries content only"
        );
        let plan = self.plan(e, &b).await?;
        let name: String =
            engine_db::query("SELECT name FROM engine_share_libraries WHERE cell::text = $1")
                .bind(e.library.as_str())
                .scalar(self.store.db())
                .await?;
        let (added, changed) = (
            plan.count(environments::Kind::Added),
            plan.count(environments::Kind::Changed),
        );
        let notes = plan.share.as_ref().map_or(0, |s| s.notes.len());
        let actor = Actor::system(&format!("library {name}")).with_batch(lifecycle::random_hex(8));
        let what = format!("shared by {name}, bundle {}", e.seq);
        environments::apply(&self.site(), plan, &actor, &what).await?;
        Ok(format!("{added} added, {changed} changed, {notes} note(s)"))
    }

    /// What the bundle changes here: new items as they are, copies already
    /// here in their fields that are not overridden.
    async fn plan(&self, e: &ShareEnvelope, b: &Bundle) -> anyhow::Result<Plan> {
        let store = &self.store;
        let reg = store.registry();
        let locales = reg.locales();
        let default = reg.default_locale();
        let mut p = Plan::default();
        environments::plan_media(b, &mut p)?;
        let mut records: Vec<ItemRecord> = b
            .json("content/items.json")
            .map_err(anyhow::Error::msg)?
            .unwrap_or_default();
        order_by_relations(&mut records, |ty| reg.get(ty));
        let mut have: HashMap<CopyKey, Copy> = copies(store, &e.library).await?;
        let mut share = SharePlan {
            library: e.library.clone(),
            seq: e.seq,
            ..Default::default()
        };
        let mut media: BTreeMap<i64, Option<String>> = BTreeMap::new();
        // The items a relation or a translation can name: here or coming.
        let mut coming: BTreeSet<(String, String)> = BTreeSet::new();
        for mut rec in records {
            let label = environments::item_label(&rec);
            let Some(t) = reg.get(&rec.ty) else {
                share.note(format!("{label}: this site has no such type"));
                continue;
            };
            let translation = rec.locale.as_deref().is_some_and(|l| l != default);
            if t.translatable != rec.locale.is_some()
                || rec
                    .locale
                    .as_deref()
                    .is_some_and(|l| locales.get(l).is_none())
            {
                share.note(format!(
                    "{label}: this site does not have it in that language"
                ));
                continue;
            }
            // Fields this site's type does not have, or keeps to itself.
            let theirs = std::mem::take(&mut rec.fields);
            for (name, v) in theirs {
                match t.field(&name) {
                    Some(f) if !f.sensitive => {
                        rec.fields.insert(name, v);
                    }
                    _ => share.note(format!("{label}: the field `{name}` is not taken here")),
                }
            }
            let key = (
                rec.ty.clone(),
                rec.slug.clone(),
                rec.locale.clone().unwrap_or_default(),
            );
            // The library's own values, before anything is left out below.
            let base = rec.fields.clone();
            for f in t.fields.iter().filter(|f| f.kind == FieldKind::Relation) {
                let (Some(to), Some(slug)) = (
                    f.to.as_deref(),
                    rec.fields.get(&f.name).and_then(Json::as_str),
                ) else {
                    continue;
                };
                let there = coming.contains(&(to.to_string(), slug.to_string()))
                    || store
                        .get(to, &Key::Slug(slug.into()), None)
                        .await?
                        .is_some();
                if !there {
                    share.note(format!(
                        "{label}: `{}` names {to}/{slug}, which is not on this site",
                        f.name
                    ));
                    rec.fields.insert(f.name.clone(), Json::Null);
                }
            }
            let Some(c) = have.remove(&key) else {
                let taken = match &rec.locale {
                    Some(l) => store.get_in(&rec.ty, &rec.slug, l, None).await?.is_some(),
                    None => store
                        .get(&rec.ty, &Key::Slug(rec.slug.clone()), None)
                        .await?
                        .is_some(),
                };
                if taken {
                    share.note(format!(
                        "{label}: this site has its own item at that address, left as it is"
                    ));
                    continue;
                }
                if translation
                    && !rec.source.as_ref().is_some_and(|s| {
                        let k = (rec.ty.clone(), s.clone());
                        coming.contains(&k) || share.known.contains_key(&k)
                    })
                {
                    share.note(format!("{label}: the item it translates is not here"));
                    continue;
                }
                if !translation {
                    coming.insert((rec.ty.clone(), rec.slug.clone()));
                }
                let idx = p.push_item(rec, None);
                share.copies.push(CopyRow {
                    at: At::New(idx),
                    key,
                    fields: base,
                    conflicts: Vec::new(),
                });
                continue;
            };
            let Some(w) = store.working(&rec.ty, &Key::Id(c.item_id)).await? else {
                share.note(format!("{label}: deleted here, left deleted"));
                share.gone.push(key);
                continue;
            };
            // Archived here: left alone, and not taken for withdrawn. Once
            // it is restored, the library's next update brings this one too.
            if !store.archived(&rec.ty, &[c.item_id]).await?.is_empty() {
                share.note(format!("{label}: in the archive here, left as it is"));
                share.gone.push(key);
                continue;
            }
            if !translation {
                share
                    .known
                    .insert((rec.ty.clone(), rec.slug.clone()), c.item_id);
            }
            let draft = w.draft();
            let mine = environments::portable(store, t, draft, &mut media, false).await?;
            let same = |name: &str, v: &Json| mine.get(name).unwrap_or(&Json::Null) == v;
            let mut conflicts = c.conflicts;
            for (name, v) in &base {
                if !c.overrides.contains(name) {
                    continue;
                }
                if same(name, v) {
                    conflicts.retain(|x| x != name);
                } else if c.fields.get(name) != Some(v) && !conflicts.contains(name) {
                    conflicts.push(name.clone());
                }
            }
            rec.fields
                .retain(|name, v| !c.overrides.contains(name) && !same(name, v));
            if !rec.fields.is_empty() {
                p.push_item(rec, Some((c.item_id, draft.version)));
            }
            share.copies.push(CopyRow {
                at: At::Here(c.item_id),
                key,
                fields: base,
                conflicts,
            });
        }
        p.share = Some(share);
        Ok(p)
    }

    // ----- a subscriber's choices, field by field ----------------------------

    /// Copy `id` of type `ty` with its library, or `None` for this site's
    /// own items.
    pub async fn copy(&self, ty: &str, id: i64) -> anyhow::Result<Option<CopyView>> {
        copy_view(&self.store, ty, id).await
    }

    /// Make `field` this site's own: the library's updates leave it alone.
    pub async fn override_field(
        &self,
        ty: &str,
        id: i64,
        field: &str,
        actor: &Actor,
    ) -> anyhow::Result<bool> {
        self.mark(
            ty,
            id,
            field,
            "UPDATE engine_share_items SET overrides = array_append(overrides, $3)
             WHERE item_type = $1 AND item_id = $2 AND jsonb_exists(fields, $3)
               AND $3 <> ALL (overrides)",
            "overridden here",
            actor,
        )
        .await
    }

    /// Keep this site's value although the library changed its own.
    pub async fn keep_mine(
        &self,
        ty: &str,
        id: i64,
        field: &str,
        actor: &Actor,
    ) -> anyhow::Result<bool> {
        self.mark(
            ty,
            id,
            field,
            "UPDATE engine_share_items SET conflicts = array_remove(conflicts, $3)
             WHERE item_type = $1 AND item_id = $2 AND $3 = ANY (conflicts)",
            "kept as it is here, against the library's change",
            actor,
        )
        .await
    }

    async fn mark(
        &self,
        ty: &str,
        id: i64,
        field: &str,
        sql: &'static str,
        what: &str,
        actor: &Actor,
    ) -> anyhow::Result<bool> {
        let mut tx = self.store.db().begin().await?;
        let n = engine_db::query(sql)
            .bind(ty)
            .bind(id)
            .bind(field)
            .execute(&mut tx)
            .await?;
        if n == 0 {
            return Ok(false);
        }
        audit(
            &mut tx,
            ty,
            &id.to_string(),
            format!("shared field `{field}`: {what}"),
            actor,
        )
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Drop the override of `field`: the library's value, as last
    /// received, is saved into the item's draft, which `version` names.
    pub async fn use_library(
        &self,
        ty: &str,
        id: i64,
        version: i32,
        field: &str,
        within: Option<engine_core::scope::Scope>,
        actor: &Actor,
    ) -> Result<(), engine_content::store::SaveError> {
        let Some(c) = self.copy(ty, id).await? else {
            return Ok(());
        };
        let t = self.store.registry().require(ty)?;
        let (Some(def), Some(v)) = (t.field(field), c.fields.get(field)) else {
            return Ok(());
        };
        let v = self.local_value(&def.kind, def.to.as_deref(), v).await?;
        let mut b = self.store.batch().await?.from_library();
        let ch = Changes {
            within,
            ..Changes::default().set(field, v)
        };
        b.save(ty, id, version, &ch, actor).await?;
        engine_db::query(
            "UPDATE engine_share_items SET overrides = array_remove(overrides, $3),
                conflicts = array_remove(conflicts, $3)
             WHERE item_type = $1 AND item_id = $2",
        )
        .bind(ty)
        .bind(id)
        .bind(field)
        .execute(b.tx()?)
        .await?;
        b.commit().await
    }

    /// A library's value as this site saves it: a file by its id here, and
    /// nothing for a file or an item that is not here.
    async fn local_value(
        &self,
        kind: &FieldKind,
        to: Option<&str>,
        v: &Json,
    ) -> anyhow::Result<Json> {
        Ok(match (kind, v.as_str(), to) {
            (FieldKind::Media, Some(s), _) => engine_db::query(
                "SELECT id FROM engine_media WHERE NOT private
                 AND (upload_id = 'bundle:' || $1 OR sha256 = $1) ORDER BY id LIMIT 1",
            )
            .bind(s.trim_start_matches("sha256:"))
            .scalar_opt::<i64>(self.store.db())
            .await?
            .map_or(Json::Null, Json::from),
            (FieldKind::Relation, Some(s), Some(to)) => {
                match self.store.get(to, &Key::Slug(s.into()), None).await? {
                    Some(_) => v.clone(),
                    None => Json::Null,
                }
            }
            _ => v.clone(),
        })
    }
}

/// Items others relate to come before the items that name them, so a
/// relation finds its item in the same import. Types that name each other
/// keep their order (the later import completes the link).
fn order_by_relations<'t>(records: &mut [ItemRecord], ty: impl Fn(&str) -> Option<&'t TypeDef>) {
    let types: BTreeSet<String> = records.iter().map(|r| r.ty.clone()).collect();
    let mut order: Vec<String> = Vec::new();
    fn visit<'t>(
        name: &str,
        types: &BTreeSet<String>,
        ty: &impl Fn(&str) -> Option<&'t TypeDef>,
        open: &mut BTreeSet<String>,
        order: &mut Vec<String>,
    ) {
        if !types.contains(name) || !open.insert(name.to_string()) {
            return;
        }
        for to in ty(name)
            .into_iter()
            .flat_map(|t| &t.fields)
            .filter_map(|f| f.to.as_deref())
        {
            visit(to, types, ty, open, order);
        }
        order.push(name.to_string());
    }
    let mut open = BTreeSet::new();
    for t in &types {
        visit(t, &types, &ty, &mut open, &mut order);
    }
    // Stable: the bundle has each source before its translations.
    records.sort_by_key(|r| order.iter().position(|t| *t == r.ty));
}

/// One audit row about sharing.
pub(crate) async fn audit(
    tx: &mut engine_db::Tx,
    object_type: &str,
    object_id: &str,
    note: String,
    actor: &Actor,
) -> anyhow::Result<()> {
    let ev = lifecycle::Event {
        id: lifecycle::random_hex(8),
        source: "sharing",
        object_type: object_type.into(),
        object_id: object_id.into(),
        action: Did::Update,
        actor: actor.clone(),
        before: None,
        after: None,
        note: Some(note),
        locale: None,
        group: None,
        sensitive: Vec::new(),
    };
    lifecycle::audit::write(tx, &ev).await
}

// ----- the origin markers ----------------------------------------------------

/// The library's name for an item: type, slug, language ('' for none).
type CopyKey = (String, String, String);

struct Copy {
    item_id: i64,
    fields: Map<String, Json>,
    overrides: Vec<String>,
    conflicts: Vec<String>,
}

fn object(v: Json) -> Map<String, Json> {
    match v {
        Json::Object(m) => m,
        _ => Map::new(),
    }
}

async fn copies(store: &Store, library: &str) -> anyhow::Result<HashMap<CopyKey, Copy>> {
    type Row = (String, String, String, i64, Json, Vec<String>, Vec<String>);
    let rows: Vec<Row> = engine_db::query(
        "SELECT item_type, slug, locale, item_id, fields, overrides, conflicts
         FROM engine_share_items WHERE library = CAST($1::text AS uuid)",
    )
    .bind(library)
    .fetch_all(store.db())
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(ty, slug, locale, item_id, fields, overrides, conflicts)| {
                let c = Copy {
                    item_id,
                    fields: object(fields),
                    overrides,
                    conflicts,
                };
                ((ty, slug, locale), c)
            },
        )
        .collect())
}

/// A local copy, for the admin.
#[derive(Debug, Clone)]
pub struct CopyView {
    pub library: String,
    pub fields: Map<String, Json>,
    pub overrides: Vec<String>,
    pub conflicts: Vec<String>,
    pub withdrawn: bool,
}

pub(crate) async fn copy_view(
    store: &Store,
    ty: &str,
    id: i64,
) -> anyhow::Result<Option<CopyView>> {
    type Row = (String, Json, Vec<String>, Vec<String>, bool);
    let row: Option<Row> = engine_db::query(
        "SELECT l.name, i.fields, i.overrides, i.conflicts, i.withdrawn
         FROM engine_share_items i JOIN engine_share_libraries l ON l.cell = i.library
         WHERE i.item_type = $1 AND i.item_id = $2",
    )
    .bind(ty)
    .bind(id)
    .fetch_optional(store.db())
    .await?;
    Ok(row.map(
        |(library, fields, overrides, conflicts, withdrawn)| CopyView {
            library,
            fields: object(fields),
            overrides,
            conflicts,
            withdrawn,
        },
    ))
}

enum At {
    /// Made by this import: the plan's item at this index.
    New(usize),
    Here(i64),
}

struct CopyRow {
    at: At,
    key: CopyKey,
    fields: Map<String, Json>,
    conflicts: Vec<String>,
}

/// What an import writes beside the items, in the same transaction.
#[derive(Default)]
pub(crate) struct SharePlan {
    library: String,
    seq: i64,
    copies: Vec<CopyRow>,
    /// Copies deleted here that the library still shares.
    gone: Vec<CopyKey>,
    /// Default-language copies by the library's address, for translations.
    pub(crate) known: HashMap<(String, String), i64>,
    notes: Vec<String>,
}

impl SharePlan {
    fn note(&mut self, n: String) {
        if self.notes.len() < MAX_NOTES {
            self.notes.push(n);
        }
    }

    /// Write the markers and the subscription's place in the sequence.
    pub(crate) async fn record(
        &self,
        tx: &mut engine_db::Tx,
        ids: &HashMap<usize, i64>,
    ) -> anyhow::Result<()> {
        let mut shared: Vec<String> = Vec::new();
        for key in &self.gone {
            shared.push(joined(key));
        }
        for c in &self.copies {
            let id = match c.at {
                At::Here(id) => id,
                At::New(idx) => *ids
                    .get(&idx)
                    .ok_or_else(|| anyhow::anyhow!("a shared item was not saved"))?,
            };
            let (ty, slug, locale) = &c.key;
            engine_db::query(
                "INSERT INTO engine_share_items (library, item_type, slug, locale, item_id, fields)
                 VALUES (CAST($1::text AS uuid), $2, $3, $4, $5, $6)
                 ON CONFLICT (library, item_type, slug, locale) DO UPDATE
                    SET fields = EXCLUDED.fields, conflicts = $7, withdrawn = false,
                        updated_at = now()",
            )
            .bind(self.library.as_str())
            .bind(ty.as_str())
            .bind(slug.as_str())
            .bind(locale.as_str())
            .bind(id)
            .bind(Json::Object(c.fields.clone()))
            .bind(c.conflicts.clone())
            .execute(&mut *tx)
            .await?;
            shared.push(joined(&c.key));
        }
        engine_db::query(
            "UPDATE engine_share_items SET withdrawn = true, updated_at = now()
             WHERE library = CAST($1::text AS uuid) AND NOT withdrawn
               AND item_type || '/' || slug || '/' || locale <> ALL ($2)",
        )
        .bind(self.library.as_str())
        .bind(shared)
        .execute(&mut *tx)
        .await?;
        let n = engine_db::query(
            "UPDATE engine_share_libraries SET seq = $2, failed_seq = 0, again = false,
                imported_at = now(), error = NULL, notes = $3
             WHERE cell = CAST($1::text AS uuid) AND subscribed_at IS NOT NULL
               AND (seq < $2 OR (again AND seq = $2))",
        )
        .bind(self.library.as_str())
        .bind(self.seq)
        .bind(Json::from(self.notes.clone()))
        .execute(&mut *tx)
        .await?;
        anyhow::ensure!(n == 1, "another import of this library came first");
        Ok(())
    }
}

fn joined((ty, slug, locale): &CopyKey) -> String {
    format!("{ty}/{slug}/{locale}")
}
