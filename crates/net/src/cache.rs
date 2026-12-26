use crate::Response;
use hyper::header::{self, HeaderMap};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DISK_CAPACITY: u64 = 256 << 20;

const CAPACITY: usize = 64 << 20;
const MAX_ENTRY: usize = 8 << 20;

struct Entry {
    response: Response,
    fresh_until: Instant,
}

/// HTTP cache: in memory, and on disk once a directory is set.
#[derive(Default)]
pub struct Cache {
    map: HashMap<String, Entry>,
    order: VecDeque<String>,
    size: usize,
    disk: Option<PathBuf>,
}

/// `None`: do not store. `Some(0)`: store but revalidate before use.
fn lifetime(headers: &HeaderMap) -> Option<Duration> {
    let mut max_age = 0;
    for v in headers.get_all(header::CACHE_CONTROL).iter().filter_map(|v| v.to_str().ok()) {
        for directive in v.split(',') {
            let d = directive.trim().to_ascii_lowercase();
            if d == "no-store" {
                return None;
            }
            if d == "no-cache" {
                return Some(Duration::ZERO);
            }
            if let Some(n) = d.strip_prefix("max-age=").and_then(|n| n.parse::<u64>().ok()) {
                max_age = n.min(31_536_000);
            }
        }
    }
    Some(Duration::from_secs(max_age))
}

impl Cache {
    /// Keep responses in `dir` too, readable by this user only.
    pub fn persist(&mut self, dir: PathBuf) {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        if builder.create(&dir).is_ok() {
            let old = dir.clone();
            std::thread::spawn(move || trim(&old, DISK_CAPACITY));
            self.disk = Some(dir);
        }
    }

    /// The stored response and whether it may be used without revalidation.
    pub fn get(&mut self, key: &str) -> Option<(Response, bool)> {
        if !self.map.contains_key(key) {
            let (response, fresh) = load(&file(self.disk.as_deref()?, key), key)?;
            self.insert(key.to_owned(), response, fresh);
        }
        let e = self.map.get(key)?;
        let mut r = e.response.clone();
        r.from_cache = true;
        Some((r, Instant::now() < e.fresh_until))
    }

    pub fn refresh(&mut self, key: &str, headers: &HeaderMap) {
        if let (Some(e), Some(age)) = (self.map.get_mut(key), lifetime(headers)) {
            e.fresh_until = Instant::now() + age;
            if let Some(dir) = &self.disk {
                save(&file(dir, key), key, &e.response, age);
            }
        }
    }

    pub fn put(&mut self, key: String, response: &Response) {
        self.remove(&key);
        let Some(age) = lifetime(&response.headers) else { return };
        let varies = response
            .headers
            .get_all(header::VARY)
            .iter()
            .any(|v| !v.to_str().is_ok_and(|v| v.eq_ignore_ascii_case("accept-encoding")));
        let reusable = !age.is_zero() || response.headers.contains_key(header::ETAG);
        if response.status != 200 || varies || !reusable || response.body.len() > MAX_ENTRY {
            return;
        }
        if let Some(dir) = &self.disk {
            save(&file(dir, &key), &key, response, age);
        }
        self.insert(key, response.clone(), age);
    }

    fn insert(&mut self, key: String, response: Response, age: Duration) {
        self.size += response.body.len();
        self.order.push_back(key.clone());
        self.map.insert(key, Entry { response, fresh_until: Instant::now() + age });
        while self.size > CAPACITY {
            let Some(old) = self.order.front().cloned() else { break };
            self.remove(&old);
        }
    }

    fn remove(&mut self, key: &str) {
        if let Some(e) = self.map.remove(key) {
            self.size -= e.response.body.len();
            self.order.retain(|k| k != key);
        }
    }
}

fn file(dir: &Path, key: &str) -> PathBuf {
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, key.as_bytes());
    dir.join(digest.as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Format: key, expiry, final URL and headers, one per line; a blank line;
/// the body.
fn save(path: &Path, key: &str, response: &Response, age: Duration) {
    let mut out = format!("{key}\n{}\n{}\n", now() + age.as_secs(), response.url).into_bytes();
    for (name, value) in &response.headers {
        if name != header::SET_COOKIE {
            out.extend_from_slice(name.as_str().as_bytes());
            out.push(b':');
            out.extend_from_slice(value.as_bytes());
            out.push(b'\n');
        }
    }
    out.push(b'\n');
    out.extend_from_slice(&response.body);
    let path = path.to_owned();
    std::thread::spawn(move || {
        // Written aside and renamed, so that a reader never sees half a file.
        let partial = path.with_extension(format!("{}", std::process::id()));
        if std::fs::write(&partial, out).is_ok() && std::fs::rename(&partial, &path).is_err() {
            let _ = std::fs::remove_file(partial);
        }
    });
}

fn load(path: &Path, key: &str) -> Option<(Response, Duration)> {
    let data = std::fs::read(path).ok()?;
    let split = data.windows(2).position(|w| w == b"\n\n")?;
    let mut lines = data[..split].split(|&b| b == b'\n');
    if lines.next()? != key.as_bytes() {
        return None;
    }
    let expires: u64 = std::str::from_utf8(lines.next()?).ok()?.parse().ok()?;
    let url = url::Url::parse(std::str::from_utf8(lines.next()?).ok()?).ok()?;
    let mut headers = HeaderMap::new();
    for line in lines {
        let colon = line.iter().position(|&b| b == b':')?;
        let name = header::HeaderName::from_bytes(&line[..colon]).ok()?;
        headers.append(name, header::HeaderValue::from_bytes(&line[colon + 1..]).ok()?);
    }
    let body = data[split + 2..].to_vec().into();
    let response = Response { url, status: hyper::StatusCode::OK, headers, body, from_cache: true };
    Some((response, Duration::from_secs(expires.saturating_sub(now()))))
}

/// Delete the least recently written files until the directory fits.
fn trim(dir: &Path, capacity: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<_> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            Some((meta.modified().ok()?, meta.len(), e.path()))
        })
        .collect();
    files.sort();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    for (_, size, path) in files {
        if total <= capacity {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= size;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("rz-cache-{}", std::process::id()));
        let mut headers = HeaderMap::new();
        headers.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("max-age=600"));
        headers.insert(header::SET_COOKIE, header::HeaderValue::from_static("secret=1"));
        let url = url::Url::parse("https://example.com/a").unwrap();
        let response = Response { url, status: hyper::StatusCode::OK, headers, body: "hello\n\nworld".into(), from_cache: false };
        let mut first = Cache::default();
        first.persist(dir.clone());
        first.put("k".into(), &response);
        for _ in 0..200 {
            if file(&dir, "k").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut second = Cache::default();
        second.persist(dir.clone());
        let (stored, fresh) = second.get("k").expect("read back from disk");
        assert!(fresh);
        assert_eq!(&stored.body[..], b"hello\n\nworld");
        assert!(!stored.headers.contains_key(header::SET_COOKIE));
        assert!(second.get("other").is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
