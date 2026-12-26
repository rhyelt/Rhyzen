//! Networking: pooled HTTP/1.1 and HTTP/2 over rustls, with redirects,
//! decompression, cookies, caching, HSTS and the web security checks that
//! belong at the network boundary (mixed content, CORS).
//!
//! Certificate validation is always on; there is no switch to disable it.
//! HTTP/3 is not implemented.

mod cache;
mod cookies;
pub mod csp;
pub mod ws;

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, StatusCode};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::{Client, connect::HttpConnector};
use hyper_util::rt::{TokioExecutor, TokioTimer};
use std::collections::HashSet;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;
pub use url::{Origin, Url};

/// Rhyzen says who it is: it does not claim to be another browser. The leading
/// `Mozilla/5.0 (platform)` is the form sites expect from any browser.
pub const USER_AGENT: &str = if cfg!(windows) {
    concat!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Rhyzen/", env!("CARGO_PKG_VERSION"))
} else if cfg!(target_os = "macos") {
    concat!("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Rhyzen/", env!("CARGO_PKG_VERSION"))
} else {
    concat!("Mozilla/5.0 (X11; Linux x86_64) Rhyzen/", env!("CARGO_PKG_VERSION"))
};
const MAX_BODY: usize = 64 << 20;
const MAX_REDIRECTS: usize = 20;
const TIMEOUT: Duration = Duration::from_secs(30);

/// Why a request is made; decides which security rules apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Top-level document load.
    Navigation,
    /// The document of an `<iframe>`.
    Frame,
    /// Scripts and stylesheets: executed or interpreted with page authority.
    Active,
    /// Images and other passive content.
    Passive,
    /// Script-initiated `fetch`; the response is subject to CORS.
    Fetch,
    /// Web fonts: subject to CORS, and blocked as mixed content.
    Font,
}

#[derive(Debug)]
pub struct Request {
    pub url: Url,
    pub method: Method,
    pub headers: HeaderMap,
    pub body: Bytes,
    pub kind: Kind,
    /// Document making the request; `None` for user-initiated navigation.
    pub initiator: Option<Url>,
}

impl Request {
    pub fn get(url: Url, kind: Kind, initiator: Option<Url>) -> Request {
        Request { url, method: Method::GET, headers: HeaderMap::new(), body: Bytes::new(), kind, initiator }
    }
}

#[derive(Clone, Debug)]
pub struct Response {
    /// Final URL after redirects.
    pub url: Url,
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
    pub from_cache: bool,
}

impl Response {
    pub fn header(&self, name: HeaderName) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }
    /// MIME type without parameters, lowercased.
    pub fn content_type(&self) -> String {
        self.header(header::CONTENT_TYPE).unwrap_or("").split(';').next().unwrap_or("").trim().to_ascii_lowercase()
    }
    /// UTF-8 and Latin-1 are supported; other charsets decode as lossy UTF-8.
    pub fn text(&self) -> String {
        let ct = self.header(header::CONTENT_TYPE).unwrap_or("").to_ascii_lowercase();
        if ct.contains("iso-8859-1") || ct.contains("windows-1252") {
            return self.body.iter().map(|&b| b as char).collect();
        }
        let body = self.body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&self.body);
        String::from_utf8_lossy(body).into_owned()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Blocked(&'static str),
    UnsupportedScheme(String),
    Network(String),
    Timeout,
    TooManyRedirects,
    TooLarge,
    Decode(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Blocked(why) => write!(f, "blocked: {why}"),
            Error::UnsupportedScheme(s) => write!(f, "unsupported URL scheme: {s}"),
            Error::Network(e) => write!(f, "network error: {e}"),
            Error::Timeout => f.write_str("request timed out"),
            Error::TooManyRedirects => f.write_str("too many redirects"),
            Error::TooLarge => f.write_str("response too large"),
            Error::Decode(what) => write!(f, "could not decode {what} response"),
        }
    }
}
impl std::error::Error for Error {}

fn chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        s.push_str(": ");
        s.push_str(&c.to_string());
        cur = c.source();
    }
    s
}

/// Registrable domain (eTLD+1), falling back to the host for IPs and locals.
fn site(url: &Url) -> Option<&str> {
    let host = url.host_str()?;
    Some(psl::domain_str(host).filter(|_| url.domain().is_some()).unwrap_or(host))
}

pub fn same_site(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme() && site(a) == site(b)
}

#[derive(Clone)]
pub struct Fetcher {
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
    cookies: cookies::Jar,
    cache: Arc<Mutex<cache::Cache>>,
    hsts: Arc<Mutex<HashSet<String>>>,
    /// The page at the top, when this fetcher serves a frame or its workers.
    embedder: Option<Url>,
    /// A sandboxed frame: its origin matches nothing, its own included.
    opaque: bool,
}

impl Default for Fetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Fetcher {
    pub fn new() -> Fetcher {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("default TLS versions are supported")
            .with_root_certificates(roots)
            .with_no_client_auth();
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls)
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .build();
        let client = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(Duration::from_secs(60))
            .build(https);
        Fetcher { client, cookies: Default::default(), cache: Default::default(), hsts: Default::default(), embedder: None, opaque: false }
    }

    /// Keep the HTTP cache in `dir`, so that it survives restarts.
    pub fn persist_cache(&self, dir: std::path::PathBuf) {
        self.cache.lock().unwrap().persist(dir);
    }

    /// The fetcher for a frame shown inside the page at `top`. Requests to
    /// other sites carry no cookies; an `opaque` frame gets none at all.
    pub fn embedded(&self, top: Url, opaque: bool) -> Fetcher {
        Fetcher { embedder: Some(top), opaque: opaque || self.opaque, ..self.clone() }
    }

    fn third_party(&self, url: &Url) -> bool {
        self.opaque || self.embedder.as_ref().is_some_and(|top| !same_site(top, url))
    }

    /// `document.cookie` getter: non-HttpOnly cookies only.
    pub fn script_cookies(&self, url: &Url) -> String {
        if self.third_party(url) {
            return String::new();
        }
        self.cookies.for_script(url)
    }
    /// `document.cookie` setter.
    pub fn set_script_cookie(&self, url: &Url, cookie: &str) {
        if !self.third_party(url) {
            self.cookies.set_from_script(url, cookie);
        }
    }

    pub async fn fetch(&self, request: Request) -> Result<Response, Error> {
        tokio::time::timeout(TIMEOUT, self.follow(request)).await.map_err(|_| Error::Timeout)?
    }

    fn check(&self, url: &Url, kind: Kind, initiator: Option<&Url>) -> Result<(), Error> {
        let Some(from) = initiator else { return Ok(()) };
        match url.scheme() {
            // Web content must never reach the local filesystem.
            "file" if from.scheme() != "file" => return Err(Error::Blocked("local file access from web content")),
            "about" => {}
            // A public site must not probe this computer or the local network.
            "http" | "https" if kind != Kind::Navigation && is_local(url) && matches!(from.scheme(), "http" | "https") && !is_local(from) => {
                return Err(Error::Blocked("local network access from a public site"));
            }
            "data" if kind == Kind::Navigation => return Err(Error::Blocked("page-initiated navigation to data: URL")),
            "http" if from.scheme() == "https" && matches!(kind, Kind::Frame | Kind::Active | Kind::Fetch | Kind::Font) => {
                return Err(Error::Blocked("mixed content"));
            }
            _ => {}
        }
        Ok(())
    }

    async fn follow(&self, mut req: Request) -> Result<Response, Error> {
        // Once a CORS request crosses origins it stays cross-origin.
        let mut crossed = false;
        for _ in 0..=MAX_REDIRECTS {
            // Images on secure pages are fetched securely or not at all.
            let secure_page = req.initiator.as_ref().is_some_and(|i| i.scheme() == "https");
            if req.url.scheme() == "http" && (self.hsts_covers(&req.url) || secure_page && req.kind == Kind::Passive && !is_local(&req.url)) {
                let _ = req.url.set_scheme("https");
            }
            self.check(&req.url, req.kind, req.initiator.as_ref())?;
            match req.url.scheme() {
                "http" | "https" => {}
                "data" => return data_url(req.url),
                "file" => return file_url(req.url).await,
                "about" => {
                    return Ok(Response { url: req.url, status: StatusCode::OK, headers: HeaderMap::new(), body: Bytes::new(), from_cache: false });
                }
                s => return Err(Error::UnsupportedScheme(s.to_owned())),
            }
            crossed |= matches!(req.kind, Kind::Fetch | Kind::Font) && req.initiator.as_ref().is_some_and(|i| self.opaque || i.origin() != req.url.origin());
            let origin = req.initiator.as_ref().map(|i| if self.opaque { "null".to_owned() } else { i.origin().ascii_serialization() });
            if crossed && needs_preflight(&req) {
                self.preflight(&req, origin.as_deref().unwrap_or("null")).await?;
            }

            // Third-party requests carry no cookies; cross-site form posts
            // don't either (CSRF).
            let cross_site = req.initiator.as_ref().is_some_and(|i| !same_site(i, &req.url));
            let credentials = !crossed && !self.third_party(&req.url) && !(cross_site && (req.kind != Kind::Navigation || req.method != Method::GET));

            let cacheable = req.method == Method::GET && !crossed && !req.headers.contains_key(header::AUTHORIZATION);
            let embedder = self.embedder.as_ref().map(|top| format!("{}://{} ", top.scheme(), top.host_str().unwrap_or(""))).unwrap_or_default();
            let key = cacheable.then(|| format!("{embedder}{} {}", site_key(&req), req.url));
            let mut stale = None;
            if let Some(key) = &key {
                match self.cache.lock().unwrap().get(key) {
                    Some((res, true)) => return Ok(res),
                    Some((res, false)) => stale = Some(res),
                    None => {}
                }
            }

            let mut headers = req.headers.clone();
            headers.entry(header::USER_AGENT).or_insert(HeaderValue::from_static(USER_AGENT));
            headers.entry(header::ACCEPT).or_insert(HeaderValue::from_static("text/html,application/xhtml+xml,*/*;q=0.8"));
            headers.entry(header::ACCEPT_LANGUAGE).or_insert(HeaderValue::from_static("en-US,en;q=0.8"));
            if req.url.scheme() == "https" {
                let site = match &req.initiator {
                    None => "none",
                    Some(i) if i.origin() == req.url.origin() => "same-origin",
                    Some(i) if same_site(i, &req.url) => "same-site",
                    Some(_) => "cross-site",
                };
                let (mode, dest) = match req.kind {
                    Kind::Navigation => ("navigate", "document"),
                    Kind::Frame => ("navigate", "iframe"),
                    Kind::Active => ("no-cors", "empty"),
                    Kind::Passive => ("no-cors", "image"),
                    Kind::Fetch => ("cors", "empty"),
                    Kind::Font => ("cors", "font"),
                };
                for (name, value) in [("sec-fetch-site", site), ("sec-fetch-mode", mode), ("sec-fetch-dest", dest)] {
                    headers.insert(HeaderName::from_static(name), HeaderValue::from_static(value));
                }
                if matches!(req.kind, Kind::Navigation | Kind::Frame) {
                    headers.insert(header::UPGRADE_INSECURE_REQUESTS, HeaderValue::from_static("1"));
                }
            }
            headers.insert(HeaderName::from_static("sec-gpc"), HeaderValue::from_static("1"));
            headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip, deflate, br"));
            headers.remove(header::COOKIE);
            if credentials {
                if let Some(v) = self.cookies.header(&req.url) {
                    headers.insert(header::COOKIE, v);
                }
            }
            if let Some(o) = origin.as_deref().filter(|_| crossed || req.method != Method::GET) {
                headers.insert(header::ORIGIN, HeaderValue::from_str(o).map_err(|_| Error::Blocked("bad origin"))?);
            }
            if let Some(etag) = stale.as_ref().and_then(|r| r.headers.get(header::ETAG)) {
                headers.insert(header::IF_NONE_MATCH, etag.clone());
            }

            let mut url = req.url.clone();
            url.set_fragment(None);
            let mut hreq = hyper::Request::builder()
                .method(req.method.clone())
                .uri(url.as_str())
                .body(Full::new(req.body.clone()))
                .map_err(|e| Error::Network(e.to_string()))?;
            *hreq.headers_mut() = headers;
            let res = self.client.request(hreq).await.map_err(|e| Error::Network(chain(&e)))?;
            let (parts, body) = res.into_parts();

            if credentials {
                self.cookies.store(&req.url, &parts.headers);
            }
            if req.url.scheme() == "https" {
                self.note_hsts(&req.url, &parts.headers);
            }
            if crossed {
                cors_allows(&parts.headers, origin.as_deref().unwrap_or("null"))?;
            }
            if parts.status == StatusCode::NOT_MODIFIED {
                if let (Some(res), Some(key)) = (stale, &key) {
                    self.cache.lock().unwrap().refresh(key, &parts.headers);
                    return Ok(res);
                }
            }
            if matches!(parts.status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = parts.headers.get(header::LOCATION).and_then(|v| v.to_str().ok()) {
                    let mut next = req.url.join(loc).map_err(|_| Error::Network("bad redirect".into()))?;
                    if !matches!(next.scheme(), "http" | "https") {
                        return Err(Error::Blocked("redirect to non-HTTP URL"));
                    }
                    if next.fragment().is_none() {
                        next.set_fragment(req.url.fragment());
                    }
                    if next.origin() != req.url.origin() {
                        req.headers.remove(header::AUTHORIZATION);
                    }
                    let to_get = parts.status == StatusCode::SEE_OTHER && req.method != Method::HEAD
                        || matches!(parts.status.as_u16(), 301 | 302) && req.method == Method::POST;
                    if to_get {
                        req.method = Method::GET;
                        req.body = Bytes::new();
                        req.headers.remove(header::CONTENT_TYPE);
                    }
                    req.url = next;
                    continue;
                }
            }

            let raw = Limited::new(body, MAX_BODY)
                .collect()
                .await
                .map_err(|e| if e.is::<http_body_util::LengthLimitError>() { Error::TooLarge } else { Error::Network(chain(&*e)) })?
                .to_bytes();
            let body = if req.method == Method::HEAD {
                raw
            } else {
                decompress(raw, parts.headers.get(header::CONTENT_ENCODING))?
            };
            let response = Response { url: req.url.clone(), status: parts.status, headers: parts.headers, body, from_cache: false };
            if let Some(key) = key {
                self.cache.lock().unwrap().put(key, &response);
            }
            return Ok(response);
        }
        Err(Error::TooManyRedirects)
    }

    async fn preflight(&self, req: &Request, origin: &str) -> Result<(), Error> {
        let names = req.headers.keys().map(|k| k.as_str()).collect::<Vec<_>>().join(",");
        let mut b = hyper::Request::builder()
            .method(Method::OPTIONS)
            .uri(req.url.as_str())
            .header(header::USER_AGENT, USER_AGENT)
            .header(header::ORIGIN, origin)
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, req.method.as_str());
        if !names.is_empty() {
            b = b.header(header::ACCESS_CONTROL_REQUEST_HEADERS, names);
        }
        let res = self
            .client
            .request(b.body(Full::default()).map_err(|e| Error::Network(e.to_string()))?)
            .await
            .map_err(|e| Error::Network(chain(&e)))?;
        if !res.status().is_success() {
            return Err(Error::Blocked("CORS preflight failed"));
        }
        cors_allows(res.headers(), origin)?;
        let listed = |h: HeaderName, want: &str| {
            res.headers()
                .get_all(h)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(','))
                .any(|v| v.trim() == "*" || v.trim().eq_ignore_ascii_case(want))
        };
        let simple_method = matches!(req.method, Method::GET | Method::HEAD | Method::POST);
        if !simple_method && !listed(header::ACCESS_CONTROL_ALLOW_METHODS, req.method.as_str()) {
            return Err(Error::Blocked("CORS: method not allowed"));
        }
        if req.headers.keys().any(|k| !listed(header::ACCESS_CONTROL_ALLOW_HEADERS, k.as_str())) {
            return Err(Error::Blocked("CORS: request header not allowed"));
        }
        Ok(())
    }

    fn note_hsts(&self, url: &Url, headers: &HeaderMap) {
        let (Some(host), Some(v)) = (url.domain(), headers.get(header::STRICT_TRANSPORT_SECURITY).and_then(|v| v.to_str().ok())) else {
            return;
        };
        let off = v.split(';').any(|d| d.trim().replace(' ', "").eq_ignore_ascii_case("max-age=0"));
        let subdomains = v.split(';').any(|d| d.trim().eq_ignore_ascii_case("includeSubDomains"));
        let mut set = self.hsts.lock().unwrap();
        // A leading dot marks an entry that covers subdomains too.
        set.remove(host);
        set.remove(&format!(".{host}"));
        if !off {
            set.insert(if subdomains { format!(".{host}") } else { host.to_owned() });
        }
    }

    fn hsts_covers(&self, url: &Url) -> bool {
        let Some(host) = url.domain() else { return false };
        let set = self.hsts.lock().unwrap();
        set.contains(host)
            || std::iter::successors(Some(host), |h| h.split_once('.').map(|p| p.1)).any(|h| set.contains(&format!(".{h}")))
    }
}

/// Whether the address names this computer or a private network. Names that
/// merely resolve to such an address are not detected.
fn is_local(url: &Url) -> bool {
    use std::net::IpAddr;
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.');
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(a)) => a.is_loopback() || a.is_private() || a.is_link_local() || a.is_unspecified(),
        Ok(IpAddr::V6(a)) => {
            a.is_loopback() || a.is_unspecified() || a.is_unique_local() || a.is_unicast_link_local()
                || a.to_ipv4_mapped().is_some_and(|a| a.is_loopback() || a.is_private() || a.is_link_local())
        }
        Err(_) => host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local"),
    }
}

/// Cache partition: keeps one site from probing what another has loaded.
fn site_key(req: &Request) -> String {
    req.initiator.as_ref().and_then(site).or_else(|| site(&req.url)).unwrap_or("").to_owned()
}

fn needs_preflight(req: &Request) -> bool {
    !matches!(req.method, Method::GET | Method::HEAD | Method::POST)
        || req.headers.iter().any(|(k, v)| {
            !(matches!(k.as_str(), "accept" | "accept-language" | "content-language")
                || k == header::CONTENT_TYPE
                    && v.to_str().is_ok_and(|v| {
                        let t = v.split(';').next().unwrap_or("").trim();
                        ["application/x-www-form-urlencoded", "multipart/form-data", "text/plain"].iter().any(|x| t.eq_ignore_ascii_case(x))
                    }))
        })
}

/// Requests are sent without credentials when cross-origin, so `*` is valid.
fn cors_allows(headers: &HeaderMap, origin: &str) -> Result<(), Error> {
    match headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).and_then(|v| v.to_str().ok()) {
        Some(v) if v == "*" || v == origin => Ok(()),
        _ => Err(Error::Blocked("CORS: origin not allowed")),
    }
}

fn read_capped(r: impl Read, what: &'static str) -> Result<Bytes, Error> {
    let mut out = Vec::new();
    r.take(MAX_BODY as u64 + 1).read_to_end(&mut out).map_err(|_| Error::Decode(what))?;
    if out.len() > MAX_BODY {
        return Err(Error::TooLarge);
    }
    Ok(out.into())
}

fn decompress(body: Bytes, encoding: Option<&HeaderValue>) -> Result<Bytes, Error> {
    let enc = encoding.and_then(|v| v.to_str().ok()).unwrap_or("").trim().to_ascii_lowercase();
    match &*enc {
        "" | "identity" => Ok(body),
        _ if body.is_empty() => Ok(body),
        "gzip" | "x-gzip" => read_capped(flate2::read::MultiGzDecoder::new(&body[..]), "gzip"),
        // "deflate" is zlib-wrapped per the spec, raw from some servers.
        "deflate" => read_capped(flate2::read::ZlibDecoder::new(&body[..]), "deflate")
            .or_else(|_| read_capped(flate2::read::DeflateDecoder::new(&body[..]), "deflate")),
        "br" => read_capped(brotli_decompressor::Decompressor::new(&body[..], 4096), "brotli"),
        _ => Err(Error::Decode("unknown-encoding")),
    }
}

fn data_url(url: Url) -> Result<Response, Error> {
    use base64::Engine;
    let (meta, data) = url.path().split_once(',').ok_or(Error::Decode("data URL"))?;
    let mut raw = percent(data);
    let meta = meta.trim();
    let (mime, b64) = meta.strip_suffix(";base64").map_or((meta, false), |m| (m, true));
    if b64 {
        raw.retain(|b| !b.is_ascii_whitespace());
        let engine = base64::engine::GeneralPurpose::new(
            &base64::alphabet::STANDARD,
            base64::engine::GeneralPurposeConfig::new().with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
        );
        raw = engine.decode(&raw).map_err(|_| Error::Decode("data URL"))?;
    }
    let mut headers = HeaderMap::new();
    let mime = if mime.is_empty() { "text/plain;charset=US-ASCII" } else { mime };
    if let Ok(v) = HeaderValue::from_str(mime) {
        headers.insert(header::CONTENT_TYPE, v);
    }
    Ok(Response { url, status: StatusCode::OK, headers, body: raw.into(), from_cache: false })
}

fn percent(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten();
        match hex.and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    out
}

async fn file_url(url: Url) -> Result<Response, Error> {
    let path = url.to_file_path().map_err(|_| Error::Blocked("bad file path"))?;
    let meta = tokio::fs::metadata(&path).await.map_err(|e| Error::Network(e.to_string()))?;
    // Reading devices such as /dev/zero would never finish.
    if !meta.is_file() {
        return Err(Error::Blocked("not a regular file"));
    }
    if meta.len() > MAX_BODY as u64 {
        return Err(Error::TooLarge);
    }
    let body = tokio::fs::read(&path).await.map_err(|e| Error::Network(e.to_string()))?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let mime = match &*ext {
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "json" => "application/json",
        _ => "text/plain",
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    Ok(Response { url, status: StatusCode::OK, headers, body: body.into(), from_cache: false })
}

/// HTTP types used in this crate's public interface.
pub mod hyper_types {
    pub use hyper::Method;
    pub use hyper::StatusCode;
    pub use hyper::header::{HeaderMap, HeaderName, HeaderValue};
}

#[cfg(test)]
mod hardening_tests {
    #[test]
    fn frames_of_other_sites_see_no_cookies() {
        let fetcher = super::Fetcher::new();
        let url = super::Url::parse("https://ads.example/x").unwrap();
        fetcher.set_script_cookie(&url, "id=1");
        let top = super::Url::parse("https://news.test/").unwrap();
        assert_eq!(fetcher.script_cookies(&url), "id=1");
        assert_eq!(fetcher.embedded(top, false).script_cookies(&url), "");
        assert_eq!(fetcher.embedded(url.clone(), false).script_cookies(&url), "id=1");
        assert_eq!(fetcher.embedded(url.clone(), true).script_cookies(&url), "");
    }

    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn public_pages_cannot_reach_local_addresses() {
        let fetcher = Fetcher::new();
        let public = url("https://example.com/");
        for target in ["https://localhost/", "https://127.0.0.1/", "https://192.168.1.1/", "https://[::1]/", "https://2130706433/", "https://printer.local/"] {
            assert!(fetcher.check(&url(target), Kind::Fetch, Some(&public)).is_err(), "{target}");
        }
        assert!(fetcher.check(&url("http://localhost:1/"), Kind::Fetch, Some(&url("http://localhost:2/"))).is_ok());
        assert!(fetcher.check(&url("http://localhost/"), Kind::Navigation, None).is_ok());
    }

    #[test]
    fn hsts_can_cover_subdomains() {
        let fetcher = Fetcher::new();
        let mut headers = HeaderMap::new();
        headers.insert(header::STRICT_TRANSPORT_SECURITY, HeaderValue::from_static("max-age=60; includeSubDomains"));
        fetcher.note_hsts(&url("https://example.com/"), &headers);
        assert!(fetcher.hsts_covers(&url("http://a.b.example.com/")));
        assert!(!fetcher.hsts_covers(&url("http://badexample.com/")));
    }
}
