//! "Where is this used": which content items refer to each file.
//!
//! An item refers to a file in a `media` field (its own or a block's), or
//! with the file's address (`/media/<id>/...`) in any text: Markdown, a
//! link, a block's text. [`record`] keeps the index current inside every
//! save's transaction; [`MediaStore::ensure_usage`] builds it once, and
//! again when the content types change. A draft staged over a published item
//! counts beside the live version ([`record`]). Revisions are
//! not counted, nor are templates that name a file themselves.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use engine_db::Tx;
use serde::Serialize;
use serde_json::{Map, Value as Json};

use crate::{MediaStore, sql};

/// What the index needs to know of the content types.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Layout {
    /// Each type's table and the names of its fields.
    pub types: BTreeMap<String, TypeLayout>,
    /// The `media` fields of each block type.
    pub blocks: BTreeMap<String, BTreeSet<String>>,
    /// The site's own address: `https://example.org/media/3/a.jpg` counts
    /// like `/media/3/a.jpg`, another site's address doesn't.
    pub base_url: String,
    /// The table of the drafts staged over published items (`item_type`,
    /// `item_id`, `fields`); empty: there are none.
    pub staged: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TypeLayout {
    pub table: String,
    /// Fields that hold a file's number.
    pub media: BTreeSet<String>,
    /// Fields that hold text or blocks.
    pub text: BTreeSet<String>,
}

/// One use: the file and the field that names it.
pub type Use = (i64, String);

/// A row of the index, for the library's pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsedBy {
    pub content_type: String,
    pub item_id: i64,
    /// Comma-separated.
    pub fields: String,
    /// Only the draft staged over the item uses it, not the live version.
    pub staged: bool,
}

fn number(v: &Json) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|n| *n > 0)
}

/// The numbers of the files whose address is in `text`.
fn addresses(text: &str, base_url: &str, mut found: impl FnMut(i64)) {
    const AT: &str = "/media/";
    let base = base_url.trim_end_matches('/');
    for (i, _) in text.match_indices(AT) {
        let before = &text[..i];
        let ours = before
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || "\"'(<>=,[".contains(c))
            || (!base.is_empty() && before.ends_with(base));
        let rest = &text[i + AT.len()..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if ours
            && rest[digits..].starts_with('/')
            && let Ok(id) = rest[..digits].parse()
        {
            found(id);
        }
    }
}

impl Layout {
    /// The files `row` (an item of type `ty`) refers to.
    pub fn uses(&self, ty: &str, row: &Map<String, Json>) -> BTreeSet<Use> {
        let mut out = BTreeSet::new();
        let Some(t) = self.types.get(ty) else {
            return out;
        };
        for f in &t.media {
            if let Some(id) = row.get(f).and_then(number) {
                out.insert((id, f.clone()));
            }
        }
        for f in &t.text {
            match row.get(f) {
                Some(Json::String(s)) => addresses(s, &self.base_url, |id| {
                    out.insert((id, f.clone()));
                }),
                Some(Json::Array(blocks)) => {
                    for b in blocks.iter().filter_map(Json::as_object) {
                        let bt = b.get("type").and_then(Json::as_str).unwrap_or("");
                        let place = format!("{f}.{bt}");
                        let media = self.blocks.get(bt);
                        for (k, v) in b {
                            if media.is_some_and(|m| m.contains(k)) {
                                if let Some(id) = number(v) {
                                    out.insert((id, place.clone()));
                                }
                            } else if let Json::String(s) = v {
                                addresses(s, &self.base_url, |id| {
                                    out.insert((id, place.clone()));
                                });
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Changes whenever an item could refer to files in another way.
    fn signature(&self) -> anyhow::Result<String> {
        use sha2::{Digest, Sha256};
        Ok(format!("1-{:x}", Sha256::digest(serde_json::to_vec(self)?)))
    }
}

async fn insert(
    tx: &mut Tx,
    ty: &str,
    staged: bool,
    rows: impl Iterator<Item = (i64, Use)>,
) -> Result<(), sqlx::Error> {
    let (mut items, mut media, mut fields) = (Vec::new(), Vec::new(), Vec::new());
    for (item, (id, field)) in rows {
        items.push(item);
        media.push(id);
        fields.push(field);
    }
    if !items.is_empty() {
        sql::USAGE_INSERT
            .bind(ty)
            .bind(items)
            .bind(media)
            .bind(fields)
            .bind(staged)
            .execute(tx)
            .await?;
    }
    Ok(())
}

/// Write what an item refers to now, `before` and `after` a save (none:
/// created or deleted), in the save's transaction; with `staged`, what the
/// draft staged over it refers to. A save that leaves its files alone costs
/// no statement.
pub async fn record(
    layout: &Layout,
    tx: &mut Tx,
    ty: &str,
    item: i64,
    staged: bool,
    before: Option<&Map<String, Json>>,
    after: Option<&Map<String, Json>>,
) -> anyhow::Result<()> {
    let of = |r: Option<&Map<String, Json>>| r.map(|r| layout.uses(ty, r)).unwrap_or_default();
    let (old, new) = (of(before), of(after));
    if old == new {
        return Ok(());
    }
    sql::USAGE_SHARE.q().execute(&mut *tx).await?;
    if !old.is_empty() {
        sql::USAGE_CLEAR
            .bind(ty)
            .bind(item)
            .bind(staged)
            .execute(&mut *tx)
            .await?;
    }
    insert(tx, ty, staged, new.into_iter().map(|u| (item, u))).await?;
    Ok(())
}

impl MediaStore {
    /// Index the uses in content of this layout.
    pub fn with_usage(mut self, layout: Layout) -> Self {
        self.usage = Some(Arc::new(layout));
        self
    }

    /// Whether this site has content whose uses are indexed.
    pub fn indexes_usage(&self) -> bool {
        self.usage.is_some()
    }

    /// Build the index if it was never built, or was built for other
    /// content types. `Some(uses)` when it was built.
    pub async fn ensure_usage(&self) -> anyhow::Result<Option<usize>> {
        let Some(layout) = &self.usage else {
            return Ok(None);
        };
        let have: Option<String> = sql::USAGE_STATE.q().scalar_opt(&self.db).await?;
        if have.as_deref() == Some(layout.signature()?.as_str()) {
            return Ok(None);
        }
        self.rebuild_usage().await.map(Some)
    }

    /// Build the index anew from the items as they are; returns the uses.
    pub async fn rebuild_usage(&self) -> anyhow::Result<usize> {
        let Some(layout) = &self.usage else {
            return Ok(0);
        };
        let mut tx = self.db.begin().await?;
        // Waits for saves that already took their share of the lock, and
        // holds back those that will, until this commits. So a save is either seen by
        // the reads below or writes its own rows after them.
        sql::USAGE_LOCK.q().execute(&mut tx).await?;
        sql::USAGE_EMPTY.q().execute(&mut tx).await?;
        let mut n = 0;
        // The live rows of each type, then the drafts staged over them. The
        // table names come from the type registry (checked identifiers),
        // never from a request.
        let mut from: Vec<(&str, bool, String)> = Vec::new();
        for (ty, t) in &layout.types {
            let live = format!(
                "SELECT id, to_jsonb(c) FROM {} c WHERE id > $1 AND $2 <> ''
                 ORDER BY id LIMIT 500",
                t.table
            );
            from.push((ty, false, live));
            if !layout.staged.is_empty() {
                let staged = format!(
                    "SELECT item_id, fields FROM {} WHERE item_id > $1 AND item_type = $2
                     ORDER BY item_id LIMIT 500",
                    layout.staged
                );
                from.push((ty, true, staged));
            }
        }
        for (ty, staged, rows_after) in from {
            let mut last = 0i64;
            loop {
                let rows: Vec<(i64, sqlx::types::Json<Map<String, Json>>)> =
                    engine_db::query(rows_after.as_str())
                        .bind(last)
                        .bind(ty)
                        .fetch_all(&mut tx)
                        .await?;
                let Some(end) = rows.last().map(|r| r.0) else {
                    break;
                };
                last = end;
                let uses: Vec<(i64, Use)> = rows
                    .iter()
                    .flat_map(|(id, row)| layout.uses(ty, &row.0).into_iter().map(|u| (*id, u)))
                    .collect();
                n += uses.len();
                insert(&mut tx, ty, staged, uses.into_iter()).await?;
            }
        }
        sql::USAGE_BUILT
            .bind(layout.signature()?)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(n)
    }

    /// The items that use file `id`, by type and number.
    pub async fn used_by(&self, id: i64) -> anyhow::Result<Vec<UsedBy>> {
        let rows: Vec<(String, i64, String, bool)> =
            sql::USED_BY.bind(id).fetch_all(&self.db).await?;
        Ok(rows
            .into_iter()
            .map(|(content_type, item_id, fields, staged)| UsedBy {
                content_type,
                item_id,
                fields,
                staged,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn layout() -> Layout {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
        Layout {
            types: BTreeMap::from([(
                "post".to_string(),
                TypeLayout {
                    table: "content_post".into(),
                    media: set(&["cover"]),
                    text: set(&["body", "sections"]),
                },
            )]),
            blocks: BTreeMap::from([("hero".to_string(), set(&["image"]))]),
            base_url: "https://example.org/".into(),
            ..Default::default()
        }
    }

    #[test]
    fn finds_media_fields_blocks_and_addresses() {
        let row = json!({
            "cover": 3,
            "body": "![x](/media/4/a.jpg) and <img src=\"/media/5/b-320.jpg\"> \
                     https://example.org/media/6/c.pdf https://other.org/media/7/d.jpg \
                     /social/media/8/ /media/9 /media/x/",
            "sections": [
                {"type": "hero", "id": "a", "image": 10, "count": 11},
                {"type": "text", "body": "[pdf](/media/12/x.pdf)", "image": 13},
            ],
            "other": "/media/14/x.jpg",
        });
        let uses = layout().uses("post", row.as_object().unwrap());
        let got: Vec<(i64, &str)> = uses.iter().map(|(i, f)| (*i, f.as_str())).collect();
        assert_eq!(
            got,
            [
                (3, "cover"),
                (4, "body"),
                (5, "body"),
                (6, "body"),
                (10, "sections.hero"),
                (12, "sections.text"),
            ]
        );
        assert!(layout().uses("page", row.as_object().unwrap()).is_empty());
    }
}
