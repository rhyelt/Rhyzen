//! `<iframe>`: each holds a whole page of its own, with its own engine. The
//! frames of a tab are kept side by side; to work on one, it takes the place of
//! the tab's page for a moment ([`Engine::within`]).

use super::*;

/// Frames in one tab, and how deeply they may nest.
const MAX_FRAMES: usize = 20;
const MAX_DEPTH: usize = 3;
const DEFAULT_SIZE: (f32, f32) = (300.0, 150.0);

pub(super) struct Frame {
    parent: u32,
    element: NodeId,
    depth: usize,
    /// What the element asked for, to notice when that changes.
    key: String,
    /// Tells a late response for an earlier address from the awaited one.
    load: u64,
    url: Url,
    sandbox: Option<String>,
    size: (f32, f32),
    pub page: Option<Page>,
}

/// What a framed page takes from the pages around it.
pub(super) struct Embed {
    pub router: rz_js::Router,
    pub id: u32,
    pub top: Url,
    pub opaque: bool,
    pub scripts: bool,
    /// For `srcdoc` and empty frames, which are part of their parent.
    pub inherited: Option<Policy>,
}

impl Frame {
    fn allows(&self, token: &str) -> bool {
        self.sandbox.as_ref().is_none_or(|s| s.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case(token)))
    }
}

impl Engine {
    /// Run `f` with the frame `id` as the current page; 0 is the tab's own.
    pub(super) fn within<R>(&mut self, id: u32, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
        if id == self.current {
            return Some(f(self));
        }
        if self.current != 0 {
            return None;
        }
        let frame = self.frames.get_mut(&id)?;
        let page = frame.page.take()?;
        let size = frame.size;
        let outer = self.page.replace(page);
        let saved = (self.viewport, self.redraw, self.unsent, self.new_document, self.next_frame);
        (self.current, self.viewport, self.redraw, self.unsent) = (id, size, false, false);
        let result = f(self);
        let changed = self.unsent;
        let mut page = std::mem::replace(&mut self.page, outer);
        if self.redraw {
            if let Some(page) = &mut page {
                page.rendered = None;
            }
        }
        if let Some(frame) = self.frames.get_mut(&id) {
            frame.page = page;
        }
        self.current = 0;
        (self.viewport, self.redraw, self.unsent, self.new_document, self.next_frame) = saved;
        self.unsent |= changed;
        Some(result)
    }

    /// The tab's own page and every frame that has loaded.
    pub(super) fn contexts(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.frames.iter().filter(|(_, f)| f.page.is_some()).map(|(&id, _)| id).collect();
        ids.sort_unstable();
        ids.insert(0, 0);
        ids
    }

    fn page_of(&self, id: u32) -> Option<&Page> {
        if id == 0 { self.page.as_ref() } else { self.frames.get(&id)?.page.as_ref() }
    }

    pub(super) fn next_timer(&self) -> Option<Instant> {
        self.contexts().into_iter().filter_map(|id| self.page_of(id)?.next_tick).min()
    }

    fn remove_frame(&mut self, id: u32) {
        self.frames.remove(&id);
        let children: Vec<u32> = self.frames.iter().filter(|(_, f)| f.parent == id).map(|(&c, _)| c).collect();
        for child in children {
            self.remove_frame(child);
        }
    }

    /// Frames follow the `<iframe>` elements and their sizes.
    pub(super) fn update_frames(&mut self) {
        for parent in self.contexts() {
            let Some(page) = self.page_of(parent) else { continue };
            // Sizes come from the parent's last layout.
            let sizes: Vec<(u32, (f32, f32))> = self
                .frames
                .iter()
                .filter(|(_, f)| f.parent == parent)
                .filter_map(|(&id, f)| {
                    let (r, _) = page.list.boxes.iter().find(|(_, n)| *n == f.element)?;
                    (r.w >= 1.0 && r.h >= 1.0 && (r.w, r.h) != f.size).then_some((id, (r.w, r.h)))
                })
                .collect();
            for (id, size) in sizes {
                if let Some(frame) = self.frames.get_mut(&id) {
                    frame.size = size;
                    if let Some(page) = &mut frame.page {
                        page.runtime.host.borrow_mut().viewport = size;
                        page.rendered = None;
                    }
                }
            }
            let Some(page) = self.page_of(parent) else { continue };
            let revision = page.runtime.host.borrow().doc.revision;
            if page.scanned == Some(revision) {
                continue;
            }
            let mut found = Vec::new();
            {
                let mut host = page.runtime.host.borrow_mut();
                let elements: Vec<NodeId> =
                    host.doc.descendants(NodeId::DOCUMENT).filter(|&n| host.doc.tag(n) == Some("iframe")).take(MAX_FRAMES).collect();
                for n in elements {
                    let id = host.frame_id(n);
                    let attr = |name: &str| host.doc.attr(n, name).map(str::to_owned);
                    let (src, srcdoc, sandbox) = (attr("src"), attr("srcdoc"), attr("sandbox"));
                    found.push((id, n, src, srcdoc, sandbox));
                }
            }
            let gone: Vec<u32> = self
                .frames
                .iter()
                .filter(|(id, f)| f.parent == parent && !found.iter().any(|x| x.0 == **id))
                .map(|(&id, _)| id)
                .collect();
            gone.into_iter().for_each(|id| self.remove_frame(id));
            let page = if parent == 0 { self.page.as_mut() } else { self.frames.get_mut(&parent).and_then(|f| f.page.as_mut()) };
            if let Some(page) = page {
                page.scanned = Some(revision);
            }
            for (id, element, src, srcdoc, sandbox) in found {
                let key = match &srcdoc {
                    Some(html) => format!("doc:{html}"),
                    None => format!("src:{}", src.as_deref().unwrap_or("")),
                };
                if self.frames.get(&id).is_none_or(|f| f.key != key) {
                    self.open_frame(parent, id, element, key, src, srcdoc, sandbox);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn open_frame(
        &mut self,
        parent: u32,
        id: u32,
        element: NodeId,
        key: String,
        src: Option<String>,
        srcdoc: Option<String>,
        sandbox: Option<String>,
    ) {
        self.remove_frame(id);
        let depth = self.frames.get(&parent).map_or(1, |f| f.depth + 1);
        if depth > MAX_DEPTH || self.frames.len() >= MAX_FRAMES {
            return;
        }
        let Some(page) = self.page_of(parent) else { return };
        let (base, policy) = {
            let host = page.runtime.host.borrow();
            (host.url.clone(), host.policy.clone())
        };
        let src = src.unwrap_or_default();
        let src = src.trim();
        let blank = srcdoc.is_some() || src.is_empty() || src == "about:blank";
        let url = if blank { Some(base.clone()) } else { base.join(src).ok() };
        let Some(url) = url else { return };
        self.next_load += 1;
        let load = self.next_load;
        let frame = Frame { parent, element, depth, key, load, url: url.clone(), sandbox, size: DEFAULT_SIZE, page: None };
        self.frames.insert(id, frame);
        if blank {
            let html = srcdoc.unwrap_or_default();
            self.install_frame(id, url, &html, &Default::default(), Some(policy));
            return;
        }
        let ancestors = self.ancestors(id);
        let refused = match url.scheme() {
            "http" | "https" => !policy.allows_frame(&base, &url),
            "file" => base.scheme() != "file",
            _ => true,
        };
        // A page framing itself would never end.
        if refused || ancestors.contains(&url) {
            self.frame_log(parent, format!("frame blocked: {url}"));
            self.loaded_frames.push((parent, element));
            return;
        }
        let Some((fetcher, top)) = self.frame_fetcher(id) else { return };
        let request = Request::get(url, Kind::Frame, Some(base));
        log::debug!("frame under {top}");
        let (sender, generation) = (self.sender.clone(), self.generation);
        self.shared.tokio.spawn(async move {
            let result = fetcher.fetch(request).await;
            let _ = sender.send(Message::FrameLoaded { generation, frame: id, load, result });
        });
    }

    /// The addresses of the pages around frame `id`, nearest first.
    fn ancestors(&self, id: u32) -> Vec<Url> {
        let mut out = Vec::new();
        let mut at = self.frames.get(&id).map(|f| f.parent);
        while let Some(parent) = at {
            if parent == 0 {
                out.extend(self.page.as_ref().map(|p| p.runtime.host.borrow().url.clone()));
                break;
            }
            let Some(frame) = self.frames.get(&parent) else { break };
            out.push(frame.url.clone());
            at = Some(frame.parent);
        }
        out
    }

    fn opaque_frame(&self, id: u32) -> bool {
        let mut at = id;
        while let Some(frame) = self.frames.get(&at) {
            if !frame.allows("allow-same-origin") {
                return true;
            }
            at = frame.parent;
        }
        false
    }

    /// Requests for a frame: no cookies go to sites other than the top page's.
    fn frame_fetcher(&self, id: u32) -> Option<(Fetcher, Url)> {
        let top = self.page.as_ref()?.runtime.host.borrow().url.clone();
        Some((self.shared.fetcher.embedded(top.clone(), self.opaque_frame(id)), top))
    }

    fn frame_log(&mut self, context: u32, message: String) {
        let page = if context == 0 { self.page.as_ref() } else { self.frames.get(&context).and_then(|f| f.page.as_ref()) };
        if let Some(page) = page {
            page.runtime.host.borrow_mut().log("error", message);
        }
    }

    pub(super) fn frame_loaded(&mut self, id: u32, load: u64, result: Result<Response, rz_net::Error>) {
        let Some((parent, element)) = self.frames.get(&id).filter(|f| f.load == load).map(|f| (f.parent, f.element)) else { return };
        let res = match result {
            Ok(res) => res,
            Err(e) => {
                self.frame_log(parent, format!("frame: {e}"));
                self.loaded_frames.push((parent, element));
                return;
            }
        };
        if !may_be_framed(&res, &self.ancestors(id)) {
            self.frame_log(parent, format!("{} refuses to be framed", res.url));
            self.loaded_frames.push((parent, element));
            return;
        }
        let html = if res.content_type().contains("html") { res.text() } else { String::new() };
        if let Some(frame) = self.frames.get_mut(&id) {
            frame.url = res.url.clone();
        }
        self.install_frame(id, res.url, &html, &res.headers, None);
    }

    fn install_frame(&mut self, id: u32, url: Url, html: &str, headers: &rz_net::hyper_types::HeaderMap, inherited: Option<Policy>) {
        let Some(top_page) = &self.page else { return };
        let (router, top, top_id) = {
            let host = top_page.runtime.host.borrow();
            (host.router.clone(), host.url.clone(), host.id)
        };
        let opaque = self.opaque_frame(id);
        let Some(frame) = self.frames.get(&id) else { return };
        let (parent, size) = (frame.parent, frame.size);
        let embed = Embed { router, id, top, opaque, scripts: frame.allows("allow-scripts"), inherited };
        let viewport = std::mem::replace(&mut self.viewport, size);
        let built = self.build(url.clone(), html, headers, Some(embed));
        self.viewport = viewport;
        match built {
            Ok(mut page) => {
                page.runtime.set_frame(if parent == 0 { top_id } else { parent }, top_id);
                if let Some(frame) = self.frames.get_mut(&id) {
                    frame.page = Some(page);
                }
                self.within(id, |engine| {
                    engine.redraw = true;
                    engine.run_document(&url);
                });
            }
            Err(e) => self.frame_log(parent, format!("frame: {e}")),
        }
    }

    /// A frame's document has run its scripts.
    pub(super) fn frame_finished(&mut self) {
        if let Some(frame) = self.frames.get(&self.current) {
            self.loaded_frames.push((frame.parent, frame.element));
        }
    }

    /// Scripts in a frame may send their own frame elsewhere, and nothing more.
    pub(super) fn navigate_frame(&mut self, url: Url) {
        let id = self.current;
        if let Some(frame) = self.frames.get(&id) {
            self.frame_requests.push((frame.parent, frame.element, url));
        }
    }

    /// What frames asked of their parents since the last turn.
    pub(super) fn settle_frames(&mut self) {
        for (parent, element, url) in std::mem::take(&mut self.frame_requests) {
            self.within(parent, |engine| {
                if let Some(page) = &mut engine.page {
                    page.runtime.host.borrow_mut().doc.set_attr(element, "src", url.as_str());
                }
            });
        }
        for (parent, element) in std::mem::take(&mut self.loaded_frames) {
            self.within(parent, |engine| {
                engine.dispatch(Some(element), "load", false);
            });
        }
    }

    /// The innermost frame under a point of the tab's page, and the point in
    /// that frame's own coordinates.
    pub(super) fn frame_at(&self, mut x: f32, mut y: f32) -> (u32, f32, f32) {
        let mut id = 0;
        while let Some(page) = self.page_of(id) {
            let Some(node) = page.list.hit(x, y) else { break };
            let Some(&child) = page.runtime.host.borrow().frames.get(&node) else { break };
            if self.page_of(child).is_none() {
                break;
            }
            let Some((r, _)) = page.list.boxes.iter().rev().find(|(_, n)| *n == node) else { break };
            (id, x, y) = (child, x - r.x, y - r.y);
        }
        (id, x, y)
    }

    /// `page`'s display list with its frames drawn into it.
    pub(super) fn compose(&self, page: &Page, images: &mut HashMap<Source, Bitmap>) -> Vec<Item> {
        let mut out = Vec::with_capacity(page.list.items.len());
        let host = page.runtime.host.borrow();
        for item in &page.list.items {
            let Item::Frame { rect, node } = item else {
                out.push(item.clone());
                continue;
            };
            let Some(&id) = host.frames.get(node) else { continue };
            let Some(child) = self.frames.get(&id).and_then(|f| f.page.as_ref()) else { continue };
            let mut own = HashMap::new();
            page_images(child, &mut own);
            let inside = self.compose(child, &mut own);
            out.push(Item::PushClip { rect: *rect, radius: [0.0; 4] });
            let background = child.list.background;
            if (background.r, background.g, background.b) != (255, 255, 255) {
                out.push(Item::Rect { rect: *rect, color: background, radius: [0.0; 4] });
            }
            // Images are keyed by element number, which only means something
            // within one document.
            let framed = |source: Source| match source {
                Source::Node(n) => Source::Framed(id, n),
                other => other,
            };
            for mut item in inside {
                item.translate(rect.x, rect.y);
                if let Item::Image { source, .. } = &mut item {
                    *source = framed(source.clone());
                }
                out.push(item);
            }
            out.push(Item::PopClip);
            images.extend(own.into_iter().map(|(source, bitmap)| (framed(source), bitmap)));
        }
        out
    }
}

/// `frame-ancestors`, and `X-Frame-Options` when that is absent.
fn may_be_framed(res: &Response, ancestors: &[Url]) -> bool {
    let mut policy = Policy::default();
    for value in res.headers.get_all("content-security-policy") {
        if let Ok(value) = value.to_str() {
            policy.add(value);
        }
    }
    if let Some(allowed) = policy.allows_ancestors(&res.url, ancestors) {
        return allowed;
    }
    res.headers.get_all("x-frame-options").iter().all(|v| {
        let v = v.to_str().unwrap_or("").to_ascii_lowercase();
        if v.contains("deny") {
            false
        } else if v.contains("sameorigin") {
            ancestors.iter().all(|a| a.origin() == res.url.origin())
        } else {
            true
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framed(header: &'static str, value: &'static str, ancestor: &str) -> bool {
        let mut headers = rz_net::hyper_types::HeaderMap::new();
        headers.insert(header, rz_net::hyper_types::HeaderValue::from_static(value));
        let url = Url::parse("https://bank.test/pay").unwrap();
        let res = Response { url, status: Default::default(), headers, body: Default::default(), from_cache: false };
        may_be_framed(&res, &[Url::parse(ancestor).unwrap()])
    }

    #[test]
    fn pages_can_refuse_to_be_framed() {
        assert!(!framed("x-frame-options", "DENY", "https://bank.test/"));
        assert!(!framed("x-frame-options", "SAMEORIGIN", "https://evil.test/"));
        assert!(framed("x-frame-options", "SAMEORIGIN", "https://bank.test/"));
        assert!(!framed("content-security-policy", "frame-ancestors 'none'", "https://bank.test/"));
        assert!(!framed("content-security-policy", "frame-ancestors 'self'", "https://evil.test/"));
        assert!(framed("content-security-policy", "frame-ancestors https://shop.test", "https://shop.test/x"));
    }
}
