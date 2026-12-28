//! The media library's list and what works on many files: the search and its
//! filters, select mode with bulk changes, the folders, and the renditions
//! of one file. Same right as the rest of the library
//! ([`crate::media::allowed`]); every page works without a script.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Form, Router};
use engine_auth::Session;
use engine_auth::web::{FormData, see_other, url_encode};
use engine_core::i18n;
use engine_media::store::Named;
use engine_media::{Change, Filter, Folder, Folders, Media, MediaError, Pick, RightsAre, Within};
use minijinja::context;
use serde::Deserialize;

use crate::media::{UPLOADS, allowed, folder_sent, media_status, view};
use crate::{Admin, PER_PAGE, Pager};

/// The list's address. Everything but the page, the notice and select mode
/// narrows it.
#[derive(Deserialize, Default)]
pub(crate) struct ListQ {
    page: Option<i64>,
    #[serde(default)]
    q: String,
    #[serde(default)]
    tag: String,
    /// A folder's number, or `none`.
    #[serde(default)]
    folder: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    rights: String,
    /// Rights that end by this day.
    #[serde(default)]
    until: String,
    #[serde(default)]
    private: String,
    /// `expiring`: the older name of `rights=due`.
    #[serde(default)]
    filter: String,
    #[serde(default)]
    select: String,
    notice: Option<String>,
    n: Option<i64>,
    of: Option<i64>,
}

impl ListQ {
    /// The filter a bulk form carries along.
    fn sent(form: &FormData) -> ListQ {
        let v = |k: &str| form.get(k).unwrap_or("").to_string();
        ListQ {
            q: v("q"),
            tag: v("in_tag"),
            folder: v("in_folder"),
            kind: v("kind"),
            rights: v("rights"),
            until: v("until"),
            select: "1".into(),
            ..Default::default()
        }
    }

    fn rights(&self) -> &str {
        if self.filter == "expiring" {
            "due"
        } else {
            &self.rights
        }
    }

    fn filter(&self, folders: &Folders) -> Result<Filter, MediaError> {
        Filter {
            private: self.private == "1",
            family: Some(self.kind.clone()).filter(|k| k == "image" || k == "pdf"),
            text: self.q.clone(),
            tag: self.tag.clone(),
            within: match self.folder.as_str() {
                "" => None,
                "none" => Some(Within::None),
                id => {
                    let tree = folders.under(id.parse().unwrap_or(0));
                    Some(Within::Folders(tree.iter().map(|f| f.id).collect()))
                }
            },
            rights: match self.rights() {
                "open" => Some(RightsAre::Open),
                "soon" => Some(RightsAre::Soon),
                "expired" => Some(RightsAre::Expired),
                "due" => Some(RightsAre::Due),
                _ => None,
            },
            ends_by: Some(self.until.clone()),
        }
        .checked()
    }

    /// What narrows the list, as it goes into addresses.
    fn narrowing(&self) -> Vec<(&'static str, &str)> {
        let all = [
            ("q", self.q.trim()),
            ("tag", self.tag.trim()),
            ("folder", self.folder.as_str()),
            ("kind", self.kind.as_str()),
            ("rights", self.rights()),
            ("until", self.until.as_str()),
            ("private", self.private.as_str()),
        ];
        all.into_iter().filter(|(_, v)| !v.is_empty()).collect()
    }

    fn href(&self, more: &str) -> String {
        let mut out = String::from("/admin/media/?");
        for (k, v) in self.narrowing() {
            out.push_str(&format!("{k}={}&", url_encode(v)));
        }
        out.push_str(more);
        out.trim_end_matches(['&', '?']).to_string()
    }
}

/// Why the list is shown again.
pub(crate) enum Problem {
    Upload(String),
    Bulk(String, FormData),
}

/// `[{id, path}]` for a select of folders.
pub(crate) fn folder_options(all: &Folders) -> Vec<minijinja::Value> {
    all.iter()
        .map(|f| context! { id => f.id.to_string(), path => f.path })
        .collect()
}

pub(crate) async fn list_page(
    a: &Admin,
    s: &Session,
    q: &ListQ,
    status: StatusCode,
    problem: Option<Problem>,
) -> Response {
    let Some(store) = a.media() else {
        return a.not_found(s);
    };
    let folders = match store.folders().await {
        Ok(f) => f,
        Err(e) => return a.error(s, e),
    };
    // A day that is none: say so, and never show more than was asked for.
    let filter = match q.filter(&folders) {
        Ok(f) => f,
        Err(e) => {
            let title = i18n::t("admin-media", &[]);
            return a.message(s, media_status(&e), &title, &e.to_string());
        }
    };
    let total = match store.search_count(&filter).await {
        Ok(n) => n,
        Err(e) => return a.error(s, e),
    };
    let select = q.select == "1" && !filter.private;
    let more = if select { "&select=1" } else { "" };
    let pager = Pager::new(q.page.unwrap_or(1), total, |p| {
        q.href(&format!("page={p}{more}"))
    });
    let items = match store.search(&filter, PER_PAGE, pager.offset()).await {
        Ok(v) => v,
        Err(e) => return a.error(s, e),
    };
    let (error, bulk_error, sent) = match problem {
        Some(Problem::Upload(e)) => (Some(e), None, FormData::default()),
        Some(Problem::Bulk(e, form)) => (None, Some(e), form),
        None => (None, None, FormData::default()),
    };
    let ticked = sent.all("id");
    let items: Vec<_> = items
        .iter()
        .map(|m| {
            context! {
                ticked => ticked.contains(&m.id.to_string().as_str()),
                folder => m.folder_id.and_then(|f| folders.get(f)).map(|f| &f.path),
                ..view(m)
            }
        })
        .collect();
    let v = |k: &str| sent.get(k).unwrap_or("").to_string();
    let bulk = context! {
        scope => v("scope"), to => v("to"), tag => v("tag"), ends => v("ends"), end => v("end"),
        rights_note => v("rights_note"), credit => v("credit"),
    };
    let cfg = store.config();
    a.page(
        status,
        "admin/media.html",
        a.base(s, "Media"),
        context! {
            items, pager, error, bulk_error, bulk, select,
            folders => folder_options(&folders),
            q => q.q, tag => q.tag, folder => q.folder, kind => q.kind,
            rights => q.rights(), until => q.until, private => filter.private,
            // Which of the filters below the fold are in use.
            narrowed => !q.narrowing().is_empty(),
            detailed => [&q.tag, &q.kind, &q.until].iter().any(|v| !v.is_empty())
                || !q.rights().is_empty(),
            select_href => q.href("select=1"), done_href => q.href(""),
            soon_days => engine_media::library::SOON_DAYS,
            notice => q.notice, n => q.n.unwrap_or(0), of => q.of.unwrap_or(0),
            max_mb => cfg.max_mb, max_megapixels => cfg.max_megapixels,
            // For the script: photos are made no larger than the widest
            // copy the server makes (no width when it makes none).
            max_width => cfg.widths.iter().max(), jpeg_quality => cfg.jpeg_quality,
            upload_note => engine_auth::web::UPLOAD_NOTE, uploads => UPLOADS,
        },
    )
}

pub(crate) async fn list(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<ListQ>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    list_page(&a, &s, &q, StatusCode::OK, None).await
}

/// The change a bulk form asks for; its button is `action`.
fn change_sent(form: &FormData) -> Result<Change, MediaError> {
    let v = |k: &str| form.get(k).unwrap_or("").trim().to_string();
    let given = |k: &str| Some(v(k)).filter(|t| !t.is_empty());
    Ok(match form.get("action").unwrap_or("") {
        "move" => match v("to").as_str() {
            "" => {
                return Err(MediaError::Invalid(i18n::t(
                    "admin-media-choose-folder",
                    &[],
                )));
            }
            "none" => Change::Move(None),
            id => Change::Move(folder_sent(id)?),
        },
        "tag" => Change::Tag(v("tag")),
        "untag" => Change::Untag(v("tag")),
        "rights" => Change::Rights {
            ends: match v("ends").as_str() {
                "on" if v("end").is_empty() => {
                    return Err(MediaError::Invalid(i18n::t("admin-media-give-day", &[])));
                }
                "on" => Some(given("end")),
                "never" => Some(None),
                _ => None,
            },
            note: given("rights_note"),
            credit: given("credit"),
        },
        _ => {
            return Err(MediaError::Invalid(
                "choose what to change: the folder, a keyword or the rights".into(),
            ));
        }
    })
}

/// `POST /admin/media/bulk/`: one change to the ticked files (`id`), or with
/// `scope=all` to everything the filter in the form matches. That is refused
/// when it no longer matches as many files (`total`) as the page showed.
pub(crate) async fn bulk(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let Some(store) = a.media() else {
        return a.not_found(&s);
    };
    let q = ListQ::sent(&form);
    let done = async {
        let change = change_sent(&form)?;
        let pick = if form.get("scope") == Some("all") {
            Pick::Matching {
                filter: q.filter(&store.folders().await?)?,
                shown: form.get("total").and_then(|n| n.parse().ok()).unwrap_or(-1),
            }
        } else {
            let ids = form.all("id");
            Pick::Ids(ids.iter().filter_map(|v| v.parse().ok()).collect())
        };
        let rights = matches!(change, Change::Rights { .. });
        Ok::<_, MediaError>((store.apply(pick, change).await?, rights))
    };
    match done.await {
        Ok((n, rights)) => {
            // Moving many files off the site (or back) can take a while;
            // what a restart cuts short, the next sweep finishes.
            if rights {
                let store = store.clone();
                tokio::spawn(async move {
                    if let Err(e) = store.apply_rights().await {
                        eprintln!("media: applying rights: {e:#}");
                    }
                });
            }
            let more = format!("notice=changed&n={}&of={}", n.changed, n.picked);
            see_other(&q.href(&more))
        }
        Err(MediaError::Other(e)) => a.error(&s, e),
        Err(e) => {
            let problem = Problem::Bulk(e.to_string(), form);
            list_page(&a, &s, &q, media_status(&e), Some(problem)).await
        }
    }
}

/// The renditions on a file's page: those made with their address, the
/// others with the address that makes them.
pub(crate) fn shown(m: &Media, all: &[Named<'_>]) -> Vec<minijinja::Value> {
    all.iter()
        .map(|(name, r, crop)| {
            let made = crop.as_ref().and_then(|c| {
                let (w, h) = *c.sizes.last()?;
                let small = c.sizes.first().map_or(w, |s| s.0);
                let url = |w| format!("/media/{}/{}", m.id, m.crop_file(&c.ratio, &c.key, w));
                Some(context! { url => url(w), small => url(small), width => w, height => h })
            });
            context! {
                name, ratio => r.ratio, width => r.width, made,
                make => format!("/admin/media/{}/rendition/{name}/", m.id),
            }
        })
        .collect()
}

/// `GET /admin/media/<id>/rendition/<name>/`: to the rendition's own
/// address, made first if no page has asked for it yet.
pub(crate) async fn rendition(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((id, name)): Path<(i64, String)>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let Some((store, shape)) = a.media().and_then(|st| Some((st, st.rendition(&name)?))) else {
        return a.not_found(&s);
    };
    let made = match store.get(id).await {
        Ok(Some(m)) => store.crop(&m, shape).await.map(|c| c.map(|c| (m, c))),
        Ok(None) => Ok(None),
        Err(e) => Err(e),
    };
    match made {
        Ok(Some((m, c))) => {
            let width = c.sizes.last().map_or(0, |s| s.0);
            let file = m.crop_file(&c.ratio, &c.key, width);
            let mut r = see_other(&format!("/media/{id}/{file}"));
            let no_store = HeaderValue::from_static("no-store");
            r.headers_mut().insert(header::CACHE_CONTROL, no_store);
            r
        }
        Ok(None) => a.not_found(&s),
        Err(e) => a.error(&s, e),
    }
}

/// The tree as nested lists, each folder with how many files are in it and
/// below.
fn nested(all: &[Folder], files: &std::collections::HashMap<i64, i64>) -> Vec<minijinja::Value> {
    let mut out = Vec::new();
    let mut rest = all;
    while let Some((f, after)) = rest.split_first() {
        let below = after.iter().take_while(|x| x.depth > f.depth).count();
        let n: i64 = rest[..=below].iter().filter_map(|x| files.get(&x.id)).sum();
        out.push(context! {
            id => f.id, name => f.name, files => n, inside => nested(&after[..below], files),
        });
        rest = &after[below..];
    }
    out
}

async fn folders_page(
    a: &Admin,
    s: &Session,
    status: StatusCode,
    notice: Option<String>,
    problem: Option<(String, &FormData)>,
) -> Response {
    let Some(store) = a.media() else {
        return a.not_found(s);
    };
    let (all, files) = match (store.folders().await, store.folder_files().await) {
        (Ok(f), Ok(n)) => (f, n),
        (Err(e), _) | (_, Err(e)) => return a.error(s, e),
    };
    let (error, name, parent) = match &problem {
        Some((e, f)) => (Some(e), f.get("name"), f.get("parent")),
        None => (None, None, None),
    };
    a.page(
        status,
        "admin/media_folders.html",
        a.base(s, &i18n::t("admin-media-folders", &[])),
        context! {
            tree => nested(all.all(), &files), folders => folder_options(&all),
            notice, error, name, parent,
        },
    )
}

#[derive(Deserialize)]
pub(crate) struct FoldersQ {
    notice: Option<String>,
}

pub(crate) async fn folders(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<FoldersQ>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    folders_page(&a, &s, StatusCode::OK, q.notice, None).await
}

pub(crate) async fn folder_add(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let Some(store) = a.media() else {
        return a.not_found(&s);
    };
    let added = match folder_sent(form.get("parent").unwrap_or("")) {
        Ok(parent) => {
            store
                .add_folder(parent, form.get("name").unwrap_or(""))
                .await
        }
        Err(e) => Err(e),
    };
    match added {
        Ok(_) => see_other("/admin/media/folders/?notice=saved"),
        Err(MediaError::Other(e)) => a.error(&s, e),
        Err(e) => {
            let problem = Some((e.to_string(), &form));
            folders_page(&a, &s, media_status(&e), None, problem).await
        }
    }
}

async fn folder_page(
    a: &Admin,
    s: &Session,
    id: i64,
    status: StatusCode,
    problem: Option<(String, &FormData)>,
) -> Response {
    let Some(store) = a.media() else {
        return a.not_found(s);
    };
    let all = match store.folders().await {
        Ok(f) => f,
        Err(e) => return a.error(s, e),
    };
    let Some(f) = all.get(id) else {
        return a.not_found(s);
    };
    // Not into itself or anything in it.
    let own = all.under(id);
    let places: Vec<_> = all
        .iter()
        .filter(|p| !own.iter().any(|o| o.id == p.id))
        .map(|p| context! { id => p.id.to_string(), path => p.path })
        .collect();
    let sent = |k: &str| {
        problem
            .as_ref()
            .and_then(|(_, f)| f.get(k))
            .map(String::from)
    };
    let name = sent("name").unwrap_or_else(|| f.name.clone());
    let parent =
        sent("parent").unwrap_or_else(|| f.parent.map(|p| p.to_string()).unwrap_or_default());
    a.page(
        status,
        "admin/media_folder.html",
        a.base(s, &f.name),
        context! {
            id, path => f.path, title => f.name, name, parent, folders => places,
            error => problem.as_ref().map(|(e, _)| e),
        },
    )
}

pub(crate) async fn folder(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    folder_page(&a, &s, id, StatusCode::OK, None).await
}

/// Rename and move, or with `action=delete` delete.
pub(crate) async fn folder_save(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let Some(store) = a.media() else {
        return a.not_found(&s);
    };
    let delete = form.get("action") == Some("delete");
    let done = if delete {
        store.delete_folder(id).await
    } else {
        match folder_sent(form.get("parent").unwrap_or("")) {
            Ok(p) => {
                store
                    .set_folder(id, p, form.get("name").unwrap_or(""))
                    .await
            }
            Err(e) => Err(e),
        }
    };
    match done {
        Ok(()) => see_other(if delete {
            "/admin/media/folders/?notice=deleted"
        } else {
            "/admin/media/folders/?notice=saved"
        }),
        Err(MediaError::Other(e)) => a.error(&s, e),
        Err(MediaError::NotFound) => a.not_found(&s),
        Err(e) => {
            let problem = Some((e.to_string(), &form));
            folder_page(&a, &s, id, media_status(&e), problem).await
        }
    }
}

pub(crate) fn routes(r: Router<Admin>) -> Router<Admin> {
    r.route("/admin/media/bulk/", post(bulk))
        .route("/admin/media/folders/", get(folders).post(folder_add))
        .route("/admin/media/folders/{id}/", get(folder).post(folder_save))
        .route("/admin/media/{id}/rendition/{name}/", get(rendition))
}
