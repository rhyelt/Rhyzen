use rz_net::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Serves canned responses chosen by request path, one per connection.
async fn server(handler: fn(&str) -> Vec<u8>) -> Url {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/", l.local_addr().unwrap())).unwrap();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0; 8192];
            let n = s.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let _ = s.write_all(&handler(&req)).await;
        }
    });
    url
}

fn reply(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

#[tokio::test]
async fn redirects_cookies_gzip_and_cache() {
    let base = server(|req| match req.split(' ').nth(1).unwrap_or("") {
        "/a" => reply("302 Found", "Location: /b\r\nSet-Cookie: s=1; Path=/; HttpOnly\r\nSet-Cookie: v=2; Path=/\r\n", b""),
        "/b" => {
            let ok = req.to_ascii_lowercase().contains("cookie: ") && req.contains("s=1");
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            std::io::Write::write_all(&mut gz, if ok { b"with cookie" } else { b"no cookie" }).unwrap();
            reply("200 OK", "Content-Encoding: gzip\r\nCache-Control: max-age=60\r\n", &gz.finish().unwrap())
        }
        "/loop" => reply("302 Found", "Location: /loop\r\n", b""),
        _ => reply("404 Not Found", "", b""),
    })
    .await;
    let f = Fetcher::new();
    let get = |p: &str| Request::get(base.join(p).unwrap(), Kind::Navigation, None);
    let r = f.fetch(get("a")).await.unwrap();
    assert_eq!((r.url.path(), r.text().as_str(), r.from_cache), ("/b", "with cookie", false));
    assert!(f.fetch(get("b")).await.unwrap().from_cache);
    assert_eq!(f.script_cookies(&base), "v=2");
    f.set_script_cookie(&base, "s=stolen; Path=/");
    assert_eq!(f.script_cookies(&base), "v=2");
    assert_eq!(f.fetch(get("loop")).await.unwrap_err(), Error::TooManyRedirects);
}

#[tokio::test]
async fn cors_is_enforced() {
    let base = server(|req| {
        let allow = if req.starts_with("GET /open") { "Access-Control-Allow-Origin: *\r\n" } else { "" };
        reply("200 OK", allow, b"secret")
    })
    .await;
    let f = Fetcher::new();
    // Local, so that only CORS decides; public pages are refused outright.
    let page = Url::parse("http://localhost:1/").unwrap();
    let get = |p: &str| Request::get(base.join(p).unwrap(), Kind::Fetch, Some(page.clone()));
    assert!(matches!(f.fetch(get("closed")).await, Err(Error::Blocked(_))));
    assert_eq!(f.fetch(get("open")).await.unwrap().text(), "secret");
}

#[tokio::test]
async fn scheme_rules() {
    let f = Fetcher::new();
    let web = Url::parse("https://example.com/").unwrap();
    for (target, kind) in [("file:///etc/passwd", Kind::Passive), ("http://example.com/a.js", Kind::Active), ("data:text/html,x", Kind::Navigation)] {
        let r = f.fetch(Request::get(Url::parse(target).unwrap(), kind, Some(web.clone()))).await;
        assert!(matches!(r, Err(Error::Blocked(_))), "{target}");
    }
    let r = f.fetch(Request::get(Url::parse("data:text/plain;base64,aGk=").unwrap(), Kind::Passive, Some(web))).await.unwrap();
    assert_eq!(r.text(), "hi");
}

#[test]
fn content_security_policy() {
    let page = Url::parse("https://a.test/x").unwrap();
    let mut p = csp::Policy::default();
    p.add("default-src 'self'; script-src 'nonce-abc' https://*.cdn.test; style-src 'unsafe-inline'");
    let u = |s: &str| Url::parse(s).unwrap();
    assert!(p.allows_url("img-src", &page, &u("https://a.test/i.png"), None));
    assert!(!p.allows_url("img-src", &page, &u("https://evil.test/i.png"), None));
    assert!(p.allows_url("script-src", &page, &u("https://x.cdn.test/s.js"), None));
    assert!(!p.allows_url("script-src", &page, &u("https://evilcdn.test/s.js"), None));
    assert!(p.allows_inline("script-src", Some("abc")));
    assert!(!p.allows_inline("script-src", None));
    assert!(p.allows_inline("style-src", None));
    assert!(!p.allows_eval());
}

/// Needs the internet: `cargo test -p rz-net -- --ignored`.
#[tokio::test]
#[ignore]
async fn real_https_and_bad_certificates() {
    let f = Fetcher::new();
    let get = |u: &str| Request::get(Url::parse(u).unwrap(), Kind::Navigation, None);
    let r = f.fetch(get("https://example.com/")).await.unwrap();
    assert!(r.text().contains("Example Domain"));
    for bad in ["https://expired.badssl.com/", "https://self-signed.badssl.com/", "https://wrong.host.badssl.com/"] {
        assert!(matches!(f.fetch(get(bad)).await, Err(Error::Network(_))), "{bad}");
    }
}
