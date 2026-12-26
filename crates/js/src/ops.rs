//! Operations behind `__rz(op, ...)`.

use crate::canvas::{self, Canvas, Segment};
use crate::{Action, Completion, HostData, Host, Letter, agents};
use boa_engine::object::ObjectInitializer;
use boa_engine::object::builtins::JsArray;
use boa_engine::property::Attribute;
use boa_engine::{Context, JsNativeError, JsResult, JsString, JsValue, Source};
use rz_dom::{NodeData, NodeId};
use rz_net::hyper_types::{HeaderName, HeaderValue, Method};
use rz_net::{Kind, Request, Url};

const MAX_NODES: usize = 1_000_000;
const MAX_IN_FLIGHT: usize = 64;
const STORAGE_QUOTA: usize = 5 << 20;

struct Args<'a, 'c> {
    values: &'a [JsValue],
    cx: &'c mut Context,
}

impl Args<'_, '_> {
    fn value(&self, i: usize) -> JsValue {
        self.values.get(i).cloned().unwrap_or_default()
    }
    fn str(&mut self, i: usize) -> JsResult<String> {
        Ok(self.value(i).to_string(self.cx)?.to_std_string_lossy())
    }
    fn opt_str(&mut self, i: usize) -> JsResult<Option<String>> {
        if self.value(i).is_null_or_undefined() {
            return Ok(None);
        }
        self.str(i).map(Some)
    }
    fn num(&mut self, i: usize) -> JsResult<f64> {
        self.value(i).to_number(self.cx)
    }
    fn node(&mut self, i: usize, host: &Host) -> JsResult<NodeId> {
        let id = NodeId(self.value(i).to_u32(self.cx)?);
        if !host.doc.contains(id) {
            return Err(error("no such node"));
        }
        Ok(id)
    }
    fn opt_node(&mut self, i: usize, host: &Host) -> JsResult<Option<NodeId>> {
        if self.value(i).is_null_or_undefined() {
            return Ok(None);
        }
        self.node(i, host).map(Some)
    }
    fn array(&mut self, values: Vec<JsValue>) -> JsValue {
        JsArray::from_iter(values, self.cx).into()
    }
}

fn error(msg: &str) -> boa_engine::JsError {
    JsNativeError::error().with_message(msg.to_owned()).into()
}

fn string(s: impl AsRef<str>) -> JsValue {
    JsString::from(s.as_ref()).into()
}

fn id_value(id: Option<NodeId>) -> JsValue {
    id.map_or(JsValue::null(), |n| n.0.into())
}

fn connected(host: &Host, n: NodeId) -> bool {
    n == NodeId::DOCUMENT || host.doc.ancestors(n).any(|a| a == NodeId::DOCUMENT)
}

fn clone(host: &mut Host, n: NodeId, deep: bool) -> JsResult<NodeId> {
    if host.doc.len() >= MAX_NODES {
        return Err(error("too many DOM nodes"));
    }
    let data = host.doc.node(n).data.clone();
    let copy = host.doc.create(data);
    if deep {
        // Iterative so that deep trees cannot overflow the stack.
        let mut work = vec![(n, copy)];
        while let Some((from, to)) = work.pop() {
            if host.doc.tag(from) == Some("template") {
                let pair = (host.doc.template_content(from), host.doc.template_content(to));
                work.push(pair);
            }
            let children: Vec<NodeId> = host.doc.children(from).collect();
            for c in children {
                if host.doc.len() >= MAX_NODES {
                    return Err(error("too many DOM nodes"));
                }
                let data = host.doc.node(c).data.clone();
                let new = host.doc.create(data);
                host.doc.append(to, new);
                work.push((c, new));
            }
        }
    }
    Ok(copy)
}

fn parse_url(url: &Url, cx: &mut Context) -> JsValue {
    let host = url.host_str().unwrap_or("");
    let port = url.port().map(|p| p.to_string()).unwrap_or_default();
    let fields: [(&str, String); 9] = [
        ("href", url.as_str().into()),
        ("protocol", format!("{}:", url.scheme())),
        ("host", if port.is_empty() { host.into() } else { format!("{host}:{port}") }),
        ("hostname", host.into()),
        ("port", port),
        ("pathname", url.path().into()),
        ("search", url.query().filter(|q| !q.is_empty()).map(|q| format!("?{q}")).unwrap_or_default()),
        ("hash", url.fragment().filter(|f| !f.is_empty()).map(|f| format!("#{f}")).unwrap_or_default()),
        ("origin", url.origin().ascii_serialization()),
    ];
    let mut o = ObjectInitializer::new(cx);
    for (k, v) in fields {
        o.property(JsString::from(k), JsString::from(v), Attribute::all());
    }
    o.build().into()
}

pub(crate) fn call(_: &JsValue, values: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let shared = cx.get_data::<HostData>().ok_or_else(|| error("no host"))?.0.clone();
    let mut a = Args { values, cx };
    let op = a.str(0)?;

    // Compiling a handler re-enters the engine, so the host must not be borrowed.
    if op == "handler" {
        let nonce = a.opt_str(1)?;
        let body = a.str(2)?;
        if !shared.borrow().policy.allows_inline("script-src", nonce.as_deref()) {
            shared.borrow_mut().log("error", "inline event handler blocked by Content Security Policy");
            return Ok(JsValue::undefined());
        }
        let source = format!("(function (event) {{\n{body}\n}})");
        return a.cx.eval(Source::from_bytes(source.as_str()));
    }
    if matches!(&*op, "post" | "portPost" | "portForward") {
        let first = a.value(1).to_number(a.cx)?;
        let data = a.str(2)?;
        if data.len() > 8 << 20 {
            return Err(error("message too large"));
        }
        let target = if op == "post" { a.str(3)? } else { String::new() };
        let list = a.value(if op == "post" { 4 } else { 3 });
        let mut ports = Vec::new();
        if let Some(list) = list.as_object() {
            let list = JsArray::from_object(list.clone())?;
            for i in 0..list.length(a.cx)?.min(32) {
                ports.push(list.get(i, a.cx)?.to_number(a.cx)? as u64);
            }
        }
        let host = shared.borrow();
        match &*op {
            "post" => {
                let origin = host.origin();
                let target_origin = match &*target {
                    "*" => target,
                    "/" => origin.clone(),
                    url => Url::parse(url)
                        .map_err(|_| JsNativeError::syntax().with_message("invalid target origin"))?
                        .origin()
                        .ascii_serialization(),
                };
                let to = first as u32;
                let ports = host.router.transfer(&ports, host.id, to);
                host.router.send(to, Letter::Message { data, origin, target_origin, source: host.id, ports });
            }
            "portPost" => host.router.post(host.id, first as u64, data, &ports),
            _ => host.router.forward(host.id, first as u64, data, &ports),
        }
        return Ok(JsValue::undefined());
    }
    // An empty same-origin frame has a window of its own in this engine, with
    // fresh built-ins, which its parent may use directly.
    if op == "blankWindow" {
        {
            let mut host = shared.borrow_mut();
            if host.blank_windows >= 32 {
                return Err(error("too many frames"));
            }
            host.blank_windows += 1;
        }
        let cx = a.cx;
        let realm = cx.create_realm()?;
        let outer = cx.enter_realm(realm);
        let window = crate::install(cx).map(|_| JsValue::from(cx.global_object()));
        cx.enter_realm(outer);
        return window;
    }
    if op == "importScript" {
        let target = a.str(1)?;
        let (fetcher, tokio, request) = {
            let host = shared.borrow();
            let url = host.url.join(&target).map_err(|_| error("invalid script address"))?;
            if !host.policy.allows_loaded_script(&host.url, &url, None) {
                return Err(error("script blocked by Content Security Policy"));
            }
            (host.fetcher.clone(), host.tokio.clone(), Request::get(url, Kind::Active, Some(host.url.clone())))
        };
        let response = tokio.block_on(fetcher.fetch(request)).map_err(|e| error(&e.to_string()))?;
        if !response.status.is_success() || !response.content_type().contains("javascript") {
            return Err(error("importScripts: not a script"));
        }
        return a.cx.eval(Source::from_bytes(response.text().as_bytes()));
    }
    // Converting arguments may run script (`toString`), which calls back here,
    // so arguments are converted before the host is borrowed mutably.
    let strings: Vec<Option<String>> = match &*op {
        "log" | "setAttr" | "removeAttr" | "setText" | "setHtml" | "query" | "matches" | "byId" | "createElement" | "createText"
        | "createComment" | "setCookie" | "navigate" | "setUrl" | "resolve" | "parseUrl" | "attr" | "wsOpen" | "wsSend"
        | "blobPut" | "blobDrop" | "workerNew" | "storageGet" | "storageSet" | "storageRemove" | "storageClear" | "storageKeys" | "fetch" | "draw" => (1..a.values.len())
            .map(|i| if a.value(i).is_object() { Ok(None) } else { a.opt_str(i) })
            .collect::<JsResult<_>>()?,
        _ => Vec::new(),
    };
    let s = |i: usize| strings.get(i - 1).cloned().flatten().unwrap_or_default();

    let mut host = shared.borrow_mut();
    let host = &mut *host;
    let out = match &*op {
        "now" => JsValue::from(host.start.elapsed().as_secs_f64() * 1000.0),
        "userAgent" => string(rz_net::USER_AGENT),
        "random" => {
            let mut bytes = vec![0u8; (a.num(1)? as usize).min(65_536)];
            aws_lc_rs::rand::fill(&mut bytes).map_err(|_| error("no randomness"))?;
            a.array(bytes.into_iter().map(JsValue::from).collect())
        }
        "log" => {
            host.log(&s(1), s(2));
            JsValue::undefined()
        }
        "type" => {
            let n = a.node(1, host)?;
            JsValue::from(match host.doc.node(n).data {
                NodeData::Element(_) => 1,
                NodeData::Text(_) => 3,
                NodeData::Comment(_) => 8,
                NodeData::Document => 9,
                NodeData::Doctype => 10,
                NodeData::Fragment => 11,
            })
        }
        "tag" => {
            let n = a.node(1, host)?;
            string(host.doc.tag(n).unwrap_or(""))
        }
        "rel" => {
            let n = a.node(1, host)?;
            let node = host.doc.node(n);
            id_value(match &*a.str(2)? {
                "parent" => node.parent,
                "first" => node.first_child,
                "last" => node.last_child,
                "next" => node.next,
                _ => node.prev,
            })
        }
        "children" => {
            let n = a.node(1, host)?;
            let ids = host.doc.children(n).map(|c| c.0.into()).collect();
            a.array(ids)
        }
        "connected" => {
            let n = a.node(1, host)?;
            connected(host, n).into()
        }
        "text" => {
            let n = a.node(1, host)?;
            string(host.doc.text_content(n))
        }
        "setText" => {
            let n = a.node(1, host)?;
            host.doc.set_text_content(n, &s(2));
            JsValue::undefined()
        }
        "insert" => {
            let parent = a.node(1, host)?;
            let child = a.node(2, host)?;
            let before = a.opt_node(3, host)?;
            host.doc.insert_before(parent, child, before).into()
        }
        "remove" => {
            let n = a.node(1, host)?;
            host.doc.detach(n);
            JsValue::undefined()
        }
        "inserted" => {
            let n = a.node(1, host)?;
            let found: Vec<NodeId> = std::iter::once(n)
                .chain(host.doc.descendants(n))
                .filter(|&d| host.doc.tag(d) == Some("script"))
                .collect();
            host.inserted.extend(found.into_iter().filter(|d| !host.inert.contains(d)));
            JsValue::undefined()
        }
        "templateContent" => {
            let n = a.node(1, host)?;
            JsValue::from(host.doc.template_content(n).0)
        }
        "written" => {
            let n = a.node(1, host)?;
            let scripts: Vec<NodeId> = host.doc.descendants(n).filter(|&d| host.doc.tag(d) == Some("script")).collect();
            for d in scripts {
                host.inert.remove(&d);
                host.written.insert(d);
            }
            JsValue::undefined()
        }
        "clone" => {
            let n = a.node(1, host)?;
            let deep = a.value(2).to_boolean();
            JsValue::from(clone(host, n, deep)?.0)
        }
        "createElement" | "createText" | "createComment" | "createFragment" => {
            if host.doc.len() >= MAX_NODES {
                return Err(error("too many DOM nodes"));
            }
            let id = match &*op {
                "createElement" => host.doc.create_element(&s(1)),
                "createText" => host.doc.create_text(s(1)),
                "createComment" => host.doc.create(NodeData::Comment(s(1))),
                _ => host.doc.create(NodeData::Fragment),
            };
            JsValue::from(id.0)
        }
        "byId" => id_value(host.doc.element_by_id(&s(1))),
        "attr" => {
            let n = a.node(1, host)?;
            host.doc.attr(n, &s(2)).map_or(JsValue::null(), string)
        }
        "attrNames" => {
            let n = a.node(1, host)?;
            let names = host.doc.element(n).map(|e| e.attrs.iter().map(|(k, _)| string(k)).collect()).unwrap_or_default();
            a.array(names)
        }
        "setAttr" => {
            let n = a.node(1, host)?;
            host.doc.set_attr(n, &s(2), s(3));
            JsValue::undefined()
        }
        "removeAttr" => {
            let n = a.node(1, host)?;
            host.doc.remove_attr(n, &s(2));
            JsValue::undefined()
        }
        "html" => {
            let n = a.node(1, host)?;
            string(host.doc.inner_html(n))
        }
        "outerHtml" => {
            let n = a.node(1, host)?;
            // Serialise through a temporary parent without moving the node.
            let copy = clone(host, n, true)?;
            let holder = host.doc.create(NodeData::Fragment);
            let tmp = host.doc.create_element("div");
            host.doc.append(holder, tmp);
            host.doc.append(tmp, copy);
            string(host.doc.inner_html(tmp))
        }
        "setHtml" => {
            let n = a.node(1, host)?;
            if host.doc.len() >= MAX_NODES {
                return Err(error("too many DOM nodes"));
            }
            rz_dom::parse_fragment_into(&mut host.doc, n, &s(2));
            let scripts: Vec<NodeId> = host.doc.descendants(n).filter(|&d| host.doc.tag(d) == Some("script")).collect();
            host.inert.extend(scripts);
            JsValue::undefined()
        }
        "query" | "matches" => {
            let n = a.node(1, host)?;
            let selectors = rz_css::parse_selector_list(&s(2)).ok_or_else(|| JsNativeError::syntax().with_message("invalid selector"))?;
            if op == "matches" {
                selectors.matches(&host.doc, n).into()
            } else {
                let found = rz_css::query_all(&host.doc, n, &selectors).into_iter().map(|c| c.0.into()).collect();
                a.array(found)
            }
        }
        "rect" => {
            let n = a.node(1, host)?;
            host.measure(n);
            let r = host.rects.get(&n).copied().unwrap_or_default();
            a.array(r.iter().map(|&v| JsValue::from(f64::from(v))).collect())
        }
        "computed" => {
            let n = a.node(1, host)?;
            host.measure(n);
            let style = host.styles.get(n.0 as usize).cloned().flatten();
            let mut o = ObjectInitializer::new(a.cx);
            if let Some(s) = style {
                let color = |c: rz_css::Color| {
                    if c.a == 255 {
                        format!("rgb({}, {}, {})", c.r, c.g, c.b)
                    } else {
                        format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, f32::from(c.a) / 255.0)
                    }
                };
                for (k, v) in [
                    ("display", format!("{:?}", s.display).to_ascii_lowercase()),
                    ("color", color(s.color)),
                    ("backgroundColor", color(s.background)),
                    ("background-color", color(s.background)),
                    ("fontSize", format!("{}px", s.font_size)),
                    ("font-size", format!("{}px", s.font_size)),
                    ("visibility", if s.visible { "visible" } else { "hidden" }.to_owned()),
                ] {
                    o.property(JsString::from(k), JsString::from(v), Attribute::all());
                }
            }
            o.build().into()
        }
        "viewport" => {
            let v = host.viewport;
            a.array(vec![f64::from(v.0).into(), f64::from(v.1).into()])
        }
        "url" => string(host.url.as_str()),
        "self" => JsValue::from(host.id),
        "channel" => match host.router.channel(host.id) {
            Some((x, y)) => a.array(vec![JsValue::from(x as f64), JsValue::from(y as f64)]),
            None => return Err(error("too many message ports")),
        },
        "frameId" => {
            let n = a.node(1, host)?;
            let connected = host.doc.tag(n) == Some("iframe") && host.doc.ancestors(n).any(|p| p == NodeId::DOCUMENT);
            if connected { JsValue::from(host.frame_id(n)) } else { JsValue::null() }
        }
        "workerNew" => {
            let url = host.url.join(&s(1)).map_err(|_| error("invalid worker address"))?;
            let script = match (url.scheme(), strings.get(1).cloned().flatten()) {
                ("blob", Some(text)) => agents::Script::Text(text),
                ("http" | "https" | "file", _) if url.origin() == host.url.origin() || url.scheme() == "file" && host.url.scheme() == "file" => {
                    agents::Script::Url(url.clone())
                }
                ("data", _) => agents::Script::Url(url.clone()),
                _ => return Err(error("SecurityError: a worker must come from this origin")),
            };
            if !host.policy.allows_worker(&host.url, &url) {
                return Err(error("SecurityError: worker blocked by Content Security Policy"));
            }
            let module = a.value(3).to_boolean();
            let name = a.value(4).as_string().map(|s| s.to_std_string_lossy()).unwrap_or_default();
            match agents::spawn_worker(host, script, url, module, name) {
                Some(id) => JsValue::from(id),
                None => return Err(error("too many workers")),
            }
        }
        "blobPut" => {
            if host.blobs.len() < 256 && s(2).len() <= 8 << 20 {
                host.blobs.insert(s(1), s(2));
            }
            JsValue::undefined()
        }
        "blobDrop" => {
            host.blobs.remove(&s(1));
            JsValue::undefined()
        }
        "workerTerminate" => {
            let id = a.value(1).as_number().unwrap_or(0.0) as u32;
            if host.workers.contains(&id) {
                host.workers.retain(|&w| w != id);
                host.router.send(id, Letter::Terminate);
            }
            JsValue::undefined()
        }
        "close" => {
            host.closed = true;
            JsValue::undefined()
        }
        "cookie" => string(host.fetcher.script_cookies(&host.url)),
        "setCookie" => {
            host.fetcher.set_script_cookie(&host.url, &s(1));
            JsValue::undefined()
        }
        "resolve" => host.url.join(&s(1)).map_or(JsValue::null(), |u| string(u.as_str())),
        "parseUrl" => {
            let base = match strings.get(1).cloned().flatten() {
                Some(b) => Url::parse(&b).ok(),
                None if strings.len() > 1 => None,
                None => Some(host.url.clone()),
            };
            let joined = match base {
                Some(b) => b.join(&s(1)).ok(),
                None => Url::parse(&s(1)).ok(),
            };
            joined.map_or(JsValue::null(), |u| parse_url(&u, a.cx))
        }
        "navigate" => {
            let replace = a.value(2).to_boolean();
            match host.url.join(&s(1)) {
                // javascript: URLs are never executed.
                Ok(url) if url.scheme() != "javascript" => host.actions.push(Action::Navigate { url, replace }),
                _ => host.log("error", "refused to navigate to that URL"),
            }
            JsValue::undefined()
        }
        "setUrl" => {
            let url = host.url.join(&s(1)).map_err(|_| error("invalid URL"))?;
            if url.origin() != host.url.origin() || url.scheme() != host.url.scheme() {
                return Err(error("SecurityError: history URL must be same-origin"));
            }
            host.url = url;
            JsValue::undefined()
        }
        "reload" => {
            host.actions.push(Action::Reload);
            JsValue::undefined()
        }
        "go" => {
            let delta = a.value(1).as_i32().unwrap_or(0);
            host.actions.push(Action::Go(delta));
            JsValue::undefined()
        }
        "activate" | "submit" => {
            let n = a.node(1, host)?;
            host.actions.push(if op == "submit" { Action::Submit(n) } else { Action::Activate(n) });
            JsValue::undefined()
        }
        "storageGet" | "storageSet" | "storageRemove" | "storageClear" | "storageKeys" => {
            let store = if s(1) == "local" { &host.local_storage } else { &host.session_storage };
            let mut map = store.lock().unwrap_or_else(|e| e.into_inner());
            match &*op {
                "storageGet" => map.get(&s(2)).map_or(JsValue::null(), string),
                "storageSet" => {
                    let (k, v) = (s(2), s(3));
                    let used: usize = map.iter().filter(|(key, _)| **key != k).map(|(k, v)| k.len() + v.len()).sum();
                    let fits = used + k.len() + v.len() <= STORAGE_QUOTA;
                    if fits {
                        map.insert(k, v);
                    }
                    fits.into()
                }
                "storageRemove" => {
                    map.remove(&s(2));
                    JsValue::undefined()
                }
                "storageClear" => {
                    map.clear();
                    JsValue::undefined()
                }
                _ => {
                    let keys = map.keys().map(string).collect();
                    drop(map);
                    a.array(keys)
                }
            }
        }
        "fetch" => {
            let id = a.value(1).as_number().unwrap_or(0.0) as u32;
            let (target, method, body) = (s(2), s(3), strings.get(4).cloned().flatten());
            let pairs = a.value(4);
            let fail = |host: &Host, e: rz_net::Error| (host.completions)(Completion::Fetch { id, result: Err(e) });
            let Ok(url) = host.url.join(&target) else {
                fail(host, rz_net::Error::Blocked("invalid URL"));
                return Ok(JsValue::undefined());
            };
            if host.in_flight >= MAX_IN_FLIGHT {
                host.in_flight += 1;
                fail(host, rz_net::Error::Blocked("too many concurrent requests"));
                return Ok(JsValue::undefined());
            }
            host.in_flight += 1;
            if !host.policy.allows_url("connect-src", &host.url, &url, None) {
                fail(host, rz_net::Error::Blocked("Content Security Policy"));
                return Ok(JsValue::undefined());
            }
            let mut request = Request::get(url, Kind::Fetch, Some(host.url.clone()));
            request.method = match Method::from_bytes(method.as_bytes()) {
                Ok(m) if !matches!(m.as_str(), "CONNECT" | "TRACE" | "TRACK") => m,
                _ => {
                    fail(host, rz_net::Error::Blocked("forbidden method"));
                    return Ok(JsValue::undefined());
                }
            };
            if let Some(b) = body {
                request.body = b.into();
            }
            if let Some(pairs) = pairs.as_object() {
                let pairs = JsArray::from_object(pairs.clone())?;
                for i in 0..pairs.length(a.cx)?.min(100) {
                    let Some(pair) = pairs.get(i, a.cx)?.as_object() else { continue };
                    let k = pair.get(0, a.cx)?.to_string(a.cx)?.to_std_string_lossy().to_ascii_lowercase();
                    let v = pair.get(1, a.cx)?.to_string(a.cx)?.to_std_string_lossy();
                    if forbidden_header(&k) {
                        continue;
                    }
                    if let (Ok(k), Ok(v)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(&v)) {
                        request.headers.insert(k, v);
                    }
                }
            }
            let fetcher = host.fetcher.clone();
            // Id 0 is a synchronous XMLHttpRequest: wait here for the answer.
            if id == 0 {
                host.in_flight -= 1;
                let tokio = host.tokio.clone();
                let response = tokio.block_on(fetcher.fetch(request)).map_err(|e| error(&e.to_string()))?;
                let headers: String = response
                    .headers
                    .iter()
                    .filter(|(k, _)| k.as_str() != "set-cookie")
                    .map(|(k, v)| format!("{k}: {}\r\n", v.to_str().unwrap_or("")))
                    .collect();
                let out = vec![
                    JsValue::from(response.status.as_u16()),
                    string(&response.text()),
                    string(&headers),
                ];
                return Ok(a.array(out));
            }
            let done = host.completions.clone();
            host.tokio.spawn(async move {
                let result = fetcher.fetch(request).await;
                done(Completion::Fetch { id, result });
            });
            JsValue::undefined()
        }
        "wsOpen" => {
            let id = a.value(1).as_number().unwrap_or(0.0) as u32;
            let done = host.completions.clone();
            let notify = move |event| done(Completion::Socket { id, event });
            let target = Url::parse(&s(2)).map_err(|_| error("invalid URL"))?;
            if host.sockets.len() >= MAX_IN_FLIGHT || !host.policy.allows_url("connect-src", &host.url, &target, None) {
                return Err(error("WebSocket blocked"));
            }
            let _guard = host.tokio.enter();
            let sender = host.fetcher.websocket(target, host.url.clone(), notify).map_err(|e| error(&e.to_string()))?;
            host.sockets.insert(id, sender);
            JsValue::undefined()
        }
        "wsSend" | "wsClose" => {
            let id = a.value(1).as_number().unwrap_or(0.0) as u32;
            if let Some(tx) = host.sockets.get(&id) {
                let msg = if op == "wsSend" { rz_net::ws::Outgoing::Text(s(2)) } else { rz_net::ws::Outgoing::Close };
                let _ = tx.send(msg);
            }
            JsValue::undefined()
        }
        "resetCanvas" => {
            let n = a.node(1, host)?;
            host.canvases.remove(&n);
            host.doc.revision += 1;
            JsValue::undefined()
        }
        "draw" => {
            draw(&mut a, host, &s(2), &s(4))?;
            JsValue::undefined()
        }
        _ => return Err(error("unknown operation")),
    };
    Ok(out)
}

/// Headers scripts may not set.
fn forbidden_header(name: &str) -> bool {
    name.starts_with("proxy-")
        || name.starts_with("sec-")
        || name.starts_with("access-control-")
        || matches!(
            name,
            "accept-charset" | "accept-encoding" | "connection" | "content-length" | "cookie" | "cookie2" | "date" | "dnt"
                | "expect" | "host" | "keep-alive" | "origin" | "referer" | "te" | "trailer" | "transfer-encoding" | "upgrade" | "via"
        )
}

/// `draw(node, kind, path, style, lineWidth, alpha, a, b, c, d, e, f)`
fn draw(a: &mut Args, host: &mut Host, kind: &str, style: &str) -> JsResult<()> {
    let n = a.node(1, host)?;
    let Some(segments) = a.value(3).as_object() else { return Ok(()) };
    let segments = JsArray::from_object(segments.clone())?;
    let mut raw = Vec::new();
    for i in 0..segments.length(a.cx)?.min(100_000) {
        let v = segments.get(i, a.cx)?;
        raw.push(match v.as_string() {
            Some(s) => (Some(s.to_std_string_lossy()), 0.0),
            None => (None, v.to_number(a.cx)? as f32),
        });
    }
    let segments: Vec<Segment> = raw.iter().map(|(s, n)| s.as_deref().map_or(Segment::Num(*n), Segment::Op)).collect();
    let Some(path) = canvas::path(&segments) else { return Ok(()) };
    let width = a.num(5)? as f32;
    let alpha = (a.num(6)? as f32).clamp(0.0, 1.0);
    let mut m = [0.0f32; 6];
    for (i, slot) in m.iter_mut().enumerate() {
        *slot = a.num(7 + i)? as f32;
    }
    let color = rz_css::parse_color(style).unwrap_or(rz_css::Color::BLACK);
    let rgba = [color.r, color.g, color.b, (f32::from(color.a) * alpha) as u8];
    let dim = |name, default: u32| host.doc.attr(n, name).and_then(|v| v.parse().ok()).unwrap_or(default);
    let (w, h) = (dim("width", 300), dim("height", 150));
    if !host.canvases.contains_key(&n) {
        let Some(c) = Canvas::new(w, h) else { return Ok(()) };
        host.canvases.insert(n, c);
    }
    let canvas = host.canvases.get_mut(&n).expect("inserted above");
    let transform = tiny_skia::Transform::from_row(m[0], m[1], m[2], m[3], m[4], m[5]);
    canvas::draw(canvas, kind, &path, rgba, width, transform);
    Ok(())
}
