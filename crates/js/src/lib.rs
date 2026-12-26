//! Boa runtime with DOM and web API bindings for one document.
//!
//! The API surface lives in `prelude.js`; it reaches the engine through one
//! native function whose operations are implemented in `ops.rs`. The function
//! is removed from the global object before any page script runs.

mod agents;
mod canvas;
mod modules;
mod ops;

pub use agents::{Letter, Router};
pub use canvas::Canvas;

use boa_engine::builtins::promise::PromiseState;
use boa_engine::context::{ContextBuilder, HostHooks};
use boa_engine::object::builtins::JsArray;
use boa_engine::realm::Realm;
use boa_engine::{Context, JsNativeError, JsObject, JsResult, JsString, JsValue, NativeFunction, Source, js_string};
use rz_dom::{Document, NodeId};
use rz_net::{Fetcher, Url, csp::Policy, ws};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Key/value storage for one origin.
pub type Storage = Arc<Mutex<BTreeMap<String, String>>>;

/// Results of work done off the script thread.
#[derive(Debug)]
pub enum Completion {
    Fetch { id: u32, result: Result<rz_net::Response, rz_net::Error> },
    Socket { id: u32, event: ws::Incoming },
    /// From another frame or a worker.
    Letter(Letter),
}

pub type Completions = Arc<dyn Fn(Completion) + Send + Sync>;

/// Things a script asked the browser to do.
#[derive(Debug, PartialEq)]
pub enum Action {
    Navigate { url: Url, replace: bool },
    Reload,
    Go(i32),
    /// The default action of a scripted `click()`.
    Activate(NodeId),
    Submit(NodeId),
}

/// State shared between the browser and the running scripts.
pub struct Host {
    /// Carries messages between this context and the others of its tab.
    pub router: Router,
    /// This context's number; assigned when its engine starts, if still 0.
    pub id: u32,
    /// A sandboxed frame or its worker, whose origin matches nothing.
    pub opaque: bool,
    /// A worker that has asked to stop.
    pub(crate) closed: bool,
    /// The context numbers of this document's `<iframe>` elements.
    pub frames: HashMap<NodeId, u32>,
    /// The text behind each `blob:` address this document made.
    pub blobs: HashMap<String, String>,
    /// Second windows made for empty frames.
    pub(crate) blank_windows: u32,
    pub(crate) workers: Vec<u32>,
    pub doc: Document,
    pub url: Url,
    pub fetcher: Fetcher,
    pub policy: Policy,
    pub local_storage: Storage,
    /// Script elements that came from `innerHTML`: they never run.
    pub inert: std::collections::HashSet<NodeId>,
    /// Script elements written by `document.write`: they run, but count as
    /// markup, not as loaded by a trusted script.
    pub written: std::collections::HashSet<NodeId>,
    pub session_storage: Storage,
    pub viewport: (f32, f32),
    /// Border boxes from the last layout.
    pub rects: HashMap<NodeId, [f32; 4]>,
    pub styles: rz_css::StyleMap,
    /// The `imports` of the page's import maps.
    imports: HashMap<String, String>,
    /// Lays the document out again, filling `rects` and `styles`.
    pub reflow: Option<Box<dyn FnMut(&mut Host)>>,
    reflowed: u64,
    pub actions: Vec<Action>,
    /// Elements connected by script; the browser loads scripts among them.
    pub inserted: Vec<NodeId>,
    pub canvases: HashMap<NodeId, Canvas>,
    pub console: Vec<(String, String)>,
    pub tokio: tokio::runtime::Handle,
    pub completions: Completions,
    sockets: HashMap<u32, tokio::sync::mpsc::UnboundedSender<ws::Outgoing>>,
    in_flight: usize,
    start: Instant,
}

impl Host {
    /// Where an import map sends `specifier`: an exact name, else the longest
    /// name ending in `/` that starts it. `scopes` are not supported.
    pub(crate) fn mapped(&self, specifier: &str) -> Option<Url> {
        if let Some(to) = self.imports.get(specifier) {
            return self.url.join(to).ok();
        }
        let (name, to) = self.imports.iter().filter(|(n, _)| n.ends_with('/') && specifier.starts_with(n.as_str())).max_by_key(|(n, _)| n.len())?;
        self.url.join(to).ok()?.join(&specifier[name.len()..]).ok()
    }

    /// Scripts may measure an element they have only just added.
    pub(crate) fn measure(&mut self, node: rz_dom::NodeId) {
        if self.rects.contains_key(&node) || self.reflowed == self.doc.revision {
            return;
        }
        self.reflowed = self.doc.revision;
        if let Some(mut reflow) = self.reflow.take() {
            reflow(self);
            self.reflow = Some(reflow);
        }
    }

    pub fn new(doc: Document, url: Url, fetcher: Fetcher, tokio: tokio::runtime::Handle, completions: Completions) -> Host {
        Host {
            router: Router::default(),
            id: 0,
            opaque: false,
            closed: false,
            frames: HashMap::new(),
            blobs: HashMap::new(),
            blank_windows: 0,
            workers: Vec::new(),
            doc,
            url,
            fetcher,
            tokio,
            completions,
            policy: Policy::default(),
            local_storage: Default::default(),
            inert: Default::default(),
            written: Default::default(),
            session_storage: Default::default(),
            viewport: (1024.0, 768.0),
            rects: HashMap::new(),
            styles: Vec::new(),
            imports: HashMap::new(),
            reflow: None,
            reflowed: u64::MAX,
            actions: Vec::new(),
            inserted: Vec::new(),
            canvases: HashMap::new(),
            console: Vec::new(),
            sockets: HashMap::new(),
            in_flight: 0,
            start: Instant::now(),
        }
    }

    /// The origin other contexts see.
    pub fn origin(&self) -> String {
        if self.opaque { "null".to_owned() } else { self.url.origin().ascii_serialization() }
    }

    /// The context number for an `<iframe>` element.
    pub fn frame_id(&mut self, element: NodeId) -> u32 {
        *self.frames.entry(element).or_insert_with(|| self.router.allocate())
    }

    pub fn log(&mut self, level: &str, message: impl Into<String>) {
        let mut message = message.into();
        if message.len() > 4096 {
            let mut end = 4096;
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            message.truncate(end);
        }
        if self.console.len() >= 1000 {
            self.console.remove(0);
        }
        self.console.push((level.to_owned(), message));
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        for &worker in &self.workers {
            self.router.send(worker, Letter::Terminate);
        }
        if self.id != 0 {
            self.router.remove(self.id);
        }
    }
}

/// Give the current realm its web APIs; returns the entry points.
pub(crate) fn install(context: &mut Context) -> JsResult<JsValue> {
    context.register_global_builtin_callable(js_string!("__rz"), 1, NativeFunction::from_fn_ptr(ops::call))?;
    context.eval(Source::from_bytes(&include_str!("prelude.js").replacen("/*WEBAPI*/", include_str!("webapi.js"), 1)))
}

pub(crate) type Shared = Rc<RefCell<Host>>;

/// Boa stores context data by type, so the handle needs a newtype.
pub(crate) struct HostData(pub Shared);

/// Refuses `eval` and `Function` when the page's CSP does.
struct Hooks(Shared);

impl HostHooks for Hooks {
    fn ensure_can_compile_strings(&self, _: Realm, _: &[JsString], _: &JsString, _: bool, _: &mut Context) -> JsResult<()> {
        if self.0.borrow().policy.allows_eval() {
            Ok(())
        } else {
            Err(JsNativeError::eval().with_message("blocked by Content Security Policy").into())
        }
    }
}

pub struct Runtime {
    context: Context,
    entry: JsObject,
    pub host: Shared,
    loader: Rc<modules::Loader>,
}

impl Runtime {
    pub fn new(host: Host) -> Result<Runtime, String> {
        let mut host = host;
        if host.id == 0 {
            host.id = host.router.allocate();
        }
        let completions = host.completions.clone();
        host.router.register(host.id, Arc::new(move |letter| completions(Completion::Letter(letter))));
        let host = Rc::new(RefCell::new(host));
        let loader = Rc::new(modules::Loader::new(host.clone()));
        let mut context = ContextBuilder::new()
            .host_hooks(Rc::new(Hooks(host.clone())))
            .module_loader(loader.clone())
            .build().map_err(|e| e.to_string())?;
        let limits = context.runtime_limits_mut();
        limits.set_loop_iteration_limit(20_000_000);
        limits.set_recursion_limit(512);
        // The default of 10 Ki values is too small for large UI libraries.
        limits.set_stack_size_limit(256 * 1024);
        context.insert_data(HostData(host.clone()));
        let entry = install(&mut context)
            .map_err(|e| format!("prelude: {e}"))?
            .as_object()
            .ok_or("prelude returned no entry points")?
            .clone();
        Ok(Runtime { context, entry, host, loader })
    }

    /// Run a closure on the engine, then drain the microtask queue. A panic in
    /// the engine is reported instead of taking down the tab.
    fn guarded(&mut self, f: impl FnOnce(&mut Context) -> JsResult<JsValue>) -> Option<JsValue> {
        let context = &mut self.context;
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let value = f(context);
            let jobs = context.run_jobs();
            (value, jobs)
        }));
        let mut host = self.host.borrow_mut();
        match outcome {
            Ok((value, jobs)) => {
                if let Err(e) = jobs {
                    host.log("error", format!("Uncaught {e}"));
                }
                value.map_err(|e| host.log("error", format!("Uncaught {e}"))).ok()
            }
            Err(_) => {
                host.log("error", "the JavaScript engine crashed while running this script");
                None
            }
        }
    }

    fn entry(&mut self, name: &str, args: &[JsValue]) -> Option<JsValue> {
        let entry = self.entry.clone();
        self.guarded(|cx| {
            let f = entry.get(JsString::from(name), cx)?;
            match f.as_callable() {
                Some(f) => f.call(&JsValue::undefined(), args, cx),
                None => Ok(JsValue::undefined()),
            }
        })
    }

    /// Tell the scripts that they are in a frame.
    pub fn set_frame(&mut self, parent: u32, top: u32) {
        self.entry("frame", &[parent.into(), top.into()]);
    }

    pub(crate) fn become_worker(&mut self, owner: u32, name: &str) {
        self.entry("worker", &[owner.into(), JsString::from(name).into()]);
    }

    fn numbers(&mut self, values: Vec<u64>) -> JsValue {
        JsArray::from_iter(values.into_iter().map(|v| JsValue::from(v as f64)), &mut self.context).into()
    }

    fn receive(&mut self, letter: Letter) {
        match letter {
            Letter::Message { data, origin, target_origin, source, ports } => {
                if target_origin != "*" && target_origin != self.host.borrow().origin() {
                    return;
                }
                let ports = self.numbers(ports);
                self.entry("letter", &[source.into(), JsString::from(data).into(), JsString::from(origin).into(), ports]);
            }
            Letter::Port { port, data, ports } => {
                let ports = self.numbers(ports);
                self.entry("port", &[JsValue::from(port as f64), JsString::from(data).into(), ports]);
            }
            Letter::Log { level, message } => self.host.borrow_mut().log(&level, message),
            Letter::Failed { worker } => {
                self.entry("workerFailed", &[worker.into()]);
            }
            Letter::Terminate => self.host.borrow_mut().closed = true,
        }
    }

    pub fn run_script(&mut self, source: &str) {
        self.guarded(|cx| cx.eval(Source::from_bytes(source)));
    }

    /// Add a `<script type=importmap>`.
    pub fn add_import_map(&mut self, json: &str) {
        let map: Result<serde_json::Value, _> = serde_json::from_str(json);
        let mut host = self.host.borrow_mut();
        let Some(imports) = map.as_ref().ok().and_then(|m| m.get("imports")?.as_object()) else {
            host.log("error", "unreadable import map");
            return;
        };
        for (name, to) in imports {
            if let Some(to) = to.as_str() {
                host.imports.entry(name.clone()).or_insert_with(|| to.to_owned());
            }
        }
    }

    /// Load, link and run a module script found at `url`.
    pub fn run_module(&mut self, source: &str, url: &str) {
        let mut promise = None;
        self.loader.prefetch(url, source);
        self.guarded(|cx| {
            promise = Some(modules::parse(source, url, cx)?.load_link_evaluate(cx));
            Ok(JsValue::undefined())
        });
        if let Some(PromiseState::Rejected(reason)) = promise.map(|p| p.state()) {
            self.host.borrow_mut().log("error", format!("Uncaught {}", reason.display()));
        }
    }

    /// Fire an event at a node (`None` is `window`). Returns false if a handler
    /// called `preventDefault`.
    pub fn dispatch(&mut self, target: Option<NodeId>, kind: &str, bubbles: bool, key: Option<&str>) -> bool {
        let extra = JsObject::with_object_proto(self.context.intrinsics());
        if let Some(key) = key {
            let _ = extra.set(js_string!("key"), JsString::from(key), false, &mut self.context);
            let code = match key {
                "Enter" => 13,
                "Backspace" => 8,
                "Tab" => 9,
                _ => 0,
            };
            for (name, value) in [("keyCode", code), ("which", code)] {
                let _ = extra.set(JsString::from(name), value, false, &mut self.context);
            }
            let _ = extra.set(js_string!("code"), JsString::from(key), false, &mut self.context);
        }
        let target = target.map_or(JsValue::null(), |n| JsValue::from(n.0));
        let args = [target, JsString::from(kind).into(), bubbles.into(), extra.into()];
        self.entry("dispatch", &args).and_then(|v| v.as_boolean()) != Some(false)
    }

    pub fn set_ready_state(&mut self, state: &str) {
        self.entry("ready", &[JsString::from(state).into()]);
    }

    /// Run due timers; the delay until the next one, if any.
    pub fn run_timers(&mut self) -> Option<Duration> {
        let ms = self.entry("tick", &[])?.as_number()?;
        (ms >= 0.0).then(|| Duration::from_secs_f64(ms.min(3_600_000.0) / 1000.0))
    }

    /// Deliver a network result to the page.
    pub fn complete(&mut self, completion: Completion) {
        match completion {
            Completion::Letter(letter) => self.receive(letter),
            Completion::Fetch { id, result } => {
                {
                    let mut host = self.host.borrow_mut();
                    host.in_flight = host.in_flight.saturating_sub(1);
                }
                let args = match result {
                    Ok(res) => {
                        let headers: Vec<JsValue> = res
                            .headers
                            .iter()
                            // Cookie headers are never exposed to script.
                            .filter(|(k, _)| !matches!(k.as_str(), "set-cookie" | "set-cookie2"))
                            .filter_map(|(k, v)| {
                                let pair = [JsString::from(k.as_str()).into(), JsString::from(v.to_str().ok()?).into()];
                                Some(JsArray::from_iter(pair, &mut self.context).into())
                            })
                            .collect();
                        [
                            id.into(),
                            JsValue::null(),
                            res.status.as_u16().into(),
                            JsString::from(res.url.as_str()).into(),
                            JsArray::from_iter(headers, &mut self.context).into(),
                            JsString::from(res.text()).into(),
                        ]
                    }
                    Err(e) => {
                        self.host.borrow_mut().log("error", format!("fetch: {e}"));
                        [id.into(), JsString::from(e.to_string()).into(), 0.into(), JsValue::null(), JsValue::null(), JsValue::null()]
                    }
                };
                self.entry("fetched", &args);
            }
            Completion::Socket { id, event } => {
                let (kind, data): (&str, JsValue) = match event {
                    ws::Incoming::Open => ("open", JsValue::null()),
                    ws::Incoming::Text(t) => ("message", JsString::from(t).into()),
                    ws::Incoming::Binary(b) => ("message", JsString::from(String::from_utf8_lossy(&b).into_owned()).into()),
                    ws::Incoming::Error(e) => {
                        self.host.borrow_mut().log("error", format!("WebSocket: {e}"));
                        ("error", JsValue::null())
                    }
                    ws::Incoming::Closed(code) => {
                        self.host.borrow_mut().sockets.remove(&id);
                        ("close", code.into())
                    }
                };
                self.entry("socket", &[id.into(), JsString::from(kind).into(), data]);
            }
        }
    }
}

#[cfg(test)]
mod tests;
