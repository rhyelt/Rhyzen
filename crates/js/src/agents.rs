//! Frames and workers. Each has its own engine and shares no object with any
//! other: they exchange copies of data, carried by the [`Router`].

use crate::{Completion, Host, Runtime};
use rz_net::csp::Policy;
use rz_net::{Fetcher, Kind, Request, Url};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

const MAX_WORKERS: usize = 16;
const MAX_HELD: usize = 256;
const MAX_PORTS: usize = 4096;

#[derive(Debug)]
pub enum Letter {
    /// `postMessage` to a window or worker.
    Message {
        data: String,
        /// Set by Rust from the sender's address, never by its script.
        origin: String,
        /// `*`, or the only origin that may receive this.
        target_origin: String,
        source: u32,
        ports: Vec<u64>,
    },
    /// A message arriving at a `MessagePort`.
    Port { port: u64, data: String, ports: Vec<u64> },
    /// Console output of a worker, shown with its owner's.
    Log { level: String, message: String },
    /// A worker's script failed to load.
    Failed { worker: u32 },
    Terminate,
}

pub type Mailbox = Arc<dyn Fn(Letter) + Send + Sync>;

struct Port {
    owner: u32,
    /// Who held it before: may still pass on what arrived late.
    before: u32,
    peer: u64,
}

#[derive(Default)]
struct Routes {
    last: u32,
    last_port: u64,
    boxes: HashMap<u32, Mailbox>,
    /// Letters for a context that is still loading.
    held: HashMap<u32, Vec<Letter>>,
    ports: HashMap<u64, Port>,
    workers: usize,
}

/// Delivers letters between the engines of one tab.
#[derive(Default, Clone)]
pub struct Router(Arc<Mutex<Routes>>);

impl Router {
    fn routes(&self) -> std::sync::MutexGuard<'_, Routes> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A number for a new context.
    pub fn allocate(&self) -> u32 {
        let mut r = self.routes();
        r.last += 1;
        let id = r.last;
        r.held.insert(id, Vec::new());
        r.last
    }

    pub fn register(&self, id: u32, mailbox: Mailbox) {
        let held = {
            let mut r = self.routes();
            r.boxes.insert(id, mailbox.clone());
            r.held.remove(&id).unwrap_or_default()
        };
        held.into_iter().for_each(|letter| mailbox(letter));
    }

    pub fn remove(&self, id: u32) {
        let mut r = self.routes();
        r.boxes.remove(&id);
        r.held.remove(&id);
        r.ports.retain(|_, p| p.owner != id);
    }

    pub fn send(&self, to: u32, letter: Letter) {
        let mailbox = {
            let mut r = self.routes();
            match r.boxes.get(&to) {
                Some(mailbox) => mailbox.clone(),
                None => {
                    if let Some(held) = r.held.get_mut(&to).filter(|h| h.len() < MAX_HELD) {
                        held.push(letter);
                    }
                    return;
                }
            }
        };
        mailbox(letter);
    }

    /// Two ports, each the other's peer, owned by `owner`.
    pub fn channel(&self, owner: u32) -> Option<(u64, u64)> {
        let mut r = self.routes();
        if r.ports.len() >= MAX_PORTS {
            return None;
        }
        let (a, b) = (r.last_port + 1, r.last_port + 2);
        r.last_port = b;
        r.ports.insert(a, Port { owner, before: owner, peer: b });
        r.ports.insert(b, Port { owner, before: owner, peer: a });
        Some((a, b))
    }

    /// Hand `ports` held by `from` to `to`. Ports it does not own are refused.
    pub fn transfer(&self, ports: &[u64], from: u32, to: u32) -> Vec<u64> {
        let mut r = self.routes();
        ports
            .iter()
            .copied()
            .filter(|id| match r.ports.get_mut(id) {
                Some(p) if p.owner == from => {
                    p.before = from;
                    p.owner = to;
                    true
                }
                _ => false,
            })
            .collect()
    }

    /// Send from the port `from_port`, owned by `sender`, to its peer.
    pub fn post(&self, sender: u32, from_port: u64, data: String, ports: &[u64]) {
        let target = {
            let r = self.routes();
            let Some(p) = r.ports.get(&from_port).filter(|p| p.owner == sender) else { return };
            r.ports.get(&p.peer).map(|q| (p.peer, q.owner))
        };
        let Some((peer, owner)) = target else { return };
        let ports = self.transfer(ports, sender, owner);
        self.send(owner, Letter::Port { port: peer, data, ports });
    }
}

impl Router {
    /// Pass on a message that reached `sender` after it gave `port` away.
    pub fn forward(&self, sender: u32, port: u64, data: String, ports: &[u64]) {
        let owner = self.routes().ports.get(&port).filter(|p| p.before == sender).map(|p| p.owner);
        if let Some(owner) = owner {
            let ports = self.transfer(ports, sender, owner);
            self.send(owner, Letter::Port { port, data, ports });
        }
    }
}

/// Where a worker's script comes from.
pub(crate) enum Script {
    Url(Url),
    /// The text behind a `blob:` address, which only the owner can read.
    Text(String),
}

/// Start a worker on its own thread and return its context number.
pub(crate) fn spawn_worker(host: &mut Host, script: Script, url: Url, module: bool, name: String) -> Option<u32> {
    let router = host.router.clone();
    {
        let mut r = router.routes();
        if r.workers >= MAX_WORKERS {
            return None;
        }
        r.workers += 1;
    }
    let id = router.allocate();
    let owner = host.id;
    let (sender, receiver) = mpsc::channel::<Completion>();
    let sender = Mutex::new(sender);
    let completions: crate::Completions = Arc::new(move |completion| {
        let _ = sender.lock().unwrap_or_else(|e| e.into_inner()).send(completion);
    });
    let (fetcher, tokio, policy, parent_url) = (host.fetcher.clone(), host.tokio.clone(), host.policy.clone(), host.url.clone());
    let opaque = host.opaque;
    let run = {
        let router = router.clone();
        move || {
            let started = load(&script, &url, &parent_url, &policy, &fetcher, &tokio).and_then(|(source, url, policy)| {
                let mut worker = Host::new(Default::default(), url.clone(), fetcher, tokio, completions);
                worker.policy = policy;
                worker.opaque = opaque;
                worker.router = router.clone();
                worker.id = id;
                let mut runtime = Runtime::new(worker)?;
                runtime.become_worker(owner, &name);
                if module {
                    runtime.run_module(&source, url.as_str());
                } else {
                    runtime.run_script(&source);
                }
                Ok(runtime)
            });
            match started {
                Ok(runtime) => serve(runtime, receiver, &router, owner),
                Err(message) => {
                    router.send(owner, Letter::Log { level: "error".into(), message });
                    router.send(owner, Letter::Failed { worker: id });
                }
            }
            router.remove(id);
            router.routes().workers -= 1;
        }
    };
    let thread = std::thread::Builder::new().name("worker".into()).stack_size(16 << 20).spawn(run);
    if thread.is_err() {
        router.remove(id);
        router.routes().workers -= 1;
        return None;
    }
    host.workers.push(id);
    Some(id)
}

fn load(
    script: &Script,
    url: &Url,
    parent: &Url,
    inherited: &Policy,
    fetcher: &Fetcher,
    tokio: &tokio::runtime::Handle,
) -> Result<(String, Url, Policy), String> {
    let target = match script {
        // A blob worker is its owner's own code, at its owner's address.
        Script::Text(text) => return Ok((text.clone(), parent.clone(), inherited.clone())),
        Script::Url(target) => target,
    };
    let request = Request::get(target.clone(), Kind::Active, Some(parent.clone()));
    let response = tokio.block_on(fetcher.fetch(request)).map_err(|e| format!("worker {url}: {e}"))?;
    if !response.status.is_success() || !response.content_type().contains("javascript") {
        return Err(format!("worker {url}: not a script"));
    }
    if target.scheme() == "data" {
        return Ok((response.text(), parent.clone(), inherited.clone()));
    }
    if response.url.origin() != parent.origin() && parent.scheme() != "file" {
        return Err(format!("worker {url}: not from this origin"));
    }
    let mut policy = Policy::default();
    for value in response.headers.get_all("content-security-policy") {
        if let Ok(value) = value.to_str() {
            policy.add(value);
        }
    }
    Ok((response.text(), response.url, policy))
}

/// The worker's event loop: until it is told to stop.
fn serve(mut runtime: Runtime, receiver: mpsc::Receiver<Completion>, router: &Router, owner: u32) {
    loop {
        let wait = runtime.run_timers().unwrap_or(Duration::from_secs(3600));
        for (level, message) in std::mem::take(&mut runtime.host.borrow_mut().console) {
            router.send(owner, Letter::Log { level, message });
        }
        if runtime.host.borrow().closed {
            return;
        }
        match receiver.recv_timeout(wait.max(Duration::from_millis(4))) {
            Ok(Completion::Letter(Letter::Terminate)) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Ok(completion) => runtime.complete(completion),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}
