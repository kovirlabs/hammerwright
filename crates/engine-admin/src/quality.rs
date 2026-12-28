//! Quality checks before publish as workflow and release gates (spec
//! v1.2). The checks themselves are `engine_content::quality`; pages are
//! rendered and links resolved by the site's renderer
//! ([`Preview::quality`]).
//!
//! - The workflow's last approval checks the item's page: on the
//!   published site, or, for a member of an open release, on the
//!   release's whole site. A block refuses the approval; a warning needs
//!   a reason from the approver (who may publish the type, as the last
//!   step requires), recorded in the audit log.
//! - Publishing a release (now or when due) checks every member's page on
//!   the release's whole site, so links between its drafts resolve. A
//!   block refuses it (a due release is held and its owners told);
//!   warnings are shown and noted in the publish's audit row: they were
//!   accepted, with a reason, when each member's last approval cleared it.
//! - Nobody waives a block: admins, super-admins and developers hold no
//!   content rights (D039, D052) and an editor's reason only covers
//!   warnings. A check's severity is changed on the workflow definition.

use engine_content::quality::{Check, Report, Rules, Severity};
use engine_content::store::Item;
use engine_content::types::TypeDef;
use minijinja::{Value, context};

use crate::preview::Preview;
use crate::workflow::{Def, definition_for};

/// The rules for `item`: its workflow definition's, else the defaults.
pub fn rules_for(defs: &[Def], t: &TypeDef, item: &Item) -> Rules {
    definition_for(defs, t, item)
        .map(|d| Rules::parse(&d.quality))
        .unwrap_or_default()
}

/// One checked page: the item and its report.
pub struct Checked {
    pub item_type: String,
    pub item_id: i64,
    pub title: String,
    pub report: Report,
}

/// Check `drafts[i]` for each index in `which` (all when `None`) through
/// the renderer. `key` names a release's whole site (see
/// [`Preview::quality`]). Types without a page have nothing to check.
pub async fn check(
    p: &dyn Preview,
    reg: &engine_content::Registry,
    defs: &[Def],
    key: Option<String>,
    drafts: Vec<Item>,
    which: Option<&[usize]>,
) -> anyhow::Result<Vec<Checked>> {
    let idx: Vec<usize> = match which {
        Some(w) => w.to_vec(),
        None => (0..drafts.len()).collect(),
    };
    let mut asked = Vec::with_capacity(idx.len());
    let mut meta = Vec::with_capacity(idx.len());
    for i in idx {
        let Some(item) = drafts.get(i) else { continue };
        let Some(t) = reg.get(&item.content_type) else {
            continue;
        };
        asked.push((i, rules_for(defs, t, item)));
        meta.push((
            item.content_type.clone(),
            item.id,
            crate::content::title_of(t, item),
        ));
    }
    let reports = p.quality(key, drafts, asked).await?;
    Ok(meta
        .into_iter()
        .zip(reports)
        .filter_map(|((item_type, item_id, title), r)| {
            r.map(|report| Checked {
                item_type,
                item_id,
                title,
                report,
            })
        })
        .collect())
}

fn label(c: Check) -> String {
    engine_core::i18n::t(&format!("admin-q-check-{}", c.as_str()), &[])
}

/// One line per finding, for a failure reason or an audit note:
/// `"<item>: <check> <detail>"`, blocks only or all.
pub fn summary(list: &[Checked], blocks_only: bool) -> String {
    let mut out = Vec::new();
    for c in list {
        for f in &c.report.findings {
            if blocks_only && f.severity != Severity::Block {
                continue;
            }
            let mut line = format!("{} #{}: {}", c.item_type, c.item_id, label(f.check));
            if !f.detail.is_empty() {
                line.push_str(" (");
                line.push_str(&f.detail);
                line.push(')');
            }
            out.push(line);
        }
    }
    out.join("; ")
}

pub fn blocks(list: &[Checked]) -> bool {
    list.iter().any(|c| c.report.blocks())
}

pub fn warns(list: &[Checked]) -> bool {
    list.iter().any(|c| c.report.warns())
}

/// The results panel's data (`admin/_quality.html`): each page's
/// findings with text labels, blocks first, and its external links.
pub fn panel(list: &[Checked]) -> Value {
    let pages: Vec<Value> = list
        .iter()
        .map(|c| {
            let mut fs: Vec<_> = c.report.findings.iter().collect();
            fs.sort_by_key(|f| f.severity != Severity::Block);
            let findings: Vec<Value> = fs
                .iter()
                .map(|f| {
                    context! {
                        block => f.severity == Severity::Block,
                        severity => engine_core::i18n::t(
                            &format!("admin-q-sev-{}", f.severity.as_str()), &[]),
                        check => label(f.check),
                        hint => engine_core::i18n::t(&format!("admin-q-check-{}-hint", f.check.as_str()), &[]),
                        detail => f.detail.clone(),
                    }
                })
                .collect();
            context! {
                title => c.title.clone(),
                url => format!("/admin/content/{}/{}/", c.item_type, c.item_id),
                findings,
                external => c.report.external.clone(),
            }
        })
        .collect();
    context! {
        pages,
        blocks => blocks(list),
        warns => warns(list),
        clean => list.iter().all(|c| c.report.findings.is_empty()),
    }
}

/// The severity choices of a definition's form: each check with its
/// current and default severity.
pub fn form_rows(rules: &Rules) -> Vec<Value> {
    Check::ALL
        .into_iter()
        .map(|c| {
            context! {
                name => c.as_str(),
                label => label(c),
                block => rules.get(c) == Severity::Block,
                default_block => c.default_severity() == Severity::Block,
            }
        })
        .collect()
}

/// Check `item`'s page before its last approval: on the published site,
/// or for a member of an open release on the release's whole site (the
/// item as given in place of its stored row). `None` when the server has
/// no renderer.
pub(crate) async fn for_item(
    a: &crate::Admin,
    defs: &[Def],
    item: &Item,
) -> anyhow::Result<Option<Vec<Checked>>> {
    let Some(p) = a.preview() else {
        return Ok(None);
    };
    let store = a.store();
    let rel = crate::releases::open_release_of(store.db(), &item.content_type, item.id).await?;
    let (key, drafts, at) = match rel {
        Some(id) => {
            let (key, mut drafts) = crate::releases::site_drafts(store, id).await?;
            let at = match drafts
                .iter()
                .position(|d| d.content_type == item.content_type && d.id == item.id)
            {
                Some(i) => {
                    drafts[i] = item.clone();
                    i
                }
                None => {
                    drafts.push(item.clone());
                    drafts.len() - 1
                }
            };
            (Some(key), drafts, at)
        }
        None => (None, vec![item.clone()], 0),
    };
    check(&**p, store.registry(), defs, key, drafts, Some(&[at]))
        .await
        .map(Some)
}
