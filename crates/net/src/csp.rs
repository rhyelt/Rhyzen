//! Content-Security-Policy: fetch directives, inline script/style and eval.
//! Nonces are honoured, and hashes for inline `<script>` and `<style>` elements.

use aws_lc_rs::digest;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use url::Url;

#[derive(Default, Clone, Debug)]
pub struct Policy {
    /// Each delivered policy must independently allow a load.
    policies: Vec<Vec<(String, Vec<String>)>>,
}

impl Policy {
    pub fn add(&mut self, header: &str) {
        for one in header.split(',') {
            let directives: Vec<_> = one
                .split(';')
                .filter_map(|d| {
                    let mut it = d.split_ascii_whitespace();
                    let name = it.next()?.to_ascii_lowercase();
                    Some((name, it.map(str::to_owned).collect()))
                })
                .collect();
            if !directives.is_empty() {
                self.policies.push(directives);
            }
        }
    }

    /// Add another set of policies; all must still allow a load.
    pub fn merge(&mut self, other: Policy) {
        self.policies.extend(other.policies);
    }

    fn all(&self, directive: &str, allows: impl Fn(&[String]) -> bool) -> bool {
        self.first_of(&[directive, "default-src"], allows)
    }

    /// Each policy is judged by the first of `directives` it names.
    fn first_of(&self, directives: &[&str], allows: impl Fn(&[String]) -> bool) -> bool {
        self.policies.iter().all(|p| {
            let find = |n: &str| p.iter().find(|(d, _)| d == n).map(|(_, v)| v.as_slice());
            match directives.iter().find_map(|d| find(d)) {
                Some(sources) => allows(sources),
                None => true,
            }
        })
    }

    pub fn allows_url(&self, directive: &str, page: &Url, target: &Url, nonce: Option<&str>) -> bool {
        self.all(directive, |sources| {
            if has_nonce(sources, nonce) {
                return true;
            }
            // With 'strict-dynamic' host lists are ignored for parser loads.
            if sources.iter().any(|s| s == "'strict-dynamic'") {
                return false;
            }
            sources.iter().any(|s| source_matches(s, page, target))
        })
    }

    /// A script file asked for by an already trusted script (`createElement`,
    /// `import`) rather than by the page's markup: `'strict-dynamic'` passes
    /// that trust on.
    pub fn allows_loaded_script(&self, page: &Url, target: &Url, nonce: Option<&str>) -> bool {
        self.all("script-src", |sources| {
            sources.iter().any(|s| s == "'strict-dynamic'") || has_nonce(sources, nonce) || sources.iter().any(|s| source_matches(s, page, target))
        })
    }

    /// May this document put `target` in an `<iframe>`?
    pub fn allows_frame(&self, page: &Url, target: &Url) -> bool {
        self.first_of(&["frame-src", "child-src", "default-src"], |sources| sources.iter().any(|s| source_matches(s, page, target)))
    }

    /// May this document start a worker from `target`?
    pub fn allows_worker(&self, page: &Url, target: &Url) -> bool {
        self.first_of(&["worker-src", "child-src", "script-src", "default-src"], |sources| {
            sources.iter().any(|s| source_matches(s, page, target))
        })
    }

    /// `frame-ancestors` of a framed document at `own`: every page around it
    /// must be listed. `None` if no policy says.
    pub fn allows_ancestors(&self, own: &Url, ancestors: &[Url]) -> Option<bool> {
        let says = self.policies.iter().any(|p| p.iter().any(|(d, _)| d == "frame-ancestors"));
        says.then(|| {
            self.first_of(&["frame-ancestors"], |sources| ancestors.iter().all(|a| sources.iter().any(|s| source_matches(s, own, a))))
        })
    }

    pub fn allows_inline(&self, directive: &str, nonce: Option<&str>) -> bool {
        self.all(directive, |sources| {
            let restricted = sources.iter().any(|s| s.starts_with("'nonce-") || s.starts_with("'sha") || s == "'strict-dynamic'");
            has_nonce(sources, nonce) || (!restricted && sources.iter().any(|s| s == "'unsafe-inline'"))
        })
    }

    /// Like [`allows_inline`](Self::allows_inline), for an element's whole text,
    /// which a hash source may name.
    pub fn allows_inline_element(&self, directive: &str, nonce: Option<&str>, text: &str) -> bool {
        self.all(directive, |sources| {
            let restricted = sources.iter().any(|s| s.starts_with("'nonce-") || s.starts_with("'sha") || s == "'strict-dynamic'");
            has_nonce(sources, nonce) || sources.iter().any(|s| hash_matches(s, text)) || (!restricted && sources.iter().any(|s| s == "'unsafe-inline'"))
        })
    }

    pub fn allows_eval(&self) -> bool {
        self.all("script-src", |s| s.iter().any(|s| s == "'unsafe-eval'"))
    }
}

fn has_nonce(sources: &[String], nonce: Option<&str>) -> bool {
    nonce.is_some_and(|n| !n.is_empty() && sources.iter().any(|s| s.strip_prefix("'nonce-").and_then(|s| s.strip_suffix('\'')) == Some(n)))
}

fn hash_matches(source: &str, text: &str) -> bool {
    let Some(inner) = source.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) else { return false };
    let Some((name, expected)) = inner.split_once('-') else { return false };
    let algorithm = match name {
        "sha256" => &digest::SHA256,
        "sha384" => &digest::SHA384,
        "sha512" => &digest::SHA512,
        _ => return false,
    };
    STANDARD.decode(expected).is_ok_and(|e| e == digest::digest(algorithm, text.as_bytes()).as_ref())
}

fn source_matches(source: &str, page: &Url, target: &Url) -> bool {
    match source {
        "'none'" => false,
        "*" => matches!(target.scheme(), "http" | "https" | "ws" | "wss"),
        "'self'" => {
            page.origin() == target.origin()
                || page.host_str() == target.host_str() && matches!((page.scheme(), target.scheme()), ("http", "https" | "ws") | ("https", "wss"))
        }
        s if s.starts_with('\'') => false,
        s if s.ends_with(':') && !s.contains('/') => target.scheme() == &s[..s.len() - 1],
        s => {
            let (scheme, rest) = s.split_once("://").map_or((None, s), |(a, b)| (Some(a), b));
            let scheme_ok = match scheme {
                Some(x) => target.scheme() == x || (x == "http" && target.scheme() == "https"),
                None => target.scheme() == page.scheme() || target.scheme() == "https",
            };
            let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
            let (host, port) = authority.rsplit_once(':').map_or((authority, None), |(h, p)| (h, Some(p)));
            let Some(th) = target.host_str() else { return false };
            let host_ok = match host.strip_prefix("*.") {
                Some(suffix) => th.len() > suffix.len() && th.ends_with(suffix) && th.as_bytes()[th.len() - suffix.len() - 1] == b'.',
                None => host == "*" || th.eq_ignore_ascii_case(host),
            };
            let port_ok = match port {
                Some("*") => true,
                Some(p) => p.parse().ok() == target.port_or_known_default(),
                None => target.port().is_none(),
            };
            let path_ok = path.is_empty() || if path.ends_with('/') { target.path().starts_with(path) } else { target.path() == path };
            scheme_ok && host_ok && port_ok && path_ok
        }
    }
}

#[cfg(test)]
mod hash_tests {
    use super::*;

    #[test]
    fn a_hash_allows_exactly_that_text() {
        let mut p = Policy::default();
        // SHA-256 of `alert(1)`.
        p.add("script-src 'sha256-bhHHL3z2vDgxUt0W3dWQOrprscmda2Y5pLsLg4GF+pI=' 'unsafe-inline'");
        assert!(p.allows_inline_element("script-src", None, "alert(1)"));
        assert!(!p.allows_inline_element("script-src", None, "alert(2)"));
    }
}

#[cfg(test)]
mod strict_dynamic_tests {
    use super::*;

    #[test]
    fn trust_passes_to_loaded_scripts_only() {
        let mut p = Policy::default();
        p.add("script-src 'nonce-a' 'strict-dynamic'");
        let page = Url::parse("https://example.com/").unwrap();
        let other = Url::parse("https://cdn.example.net/x.js").unwrap();
        assert!(!p.allows_url("script-src", &page, &other, None));
        assert!(p.allows_loaded_script(&page, &other, None));
        let mut p = Policy::default();
        p.add("script-src 'self'");
        assert!(!p.allows_loaded_script(&page, &other, None));
    }
}
