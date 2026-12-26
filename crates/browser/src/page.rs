//! One tab's engine: loading, scripting, styling and layout, on its own thread.
//! The UI talks to it with [`Command`]s and receives [`Update`]s.

use crate::images::{Decoded, decode};
use crate::paint::Bitmap;
use rz_css::{Cursor, Display, StyleMap, Styles};
use rz_dom::{Document, NodeId};
use rz_js::{Action, Completion, Host, Runtime, Storage};
use rz_layout::{DisplayList, Fonts, Input, Item, Source};
use rz_net::{Fetcher, Kind, Request, Response, Url, csp::Policy, hyper_types::HeaderValue};
use rz_store::Store;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_IMAGES: usize = 200;
const MAX_SVGS: usize = 500;

/// State shared by all tabs.
pub struct Shared {
    pub fetcher: Fetcher,
    pub fonts: Arc<Mutex<Fonts>>,
    pub store: Option<Store>,
    pub tokio: tokio::runtime::Handle,
    local_storage: Mutex<HashMap<String, Storage>>,
    pub settings: Mutex<Settings>,
}

/// Where settings are kept in the store; no web page has this origin.
const SETTINGS: &str = "rhyzen://settings";

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub fn name(self) -> &'static str {
        match self {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub struct Settings {
    pub theme: Theme,
    pub bionic: bool,
}

impl Settings {
    /// Change what `key` names; unknown keys and values are ignored.
    fn set(&mut self, key: &str, value: &str) {
        match (key, value) {
            ("theme", "system") => self.theme = Theme::System,
            ("theme", "light") => self.theme = Theme::Light,
            ("theme", "dark") => self.theme = Theme::Dark,
            ("bionic", "on") => self.bionic = true,
            ("bionic", "off") => self.bionic = false,
            _ => {}
        }
        rz_layout::BIONIC.store(self.bionic, Ordering::Relaxed);
    }
}

impl Shared {
    pub fn new(fonts: Arc<Mutex<Fonts>>, store: Option<Store>, tokio: tokio::runtime::Handle) -> Shared {
        let mut settings = Settings::default();
        for (key, value) in store.as_ref().and_then(|s| s.load_storage(SETTINGS).ok()).unwrap_or_default() {
            settings.set(&key, &value);
        }
        let fetcher = Fetcher::new();
        // A screenshot run (no profile) leaves no cache either, unless told to.
        let cache = std::env::var_os("RHYZEN_CACHE").map(std::path::PathBuf::from).or_else(|| store.as_ref().and_then(|_| crate::download::cache_dir()));
        if let Some(dir) = cache {
            fetcher.persist_cache(dir);
        }
        Shared { fetcher, fonts, store, tokio, local_storage: Default::default(), settings: Mutex::new(settings) }
    }

    /// Write every origin's `localStorage` back to disk.
    pub fn flush_storage(&self) {
        let Some(store) = &self.store else { return };
        for (origin, data) in self.local_storage.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            let data = data.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = store.save_storage(origin, &data) {
                log::warn!("localStorage: {e}");
            }
        }
    }

    fn change_settings(&self, url: &Url) {
        let mut settings = self.settings.lock().unwrap_or_else(|e| e.into_inner());
        for (key, value) in url.query_pairs() {
            settings.set(&key, &value);
        }
        if let Some(store) = &self.store {
            let bionic = if settings.bionic { "on" } else { "off" };
            let data = [("theme", settings.theme.name()), ("bionic", bionic)].map(|(k, v)| (k.to_owned(), v.to_owned()));
            if let Err(e) = store.save_storage(SETTINGS, &data.into()) {
                log::warn!("settings: {e}");
            }
        }
    }

    fn storage_for(&self, origin: &str) -> Storage {
        let mut map = self.local_storage.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(origin.to_owned())
            .or_insert_with(|| {
                let data = self.store.as_ref().and_then(|s| s.load_storage(origin).ok()).unwrap_or_default();
                Arc::new(Mutex::new(data))
            })
            .clone()
    }
}

pub enum Command {
    /// Settings changed: lay the page out again.
    Redraw,
    /// A navigation started by the user.
    Navigate(Url),
    Back,
    Forward,
    Reload,
    /// Abandon a navigation in progress.
    Stop,
    Viewport(f32, f32),
    /// In page coordinates.
    Click(f32, f32),
    /// The pointer moved to page coordinates, or left the page.
    Hover(Option<(f32, f32)>),
    /// Scroll an element by some pixels.
    ScrollElement(NodeId, f32),
    Text(String),
    Key(Key),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Key {
    Enter,
    Backspace,
    Tab,
}

pub enum Update {
    Hover { cursor: Cursor, link: Option<String> },
    Frame { list: Box<DisplayList>, images: HashMap<Source, Bitmap>, new_document: bool },
    Location { url: String, title: String, can_back: bool, can_forward: bool },
    Loading(bool),
    Console(Vec<(String, String)>),
    Source(String),
    Notice(String),
}

enum Message {
    Command(Command),
    Loaded { generation: u64, result: Result<Response, rz_net::Error> },
    Image { generation: u64, node: NodeId, image: Option<Decoded> },
    Script { generation: u64, completion: Completion },
    CssImage { generation: u64, url: Arc<str>, image: Option<Decoded> },
    Font { scope: u64, id: usize, data: Option<Vec<u8>> },
    /// The document's scripts have arrived.
    FrameLoaded { generation: u64, frame: u32, load: u64, result: Result<Response, rz_net::Error> },
    /// A message for one of the frames.
    Framed(u32, Box<Message>),
    Scripts { generation: u64, scripts: Vec<NodeId>, fetched: Vec<(Url, Result<Response, rz_net::Error>)> },
}


pub struct Handle(Sender<Message>);

impl Handle {
    pub fn send(&self, command: Command) {
        let _ = self.0.send(Message::Command(command));
    }
}

/// Start a tab engine. `wake` is called after updates are queued.
pub fn spawn(shared: Arc<Shared>, updates: Sender<Update>, wake: impl Fn() + Send + 'static) -> std::io::Result<Handle> {
    let (tx, rx) = channel();
    let sender = tx.clone();
    std::thread::Builder::new()
        .name("tab".into())
        // Layout and style recurse over the document.
        .stack_size(32 << 20)
        .spawn(move || {
            Engine {
                hovering: Default::default(),
                next_frame: None,
                shared,
                updates,
                wake: Box::new(wake),
                sender,
                generation: 0,
                page: None,
                history: Vec::new(),
                position: 0,
                viewport: (1024.0, 700.0),
                pending: None,
                redraw: false,
                unsent: false,
                new_document: false,
                current: 0,
                frames: HashMap::new(),
                next_load: 0,
                typing_in: 0,
                loaded_frames: Vec::new(),
                frame_requests: Vec::new(),
            }
            .run(rx)
        })?;
    Ok(Handle(tx))
}

struct Page {
    scrolls: HashMap<NodeId, f32>,
    /// The innermost hovered element.
    hover: Option<NodeId>,
    /// Script downloads started before they were needed.
    preloaded: HashMap<Url, Fetching>,
    /// Names this document's web fonts in the shared font table.
    scope: u64,
    runtime: Runtime,
    styles: Rc<RefCell<Styles>>,
    images: HashMap<NodeId, Decoded>,
    requested: HashSet<NodeId>,
    /// CSS `url()` images, and the inline `<svg>` drawings with a hash of their markup.
    urls: HashMap<Arc<str>, Decoded>,
    requested_urls: HashSet<Arc<str>>,
    svgs: HashMap<NodeId, (u64, Decoded)>,
    executed: HashSet<NodeId>,
    list: DisplayList,
    rendered: Option<u64>,
    canvas_revisions: u64,
    focus: Option<NodeId>,
    title: String,
    next_tick: Option<Instant>,
    /// The document revision whose `<iframe>` elements are known.
    scanned: Option<u64>,
}

#[path = "frames.rs"]
mod frames;

/// A navigation that is waiting for its response.
struct Pending {
    push: bool,
}

struct Engine {
    /// When an animation needs drawing again.
    next_frame: Option<Instant>,
    /// What the window was last told about the pointer.
    hovering: (Cursor, Option<String>),
    shared: Arc<Shared>,
    updates: Sender<Update>,
    wake: Box<dyn Fn() + Send>,
    sender: Sender<Message>,
    /// Incremented per navigation so late results for old pages are dropped.
    generation: u64,
    page: Option<Page>,
    history: Vec<Url>,
    position: usize,
    viewport: (f32, f32),
    pending: Option<Pending>,
    redraw: bool,
    /// Laid out since the last frame was sent to the window.
    unsent: bool,
    new_document: bool,
    /// The frame standing in for `page` at the moment; 0 for none.
    current: u32,
    frames: HashMap<u32, frames::Frame>,
    next_load: u64,
    /// The frame last clicked, which gets the keys.
    typing_in: u32,
    /// Elements whose frames have loaded, and addresses frames asked for.
    loaded_frames: Vec<(u32, NodeId)>,
    frame_requests: Vec<(u32, NodeId, Url)>,
}

impl Engine {
    /// Wrap a message so that it comes back to the frame now being worked on.
    fn address(frame: u32, message: Message) -> Message {
        if frame == 0 { message } else { Message::Framed(frame, Box::new(message)) }
    }

    fn send(&self, update: Update) {
        // A frame's page has no say over the window.
        if self.current != 0 && !matches!(update, Update::Console(_)) {
            return;
        }
        let _ = self.updates.send(update);
        (self.wake)();
    }

    fn run(mut self, rx: Receiver<Message>) {
        loop {
            let due = [self.next_timer(), self.next_frame].into_iter().flatten().min();
            let wait = due.map_or(Duration::from_secs(3600), |t| t.saturating_duration_since(Instant::now()));
            let first = match rx.recv_timeout(wait) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            // A bug met by one page must not take the tab with it.
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.turn(first, &rx))).is_err() {
                self.recover();
            }
        }
    }

    fn turn(&mut self, first: Option<Message>, rx: &Receiver<Message>) {
        if let Some(message) = first {
            self.handle(message);
            // Batch whatever else is queued before redrawing.
            for _ in 0..256 {
                let Ok(message) = rx.try_recv() else { break };
                self.handle(message);
            }
        }
        if self.next_frame.is_some_and(|t| t <= Instant::now()) {
            self.next_frame = None;
            self.redraw = true;
        }
        // Show what arrived before running any more script, which can be slow.
        self.render();
        for id in self.contexts() {
            self.within(id, |engine| {
                if engine.page.as_ref().and_then(|p| p.next_tick).is_some_and(|t| t <= Instant::now()) {
                    engine.tick();
                }
                engine.after_script();
            });
        }
        self.update_frames();
        self.settle_frames();
        for id in self.contexts().into_iter().skip(1) {
            self.within(id, Engine::render);
        }
        self.render();
    }

    /// Give up on the current page after a panic, keeping the tab usable.
    fn recover(&mut self) {
        // Its state is unknown, so it is left in memory: dropping it could
        // panic again and abort the whole browser.
        std::mem::forget(self.page.take());
        std::mem::forget(std::mem::take(&mut self.frames));
        self.current = 0;
        self.generation += 1;
        self.pending = None;
        self.next_frame = None;
        self.redraw = false;
        self.send(Update::Loading(false));
        self.send(Update::Notice("Something went wrong showing this page. Reload to try again.".into()));
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Command(c) => self.command(c),
            Message::Framed(id, message) => {
                self.within(id, |engine| engine.handle(*message));
            }
            Message::FrameLoaded { generation, frame, load, result } if generation == self.generation => self.frame_loaded(frame, load, result),
            Message::Loaded { generation, result } if generation == self.generation => self.loaded(result),
            Message::Image { generation, node, image } if generation == self.generation => {
                if let (Some(page), Some(image)) = (&mut self.page, image) {
                    page.images.insert(node, image);
                    self.redraw = true;
                }
                self.dispatch(Some(node), "load", false);
            }
            Message::CssImage { generation, url, image } if generation == self.generation => {
                if let (Some(page), Some(image)) = (&mut self.page, image) {
                    page.urls.insert(url, image);
                    self.redraw = true;
                }
            }
            Message::Font { scope, id, data } => {
                if let (Some(page), Some(data)) = (&self.page, data) {
                    if page.scope == scope && self.shared.fonts.lock().unwrap_or_else(|e| e.into_inner()).provide(scope, id, data) {
                        self.redraw = true;
                    }
                }
            }
            Message::Scripts { generation, scripts, fetched } if generation == self.generation => {
                let ready: Vec<_> = fetched.into_iter().map(|(url, r)| (url, self.shared.tokio.spawn(async move { r }))).collect();
                if let Some(page) = &mut self.page {
                    page.preloaded.extend(ready);
                    self.finish_document(scripts);
                    self.send(Update::Loading(false));
                    self.location();
                }
            }
            Message::Script { generation, completion } if generation == self.generation => {
                if let Some(page) = &mut self.page {
                    page.runtime.complete(completion);
                    self.tick();
                }
            }
            _ => {}
        }
    }

    fn tick(&mut self) {
        let next = self.page.as_mut().and_then(|p| p.runtime.run_timers());
        if let Some(page) = &mut self.page {
            page.next_tick = next.map(|d| Instant::now() + d.max(Duration::from_millis(4)));
        }
    }

    fn dispatch(&mut self, node: Option<NodeId>, kind: &str, bubbles: bool) -> bool {
        let Some(page) = &mut self.page else { return true };
        let ok = page.runtime.dispatch(node, kind, bubbles, None);
        // Timers run from the main loop, after the next frame.
        page.next_tick = Some(Instant::now());
        ok
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Navigate(url) => self.navigate(Request::get(url, Kind::Navigation, None), true),
            Command::Back => self.travel(-1),
            Command::Forward => self.travel(1),
            Command::Reload => self.travel(0),
            Command::Stop => {
                if self.pending.take().is_some() {
                    // A later generation is ignored when the response arrives.
                    self.generation += 1;
                    self.send(Update::Loading(false));
                }
            }
            Command::Viewport(w, h) => {
                if self.viewport != (w, h) {
                    let width_changed = self.viewport.0 != w;
                    self.viewport = (w, h);
                    if let Some(page) = &mut self.page {
                        page.runtime.host.borrow_mut().viewport = (w, h);
                    }
                    self.redraw = true;
                    if width_changed {
                        self.dispatch(None, "resize", false);
                    }
                }
            }
            Command::Click(x, y) => {
                let (frame, x, y) = self.frame_at(x, y);
                self.typing_in = frame;
                self.within(frame, |engine| engine.click(x, y));
            }
            Command::Hover(at) => self.hover(at),
            Command::ScrollElement(node, dy) => {
                if let Some(page) = &mut self.page {
                    if let Some(s) = page.list.scrollers.iter().find(|s| s.node == node) {
                        page.scrolls.insert(node, (s.offset + dy).clamp(0.0, s.max));
                        self.redraw = true;
                        self.dispatch(Some(node), "scroll", false);
                    }
                }
            }
            Command::Text(t) => {
                self.within(self.typing_in, |engine| engine.typed(&t));
            }
            Command::Redraw => self.redraw = true,
            Command::Key(k) => {
                self.within(self.typing_in, |engine| engine.key(k));
            }
        }
    }

    fn travel(&mut self, delta: i32) {
        let target = self.position as i64 + i64::from(delta);
        if let Some(url) = usize::try_from(target).ok().and_then(|i| self.history.get(i)).cloned() {
            self.position = target as usize;
            self.navigate(Request::get(url, Kind::Navigation, None), false);
        }
    }

    fn navigate(&mut self, mut request: Request, push: bool) {
        // A frame may only send itself somewhere, never the window.
        if self.current != 0 {
            if request.method == rz_net::hyper_types::Method::GET {
                self.navigate_frame(request.url);
            }
            return;
        }
        self.generation += 1;
        self.pending = Some(Pending { push });
        self.send(Update::Loading(true));
        // Site workaround: DuckDuckGo's script-built results page renders
        // blank here, so its searches use the plain HTML results page.
        if let Some(url) = plain_search(&request.url) {
            request.url = url;
        }
        if request.url.scheme() == "rhyzen" {
            // Only the user and Rhyzen's own pages may change settings, never
            // a website that links or redirects here.
            if request.initiator.as_ref().is_none_or(|u| u.scheme() == "rhyzen") && request.url.query().is_some() {
                self.shared.change_settings(&request.url);
            }
            request.url.set_query(None);
        }
        if request.url.as_str().starts_with("about:") || request.url.scheme() == "rhyzen" {
            let result = Ok(Response {
                url: request.url.clone(),
                status: Default::default(),
                headers: Default::default(),
                body: Default::default(),
                from_cache: false,
            });
            let _ = self.sender.send(Message::Loaded { generation: self.generation, result });
            return;
        }
        request.kind = Kind::Navigation;
        let (fetcher, sender, generation) = (self.shared.fetcher.clone(), self.sender.clone(), self.generation);
        self.shared.tokio.spawn(async move {
            let result = fetcher.fetch(request).await;
            let _ = sender.send(Message::Loaded { generation, result });
        });
    }

    /// The HTML to show for a response, or `None` if it was downloaded.
    fn document_for(&mut self, res: &Response) -> Option<String> {
        let mime = res.content_type();
        let attachment = res
            .headers
            .get("content-disposition")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("attachment"));
        if res.url.scheme() == "rhyzen" {
            let settings = *self.shared.settings.lock().unwrap_or_else(|e| e.into_inner());
            return Some(crate::internal::settings(settings));
        }
        if res.url.scheme() == "about" {
            return Some(crate::internal::page(res.url.path(), self.shared.store.as_ref()));
        }
        if attachment {
            self.download(res);
            return None;
        }
        match &*mime {
            "text/html" | "application/xhtml+xml" | "" => Some(res.text()),
            "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp" | "image/x-icon" => Some(format!(
                "<!doctype html><title>Image</title><body style='margin:0;background:#222'><img src=\"{}\">",
                crate::internal::escape(res.url.as_str())
            )),
            m if m.starts_with("text/") || m == "application/json" || m == "application/javascript" || m.ends_with("+xml") || m == "application/xml" => {
                Some(format!("<!doctype html><pre>{}</pre>", crate::internal::escape(&res.text())))
            }
            _ => {
                self.download(res);
                None
            }
        }
    }

    fn download(&mut self, res: &Response) {
        let notice = match crate::download::save(res) {
            Ok(path) => format!("Downloaded {}", path.display()),
            Err(e) => format!("Download failed: {e}"),
        };
        self.send(Update::Notice(notice));
    }

    fn loaded(&mut self, result: Result<Response, rz_net::Error>) {
        let push = self.pending.take().is_none_or(|p| p.push);
        let (url, html, headers, failed) = match result {
            Ok(res) => {
                let Some(html) = self.document_for(&res) else {
                    self.send(Update::Loading(false));
                    return;
                };
                (res.url, html, res.headers, false)
            }
            Err(e) => {
                let url = Url::parse("about:error").expect("valid");
                (url, crate::internal::error(&e.to_string()), Default::default(), true)
            }
        };
        if !failed {
            if push {
                self.history.truncate(self.position + usize::from(!self.history.is_empty()));
                self.history.push(url.clone());
                self.position = self.history.len() - 1;
            } else if let Some(slot) = self.history.get_mut(self.position) {
                *slot = url.clone();
            }
        }
        self.send(Update::Source(html.clone()));
        self.shared.flush_storage();
        self.frames.clear();
        self.loaded_frames.clear();
        self.frame_requests.clear();
        if let Some(old) = self.page.take() {
            self.shared.fonts.lock().unwrap_or_else(|e| e.into_inner()).drop_scope(old.scope);
        }
        let start = Instant::now();
        let built = self.build(url.clone(), &html, &headers, None);
        timing("parse", start);
        let mut waiting = false;
        match built {
            Ok(page) => {
                self.page = Some(page);
                self.new_document = true;
                self.redraw = true;
                waiting = self.run_document(&url);
            }
            Err(e) => self.send(Update::Notice(format!("Could not start the page: {e}"))),
        }
        if !waiting {
            self.send(Update::Loading(false));
        }
        self.location();
        if let (Some(store), Some(page), false) = (&self.shared.store, &self.page, failed || matches!(url.scheme(), "about" | "rhyzen")) {
            let millis = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
            if let Err(e) = store.add_history(millis, url.as_str(), &page.title) {
                log::warn!("history: {e}");
            }
        }
    }

    fn location(&self) {
        let Some(page) = &self.page else { return };
        let url = page.runtime.host.borrow().url.to_string();
        let url = if url == "about:error" { self.history.get(self.position).map_or(url, Url::to_string) } else { url };
        self.send(Update::Location {
            url,
            title: page.title.clone(),
            can_back: self.position > 0,
            can_forward: self.position + 1 < self.history.len(),
        });
    }

    fn build(&mut self, url: Url, html: &str, headers: &rz_net::hyper_types::HeaderMap, embed: Option<frames::Embed>) -> Result<Page, String> {
        let doc = rz_dom::parse_html(html);
        let mut policy = Policy::default();
        for v in headers.get_all("content-security-policy") {
            if let Ok(v) = v.to_str() {
                policy.add(v);
            }
        }
        for n in doc.descendants(NodeId::DOCUMENT) {
            let is_csp = doc.tag(n) == Some("meta")
                && doc.attr(n, "http-equiv").is_some_and(|v| v.eq_ignore_ascii_case("content-security-policy"));
            if let Some(content) = is_csp.then(|| doc.attr(n, "content")).flatten() {
                policy.add(content);
            }
        }
        let origin = url.origin().ascii_serialization();
        let (sender, generation) = (self.sender.clone(), self.generation);
        let frame = embed.as_ref().map_or(0, |e| e.id);
        let completions: rz_js::Completions = Arc::new(move |completion| {
            let _ = sender.send(Engine::address(frame, Message::Script { generation, completion }));
        });
        let fetcher = match &embed {
            Some(e) => self.shared.fetcher.embedded(e.top.clone(), e.opaque),
            None => self.shared.fetcher.clone(),
        };
        let mut host = Host::new(doc, url.clone(), fetcher, self.shared.tokio.clone(), completions);
        // Storage is kept for the site the user is on, not for embedded ones.
        let mut persisted = true;
        if let Some(e) = embed {
            if let Some(mut inherited) = e.inherited {
                inherited.merge(policy);
                policy = inherited;
            }
            if !e.scripts {
                policy.add("script-src 'none'");
            }
            persisted = !e.opaque && url.origin() == e.top.origin();
            (host.router, host.id, host.opaque) = (e.router, e.id, e.opaque);
        }
        host.policy = policy;
        host.viewport = self.viewport;
        // Opaque origins (file:, data:) get storage that is not persisted.
        if origin != "null" && persisted {
            host.local_storage = self.shared.storage_for(&origin);
        }
        let scope = NEXT_SCOPE.fetch_add(1, Ordering::Relaxed);
        let styles = Rc::new(RefCell::new(Styles::default()));
        host.reflow = Some(reflow(styles.clone(), self.shared.fonts.clone(), scope));
        Ok(Page {
            runtime: Runtime::new(host)?,
            styles,
            images: HashMap::new(),
            requested: HashSet::new(),
            urls: HashMap::new(),
            requested_urls: HashSet::new(),
            scrolls: HashMap::new(),
            hover: None,
            preloaded: HashMap::new(),
            scope,
            svgs: HashMap::new(),
            executed: HashSet::new(),
            list: DisplayList::default(),
            rendered: None,
            canvas_revisions: 0,
            focus: None,
            title: String::new(),
            next_tick: None,
            scanned: None,
        })
    }

    /// The fetcher of the current page, which knows whether it is framed.
    fn fetcher(&self) -> Fetcher {
        self.page.as_ref().map_or_else(|| self.shared.fetcher.clone(), |p| p.runtime.host.borrow().fetcher.clone())
    }

    fn start_fetch(&self, request: Request) -> Fetching {
        // A `blob:` script is text the document made itself.
        if request.url.scheme() == "blob" {
            let text = self.page.as_ref().and_then(|p| p.runtime.host.borrow().blobs.get(request.url.as_str()).cloned());
            let url = request.url;
            return self.shared.tokio.spawn(async move {
                let text = text.ok_or(rz_net::Error::Blocked("unknown blob: address"))?;
                let headers = Default::default();
                Ok(Response { url, status: rz_net::hyper_types::StatusCode::OK, headers, body: text.into(), from_cache: false })
            });
        }
        let fetcher = self.fetcher();
        self.shared.tokio.spawn(async move { fetcher.fetch(request).await })
    }

    /// Wait for fetches already running, preserving order.
    fn finish_all(&self, tasks: Vec<Option<Fetching>>) -> Vec<Option<Response>> {
        self.shared.tokio.block_on(async move {
            let mut out = Vec::new();
            for t in tasks {
                out.push(match t {
                    Some(t) => t.await.ok().and_then(Result::ok).filter(|r| r.status.is_success()),
                    None => None,
                });
            }
            out
        })
    }

    /// Start downloading the document's scripts while its stylesheets load.
    fn preload_scripts(&mut self, base: &Url) {
        let Some(page) = &self.page else { return };
        let requests: Vec<Request> = {
            let host = page.runtime.host.borrow();
            let doc = &host.doc;
            doc.descendants(NodeId::DOCUMENT)
                .filter(|&n| doc.tag(n) == Some("script"))
                .filter(|&n| {
                    let kind = doc.attr(n, "type").unwrap_or("").trim().to_ascii_lowercase();
                    matches!(&*kind, "" | "module" | "text/javascript" | "application/javascript")
                })
                .filter_map(|n| {
                    let url = base.join(doc.attr(n, "src")?.trim()).ok()?;
                    let module = doc.attr(n, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("module"));
                    let kind = if module { Kind::Fetch } else { Kind::Active };
                    host.policy.allows_url("script-src", base, &url, doc.attr(n, "nonce")).then(|| Request::get(url, kind, Some(base.clone())))
                })
                .collect()
        };
        let started: Vec<_> = requests.into_iter().map(|r| (r.url.clone(), self.start_fetch(r))).collect();
        if let Some(page) = &mut self.page {
            page.preloaded.extend(started);
        }
    }

    /// Load stylesheets and run scripts for a freshly parsed document. Returns
    /// whether the scripts are still to come.
    fn run_document(&mut self, base: &Url) -> bool {
        self.preload_scripts(base);
        let Some(page) = &self.page else { return false };
        enum Source {
            Inline(String),
            External(Request),
        }
        let mut sheets = Vec::new();
        let mut scripts = Vec::new();
        {
            let host = page.runtime.host.borrow();
            let (doc, policy) = (&host.doc, &host.policy);
            let resolve = |href: &str| base.join(href.trim()).ok();
            for n in doc.descendants(NodeId::DOCUMENT) {
                let nonce = doc.attr(n, "nonce");
                match doc.tag(n) {
                    Some("style") => {
                        if policy.allows_inline_element("style-src", nonce, &doc.text_content(n)) {
                            sheets.push((Source::Inline(doc.text_content(n)), doc.attr(n, "media").unwrap_or("").to_owned()));
                        }
                    }
                    Some("link") if doc.attr(n, "rel").is_some_and(|r| r.split_ascii_whitespace().any(|r| r.eq_ignore_ascii_case("stylesheet"))) => {
                        let Some(url) = doc.attr(n, "href").and_then(resolve) else { continue };
                        if policy.allows_url("style-src", base, &url, nonce) {
                            let request = Request::get(url, Kind::Active, Some(base.clone()));
                            sheets.push((Source::External(request), doc.attr(n, "media").unwrap_or("").to_owned()));
                        }
                    }
                    _ => {}
                }
            }
        }
        let requests: Vec<_> = sheets
            .iter()
            .map(|(s, _)| match s {
                Source::External(r) => Some(clone_request(r)),
                Source::Inline(_) => None,
            })
            .collect();
        let start = Instant::now();
        let tasks = requests.into_iter().map(|r: Option<Request>| r.map(|r| self.start_fetch(r))).collect();
        let responses = self.finish_all(tasks);
        timing("stylesheets", start);
        {
            let host = page.runtime.host.borrow();
            scripts.extend(host.doc.descendants(NodeId::DOCUMENT).filter(|&n| host.doc.tag(n) == Some("script")));
        }
        let Some(page) = &mut self.page else { return false };
        for ((source, media), response) in sheets.into_iter().zip(responses) {
            match source {
                Source::Inline(css) => {
                    page.styles.borrow_mut().add(&css, Some(base), &media);
                    declare_fonts(&self.shared, page.scope, &css, base);
                }
                Source::External(_) => {
                    if let Some(res) = response {
                        let css = res.text();
                        page.styles.borrow_mut().add(&css, Some(&res.url), &media);
                        declare_fonts(&self.shared, page.scope, &css, &res.url);
                    }
                }
            }
        }
        // Lay out once so scripts can measure.
        // Show the page before its scripts run.
        self.redraw = true;
        self.render();
        // Scripts still on their way are waited for in the background, so the
        // page stays usable meanwhile.
        let Some(page) = &mut self.page else { return false };
        if !page.preloaded.is_empty() {
            let waiting = std::mem::take(&mut page.preloaded);
            let (sender, generation, frame) = (self.sender.clone(), self.generation, self.current);
            self.shared.tokio.spawn(async move {
                let mut fetched = Vec::new();
                for (url, task) in waiting {
                    let result = task.await.unwrap_or_else(|e| Err(rz_net::Error::Network(e.to_string())));
                    fetched.push((url, result));
                }
                let _ = sender.send(Engine::address(frame, Message::Scripts { generation, scripts, fetched }));
            });
            return true;
        }
        self.finish_document(scripts);
        false
    }

    /// Run the scripts and announce that the document has loaded.
    fn finish_document(&mut self, scripts: Vec<NodeId>) {
        let start = Instant::now();
        self.run_scripts(scripts, false);
        timing("scripts", start);
        if let Some(page) = &mut self.page {
            page.runtime.set_ready_state("interactive");
        }
        self.dispatch(None, "DOMContentLoaded", false);
        let document = Some(NodeId::DOCUMENT);
        self.dispatch(document, "DOMContentLoaded", true);
        if let Some(page) = &mut self.page {
            page.runtime.set_ready_state("complete");
        }
        self.dispatch(None, "load", false);
        self.tick();
        self.frame_finished();
    }

    /// Execute classic scripts in order, then deferred ones. ES modules are not
    /// supported.
    fn run_scripts(&mut self, nodes: Vec<NodeId>, loaded: bool) {
        let Some(page) = &mut self.page else { return };
        let mut queue = Vec::new();
        let mut deferred = Vec::new();
        let mut maps = Vec::new();
        let mut failed = Vec::new();
        {
            let mut host = page.runtime.host.borrow_mut();
            let base = host.url.clone();
            let mut refused = Vec::new();
            for n in nodes {
                if !page.executed.insert(n) {
                    continue;
                }
                let doc = &host.doc;
                let kind = doc.attr(n, "type").unwrap_or("").trim().to_ascii_lowercase();
                if kind == "importmap" {
                    if host.policy.allows_inline_element("script-src", doc.attr(n, "nonce"), &doc.text_content(n)) {
                        maps.push(doc.text_content(n));
                    }
                    continue;
                }
                let module = kind == "module";
                if !matches!(&*kind, "" | "module" | "text/javascript" | "application/javascript") {
                    continue;
                }
                let nonce = doc.attr(n, "nonce");
                match doc.attr(n, "src") {
                    Some(src) => match base.join(src.trim()) {
                        Ok(url)
                            if if loaded && !host.written.contains(&n) {
                                host.policy.allows_loaded_script(&base, &url, nonce)
                            } else {
                                host.policy.allows_url("script-src", &base, &url, nonce)
                            } =>
                        {
                            let later = module || doc.attr(n, "defer").is_some() || doc.attr(n, "async").is_some();
                            let kind = if module { Kind::Fetch } else { Kind::Active };
                            let item = (Some(Request::get(url, kind, Some(base.clone()))), None, module, n);
                            if later { deferred.push(item) } else { queue.push(item) }
                        }
                        _ => {
                            refused.push(format!("script blocked: {src}"));
                            failed.push(n);
                        }
                    },
                    None => {
                        if host.policy.allows_inline_element("script-src", nonce, &doc.text_content(n)) {
                            let item = (None, Some(doc.text_content(n)), module, n);
                            if module { deferred.push(item) } else { queue.push(item) }
                        } else {
                            refused.push("inline script blocked by Content Security Policy".to_owned());
                        }
                    }
                }
            }
            for message in refused {
                host.log("error", message);
            }
        }
        queue.append(&mut deferred);
        for map in maps {
            page.runtime.add_import_map(&map);
        }
        let tasks = queue
            .iter()
            .map(|(r, ..)| {
                r.as_ref().map(|r| {
                    let running = self.page.as_mut().and_then(|p| p.preloaded.remove(&r.url));
                    running.unwrap_or_else(|| self.start_fetch(clone_request(r)))
                })
            })
            .collect();
        let responses = self.finish_all(tasks);
        for n in failed {
            self.dispatch(Some(n), "error", false);
        }
        for ((request, inline, module, element), response) in queue.into_iter().zip(responses) {
            let Some(page) = &mut self.page else { return };
            let url = request.as_ref().map_or_else(|| page.runtime.host.borrow().url.to_string(), |r| r.url.to_string());
            let external = request.as_ref().map(|r| r.url.clone());
            let source = match (request, inline, response) {
                (None, Some(code), _) => code,
                (Some(r), _, Some(res)) => {
                    let nosniff = res.headers.get("x-content-type-options").is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"nosniff"));
                    if nosniff && !res.content_type().contains("javascript") {
                        page.runtime.host.borrow_mut().log("error", format!("refused to run {}: not a script MIME type", r.url));
                        continue;
                    }
                    res.text()
                }
                (Some(r), _, None) => {
                    page.runtime.host.borrow_mut().log("error", format!("failed to load script {}", r.url));
                    self.dispatch(Some(element), "error", false);
                    continue;
                }
                (None, None, _) => continue,
            };
            if module {
                page.runtime.run_module(&source, &url);
            } else {
                // Lets `document.currentScript` find the element being run.
                let running = {
                    let mut host = page.runtime.host.borrow_mut();
                    let base = host.url.clone();
                    let found = host.doc.descendants(NodeId::DOCUMENT).find(|&n| {
                        host.doc.tag(n) == Some("script")
                            && match &external {
                                Some(u) => host.doc.attr(n, "src").and_then(|s| base.join(s.trim()).ok()).as_ref() == Some(u),
                                None => host.doc.attr(n, "src").is_none() && host.doc.text_content(n) == source,
                            }
                    });
                    if let Some(n) = found {
                        host.doc.set_attr(n, "data-rz-running", "");
                    }
                    found
                };
                page.runtime.run_script(&source);
                if let Some(n) = running {
                    page.runtime.host.borrow_mut().doc.remove_attr(n, "data-rz-running");
                }
            }
            // Code loaded on demand waits for this.
            if external.is_some() {
                self.dispatch(Some(element), "load", false);
            }
        }
    }

    /// Act on what scripts asked for since the last turn.
    fn after_script(&mut self) {
        for _ in 0..4 {
            let Some(page) = &mut self.page else { return };
            let (inserted, actions, console, url_changed) = {
                let mut host = page.runtime.host.borrow_mut();
                let url = host.url.clone();
                let changed = self.history.get(self.position).is_some_and(|h| *h != url) && url.scheme() != "about";
                (std::mem::take(&mut host.inserted), std::mem::take(&mut host.actions), std::mem::take(&mut host.console), changed.then_some(url))
            };
            if !console.is_empty() {
                self.send(Update::Console(console));
            }
            // history.pushState
            if let (Some(url), None, 0) = (url_changed, &self.pending, self.current) {
                self.history.truncate(self.position + 1);
                self.history.push(url);
                self.position = self.history.len() - 1;
                self.location();
            }
            if inserted.is_empty() && actions.is_empty() {
                return;
            }
            for action in actions {
                if self.current != 0 {
                    if let Action::Navigate { url, .. } = action {
                        self.navigate_frame(url);
                    }
                    continue;
                }
                match action {
                    Action::Navigate { url, replace } => self.follow(url, !replace),
                    Action::Reload => self.travel(0),
                    Action::Go(d) => self.travel(d),
                    Action::Activate(n) => self.activate(n),
                    Action::Submit(n) => self.submit(n),
                }
            }
            if !inserted.is_empty() {
                self.run_scripts(inserted, true);
            }
        }
    }

    fn render(&mut self) {
        self.layout();
        // A frame is only laid out; the tab's page draws it.
        if self.current != 0 || !std::mem::take(&mut self.unsent) {
            return;
        }
        let Some(page) = &self.page else { return };
        let mut images = HashMap::new();
        page_images(page, &mut images);
        let items = self.compose(page, &mut images);
        let list = DisplayList {
            items,
            boxes: page.list.boxes.clone(),
            width: page.list.width,
            height: page.list.height,
            scrollers: page.list.scrollers.clone(),
            background: page.list.background,
            wanted: Vec::new(),
        };
        let title_changed = {
            let title = page_title(&page.runtime.host.borrow().doc);
            title != page.title
        };
        let new_document = std::mem::take(&mut self.new_document);
        self.send(Update::Frame { list: Box::new(list), images, new_document });
        if title_changed {
            if let Some(page) = &mut self.page {
                page.title = page_title(&page.runtime.host.borrow().doc);
            }
            self.location();
        }
    }

    /// Restyle and lay out if anything changed. Returns whether it did.
    fn layout(&mut self) -> bool {
        let Some(page) = &mut self.page else { return false };
        let shared = &self.shared;
        let mut host = page.runtime.host.borrow_mut();
        let canvas: u64 = host.canvases.values().map(|c| c.revision).sum();
        if !self.redraw && page.rendered == Some(host.doc.revision) && canvas == page.canvas_revisions {
            return false;
        }
        self.redraw = false;
        self.unsent = true;
        page.canvas_revisions = canvas;
        let start = Instant::now();
        let began = Instant::now();
        let styles = page.styles.borrow_mut().compute(&host.doc, self.viewport);
        let animating = page.styles.borrow().animating();
        timing("style", start);
        let start = Instant::now();
        draw_svgs(&host.doc, &styles, &mut page.svgs);
        let mut sizes: HashMap<NodeId, (f32, f32)> = page.images.iter().map(|(&n, i)| (n, i.natural)).collect();
        sizes.extend(page.svgs.iter().map(|(&n, (_, i))| (n, i.natural)));
        let urls: HashMap<Arc<str>, (f32, f32)> = page.urls.iter().map(|(u, i)| (u.clone(), i.natural)).collect();
        {
            let mut fonts = shared.fonts.lock().unwrap_or_else(|e| e.into_inner());
            let input = Input { doc: &host.doc, styles: &styles, viewport: self.viewport, images: &sizes, urls: &urls, scrolls: &page.scrolls };
            fonts.scope = page.scope;
            page.list = rz_layout::layout(&input, &mut fonts);
        }
        timing("layout", start);
        // Leave the tab half its time for input, however slow a frame is.
        self.next_frame = animating.then(|| Instant::now() + (began.elapsed() * 2).max(Duration::from_millis(16)));
        host.rects = page.list.boxes.iter().rev().map(|(r, n)| (*n, [r.x, r.y, r.w, r.h])).collect();
        host.styles = styles;
        page.rendered = Some(host.doc.revision);

        // Start loading images that are now displayed.
        let base = host.url.clone();
        let mut wanted = Vec::new();
        for n in host.doc.descendants(NodeId::DOCUMENT) {
            if host.doc.tag(n) != Some("img") || page.requested.contains(&n) || page.requested.len() + wanted.len() >= MAX_IMAGES {
                continue;
            }
            let shown = host.styles.get(n.0 as usize).and_then(Option::as_ref).is_some_and(|s| s.display != Display::None);
            let Some(url) = host.doc.attr(n, "src").filter(|_| shown).and_then(|s| base.join(s.trim()).ok()) else { continue };
            if host.policy.allows_url("img-src", &base, &url, None) {
                wanted.push((n, url));
            }
        }
        let fonts = shared.fonts.lock().unwrap_or_else(|e| e.into_inner()).take_wanted();
        for font in fonts {
            let urls: Vec<Url> = font.urls.iter().filter_map(|u| Url::parse(u).ok()).filter(|u| host.policy.allows_url("font-src", &base, u, None)).collect();
            let (fetcher, sender, scope, id, initiator, frame) = (host.fetcher.clone(), self.sender.clone(), page.scope, font.id, base.clone(), self.current);
            shared.tokio.spawn(async move {
                let mut data = None;
                for url in urls {
                    let request = Request::get(url, Kind::Font, Some(initiator.clone()));
                    if let Ok(res) = fetcher.fetch(request).await {
                        if res.status.is_success() {
                            data = tokio::task::spawn_blocking(move || decode_font(&res.body)).await.ok().flatten();
                        }
                    }
                    if data.is_some() {
                        break;
                    }
                }
                let _ = sender.send(Engine::address(frame, Message::Font { scope, id, data }));
            });
        }
        for image in &page.list.wanted {
            if page.requested_urls.len() >= MAX_IMAGES || page.requested_urls.contains(&image.url) {
                continue;
            }
            let Ok(url) = Url::parse(&image.url) else { continue };
            if !host.policy.allows_url("img-src", &base, &url, None) {
                continue;
            }
            page.requested_urls.insert(image.url.clone());
            let request = Request::get(url, Kind::Passive, Some(base.clone()));
            let (fetcher, sender, generation, key, frame) = (host.fetcher.clone(), self.sender.clone(), self.generation, image.url.clone(), self.current);
            shared.tokio.spawn(async move {
                let image = match fetcher.fetch(request).await {
                    Ok(res) if res.status.is_success() => tokio::task::spawn_blocking(move || decode(&res.body)).await.ok().flatten(),
                    _ => None,
                };
                let _ = sender.send(Engine::address(frame, Message::CssImage { generation, url: key, image }));
            });
        }
        for (node, url) in wanted {
            page.requested.insert(node);
            // An image document loads its own URL.
            let request = Request::get(url.clone(), Kind::Passive, (url != base).then(|| base.clone()));
            let (fetcher, sender, generation, frame) = (host.fetcher.clone(), self.sender.clone(), self.generation, self.current);
            shared.tokio.spawn(async move {
                let image = match fetcher.fetch(request).await {
                    Ok(res) if res.status.is_success() => tokio::task::spawn_blocking(move || decode(&res.body)).await.ok().flatten(),
                    _ => None,
                };
                let _ = sender.send(Engine::address(frame, Message::Image { generation, node, image }));
            });
        }
        true
    }

    /// Navigate from page content; same-document fragments only move the URL.
    fn follow(&mut self, url: Url, push: bool) {
        let Some(page) = &mut self.page else { return };
        let current = page.runtime.host.borrow().url.clone();
        let same_document = url.fragment().is_some() && url[..url::Position::AfterQuery] == current[..url::Position::AfterQuery];
        if same_document {
            page.runtime.host.borrow_mut().url = url;
            self.dispatch(None, "hashchange", false);
            return;
        }
        self.navigate(Request::get(url, Kind::Navigation, Some(current)), push);
    }

    fn hover(&mut self, at: Option<(f32, f32)>) {
        let Some(page) = &mut self.page else { return };
        let node = at.and_then(|(x, y)| page.list.hit(x, y));
        let (chain, cursor, link, old, new) = {
            let host = page.runtime.host.borrow();
            let doc = &host.doc;
            let elements = |n: NodeId| std::iter::once(n).chain(doc.ancestors(n)).filter(|&a| doc.element(a).is_some());
            let chain: HashSet<NodeId> = node.into_iter().flat_map(elements).collect();
            let anchor = node.into_iter().flat_map(elements).find(|&a| doc.tag(a) == Some("a") && doc.attr(a, "href").is_some());
            let link = anchor.and_then(|a| host.url.join(doc.attr(a, "href")?.trim()).ok()).map(String::from);
            let style = node.and_then(|n| host.styles.get(n.0 as usize)?.as_deref());
            let cursor = match style.map_or(Cursor::Auto, |s| s.cursor) {
                Cursor::Auto if link.is_some() => Cursor::Pointer,
                Cursor::Auto => match node.map(|n| (&doc.node(n).data, doc.tag(n), doc.attr(n, "type"))) {
                    Some((rz_dom::NodeData::Text(_), ..)) | Some((_, Some("textarea"), _)) => Cursor::Text,
                    Some((_, Some("input"), kind)) if matches!(kind.unwrap_or("text"), "text" | "search" | "email" | "url" | "password" | "tel" | "number") => Cursor::Text,
                    _ => {
                        let mut parts = node.into_iter().flat_map(elements);
                        let control = parts.find(|&a| {
                            matches!(doc.tag(a), Some("button" | "select" | "summary" | "label"))
                                || doc.attr(a, "role") == Some("button")
                                || doc.tag(a) == Some("input") && matches!(doc.attr(a, "type"), Some("submit" | "button" | "reset" | "checkbox" | "radio" | "image" | "file"))
                        });
                        match control {
                            Some(a) if doc.attr(a, "disabled").is_some() => Cursor::NotAllowed,
                            Some(_) => Cursor::Pointer,
                            None => Cursor::Default,
                        }
                    }
                },
                other => other,
            };
            let new = node.and_then(|n| elements(n).next());
            let old = page.hover.filter(|&n| (n.0 as usize) < doc.len());
            (chain, cursor, link, old, new)
        };
        let changed = page.styles.borrow().hovered != chain;
        if changed {
            let restyle = page.styles.borrow_mut().hover(&page.runtime.host.borrow().doc, chain);
            page.hover = new;
            self.redraw |= restyle;
        }
        if self.hovering != (cursor, link.clone()) {
            self.hovering = (cursor, link.clone());
            self.send(Update::Hover { cursor, link });
        }
        if changed && old != new {
            if let Some(n) = old {
                self.dispatch(Some(n), "mouseout", true);
            }
            if let Some(n) = new {
                self.dispatch(Some(n), "mouseover", true);
            }
        }
    }

    fn click(&mut self, x: f32, y: f32) {
        let Some(page) = &mut self.page else { return };
        let Some(node) = page.list.hit(x, y) else {
            page.focus = None;
            page.styles.borrow_mut().focused = None;
            self.redraw = true;
            return;
        };
        let is_field = matches!(page.runtime.host.borrow().doc.tag(node), Some("input" | "textarea"));
        let focus = is_field.then_some(node);
        {
            let mut host = page.runtime.host.borrow_mut();
            if let Some(old) = page.focus.filter(|&o| Some(o) != focus && (o.0 as usize) < host.doc.len()) {
                host.doc.remove_attr(old, "data-rz-caret");
            }
            if let Some(new) = focus {
                host.doc.set_attr(new, "data-rz-caret", "");
            }
        }
        page.focus = focus;
        page.styles.borrow_mut().focused = page.focus;
        self.redraw = true;
        if self.dispatch(Some(node), "click", true) {
            self.activate(node);
        }
    }

    /// The default action of a click.
    fn activate(&mut self, node: NodeId) {
        let Some(page) = &mut self.page else { return };
        enum Do {
            Follow(Url),
            Submit,
            Toggle(NodeId),
            Nothing,
        }
        let action = {
            let host = page.runtime.host.borrow();
            let doc = &host.doc;
            let chain: Vec<NodeId> = std::iter::once(node).chain(doc.ancestors(node)).collect();
            chain
                .iter()
                .find_map(|&n| match doc.tag(n)? {
                    "a" => doc.attr(n, "href").and_then(|h| host.url.join(h.trim()).ok()).map(Do::Follow),
                    "button" if doc.attr(n, "type").is_none_or(|t| t.eq_ignore_ascii_case("submit")) => Some(Do::Submit),
                    "input" => match doc.attr(n, "type").unwrap_or("text") {
                        "submit" | "image" => Some(Do::Submit),
                        "checkbox" | "radio" => Some(Do::Toggle(n)),
                        _ => Some(Do::Nothing),
                    },
                    "label" => doc.descendants(n).find(|&d| doc.attr(d, "type") == Some("checkbox")).map(Do::Toggle),
                    _ => None,
                })
                .unwrap_or(Do::Nothing)
        };
        match action {
            Do::Follow(url) if url.scheme() != "javascript" => self.follow(url, true),
            Do::Submit => self.submit(node),
            Do::Toggle(n) => {
                {
                    let mut host = page.runtime.host.borrow_mut();
                    let doc = &mut host.doc;
                    if doc.attr(n, "type") == Some("radio") {
                        let name = doc.attr(n, "name").unwrap_or("").to_owned();
                        let others: Vec<NodeId> = doc
                            .descendants(NodeId::DOCUMENT)
                            .filter(|&d| doc.attr(d, "type") == Some("radio") && doc.attr(d, "name") == Some(&name))
                            .collect();
                        others.into_iter().for_each(|d| doc.remove_attr(d, "checked"));
                        doc.set_attr(n, "checked", "");
                    } else if doc.attr(n, "checked").is_some() {
                        doc.remove_attr(n, "checked");
                    } else {
                        doc.set_attr(n, "checked", "");
                    }
                }
                self.dispatch(Some(n), "change", true);
            }
            _ => {}
        }
    }

    /// Submit the form enclosing `node` (url-encoded GET or POST).
    fn submit(&mut self, node: NodeId) {
        let Some(page) = &self.page else { return };
        let form = {
            let host = page.runtime.host.borrow();
            std::iter::once(node).chain(host.doc.ancestors(node)).find(|&n| host.doc.tag(n) == Some("form"))
        };
        let Some(form) = form else { return };
        if !self.dispatch(Some(form), "submit", true) {
            return;
        }
        let Some(page) = &self.page else { return };
        let (mut url, post, body, from) = {
            let host = page.runtime.host.borrow();
            let doc = &host.doc;
            let action = doc.attr(form, "action").unwrap_or("");
            let Ok(url) = host.url.join(action) else { return };
            let mut body = url::form_urlencoded::Serializer::new(String::new());
            for n in doc.descendants(form) {
                let Some(name) = doc.attr(n, "name").filter(|n| !n.is_empty()) else { continue };
                if doc.attr(n, "disabled").is_some() {
                    continue;
                }
                match doc.tag(n) {
                    Some("input") => match doc.attr(n, "type").unwrap_or("text") {
                        "checkbox" | "radio" if doc.attr(n, "checked").is_some() => {
                            body.append_pair(name, doc.attr(n, "value").unwrap_or("on"));
                        }
                        "checkbox" | "radio" | "button" | "reset" | "file" | "image" => {}
                        "submit" if n != node => {}
                        _ => {
                            body.append_pair(name, doc.attr(n, "value").unwrap_or(""));
                        }
                    },
                    Some("textarea") => {
                        let text = doc.attr(n, "value").map_or_else(|| doc.text_content(n), str::to_owned);
                        body.append_pair(name, &text);
                    }
                    Some("select") => {
                        let options: Vec<NodeId> = doc.descendants(n).filter(|&d| doc.tag(d) == Some("option")).collect();
                        if let Some(&o) = options.iter().find(|&&o| doc.attr(o, "selected").is_some()).or(options.first()) {
                            let value = doc.attr(o, "value").map_or_else(|| doc.text_content(o), str::to_owned);
                            body.append_pair(name, &value);
                        }
                    }
                    _ => {}
                }
            }
            let post = doc.attr(form, "method").is_some_and(|m| m.eq_ignore_ascii_case("post"));
            (url, post, body.finish(), host.url.clone())
        };
        if !matches!(url.scheme(), "http" | "https" | "file") {
            return;
        }
        if !post {
            url.set_query(Some(&body));
        }
        let mut request = Request::get(url, Kind::Navigation, Some(from));
        if post {
            request.method = rz_net::hyper_types::Method::POST;
            request.headers.insert("content-type", HeaderValue::from_static("application/x-www-form-urlencoded"));
            request.body = body.into_bytes().into();
        }
        self.navigate(request, true);
    }

    fn edit(&mut self, f: impl FnOnce(&mut String) -> bool) {
        let Some(page) = &mut self.page else { return };
        let Some(node) = page.focus else { return };
        {
            let mut host = page.runtime.host.borrow_mut();
            let doc = &mut host.doc;
            if doc.attr(node, "disabled").is_some() || doc.attr(node, "readonly").is_some() {
                return;
            }
            if matches!(doc.attr(node, "type"), Some("checkbox" | "radio" | "submit" | "button" | "reset" | "file")) {
                return;
            }
            let mut value = doc.attr(node, "value").map_or_else(|| doc.text_content(node), str::to_owned);
            if !f(&mut value) {
                return;
            }
            if doc.tag(node) == Some("textarea") {
                doc.set_text_content(node, &value);
            }
            doc.set_attr(node, "value", value);
        }
        self.dispatch(Some(node), "input", true);
    }

    fn typed(&mut self, text: &str) {
        self.edit(|v| {
            v.extend(text.chars().filter(|c| !c.is_control()));
            v.len() <= 1 << 20
        });
    }

    fn key(&mut self, key: Key) {
        let Some(page) = &mut self.page else { return };
        let focus = page.focus;
        let (name, textarea) = (
            match key {
                Key::Enter => "Enter",
                Key::Backspace => "Backspace",
                Key::Tab => "Tab",
            },
            focus.is_some_and(|n| page.runtime.host.borrow().doc.tag(n) == Some("textarea")),
        );
        // Its script swallows Enter in the search box without searching.
        if let (Key::Enter, Some(n)) = (&key, focus) {
            let search = {
                let host = page.runtime.host.borrow();
                let value = host.doc.attr(n, "value").filter(|v| !v.is_empty());
                value
                    .filter(|_| host.url.host_str() == Some("duckduckgo.com") && host.doc.attr(n, "name") == Some("q"))
                    .and_then(|v| Url::parse_with_params("https://duckduckgo.com/html/", [("q", v)]).ok())
            };
            if let Some(url) = search {
                self.navigate(Request::get(url, Kind::Navigation, None), true);
                return;
            }
        }
        if !page.runtime.dispatch(focus.or(Some(NodeId::DOCUMENT)), "keydown", true, Some(name)) {
            return;
        }
        match key {
            Key::Backspace => self.edit(|v| v.pop().is_some()),
            Key::Enter if textarea => self.edit(|v| {
                v.push('\n');
                true
            }),
            Key::Enter => {
                if let Some(n) = focus {
                    self.submit(n);
                }
            }
            Key::Tab => {
                let Some(page) = &mut self.page else { return };
                let host = page.runtime.host.borrow();
                let fields: Vec<NodeId> = host
                    .doc
                    .descendants(NodeId::DOCUMENT)
                    .filter(|&n| matches!(host.doc.tag(n), Some("input" | "textarea")) && host.doc.attr(n, "type") != Some("hidden"))
                    .collect();
                let next = focus.and_then(|f| fields.iter().position(|&n| n == f)).map_or(0, |i| i + 1);
                drop(host);
                let mut host = page.runtime.host.borrow_mut();
                if let Some(old) = focus.filter(|o| (o.0 as usize) < host.doc.len()) {
                    host.doc.remove_attr(old, "data-rz-caret");
                }
                page.focus = fields.get(next % fields.len().max(1)).copied();
                if let Some(new) = page.focus {
                    host.doc.set_attr(new, "data-rz-caret", "");
                }
                drop(host);
                self.redraw = true;
            }
        }
    }
}

/// The plain HTML results page for a DuckDuckGo search URL.
fn plain_search(url: &Url) -> Option<Url> {
    if url.host_str() != Some("duckduckgo.com") || url.path() != "/" {
        return None;
    }
    let query = url.query_pairs().find(|(k, v)| k == "q" && !v.is_empty())?.1;
    Url::parse_with_params("https://duckduckgo.com/html/", [("q", &*query)]).ok()
}

fn clone_request(r: &Request) -> Request {
    Request::get(r.url.clone(), r.kind, r.initiator.clone())
}

/// Rasterise the inline `<svg>` elements that are displayed and changed.
fn draw_svgs(doc: &Document, styles: &StyleMap, cache: &mut HashMap<NodeId, (u64, Decoded)>) {
    use std::hash::{Hash, Hasher};
    let mut seen = HashSet::new();
    for n in doc.descendants(NodeId::DOCUMENT) {
        if doc.tag(n) != Some("svg") || seen.len() >= MAX_SVGS {
            continue;
        }
        let Some(style) = styles.get(n.0 as usize).and_then(Option::as_ref) else { continue };
        if style.display == Display::None {
            continue;
        }
        seen.insert(n);
        let color = style.color;
        let mut markup = doc.outer_html(n).replace("currentColor", &format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b));
        if !markup.contains("xmlns=") {
            markup = markup.replacen("<svg", "<svg xmlns=\"http://www.w3.org/2000/svg\"", 1);
        }
        let mut hasher = std::hash::DefaultHasher::new();
        markup.hash(&mut hasher);
        let hash = hasher.finish();
        if cache.get(&n).is_some_and(|c| c.0 == hash) {
            continue;
        }
        match crate::images::svg(markup.as_bytes()) {
            Some(image) => {
                cache.insert(n, (hash, image));
            }
            None => {
                cache.remove(&n);
            }
        }
    }
    cache.retain(|n, _| seen.contains(n));
}

static NEXT_SCOPE: AtomicU64 = AtomicU64::new(1);

type Fetching = tokio::task::JoinHandle<Result<Response, rz_net::Error>>;

/// The layout scripts force by measuring. Images take no space here; the next
/// frame is laid out with them.
fn reflow(styles: Rc<RefCell<Styles>>, fonts: Arc<Mutex<Fonts>>, scope: u64) -> Box<dyn FnMut(&mut Host)> {
    Box::new(move |host| {
        let computed = styles.borrow_mut().compute(&host.doc, host.viewport);
        let mut fonts = fonts.lock().unwrap_or_else(|e| e.into_inner());
        fonts.scope = scope;
        let empty = HashMap::new();
        let input = Input { doc: &host.doc, styles: &computed, viewport: host.viewport, images: &empty, urls: &HashMap::new(), scrolls: &HashMap::new() };
        let list = rz_layout::layout(&input, &mut fonts);
        host.rects = list.boxes.iter().rev().map(|(r, n)| (*n, [r.x, r.y, r.w, r.h])).collect();
        host.styles = computed;
    })
}

fn declare_fonts(shared: &Shared, scope: u64, css: &str, base: &Url) {
    let faces = rz_css::font_faces(css, Some(base));
    if faces.is_empty() {
        return;
    }
    let mut fonts = shared.fonts.lock().unwrap_or_else(|e| e.into_inner());
    for f in faces {
        let urls = f.urls.iter().map(Url::to_string).collect();
        fonts.declare(scope, &f.family, f.bold, f.italic, f.ranges, urls);
    }
}

/// Unpack a downloaded web font into plain OpenType.
fn decode_font(data: &[u8]) -> Option<Vec<u8>> {
    const MAX: usize = 32 << 20;
    // Both WOFF headers give the unpacked size at offset 16.
    let unpacked = || data.get(16..20).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let out = match data.get(..4)? {
        b"wOFF" if unpacked()? <= MAX => wuff::decompress_woff1(data).ok()?,
        b"wOF2" if unpacked()? <= MAX => wuff::decompress_woff2(data).ok()?,
        b"wOFF" | b"wOF2" => return None,
        _ => data.to_vec(),
    };
    (out.len() <= MAX).then_some(out)
}

fn timing(phase: &str, since: Instant) {
    if std::env::var_os("RHYZEN_TIMING").is_some() {
        eprintln!("timing {phase} {:.1} ms", since.elapsed().as_secs_f64() * 1000.0);
    }
}

fn page_title(doc: &Document) -> String {
    doc.find_tag("title").map(|t| doc.text_content(t).split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_default()
}


/// The bitmaps a page's display list refers to.
fn page_images(page: &Page, images: &mut HashMap<Source, Bitmap>) {
        let bitmap = |i: &Decoded, revision| Bitmap { width: i.width, height: i.height, pixels: i.pixels.clone(), revision };
        images.extend(page.images.iter().map(|(&n, i)| (Source::Node(n), bitmap(i, 0))));
        images.extend(page.svgs.iter().map(|(&n, (hash, i))| (Source::Node(n), bitmap(i, *hash))));
        for item in &page.list.items {
            let Item::Image { source, .. } = item else { continue };
            if images.contains_key(source) {
                continue;
            }
            let found = match source {
                Source::Url(url) => page.urls.get(url).map(|i| bitmap(i, 0)),
                Source::Mask(url, color) => page.urls.get(url).map(|i| bitmap(&i.tinted(*color), 0)),
                Source::Node(_) | Source::Framed(..) => None,
            };
            if let Some(found) = found {
                images.insert(source.clone(), found);
            }
        }
        for (&n, canvas) in &page.runtime.host.borrow().canvases {
            let mut pixels = canvas.pixmap.data().to_vec();
            pixels.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
            let (width, height) = (canvas.pixmap.width(), canvas.pixmap.height());
            images.insert(Source::Node(n), Bitmap { width, height, pixels: Arc::new(pixels), revision: canvas.revision });
        }
}
