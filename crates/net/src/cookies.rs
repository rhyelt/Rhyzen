use cookie_store::{CookieStore, RawCookie};
use hyper::header::{HeaderMap, HeaderValue, SET_COOKIE};
use std::sync::{Arc, Mutex};
use url::Url;

/// Session cookie jar, held in memory only.
#[derive(Clone, Default)]
pub struct Jar(Arc<Mutex<CookieStore>>);

/// Rejects "supercookies" (a `Domain` that is a public suffix) and violations
/// of the `__Secure-` / `__Host-` prefixes.
fn acceptable(url: &Url, c: &RawCookie) -> bool {
    let secure_origin = url.scheme() == "https";
    let secure = c.secure() == Some(true);
    if secure && !secure_origin {
        return false;
    }
    if c.name().starts_with("__Secure-") && !secure {
        return false;
    }
    if c.name().starts_with("__Host-") && !(secure && c.domain().is_none() && c.path() == Some("/")) {
        return false;
    }
    match c.domain() {
        Some(d) => {
            let d = d.trim_start_matches('.').to_ascii_lowercase();
            url.host_str() == Some(&d) || psl::domain_str(&d).is_some()
        }
        None => true,
    }
}

impl Jar {
    fn insert(&self, url: &Url, text: &str, from_script: bool) {
        if text.len() > 4096 {
            return;
        }
        let Ok(mut c) = RawCookie::parse(text.to_owned()) else { return };
        if !acceptable(url, &c) || (from_script && c.http_only() == Some(true)) {
            return;
        }
        if from_script {
            // Script must not overwrite an HttpOnly cookie.
            let store = self.0.lock().unwrap();
            if store.matches(url).iter().any(|e| e.name() == c.name() && e.http_only() == Some(true)) {
                return;
            }
        }
        c.set_http_only(c.http_only().unwrap_or(false));
        let _ = self.0.lock().unwrap().insert_raw(&c, url);
    }

    pub fn store(&self, url: &Url, headers: &HeaderMap) {
        for v in headers.get_all(SET_COOKIE) {
            if let Ok(s) = v.to_str() {
                self.insert(url, s, false);
            }
        }
    }

    pub fn set_from_script(&self, url: &Url, cookie: &str) {
        self.insert(url, cookie, true);
    }

    fn join(&self, url: &Url, include_http_only: bool) -> String {
        let store = self.0.lock().unwrap();
        store
            .matches(url)
            .iter()
            .filter(|c| include_http_only || c.http_only() != Some(true))
            .map(|c| format!("{}={}", c.name(), c.value()))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn for_script(&self, url: &Url) -> String {
        self.join(url, false)
    }

    pub fn header(&self, url: &Url) -> Option<HeaderValue> {
        let s = self.join(url, true);
        (!s.is_empty()).then(|| HeaderValue::from_str(&s).ok()).flatten()
    }
}
