//! The media library (`media` feature): `/admin/media/`.
//!
//! Upload (multipart, checked by `engine_media`), list with type filter and
//! paging, `?filter=expiring` (rights that ended or end soon), describe
//! (texts, rights, focal point; version-checked), where a file is used,
//! delete (asking first when it is used), and download of private files
//! (form attachments). Who: anyone who may create or edit
//! some content type ([`engine_auth::Access::can_manage_media`]).
//!
//! The form takes a file in one request and needs no script. The page's own
//! script (`assets/upload.mjs`) makes large photos smaller and sends the file
//! in parts to `/admin/api/media/uploads/` and go on where a lost
//! connection left off: the core of the tus protocol 1.0 with its creation,
//! expiration and termination extensions (<https://tus.io>), and a `finish/`
//! of our own (docs, "Uploads that continue"; [`engine_media::partial`]).
//! Every one of those requests needs the session, the media right and the
//! CSRF token in `X-CSRF-Token`; errors are JSON.

use crate::Refusal;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, head, post};
use axum::{Form, Router};
use engine_auth::web::{FormData, csrf_ok, forbidden_csrf, see_other};
use engine_auth::{Action, Session};
use engine_content::store::{ListQuery, Status};
use engine_core::i18n;
use engine_media::upload::{body_limit, read_multipart};
use engine_media::{
    Details, ImageData, Media, MediaError, PartialError, Partials, Progress, Rights, Upload,
};
use minijinja::context;
use serde::Deserialize;
use serde_json::json;

use crate::blocksapi::{self, json_response};
use crate::{Admin, PER_PAGE, Pager};

#[derive(Deserialize)]
pub(crate) struct ListQ {
    page: Option<i64>,
    kind: Option<String>,
    private: Option<String>,
    filter: Option<String>,
    notice: Option<String>,
}

fn allowed(a: &Admin, s: &Session) -> Result<(), Refusal> {
    if s.access.can_manage_media() {
        Ok(())
    } else {
        Err(Box::new(a.forbidden(s, "use the media library")))
    }
}

/// What an editor should know about a file's rights, in the request's
/// language: withdrawn, ended or ending soon.
pub(crate) fn flag(m: &Media) -> Option<String> {
    if m.withdrawn_at.is_some() {
        return Some(i18n::t("admin-media-withdrawn", &[]));
    }
    let id = match m.rights() {
        Rights::Fine => return None,
        Rights::Soon => "admin-media-rights-soon",
        Rights::Expired => "admin-media-rights-expired",
    };
    let date = m.rights_expires.as_deref().unwrap_or("");
    Some(i18n::t(
        id,
        &[("date", i18n::fluent::Arg::Str(date.into()))],
    ))
}

fn view(m: &Media) -> minijinja::Value {
    let icon = match m.rights() {
        _ if m.withdrawn_at.is_some() => "✕",
        Rights::Expired => "⚠",
        _ => "◷",
    };
    context! {
        flag => flag(m).map(|text| context! { icon, text }), withdrawn => m.withdrawn_at.is_some(),
        title => m.title, credit => m.credit,
        id => m.id, name => m.file_name(), original_name => m.original_name, mime => m.mime,
        kb => (m.bytes + 1023) / 1024, width => m.width, height => m.height, alt => m.alt,
        private => m.private, version => m.version, created_at => m.created_at,
        is_image => m.is_image(), url => m.url(), srcset => m.srcset(),
        thumb => m.variants.first().and_then(|w| m.variant_url(*w)).or_else(|| m.url()),
        variants => m.variants.iter().filter_map(|w| m.variant_url(*w).map(|u| context! { width => w, url => u })).collect::<Vec<_>>(),
        data => ImageData::of(m).map(|d| minijinja::Value::from_serialize(&d)),
    }
}

async fn list_page(
    a: &Admin,
    s: &Session,
    q: &ListQ,
    status: StatusCode,
    error: Option<String>,
) -> Response {
    let Some(store) = a.media() else {
        return a.not_found(s);
    };
    let kind = q.kind.as_deref().filter(|k| ["image", "pdf"].contains(k));
    let private = q.private.as_deref() == Some("1");
    let expiring = q.filter.as_deref() == Some("expiring");
    let (kind, private) = if expiring {
        (None, false)
    } else {
        (kind, private)
    };
    let total = if expiring {
        store.expiring_count().await
    } else {
        store.count(private, kind).await
    };
    let total = match total {
        Ok(n) => n,
        Err(e) => return a.error(s, e),
    };
    let href = |p: i64| {
        format!(
            "/admin/media/?page={p}{}{}{}",
            if expiring { "&filter=expiring" } else { "" },
            kind.map(|k| format!("&kind={k}")).unwrap_or_default(),
            if private { "&private=1" } else { "" }
        )
    };
    let pager = Pager::new(q.page.unwrap_or(1), total, href);
    let items = if expiring {
        store.expiring(PER_PAGE, pager.offset()).await
    } else {
        store.list(private, kind, PER_PAGE, pager.offset()).await
    };
    let items = match items {
        Ok(v) => v,
        Err(e) => return a.error(s, e),
    };
    let items: Vec<_> = items.iter().map(view).collect();
    let cfg = store.config();
    a.page(
        status,
        "admin/media.html",
        a.base(s, "Media"),
        context! {
            items, pager, kind, private, expiring, error,
            soon_days => engine_media::library::SOON_DAYS,
            notice => q.notice,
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

pub(crate) async fn upload(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    mp: Multipart,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let Some(store) = a.media() else {
        return a.not_found(&s);
    };
    let q = ListQ {
        page: None,
        kind: None,
        private: None,
        filter: None,
        notice: None,
    };
    let parts = match read_multipart(mp, store.config().max_bytes(), 1).await {
        Ok(p) => p,
        Err(MediaError::Other(e)) => return a.error(&s, e),
        Err(e) => {
            let status = media_status(&e);
            return list_page(&a, &s, &q, status, Some(e.to_string())).await;
        }
    };
    // The CSRF token travels in the multipart body.
    if !csrf_ok(&s, &headers, &FormData(parts.fields.clone())) {
        return forbidden_csrf(a.ui());
    }
    let alt = parts
        .fields
        .iter()
        .rev()
        .find(|(k, _)| k == "alt")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let Some(file) = parts.files.first() else {
        return list_page(
            &a,
            &s,
            &q,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("Choose a file to upload.".into()),
        )
        .await;
    };
    match store
        .upload(Upload {
            bytes: &file.bytes,
            filename: &file.filename,
            alt,
            private: false,
            uploaded_by: Some(s.user.id),
            upload_id: None,
        })
        .await
    {
        Ok(m) => see_other(&format!("/admin/media/{}/?notice=uploaded", m.id)),
        Err(MediaError::Other(e)) => a.error(&s, e),
        Err(e) => list_page(&a, &s, &q, media_status(&e), Some(e.to_string())).await,
    }
}

fn media_status(e: &MediaError) -> StatusCode {
    match e {
        MediaError::TooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
        MediaError::Refused(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        MediaError::Later(_) => StatusCode::SERVICE_UNAVAILABLE,
        MediaError::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
        MediaError::Conflict { .. } => StatusCode::CONFLICT,
        MediaError::NotFound => StatusCode::NOT_FOUND,
        MediaError::Other(e) if engine_db::health::is_unavailable_any(e) => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        MediaError::Other(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

#[derive(Deserialize)]
pub(crate) struct ItemQ {
    notice: Option<String>,
}

/// Used-by items named on a file's page.
const USED_SHOWN: usize = 20;

/// Where file `m` is used: the items this account may see by name, the rest
/// as a number. `None` without an index or for a private file.
async fn used(a: &Admin, s: &Session, m: &Media) -> anyhow::Result<Option<minijinja::Value>> {
    let Some(store) = a.media().filter(|st| st.indexes_usage() && !m.private) else {
        return Ok(None);
    };
    let all = store.used_by(m.id).await?;
    let mut items = Vec::new();
    let shown: Vec<_> = all
        .iter()
        .filter(|u| s.access.can(&u.content_type, Action::View))
        .take(USED_SHOWN)
        .collect();
    // One query per content type (the uses come sorted by it).
    for group in shown.chunk_by(|x, y| x.content_type == y.content_type) {
        let ty = &group[0].content_type;
        let Some(t) = a.store().registry().get(ty) else {
            continue;
        };
        let q = ListQuery {
            ids: Some(group.iter().map(|u| u.item_id).collect()),
            limit: Some(USED_SHOWN as i64),
            ..Default::default()
        };
        for i in a.store().list(ty, &q).await? {
            let fields = group.iter().find(|u| u.item_id == i.id).map(|u| &u.fields);
            items.push(context! {
                url => crate::content::edit_url(ty, i.id), title => crate::content::title_of(t, &i),
                type => t.label, draft => i.status == Status::Draft, fields,
            });
        }
    }
    let more = all.len() - items.len();
    Ok(Some(context! { total => all.len(), items, more }))
}

/// The form's fields as saved.
fn fields_of(m: &Media) -> minijinja::Value {
    let d = Details::of(m);
    let percent = |v: f64| format!("{:.0}", v * 100.0);
    context! {
        alt => d.alt, title => d.title, caption => d.caption, credit => d.credit,
        keywords => d.keywords, rights_note => d.rights_note,
        rights_expires => d.rights_expires.unwrap_or_default(),
        focal_x => d.focal.map(|f| percent(f.0)).unwrap_or_default(),
        focal_y => d.focal.map(|f| percent(f.1)).unwrap_or_default(),
    }
}

/// The form's fields as sent, to show again with an error.
fn fields_sent(form: &FormData) -> minijinja::Value {
    let v = |k: &str| form.get(k).unwrap_or("").to_string();
    context! {
        alt => v("alt"), title => v("title"), caption => v("caption"), credit => v("credit"),
        keywords => v("keywords"), rights_note => v("rights_note"),
        rights_expires => v("rights_expires"), focal_x => v("focal_x"), focal_y => v("focal_y"),
    }
}

/// The details a form asks for. A PDF's form has no focal point.
fn details_sent(form: &FormData) -> Result<Details, MediaError> {
    let v = |k: &str| form.get(k).unwrap_or("").trim().to_string();
    let percent = |s: String| s.parse::<f64>().map(|n| n / 100.0);
    let focal = match (v("focal_x"), v("focal_y")) {
        (x, y) if x.is_empty() && y.is_empty() => None,
        (x, y) => match (percent(x), percent(y)) {
            (Ok(x), Ok(y)) => Some((x, y)),
            _ => {
                return Err(MediaError::Invalid(i18n::t("admin-media-focal-both", &[])));
            }
        },
    };
    Ok(Details {
        alt: v("alt"),
        title: v("title"),
        caption: v("caption"),
        credit: v("credit"),
        rights_note: v("rights_note"),
        rights_expires: Some(v("rights_expires")),
        keywords: v("keywords"),
        focal,
    })
}

async fn item_page(
    a: &Admin,
    s: &Session,
    id: i64,
    status: StatusCode,
    notice: Option<String>,
    error: Option<String>,
    sent: Option<&FormData>,
) -> Response {
    let Some(store) = a.media() else {
        return a.not_found(s);
    };
    let m = match store.get(id).await {
        Ok(Some(m)) => m,
        Ok(None) => return a.not_found(s),
        Err(e) => return a.error(s, e),
    };
    let used = match used(a, s, &m).await {
        Ok(u) => u,
        Err(e) => return a.error(s, e),
    };
    let f = sent.map_or_else(|| fields_of(&m), fields_sent);
    a.page(
        status,
        "admin/media_item.html",
        a.base(s, &m.file_name()),
        context! { m => view(&m), f, used, notice, error },
    )
}

pub(crate) async fn item(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
    Query(q): Query<ItemQ>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    item_page(&a, &s, id, StatusCode::OK, q.notice, None, None).await
}

pub(crate) async fn save(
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
    let version: i32 = form
        .get("_version")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let saved = match details_sent(&form) {
        Ok(d) => store.set_details(id, version, &d).await,
        Err(e) => Err(e),
    };
    match saved {
        Ok(_) => see_other(&format!("/admin/media/{id}/?notice=saved")),
        Err(MediaError::Other(e)) => a.error(&s, e),
        Err(e) => {
            let (status, message) = (media_status(&e), Some(e.to_string()));
            item_page(&a, &s, id, status, None, message, Some(&form)).await
        }
    }
}

pub(crate) async fn delete(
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
    let version: i32 = form
        .get("_version")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    // Used by content: ask first (the page's box), whoever sends this.
    if form.get("used").is_none() && store.indexes_usage() {
        match store.used_by(id).await {
            Ok(u) if u.is_empty() => {}
            Ok(_) => {
                let message = Some(i18n::t("admin-media-delete-ask", &[]));
                return item_page(&a, &s, id, StatusCode::CONFLICT, None, message, None).await;
            }
            Err(e) => return a.error(&s, e),
        }
    }
    match store.delete(id, version).await {
        Ok(()) => see_other("/admin/media/?notice=deleted"),
        Err(MediaError::Other(e)) => a.error(&s, e),
        Err(e) => {
            let (status, message) = (media_status(&e), Some(e.to_string()));
            item_page(&a, &s, id, status, None, message, None).await
        }
    }
}

/// `GET /admin/media/<id>/file`: the file itself, private ones included,
/// always as a download with the safe headers.
pub(crate) async fn file(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(store) = a.media() else {
        return a.not_found(&s);
    };
    let m = match store.get(id).await {
        Ok(Some(m)) => m,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    // Private files are form attachments: for people who read submissions.
    let ok = if m.private {
        s.access.can_manage_forms()
    } else {
        s.access.can_manage_media()
    };
    if !ok {
        return a.forbidden(&s, "open this file");
    }
    // Held until a scan or a moderator clears it: nobody downloads it.
    if m.quarantine.is_some() {
        return a.message(
            &s,
            StatusCode::CONFLICT,
            "In quarantine",
            "This file is in quarantine: release it from the moderation queue \
             (/admin/moderation/) before it can be downloaded.",
        );
    }
    // A visitor's file is handed out from the user-content origin when
    // there is one: never from the admin's own origin.
    if m.private
        && let Some(link) = store.user_content_link(&m)
    {
        return see_other(&link);
    }
    let Some(kind) = m.kind() else {
        return a.not_found(&s);
    };
    let bytes = match store.read(&m).await {
        Ok(b) => b,
        Err(e) => return a.error(&s, e),
    };
    let mut resp = bytes.into_response();
    let h = resp.headers_mut();
    for (k, v) in engine_media::web::safe_headers(kind) {
        h.insert(k, v);
    }
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{}\"", m.file_name())) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    resp
}

const TUS: &str = "1.0.0";
const TUS_RESUMABLE: HeaderName = HeaderName::from_static("tus-resumable");
const UPLOAD_OFFSET: HeaderName = HeaderName::from_static("upload-offset");
const UPLOAD_LENGTH: HeaderName = HeaderName::from_static("upload-length");
const UPLOAD_EXPIRES: HeaderName = HeaderName::from_static("upload-expires");
const UPLOADS: &str = "/admin/api/media/uploads/";

/// The gate of every request about an upload in parts.
async fn parts_gate(a: &Admin, headers: &HeaderMap) -> Result<(Partials, Session), Refusal> {
    let s = blocksapi::gated(a, headers).await?;
    let no = |status, code, message| Err(Box::new(blocksapi::error(status, code, message)));
    if !csrf_ok(&s, headers, &FormData::default()) {
        return no(
            StatusCode::FORBIDDEN,
            "csrf",
            "send the session's CSRF token in X-CSRF-Token, from this site",
        );
    }
    if !s.access.can_manage_media() {
        return no(
            StatusCode::FORBIDDEN,
            "forbidden",
            "your roles do not allow you to use the media library",
        );
    }
    let Some(store) = a.media() else {
        return no(StatusCode::NOT_FOUND, "not_found", "no media library");
    };
    Ok((store.partials(), s))
}

/// [`parts_gate`] for tus's own requests, which name their version.
async fn tus_gate(a: &Admin, headers: &HeaderMap) -> Result<(Partials, Session), Refusal> {
    let ok = parts_gate(a, headers).await?;
    if headers.get(TUS_RESUMABLE).is_none_or(|v| v != TUS) {
        let mut r = blocksapi::error(
            StatusCode::PRECONDITION_FAILED,
            "tus_version",
            "send Tus-Resumable: 1.0.0",
        );
        r.headers_mut().insert(
            HeaderName::from_static("tus-version"),
            HeaderValue::from_static(TUS),
        );
        return Err(Box::new(r));
    }
    Ok(ok)
}

fn part_error(e: PartialError) -> Response {
    let message = e.to_string();
    let offset = match e {
        PartialError::WrongOffset { offset } | PartialError::Incomplete { offset, .. } => {
            Some(offset)
        }
        _ => None,
    };
    let (status, code) = match e {
        PartialError::Media(MediaError::Other(e)) => return tus(blocksapi::server_error(e)),
        PartialError::Media(e) => (
            media_status(&e),
            match e {
                MediaError::TooLarge { .. } => "too_large",
                MediaError::Refused(_) => "refused",
                MediaError::Later(_) => "try_later",
                _ => "invalid",
            },
        ),
        PartialError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
        PartialError::WrongOffset { .. } => (StatusCode::CONFLICT, "wrong_offset"),
        PartialError::Incomplete { .. } => (StatusCode::CONFLICT, "incomplete"),
        PartialError::TooLong { .. } => (StatusCode::PAYLOAD_TOO_LARGE, "too_long"),
        PartialError::TooMany => (StatusCode::TOO_MANY_REQUESTS, "too_many_uploads"),
        PartialError::Busy => (StatusCode::LOCKED, "finishing"),
        PartialError::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid"),
    };
    let mut r = tus(blocksapi::error(status, code, &message));
    let h = r.headers_mut();
    if let Some(o) = offset {
        h.insert(UPLOAD_OFFSET, o.into());
    }
    match status {
        StatusCode::LOCKED => h.insert(header::RETRY_AFTER, HeaderValue::from_static("2")),
        StatusCode::SERVICE_UNAVAILABLE => {
            h.insert(header::RETRY_AFTER, HeaderValue::from_static("60"))
        }
        _ => None,
    };
    r
}

fn tus(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert(TUS_RESUMABLE, HeaderValue::from_static(TUS));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// An answer that says where the upload is.
fn at(status: StatusCode, p: Progress) -> Response {
    let mut r = tus(status.into_response());
    let h = r.headers_mut();
    h.insert(UPLOAD_OFFSET, p.offset.into());
    h.insert(UPLOAD_LENGTH, p.length.into());
    if let Some(v) = engine_db::Timestamp::from_unix(p.expires)
        .and_then(|t| HeaderValue::from_str(&t.http_date()).ok())
    {
        h.insert(UPLOAD_EXPIRES, v);
    }
    r
}

fn number(headers: &HeaderMap, name: impl header::AsHeaderName) -> Option<u64> {
    let v = headers.get(name)?.to_str().ok()?;
    // `parse` alone would take a sign.
    v.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| v.parse().ok())?
}

/// `POST /admin/api/media/uploads/`: start one.
pub(crate) async fn part_create(State(a): State<Admin>, headers: HeaderMap) -> Response {
    let (parts, s) = match tus_gate(&a, &headers).await {
        Ok(v) => v,
        Err(r) => return *r,
    };
    let Some(length) = number(&headers, UPLOAD_LENGTH) else {
        return part_error(PartialError::Invalid(
            "send the file's size in Upload-Length",
        ));
    };
    let metadata = headers
        .get("upload-metadata")
        .map_or("", |v| v.to_str().unwrap_or(""));
    let Some(filename) = engine_media::partial::filename(metadata) else {
        return part_error(PartialError::Invalid(
            "Upload-Metadata must hold the file's name: filename <base64>",
        ));
    };
    match parts.create(s.user.id, &filename, length).await {
        Ok((id, p)) => {
            let mut r = at(StatusCode::CREATED, p);
            if let Ok(v) = HeaderValue::from_str(&format!("{UPLOADS}{id}/")) {
                r.headers_mut().insert(header::LOCATION, v);
            }
            r
        }
        Err(e) => part_error(e),
    }
}

/// `HEAD /admin/api/media/uploads/<id>/`: where it is.
pub(crate) async fn part_offset(
    State(a): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let (parts, s) = match tus_gate(&a, &headers).await {
        Ok(v) => v,
        Err(r) => return *r,
    };
    match parts.progress(s.user.id, &id).await {
        Ok(p) => at(StatusCode::OK, p),
        Err(e) => part_error(e),
    }
}

/// `PATCH /admin/api/media/uploads/<id>/`: add bytes at `Upload-Offset`.
/// The body is written as it comes in, never held whole, so it needs no
/// body limit: the upload's announced length is one.
pub(crate) async fn part_append(
    State(a): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Body,
) -> Response {
    let (parts, s) = match tus_gate(&a, &headers).await {
        Ok(v) => v,
        Err(r) => return *r,
    };
    if headers
        .get(header::CONTENT_TYPE)
        .is_none_or(|v| v != "application/offset+octet-stream")
    {
        return tus(blocksapi::error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content_type",
            "send Content-Type: application/offset+octet-stream",
        ));
    }
    let Some(offset) = number(&headers, UPLOAD_OFFSET) else {
        return part_error(PartialError::Invalid("send the position in Upload-Offset"));
    };
    let announced = number(&headers, header::CONTENT_LENGTH);
    match parts.append(s.user.id, &id, offset, announced, body).await {
        Ok(p) => at(StatusCode::NO_CONTENT, p),
        Err(e) => part_error(e),
    }
}

/// `DELETE /admin/api/media/uploads/<id>/`: give it up.
pub(crate) async fn part_cancel(
    State(a): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let (parts, s) = match tus_gate(&a, &headers).await {
        Ok(v) => v,
        Err(r) => return *r,
    };
    match parts.cancel(s.user.id, &id).await {
        Ok(()) => tus(StatusCode::NO_CONTENT.into_response()),
        Err(e) => part_error(e),
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Finish {
    alt: String,
}

/// `POST /admin/api/media/uploads/<id>/finish/`, body `{"alt": "..."}` (or
/// none): check the complete file and put it into the library.
pub(crate) async fn part_finish(
    State(a): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let (parts, s) = match parts_gate(&a, &headers).await {
        Ok(v) => v,
        Err(r) => return *r,
    };
    let finish: Finish = if body.is_empty() {
        Finish::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(f) => f,
            Err(_) => {
                return part_error(PartialError::Invalid("the body must be {\"alt\": \"...\"}"));
            }
        }
    };
    match parts.finish(s.user.id, &id, &finish.alt).await {
        Ok(m) => json_response(
            StatusCode::OK,
            &json!({
                "id": m.id, "name": m.file_name(), "type": m.mime, "bytes": m.bytes,
                "width": m.width, "height": m.height, "alt": m.alt, "url": m.url(),
                "edit": format!("/admin/media/{}/", m.id),
            }),
        ),
        Err(e) => part_error(e),
    }
}

/// The library's routes; uploads get a body limit that fits `[media] max_mb`.
pub(crate) fn routes(r: Router<Admin>, max_bytes: u64) -> Router<Admin> {
    r.route(
        "/admin/media/",
        get(list)
            .post(upload)
            .layer(DefaultBodyLimit::max(body_limit(max_bytes, 1))),
    )
    .route("/admin/media/{id}/", get(item).post(save))
    .route("/admin/media/{id}/delete/", post(delete))
    .route("/admin/media/{id}/file", get(file))
    .route("/admin/api/media/uploads/", post(part_create))
    .route(
        "/admin/api/media/uploads/{id}/",
        head(part_offset).patch(part_append).delete(part_cancel),
    )
    .route(
        "/admin/api/media/uploads/{id}/finish/",
        post(part_finish).layer(DefaultBodyLimit::max(16 * 1024)),
    )
}
