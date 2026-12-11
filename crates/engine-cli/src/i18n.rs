//! Languages in `engine serve` (DECISIONS.md, "Internationalisation"):
//!
//! * the engine's own pages (sign-in, the admin, forms, the shop) are
//!   answered in the visitor's chosen language: [`layer`], on the feature
//!   routers only, so published files and request pages never read it;
//! * `/_engine/lang/?set=pl&next=/pl/` keeps an explicit choice in a cookie
//!   ([`router`]); signed-in visitors also keep it on their account from
//!   their profile;
//! * `/` sends a visitor to their language when every language has a
//!   prefix ([`root_redirect`]): their explicit choice, else
//!   `Accept-Language`. It is the only answer that reads that header;
//!   published pages never vary on it.

use std::sync::Arc;

use axum::Router;
use axum::extract::{RawQuery, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use engine_core::i18n::{self, I18n, LANG_COOKIE, TZ_COOKIE};

/// Answer the engine's pages in the request's language.
pub fn layer(router: Router, i18n: Arc<I18n>) -> Router {
    router.layer(axum::middleware::from_fn(
        move |req: Request, next: Next| {
            let r = i18n::for_request(&i18n, req.headers());
            async move { i18n::scope(r, next.run(req)).await }
        },
    ))
}

#[derive(Clone)]
struct Lang {
    i18n: Arc<I18n>,
    secure: bool,
}

/// Only a path of this site: the engine's one check
/// ([`engine_core::routes::safe_path`]), else `/`.
fn safe_next(next: Option<&str>) -> String {
    engine_core::routes::safe_path(next).unwrap_or_else(|| "/".into())
}

/// `/_engine/lang/`: keep the visitor's language (and zone) and go on.
pub fn router(i18n: Arc<I18n>, secure: bool) -> Router {
    Router::new()
        .route("/_engine/lang/", axum::routing::get(set_lang))
        .with_state(Lang { i18n, secure })
}

async fn set_lang(State(s): State<Lang>, RawQuery(q): RawQuery) -> Response {
    let q = q.unwrap_or_default();
    let get = |k: &str| i18n::query_value(&q, k);
    let (set, tz, next) = (get("set"), get("tz"), get("next"));
    let mut cookies = Vec::new();
    if let Some(tag) = set.as_deref() {
        let ok = i18n::normalize_tag(tag).filter(|t| {
            s.i18n.locales.get(t).is_some() || i18n::ENGINE_CATALOGUES.iter().any(|(e, _)| e == t)
        });
        let Some(tag) = ok else {
            return (StatusCode::BAD_REQUEST, "Unknown language\n").into_response();
        };
        cookies.extend(i18n::set_cookie(LANG_COOKIE, &tag, s.secure));
    }
    if let Some(tz) = tz.as_deref() {
        if !tz.is_empty() && !i18n::format::valid_zone(tz) {
            return (StatusCode::BAD_REQUEST, "Unknown time zone\n").into_response();
        }
        cookies.extend(i18n::set_cookie(TZ_COOKIE, tz, s.secure));
    }
    let mut r = (
        StatusCode::SEE_OTHER,
        [(header::LOCATION, safe_next(next.as_deref()))],
    )
        .into_response();
    for c in cookies {
        r.headers_mut().append(header::SET_COOKIE, c);
    }
    r
}

/// `/` on a site whose every language has a prefix: to the visitor's
/// language. `None` when the default language is at the root (`/` is then
/// its home page, a published file like any other).
pub fn root_redirect(i18n: Arc<I18n>) -> Option<Router> {
    let l = &i18n.locales;
    if !l.is_multilingual() || l.default().prefix.is_empty() {
        return None;
    }
    Some(Router::new().route(
        "/",
        axum::routing::get(move |headers: HeaderMap| {
            let i18n = i18n.clone();
            async move { choose(&i18n, &headers) }
        }),
    ))
}

fn choose(i18n: &I18n, headers: &HeaderMap) -> Response {
    let l = &i18n.locales;
    let chosen = i18n::cookie(headers, LANG_COOKIE)
        .and_then(|c| l.get(c))
        .or_else(|| {
            headers
                .get(header::ACCEPT_LANGUAGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|a| l.negotiate(a))
        })
        .unwrap_or(l.default());
    let to = match &chosen.domain {
        Some(d) => format!("{d}/"),
        None => l.path(chosen, "/"),
    };
    let mut r = (StatusCode::FOUND, [(header::LOCATION, to)]).into_response();
    let h = r.headers_mut();
    h.insert(
        header::VARY,
        HeaderValue::from_static("Accept-Language, Cookie"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn i18n(t: &str) -> Arc<I18n> {
        let c: i18n::I18nConfig = toml::from_str(t).unwrap();
        Arc::new(I18n::new(
            i18n::Locales::from_config("en", &c).unwrap(),
            None,
        ))
    }

    #[test]
    fn the_root_goes_to_the_choice_then_the_header() {
        let i = i18n("locales = ['en', 'pl']\nprefix_default = true");
        let mut h = HeaderMap::new();
        h.insert(
            header::ACCEPT_LANGUAGE,
            HeaderValue::from_static("pl,en;q=0.5"),
        );
        let r = choose(&i, &h);
        assert_eq!(r.status(), StatusCode::FOUND);
        assert_eq!(r.headers()[header::LOCATION], "/pl/");
        assert_eq!(r.headers()[header::VARY], "Accept-Language, Cookie");
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("hammerwright_lang=en"),
        );
        assert_eq!(choose(&i, &h).headers()[header::LOCATION], "/en/");
        assert!(root_redirect(i18n("locales = ['en', 'pl']")).is_none());
        assert_eq!(safe_next(Some("//evil")), "/");
        assert_eq!(safe_next(Some("/pl/x/")), "/pl/x/");
        // Browsers drop a tab: `/\t/evil.example` would be `//evil.example`.
        assert_eq!(safe_next(Some("/\t/evil.example")), "/");
        assert_eq!(safe_next(Some("/\\evil")), "/");
        assert_eq!(safe_next(Some("/%09/evil")), "/%09/evil");
    }
}
