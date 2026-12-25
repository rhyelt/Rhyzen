use crate::Response;
use hyper::header::{self, HeaderMap};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

const CAPACITY: usize = 64 << 20;
const MAX_ENTRY: usize = 8 << 20;

struct Entry {
    response: Response,
    fresh_until: Instant,
}

/// In-memory HTTP cache with first-in-first-out eviction.
#[derive(Default)]
pub struct Cache {
    map: HashMap<String, Entry>,
    order: VecDeque<String>,
    size: usize,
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
    /// The stored response and whether it may be used without revalidation.
    pub fn get(&self, key: &str) -> Option<(Response, bool)> {
        let e = self.map.get(key)?;
        let mut r = e.response.clone();
        r.from_cache = true;
        Some((r, Instant::now() < e.fresh_until))
    }

    pub fn refresh(&mut self, key: &str, headers: &HeaderMap) {
        if let (Some(e), Some(age)) = (self.map.get_mut(key), lifetime(headers)) {
            e.fresh_until = Instant::now() + age;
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
        self.size += response.body.len();
        self.order.push_back(key.clone());
        self.map.insert(key, Entry { response: response.clone(), fresh_until: Instant::now() + age });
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
