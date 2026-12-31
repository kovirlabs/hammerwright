//! Redirect URIs: what may be registered, what a request may name, and what
//! the consent page's policy lets its form lead to.
//!
//! A request's URI equals a registered one byte for byte (OAuth 2.1 section
//! 4.1.1), except for the port on this machine's own addresses (8.4.2).

/// `scheme://authority` and the rest, of an `http(s)` URI.
fn split(uri: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = uri.split_once("://")?;
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    Some((scheme, &rest[..end], &rest[end..]))
}

/// Host and port (with its colon, or empty) of an authority.
fn host_port(authority: &str) -> (&str, &str) {
    let from = authority.rfind(']').map_or(0, |i| i + 1);
    match authority[from..].find(':') {
        Some(i) => authority.split_at(from + i),
        None => (authority, ""),
    }
}

fn port_ok(port: &str) -> bool {
    port.is_empty()
        || port.strip_prefix(':').is_some_and(|p| {
            p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n > 0)
        })
}

/// This machine's own names. `localhost` is not recommended by the draft,
/// but common desktop apps register it, and browsers resolve it to loopback.
fn loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "[::1]" | "localhost")
}

/// Whether `uri` may be registered. The message key says why not.
pub fn check(uri: &str) -> Result<(), &'static str> {
    let plain = uri
        .bytes()
        .all(|b| b.is_ascii_graphic() && !b"\"<>\\^`{|}#".contains(&b));
    if !plain || uri.len() > 500 {
        return Err("oauth-uri-characters");
    }
    if let Some((scheme, authority, _)) = split(uri) {
        let (host, port) = host_port(authority);
        let name = !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
        return match scheme {
            "https" if name && port_ok(port) => Ok(()),
            "http" if loopback(host) && port_ok(port) => Ok(()),
            "https" => Err("oauth-uri-host"),
            _ => Err("oauth-uri-scheme"),
        };
    }
    // An app's own scheme: a domain name backwards, then one slash (8.4.3).
    let ok = uri.split_once(":/").is_some_and(|(s, _)| {
        s.contains('.')
            && s.starts_with(|c: char| c.is_ascii_lowercase())
            && s.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+')
            })
    });
    if ok { Ok(()) } else { Err("oauth-uri-scheme") }
}

/// Whether an app may register `uri` by itself: `https`, or this machine.
/// An app's own scheme takes an administrator, since any other app on the
/// device can claim the same one.
pub fn check_self(uri: &str) -> bool {
    check(uri).is_ok() && split(uri).is_some()
}

/// Whether a request for `asked` may be answered there.
pub fn matches(registered: &str, asked: &str) -> bool {
    if registered == asked {
        return true;
    }
    let (Some((rs, ra, rr)), Some((s, a, r))) = (split(registered), split(asked)) else {
        return false;
    };
    let ((rh, _), (h, p)) = (host_port(ra), host_port(a));
    rs == "http" && s == "http" && loopback(rh) && rh == h && rr == r && port_ok(p)
}

/// The host to show on the consent page (an app's own scheme as it is).
pub fn shown(uri: &str) -> &str {
    match split(uri) {
        Some((_, authority, _)) => authority,
        None => uri.split(':').next().unwrap_or(uri),
    }
}

/// The one `form-action` source that covers `uri`. `None` for `[::1]`: a
/// policy can't name an IPv6 address, so that answer is a page that moves on
/// by itself instead of a redirect.
pub fn form_source(uri: &str) -> Option<String> {
    match split(uri) {
        Some((_, authority, _)) if authority.starts_with('[') => None,
        Some((scheme, authority, _)) => Some(format!("{scheme}://{authority}")),
        None => uri.split(':').next().map(|s| format!("{s}:")),
    }
}

/// `uri` with `params` added to its query, which it keeps.
pub fn with_params(uri: &str, params: &[(&str, &str)]) -> String {
    let mut out = uri.to_string();
    let mut sep = if uri.contains('?') { '&' } else { '?' };
    for (k, v) in params {
        out.push(sep);
        out.push_str(k);
        out.push('=');
        out.push_str(&engine_core::web::url_encode(v));
        sep = '&';
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_may_be_registered() {
        for ok in [
            "https://app.example/cb",
            "https://app.example:8443/cb?x=1",
            "http://127.0.0.1/cb",
            "http://127.0.0.1:9000/cb",
            "http://[::1]/cb",
            "http://localhost:3000/cb",
            "com.example.app:/cb",
        ] {
            assert_eq!(check(ok), Ok(()), "{ok}");
        }
        for bad in [
            "",
            "/cb",
            "http://app.example/cb",
            "https://",
            "https://*.example/cb",
            "https://user@app.example/cb",
            "https://app.example@evil.example/cb",
            "https://app.example/cb#x",
            "https://app.example/c b",
            "https://app.example;script-src/cb",
            "https://App.example/cb",
            "https://app.example:0/cb",
            "https://app.example:x/cb",
            "https://b\u{fc}cher.example/cb",
            "http://127.0.0.1.evil.example/cb",
            "http://127.0.0.1@evil.example/cb",
            "javascript:alert(1)",
            "javascript:/x",
            "data:text/html,x",
            "myapp:/cb",
            "com.example.app://cb",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_a_loopback_port_may_differ() {
        let web = "https://app.example/cb";
        assert!(matches(web, web));
        for other in [
            "https://app.example/cb/",
            "https://app.example/cb?x=1",
            "https://app.example/CB",
            "https://app.example:443/cb",
            "https://app.example:8443/cb",
            "https://app.example/cb/../x",
            "https://app.example.evil.example/cb",
            "https://app.example@evil.example/cb",
            "http://app.example/cb",
        ] {
            assert!(!matches(web, other), "{other}");
        }
        let own = "http://127.0.0.1/cb";
        assert!(matches(own, "http://127.0.0.1:51004/cb"));
        assert!(matches("http://[::1]:1/cb", "http://[::1]:61023/cb"));
        for other in [
            "http://127.0.0.1:51004/other",
            "http://127.0.0.1:0/cb",
            "http://127.0.0.1:99999/cb",
            "http://127.0.0.1:+80/cb",
            "http://127.0.0.1:80@evil.example/cb",
            "http://127.0.0.1:/cb",
            "http://localhost:51004/cb",
            "http://127.0.0.2:51004/cb",
            "https://127.0.0.1:51004/cb",
        ] {
            assert!(!matches(own, other), "{other}");
        }
    }

    #[test]
    fn policy_sources_and_answers() {
        let source = |u| form_source(u);
        assert_eq!(
            source("https://app.example:8443/cb?x").as_deref(),
            Some("https://app.example:8443")
        );
        assert_eq!(
            source("com.example.app:/cb").as_deref(),
            Some("com.example.app:")
        );
        assert_eq!(source("http://[::1]:9/cb"), None);
        assert_eq!(shown("com.example.app:/cb"), "com.example.app");
        assert_eq!(shown("https://app.example/cb"), "app.example");
        assert_eq!(
            with_params("https://app.example/cb?x=1", &[("state", "a&b#c")]),
            "https://app.example/cb?x=1&state=a%26b%23c"
        );
    }
}
