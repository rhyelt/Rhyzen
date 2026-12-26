// ---- wider web platform surface (included inside prelude.js) ----

// ---- MutationObserver ----
const observers = new Set();
let delivering = false;
function deliver() {
  delivering = false;
  for (const o of [...observers]) {
    const records = o._records.splice(0);
    if (records.length) try { o._callback.call(o, records, o); } catch (e) { report(e); }
  }
}
function mutated(type, target, added, removed, attributeName, oldValue) {
  if (!observers.size || !target) return;
  for (const o of observers) {
    for (const [node, init] of o._targets) {
      if (!(node === target || (init.subtree && node.contains(target)))) continue;
      if (type === "childList" ? !init.childList : type === "attributes" ? !(init.attributes || init.attributeFilter || init.attributeOldValue) : !init.characterData) continue;
      if (type === "attributes" && init.attributeFilter && !init.attributeFilter.includes(attributeName)) continue;
      o._records.push({ type, target, addedNodes: added || [], removedNodes: removed || [], attributeName: attributeName || null,
        attributeNamespace: null, oldValue: init.attributeOldValue || init.characterDataOldValue ? oldValue ?? null : null,
        previousSibling: null, nextSibling: null });
      if (!delivering) { delivering = true; Promise.resolve().then(deliver); }
      break;
    }
  }
}
g.MutationObserver = class MutationObserver {
  constructor(callback) { this._callback = callback; this._targets = new Map(); this._records = []; }
  observe(node, init = {}) { this._targets.set(node, init); observers.add(this); }
  disconnect() { this._targets.clear(); this._records.length = 0; observers.delete(this); }
  takeRecords() { return this._records.splice(0); }
};

// ---- custom elements ----
const definitions = new Map(), awaiting = new Map(), upgraded = new WeakSet();
function connected(element, on) {
  const f = on ? element.connectedCallback : element.disconnectedCallback;
  if (typeof f === "function") try { f.call(element); } catch (e) { report(e); }
}
function upgrade(element) {
  const Class = definitions.get(element.localName);
  if (!Class || upgraded.has(element)) return;
  upgrading = element._id;
  let instance;
  try { instance = new Class(); } catch (e) { report(e); return; } finally { upgrading = null; }
  upgraded.add(instance);
  const own = listeners.get(element);
  if (own) listeners.set(instance, own);
  wrappers.set(instance._id, instance);
  for (const name of Class.observedAttributes || []) {
    const value = instance.getAttribute(name);
    if (value !== null && instance.attributeChangedCallback) try { instance.attributeChangedCallback(name, null, value, null); } catch (e) { report(e); }
  }
  if (instance.isConnected) connected(instance, true);
}
// Elements of defined names in and under `node`.
function customIn(node) {
  if (!definitions.size || !node || node.nodeType === 3 || node.nodeType === 8) return [];
  const found = node.querySelectorAll([...definitions.keys()].join(","));
  return node.nodeType === 1 && definitions.has(node.localName) ? [node, ...found] : found;
}
function added(parent, nodes) {
  mutated("childList", parent, nodes, []);
  if (!definitions.size || !parent.isConnected) return;
  for (const n of nodes) for (const e of customIn(n)) upgraded.has(e) ? connected(e, true) : upgrade(e);
}
function removing(node) {
  if (!definitions.size || !node.isConnected) return [];
  return customIn(node).filter((e) => upgraded.has(e));
}
g.customElements = {
  define(name, Class) {
    name = String(name);
    if (!name.includes("-") || definitions.has(name)) throw new Error("NotSupportedError: " + name);
    definitions.set(name, Class);
    for (const e of g.document.querySelectorAll(name)) upgrade(e);
    awaiting.get(name)?.forEach((resolve) => resolve(Class));
    awaiting.delete(name);
  },
  get: (name) => definitions.get(name),
  getName: (Class) => [...definitions].find((d) => d[1] === Class)?.[0] ?? null,
  upgrade(node) { for (const e of customIn(node)) upgrade(e); },
  whenDefined(name) {
    if (definitions.has(name)) return Promise.resolve(definitions.get(name));
    return new Promise((resolve) => awaiting.set(name, [...(awaiting.get(name) || []), resolve]));
  },
};

const patch = (proto, name, make) => { proto[name] = make(proto[name]); };
patch(Document.prototype, "createElement", (old) => function (tag, options) {
  const element = old.call(this, tag, options);
  if (!definitions.has(element.localName)) return element;
  upgrade(element);
  return wrappers.get(element._id);
});

// Report every change to the tree and to attributes.
patch(Node.prototype, "insertBefore", (old) => function (child, ref) {
  const nodes = child.nodeType === 11 ? child.childNodes : [child];
  old.call(this, child, ref);
  added(this, nodes);
  return child;
});
patch(Node.prototype, "removeChild", (old) => function (child) {
  const gone = removing(child);
  old.call(this, child);
  mutated("childList", this, [], [child]);
  gone.forEach((e) => connected(e, false));
  return child;
});
patch(Node.prototype, "remove", (old) => function () {
  const parent = this.parentNode, gone = removing(this);
  old.call(this);
  if (parent) mutated("childList", parent, [], [this]);
  gone.forEach((e) => connected(e, false));
});
for (const [proto, name] of [[Node.prototype, "textContent"], [Element.prototype, "innerHTML"]]) {
  const d = Object.getOwnPropertyDescriptor(proto, name);
  Object.defineProperty(proto, name, { configurable: true, get: d.get, set(v) {
    const text = this.nodeType === 3 || this.nodeType === 8;
    const before = observers.size || definitions.size ? (text ? d.get.call(this) : this.childNodes) : null;
    d.set.call(this, v);
    if (before === null) return;
    if (text) mutated("characterData", this, [], [], null, before);
    else {
      if (before.length) mutated("childList", this, [], before);
      added(this, this.childNodes);
    }
  } });
}
for (const name of ["setAttribute", "removeAttribute"]) {
  patch(Element.prototype, name, (old) => function (attribute, value) {
    const custom = upgraded.has(this) && this.attributeChangedCallback;
    if (!observers.size && !custom) return old.call(this, attribute, value);
    attribute = String(attribute).toLowerCase();
    const before = this.getAttribute(attribute);
    old.call(this, attribute, value);
    mutated("attributes", this, [], [], attribute, before);
    if (custom && (this.constructor.observedAttributes || []).includes(attribute))
      try { this.attributeChangedCallback(attribute, before, this.getAttribute(attribute), null); } catch (e) { report(e); }
  });
}

// ---- events ----
for (const [name, fields] of Object.entries({
  UIEvent: { view: null, detail: 0 },
  MouseEvent: { clientX: 0, clientY: 0, pageX: 0, pageY: 0, screenX: 0, screenY: 0, button: 0, buttons: 0, ctrlKey: false, shiftKey: false, altKey: false, metaKey: false, relatedTarget: null },
  PointerEvent: { pointerId: 1, pointerType: "mouse", isPrimary: true, clientX: 0, clientY: 0, button: 0 },
  KeyboardEvent: { key: "", code: "", keyCode: 0, which: 0, repeat: false, ctrlKey: false, shiftKey: false, altKey: false, metaKey: false },
  FocusEvent: { relatedTarget: null },
  InputEvent: { data: null, inputType: "" },
  ErrorEvent: { message: "", filename: "", lineno: 0, colno: 0, error: null },
  PromiseRejectionEvent: { promise: null, reason: undefined },
  MessageEvent: { data: null, origin: "", source: null, lastEventId: "", ports: [] },
  PopStateEvent: { state: null },
  HashChangeEvent: { oldURL: "", newURL: "" },
  ProgressEvent: { lengthComputable: false, loaded: 0, total: 0 },
  SubmitEvent: { submitter: null },
  TransitionEvent: { propertyName: "", elapsedTime: 0 },
  AnimationEvent: { animationName: "", elapsedTime: 0 },
})) {
  g[name] = class extends Event {
    constructor(type, init) {
      super(type, init);
      for (const k in fields) this[k] = init && k in init ? init[k] : fields[k];
    }
  };
  Object.defineProperty(g[name], "name", { value: name });
}
Event.prototype.composedPath = function () {
  const path = [];
  for (let n = this.target; n; n = n._parentTarget()) path.push(n);
  return path;
};
Event.prototype.initEvent = Event.prototype.initCustomEvent = function (type, bubbles, cancelable, detail) {
  Object.assign(this, { type: String(type), bubbles: !!bubbles, cancelable: !!cancelable, detail });
};
g.reportError = report;
// ---- messages between windows, frames and workers ----
// A value travels as JSON with a tag on everything that is not plain.
const cloneError = (what) => new g.DOMException(what + " cannot be cloned", "DataCloneError");
const encode = (value, ports) => {
  const seen = new Map();
  const enc = (v, depth) => {
    if (v === null || typeof v === "string" || typeof v === "boolean" || (typeof v === "number" && Number.isFinite(v) && !Object.is(v, -0))) return v;
    if (v === undefined) return { $: "u" };
    if (typeof v === "number") return { $: "n", v: Object.is(v, -0) ? "-0" : String(v) };
    if (typeof v === "bigint") return { $: "b", v: String(v) };
    if (typeof v !== "object" || depth > 200) throw cloneError(typeof v);
    if (seen.has(v)) return { $: "r", i: seen.get(v) };
    if (v instanceof MessagePort) {
      const k = ports.indexOf(v);
      if (k < 0) throw cloneError("a port that is not transferred");
      return { $: "p", k };
    }
    if (v instanceof Node) throw cloneError("a node");
    seen.set(v, seen.size);
    const all = (list) => list.map((x) => enc(x, depth + 1));
    if (v instanceof Date) return { $: "d", v: v.getTime() };
    if (v instanceof RegExp) return { $: "x", s: v.source, f: v.flags };
    if (v instanceof ArrayBuffer) return { $: "a", v: Array.from(new Uint8Array(v)) };
    if (ArrayBuffer.isView(v)) return { $: "t", c: v.constructor.name, v: Array.from(new Uint8Array(v.buffer, v.byteOffset, v.byteLength)) };
    if (v instanceof Map) return { $: "m", v: [...v].map((e) => all(e)) };
    if (v instanceof Set) return { $: "s", v: all([...v]) };
    if (v instanceof g.Blob) return { $: "B", t: v.type, v: v._text };
    if (v instanceof Error) return { $: "e", n: v.name, m: v.message };
    if (Array.isArray(v)) return { $: "A", v: all(v) };
    return { $: "o", v: Object.keys(v).map((k) => [k, enc(v[k], depth + 1)]) };
  };
  return JSON.stringify(enc(value, 0));
};
const decode = (text, ports) => {
  const refs = [];
  const dec = (e) => {
    if (e === null || typeof e !== "object") return e;
    if (e.$ === "u") return undefined;
    if (e.$ === "n") return Number(e.v);
    if (e.$ === "b") return BigInt(e.v);
    if (e.$ === "r") return refs[e.i];
    if (e.$ === "p") return ports[e.k];
    const at = refs.push(null) - 1;
    const keep = (v) => (refs[at] = v);
    if (e.$ === "d") return keep(new Date(e.v));
    if (e.$ === "x") return keep(new RegExp(e.s, e.f));
    if (e.$ === "a") return keep(new Uint8Array(e.v).buffer);
    if (e.$ === "t") {
      const View = g[e.c] ?? Uint8Array, bytes = new Uint8Array(e.v).buffer;
      return keep(View === DataView ? new DataView(bytes) : new View(bytes));
    }
    if (e.$ === "m") { const m = keep(new Map()); for (const [k, v] of e.v) m.set(dec(k), dec(v)); return m; }
    if (e.$ === "s") { const s = keep(new Set()); for (const v of e.v) s.add(dec(v)); return s; }
    if (e.$ === "B") return keep(new g.Blob([e.v], { type: e.t }));
    if (e.$ === "e") { const x = keep(new (g[e.n] ?? Error)(e.m)); return x; }
    if (e.$ === "A") { const a = keep([]); for (const v of e.v) a.push(dec(v)); return a; }
    const o = keep({});
    for (const [k, v] of e.v) Object.defineProperty(o, k, { value: dec(v), writable: true, enumerable: true, configurable: true });
    return o;
  };
  return dec(JSON.parse(text));
};
const portMap = new Map();
class MessagePort extends EventTarget {
  constructor(id) { super(); this._id = id; this._queue = []; this._on = false; portMap.set(id, this); }
  _handler(t) { return this["_on" + t]; }
  get onmessage() { return this._onmessage ?? null; }
  set onmessage(f) { this._onmessage = f; this.start(); }
  get onmessageerror() { return this._onmessageerror ?? null; }
  set onmessageerror(f) { this._onmessageerror = f; }
  postMessage(data, transfer) { if (portMap.get(this._id) === this) transferring(data, transfer, (text, ids) => rz("portPost", this._id, text, ids)); }
  start() {
    if (this._on) return;
    this._on = true;
    for (const m of this._queue.splice(0)) setTimeout(() => this._deliver(m), 0);
  }
  _deliver([data, ids]) {
    const ports = ids.map((id) => new MessagePort(id));
    const event = new g.MessageEvent("message");
    Object.assign(event, { data: decode(data, ports), ports, origin: "", source: null });
    this.dispatchEvent(event);
  }
  close() { portMap.delete(this._id); }
}
// Encode, send, and give up the ports that went along.
function transferring(data, transfer, send) {
  const list = Array.isArray(transfer) ? transfer : transfer?.transfer ?? [];
  const ports = list.filter((p) => p instanceof MessagePort);
  send(encode(data, ports), ports.map((p) => p._id));
  for (const p of ports) {
    portMap.delete(p._id);
    for (const [queued, ids] of p._queue.splice(0)) rz("portForward", p._id, queued, ids);
  }
}
g.MessagePort = MessagePort;
g.MessageChannel = class MessageChannel {
  constructor() {
    const [a, b] = rz("channel");
    this.port1 = new MessagePort(a);
    this.port2 = new MessagePort(b);
  }
};
const selfId = rz("self");
const proxies = new Map();
const postTo = (id, data, target, transfer) => transferring(data, transfer, (text, ids) => rz("post", id, text, target, ids));
// All that one document may see of another's window.
// An empty frame that the sandbox does not cut off is part of this document.
function isBlankFrame(frame) {
  const src = frame.getAttribute("src"), sandbox = frame.getAttribute("sandbox");
  return (!src || src === "about:blank") && !frame.hasAttribute("srcdoc") && (sandbox === null || /(^|\s)allow-same-origin(\s|$)/i.test(sandbox));
}
const blankWindows = new Map();
function blankWindow(id, frame) {
  let w = blankWindows.get(id);
  if (w) return w;
  w = rz("blankWindow");
  w.document = w.document.implementation.createHTMLDocument();
  w.document.defaultView = w;
  w.parent = g;
  w.top = g.top;
  w.frameElement = frame;
  // Only this window's timers and network are served by the browser.
  for (const k of ["setTimeout", "setInterval", "clearTimeout", "clearInterval", "requestAnimationFrame", "cancelAnimationFrame", "fetch", "XMLHttpRequest", "WebSocket", "Worker"]) w[k] = g[k];
  w.postMessage = (data) => g.setTimeout(() => w.dispatchEvent(Object.assign(new w.MessageEvent("message"), { data, source: g, origin: g.location.origin })), 0);
  blankWindows.set(id, w);
  return w;
}
function windowProxy(id) {
  if (id === selfId) return g;
  let p = proxies.get(id);
  if (!p) {
    p = {
      postMessage(data, target = "/", transfer) {
        const options = typeof target === "object" && target !== null;
        postTo(id, data, String(options ? target.targetOrigin ?? "/" : target), options ? target.transfer : transfer);
      },
      closed: false, length: 0, focus() {}, blur() {}, close() {},
    };
    p.window = p.self = p.frames = p;
    proxies.set(id, p);
  }
  return p;
}
g.postMessage = (data, target = "/", transfer) => {
  const options = typeof target === "object" && target !== null;
  postTo(selfId, data, String(options ? target.targetOrigin ?? "/" : target), options ? target.transfer : transfer);
};
Object.defineProperty(Element.prototype, "contentWindow", { configurable: true, get() {
  if (this.localName !== "iframe") return undefined;
  const id = rz("frameId", this._id);
  if (id === null) return null;
  return isBlankFrame(this) ? blankWindow(id, this) : windowProxy(id);
} });
// Only an empty frame's own document is handed out; loaded pages run apart.
Object.defineProperty(Element.prototype, "contentDocument", { configurable: true, get() {
  if (this.localName !== "iframe") return undefined;
  return isBlankFrame(this) ? this.contentWindow?.document ?? null : null;
} });

const blobs = new Map();
let nextBlob = 1;
g.URL.createObjectURL = (blob) => {
  const url = "blob:" + g.location.origin + "/" + selfId + "-" + nextBlob++;
  blobs.set(url, blob);
  if (blob instanceof g.Blob) rz("blobPut", url, blob._text);
  return url;
};
g.URL.revokeObjectURL = (url) => { blobs.delete(String(url)); rz("blobDrop", String(url)); };
const network = g.fetch;
g.fetch = function fetch(input, init) {
  const blob = blobs.get(String(input?.url ?? input));
  return blob ? Promise.resolve(new Response(blob._text, { headers: { "content-type": blob.type } })) : network(input, init);
};
const workers = new Map();
g.Worker = class Worker extends EventTarget {
  constructor(url, options = {}) {
    super();
    const address = String(url);
    const blob = address.startsWith("blob:") ? blobs.get(address) : null;
    this._id = rz("workerNew", address, blob ? blob._text : null, options.type === "module", String(options.name ?? ""));
    workers.set(this._id, this);
  }
  _handler(t) { return this["on" + t]; }
  postMessage(data, transfer) { if (workers.has(this._id)) postTo(this._id, data, "*", transfer); }
  terminate() { rz("workerTerminate", this._id); workers.delete(this._id); }
};
g.BroadcastChannel = class BroadcastChannel extends EventTarget {
  constructor(name) { super(); this.name = String(name); }
  postMessage() {}
  close() {}
};

// ---- scheduling and data ----
g.requestIdleCallback = (fn) => setTimeout(() => { const end = performance.now() + 10; fn({ didTimeout: false, timeRemaining: () => Math.max(0, end - performance.now()) }); }, 1);
g.cancelIdleCallback = g.clearTimeout;
g.setImmediate = (fn, ...a) => setTimeout(fn, 0, ...a);
g.structuredClone = function structuredClone(value) {
  const seen = new Map();
  const copy = (v) => {
    if (typeof v === "function" || typeof v === "symbol") throw new TypeError("DataCloneError");
    if (v === null || typeof v !== "object") return v;
    if (seen.has(v)) return seen.get(v);
    let out;
    if (v instanceof Date) out = new Date(v.getTime());
    else if (v instanceof RegExp) out = new RegExp(v.source, v.flags);
    else if (ArrayBuffer.isView(v)) out = new v.constructor(v.slice().buffer);
    else if (v instanceof ArrayBuffer) out = v.slice(0);
    else if (v instanceof Map) { seen.set(v, (out = new Map())); for (const [k, x] of v) out.set(copy(k), copy(x)); return out; }
    else if (v instanceof Set) { seen.set(v, (out = new Set())); for (const x of v) out.add(copy(x)); return out; }
    else out = Array.isArray(v) ? [] : {};
    seen.set(v, out);
    if (out instanceof Array || Object.getPrototypeOf(out) === Object.prototype) for (const k of Object.keys(v)) out[k] = copy(v[k]);
    return out;
  };
  return copy(value);
};
g.TextEncoder = class TextEncoder {
  get encoding() { return "utf-8"; }
  encode(text = "") {
    const out = [];
    for (const c of String(text)) {
      let p = c.codePointAt(0);
      if (p >= 0xd800 && p < 0xe000) p = 0xfffd;
      if (p < 0x80) out.push(p);
      else if (p < 0x800) out.push(0xc0 | (p >> 6), 0x80 | (p & 63));
      else if (p < 0x10000) out.push(0xe0 | (p >> 12), 0x80 | ((p >> 6) & 63), 0x80 | (p & 63));
      else out.push(0xf0 | (p >> 18), 0x80 | ((p >> 12) & 63), 0x80 | ((p >> 6) & 63), 0x80 | (p & 63));
    }
    return new Uint8Array(out);
  }
};
// UTF-8 only.
g.TextDecoder = class TextDecoder {
  get encoding() { return "utf-8"; }
  decode(input) {
    if (input === undefined) return "";
    const b = input instanceof ArrayBuffer ? new Uint8Array(input) : new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
    let out = "", units = [];
    for (let i = b[0] === 0xef && b[1] === 0xbb && b[2] === 0xbf ? 3 : 0; i < b.length;) {
      const first = b[i++];
      let p = first, need = 0, min = 0;
      if (first >= 0xf0 && first < 0xf5) { p = first & 7; need = 3; min = 0x10000; }
      else if (first >= 0xe0 && first < 0xf0) { p = first & 15; need = 2; min = 0x800; }
      else if (first >= 0xc2 && first < 0xe0) { p = first & 31; need = 1; min = 0x80; }
      else if (first >= 0x80) p = 0xfffd;
      for (; need > 0; need--) {
        if ((b[i] & 0xc0) !== 0x80) { p = 0xfffd; break; }
        p = (p << 6) | (b[i++] & 63);
      }
      if (p < min || p > 0x10ffff || (p >= 0xd800 && p < 0xe000)) p = 0xfffd;
      units.push(p);
      if (units.length > 4096) { out += String.fromCodePoint(...units); units = []; }
    }
    return out + String.fromCodePoint(...units);
  }
};
const B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
g.btoa = (text) => {
  const s = String(text);
  let out = "";
  for (let i = 0; i < s.length; i += 3) {
    const codes = [s.charCodeAt(i), s.charCodeAt(i + 1), s.charCodeAt(i + 2)];
    if (codes[0] > 255 || codes[1] > 255 || codes[2] > 255) throw new Error("InvalidCharacterError");
    const n = (codes[0] << 16) | ((codes[1] || 0) << 8) | (codes[2] || 0);
    out += B64[n >> 18] + B64[(n >> 12) & 63] + (i + 1 < s.length ? B64[(n >> 6) & 63] : "=") + (i + 2 < s.length ? B64[n & 63] : "=");
  }
  return out;
};
g.atob = (text) => {
  const s = String(text).replace(/[\t\n\f\r ]/g, "").replace(/={1,2}$/, "");
  if (s.length % 4 === 1 || /[^A-Za-z0-9+/]/.test(s)) throw new Error("InvalidCharacterError");
  let out = "", bits = 0, n = 0;
  for (const c of s) {
    n = ((n << 6) | B64.indexOf(c)) & 0xffffff;
    bits += 6;
    if (bits >= 8) { bits -= 8; out += String.fromCharCode((n >> bits) & 255); }
  }
  return out;
};
g.crypto = {
  getRandomValues(array) {
    if (array.byteLength > 65536) throw new Error("QuotaExceededError");
    const bytes = new Uint8Array(array.buffer, array.byteOffset, array.byteLength);
    bytes.set(rz("random", bytes.length));
    return array;
  },
  randomUUID() {
    const b = this.getRandomValues(new Uint8Array(16));
    b[6] = (b[6] & 15) | 64;
    b[8] = (b[8] & 63) | 128;
    const h = [...b].map((x) => x.toString(16).padStart(2, "0")).join("");
    return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
  },
};
g.Blob = class Blob {
  constructor(parts = [], options = {}) {
    this._text = parts.map((p) => (p instanceof Blob ? p._text : typeof p === "string" ? p : new g.TextDecoder().decode(p))).join("");
    this.type = String(options.type || "").toLowerCase();
  }
  get size() { return new g.TextEncoder().encode(this._text).length; }
  text() { return Promise.resolve(this._text); }
  arrayBuffer() { return Promise.resolve(new g.TextEncoder().encode(this._text).buffer); }
  slice(a, b, type) { return new Blob([this._text.slice(a, b)], { type }); }
};
g.File = class File extends g.Blob {
  constructor(parts, name, options = {}) { super(parts, options); this.name = String(name); this.lastModified = options.lastModified ?? Date.now(); }
};
g.FileReader = class FileReader extends EventTarget {
  constructor() { super(); this.result = null; this.readyState = 0; }
  _handler(t) { return this["on" + t]; }
  _read(value) {
    setTimeout(() => { this.result = value(); this.readyState = 2; this.dispatchEvent(new Event("load")); this.dispatchEvent(new Event("loadend")); }, 0);
  }
  readAsText(b) { this._read(() => b._text); }
  readAsDataURL(b) { this._read(() => "data:" + b.type + ";base64," + g.btoa(String.fromCharCode(...new g.TextEncoder().encode(b._text)))); }
  readAsArrayBuffer(b) { this._read(() => new g.TextEncoder().encode(b._text).buffer); }
};
g.FormData = class FormData {
  constructor(form) {
    this._l = [];
    if (!form) return;
    for (const f of form.querySelectorAll("input,select,textarea")) {
      if (!f.name || f.disabled) continue;
      if ((f.type === "checkbox" || f.type === "radio") && !f.checked) continue;
      if (["button", "submit", "reset", "file", "image"].includes(f.type)) continue;
      this._l.push([f.name, f.type === "checkbox" || f.type === "radio" ? f.getAttribute("value") ?? "on" : f.value]);
    }
  }
};
for (const k of ["get", "getAll", "has", "append", "delete", "set", "forEach", "entries"]) g.FormData.prototype[k] = URLSearchParams.prototype[k];
g.FormData.prototype[Symbol.iterator] = function () { return this._l[Symbol.iterator](); };
for (const k of ["keys", "values"]) {
  const at = k === "keys" ? 0 : 1;
  URLSearchParams.prototype[k] = g.FormData.prototype[k] = function () { return this._l.map((e) => e[at])[Symbol.iterator](); };
}
Response.prototype.arrayBuffer = function () { return this.text().then((t) => new g.TextEncoder().encode(t).buffer); };
Response.prototype.blob = function () { return this.text().then((t) => new g.Blob([t], { type: this.headers.get("content-type") || "" })); };
g.Request = class Request {
  constructor(input, init = {}) {
    const from = typeof input === "object" && input instanceof Request ? input : null;
    this.url = from ? from.url : rz("resolve", String(input)) ?? String(input);
    this.method = String(init.method ?? from?.method ?? "GET").toUpperCase();
    this.headers = new Headers(init.headers ?? from?.headers);
    this.body = init.body ?? from?.body ?? null;
    this.signal = init.signal ?? from?.signal;
    this.credentials = init.credentials ?? "same-origin";
  }
};
AbortSignal.prototype._handler = function (t) { return this["on" + t]; };
AbortSignal.prototype.throwIfAborted = function () { if (this.aborted) throw this.reason ?? new Error("AbortError"); };
AbortSignal.timeout = (ms) => { const c = new AbortController(); setTimeout(() => c.abort(), ms); return c.signal; };

// ---- Intl: English only, enough not to throw ----
const group = (n, min, max) => {
  if (!isFinite(n)) return String(n);
  let [i, f = ""] = Math.abs(n).toFixed(max).split(".");
  f = f.replace(/0+$/, "").padEnd(min, "0");
  return (n < 0 ? "-" : "") + i.replace(/\B(?=(\d{3})+$)/g, ",") + (f ? "." + f : "");
};
const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const formatter = (format) => class {
  constructor(locale, options) { this.options = options || {}; this.format = (v) => format(v, this.options); }
  resolvedOptions() { return { locale: "en-US", timeZone: "UTC", ...this.options }; }
  formatToParts(v) { return [{ type: "literal", value: this.format(v) }]; }
  static supportedLocalesOf() { return ["en-US"]; }
};
g.Intl = {
  NumberFormat: formatter((v, o) => (o.style === "currency" ? "$" : "") + group(o.style === "percent" ? v * 100 : +v, o.minimumFractionDigits ?? (o.style === "currency" ? 2 : 0), o.maximumFractionDigits ?? (o.style === "currency" ? 2 : 3)) + (o.style === "percent" ? "%" : "")),
  DateTimeFormat: formatter((v, o) => {
    const d = new Date(v ?? Date.now());
    if (o.hour && !o.year && !o.month) return d.getHours() % 12 || 12 + ":" + String(d.getMinutes()).padStart(2, "0") + (d.getHours() < 12 ? " AM" : " PM");
    const month = o.month === "long" ? MONTHS[d.getMonth()] : MONTHS[d.getMonth()].slice(0, 3);
    return month + " " + d.getDate() + ", " + d.getFullYear();
  }),
  RelativeTimeFormat: class {
    format(v, unit) { const u = String(unit).replace(/s$/, "") + (Math.abs(v) === 1 ? "" : "s"); return v < 0 || Object.is(v, -0) ? `${-v} ${u} ago` : `in ${v} ${u}`; }
  },
  PluralRules: class { select(n) { return n === 1 ? "one" : "other"; } },
  Collator: class { constructor() { this.compare = (a, b) => (a < b ? -1 : a > b ? 1 : 0); } },
  Segmenter: class { segment(s) { return [...s].map((segment, index) => ({ segment, index, input: s })); } },
  ListFormat: class { format(l) { const a = [...l]; return a.length < 3 ? a.join(" and ") : a.slice(0, -1).join(", ") + ", and " + a[a.length - 1]; } },
};

// ---- elements ----
for (const [name, tags] of Object.entries({
  HTMLAnchorElement: "a", HTMLAreaElement: "area", HTMLBodyElement: "body", HTMLButtonElement: "button", HTMLDivElement: "div",
  HTMLFormElement: "form", HTMLHeadElement: "head", HTMLHtmlElement: "html", HTMLIFrameElement: "iframe", HTMLImageElement: "img",
  HTMLInputElement: "input", HTMLLabelElement: "label", HTMLLIElement: "li", HTMLLinkElement: "link", HTMLMetaElement: "meta",
  HTMLOptionElement: "option", HTMLParagraphElement: "p", HTMLScriptElement: "script", HTMLSelectElement: "select",
  HTMLSpanElement: "span", HTMLStyleElement: "style", HTMLTableElement: "table", HTMLTemplateElement: "template",
  HTMLTextAreaElement: "textarea", HTMLUListElement: "ul", HTMLVideoElement: "video", HTMLAudioElement: "audio",
  HTMLMediaElement: "audio video", HTMLSlotElement: "slot", HTMLDialogElement: "dialog", HTMLDetailsElement: "details", SVGElement: "svg path g circle rect use",
})) {
  const set = new Set(tags.split(" "));
  g[name] = class { static [Symbol.hasInstance](v) { return v instanceof Element && set.has(v.localName); } };
}
g.ShadowRoot = class ShadowRoot extends DocumentFragment {};
g.Image = function (width, height) { const e = g.document.createElement("img"); if (width !== undefined) e.setAttribute("width", width); if (height !== undefined) e.setAttribute("height", height); return e; };
g.Option = function (text = "", value) { const e = g.document.createElement("option"); e.textContent = text; if (value !== undefined) e.setAttribute("value", value); return e; };
g.Audio = function () { return g.document.createElement("audio"); };
g.DOMRect = class DOMRect {
  constructor(x = 0, y = 0, width = 0, height = 0) { Object.assign(this, { x, y, width, height, left: x, top: y, right: x + width, bottom: y + height }); }
};
const define = (proto, name, get, set) => Object.defineProperty(proto, name, { configurable: true, get, set: set || function () {} });
define(Element.prototype, "namespaceURI", function () { return this.localName === "svg" || this.closest("svg") ? "http://www.w3.org/2000/svg" : "http://www.w3.org/1999/xhtml"; });
define(Element.prototype, "attributes", function () {
  const list = this.getAttributeNames().map((name) => ({ name, localName: name, value: this.getAttribute(name), ownerElement: this }));
  for (const a of list) list[a.name] ??= a;
  list.getNamedItem = (n) => list.find((a) => a.name === n) || null;
  return list;
});
define(Element.prototype, "scrollTop", () => 0);
define(Element.prototype, "scrollLeft", () => 0);
define(Element.prototype, "scrollWidth", function () { return this.offsetWidth; });
define(Element.prototype, "scrollHeight", function () { return this.offsetHeight; });
define(Element.prototype, "offsetParent", function () { return this.isConnected ? this.parentElement : null; });
define(Element.prototype, "tabIndex", function () { return +(this.getAttribute("tabindex") ?? (/^(a|button|input|select|textarea)$/.test(this.localName) ? 0 : -1)); },
  function (v) { this.setAttribute("tabindex", v); });
define(HTMLTemplate(), "content", function () {
  if (this.localName !== "template") return this.getAttribute("content") ?? "";
  return wrap(rz("templateContent", this._id));
}, function (v) { this.setAttribute("content", v); });
function HTMLTemplate() { return Element.prototype; }
Object.assign(Element.prototype, {
  hasAttributes() { return this.getAttributeNames().length > 0; },
  getAttributeNS(ns, n) { return this.getAttribute(n); },
  setAttributeNS(ns, n, v) { this.setAttribute(String(n).replace(/^.*:/, ""), v); },
  removeAttributeNS(ns, n) { this.removeAttribute(n); },
  hasAttributeNS(ns, n) { return this.hasAttribute(n); },
  insertAdjacentText(where, text) { this.insertAdjacentElement(where, g.document.createTextNode(text)); },
  animate() { const a = { finished: Promise.resolve(), ready: Promise.resolve(), cancel() {}, finish() {}, play() {}, pause() {}, addEventListener() {}, removeEventListener() {} }; setTimeout(() => a.onfinish?.(), 0); return a; },
  getAnimations: () => [],
  setPointerCapture() {}, releasePointerCapture() {}, scroll() {}, scrollTo() {}, scrollBy() {},
});
Object.assign(Node.prototype, {
  getRootNode() { let n = this; while (n.parentNode) n = n.parentNode; return n; },
  isSameNode(other) { return this === other; },
  isEqualNode(other) { return !!other && (this === other || (this.nodeType === other.nodeType && (this.nodeType === 1 ? this.outerHTML === other.outerHTML : this.textContent === other.textContent))); },
  normalize() {
    for (let c = this.firstChild; c;) {
      const next = c.nextSibling;
      if (c.nodeType === 3) {
        if (next && next.nodeType === 3) { c.data += next.data; next.remove(); continue; }
        if (!c.data) c.remove();
      } else c.normalize();
      c = next;
    }
  },
  compareDocumentPosition(other) {
    if (other === this) return 0;
    const chain = (n) => { const out = []; for (; n; n = n.parentNode) out.unshift(n); return out; };
    const a = chain(this), b = chain(other);
    if (a[0] !== b[0]) return 33;
    let i = 0;
    while (a[i] === b[i] && i < a.length) i++;
    if (i === a.length) return 20;
    if (i === b.length) return 10;
    for (let n = a[i]; n; n = n.nextSibling) if (n === b[i]) return 4;
    return 2;
  },
});

// ---- traversal and ranges ----
g.NodeFilter = { FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xffffffff, SHOW_ELEMENT: 1, SHOW_TEXT: 4, SHOW_COMMENT: 128 };
class TreeWalker {
  constructor(root, show = 0xffffffff, filter = null) { this.root = root; this.whatToShow = show; this.filter = filter; this.currentNode = root; }
  _test(n) {
    if (!(this.whatToShow & (1 << (n.nodeType - 1)))) return 3;
    const f = this.filter;
    return f ? (typeof f === "function" ? f(n) : f.acceptNode(n)) : 1;
  }
  nextNode() {
    let n = this.currentNode, skip = false;
    for (;;) {
      let next = skip ? null : n.firstChild;
      for (let up = n; !next && up && up !== this.root; up = up.parentNode) next = up.nextSibling;
      if (!next) return null;
      const verdict = this._test(next);
      if (verdict === 1) return (this.currentNode = next);
      n = next;
      skip = verdict === 2;
    }
  }
  previousNode() {
    let n = this.currentNode;
    while (n !== this.root) {
      let p = n.previousSibling;
      if (p) while (p.lastChild) p = p.lastChild;
      else p = n.parentNode;
      if (!p) return null;
      n = p;
      if (this._test(n) === 1) return (this.currentNode = n);
    }
    return null;
  }
  parentNode() {
    for (let n = this.currentNode.parentNode; n && this.currentNode !== this.root; n = n.parentNode) {
      if (this._test(n) === 1) return (this.currentNode = n);
      if (n === this.root) break;
    }
    return null;
  }
}
class Range {
  constructor() { this.startContainer = this.endContainer = g.document; this.startOffset = this.endOffset = 0; }
  get collapsed() { return this.startContainer === this.endContainer && this.startOffset === this.endOffset; }
  get commonAncestorContainer() { let n = this.startContainer; while (n && !n.contains(this.endContainer)) n = n.parentNode; return n; }
  setStart(n, o) { this.startContainer = n; this.startOffset = o; }
  setEnd(n, o) { this.endContainer = n; this.endOffset = o; }
  setStartBefore(n) { this.setStart(n.parentNode, n.parentNode.childNodes.indexOf(n)); }
  setEndAfter(n) { this.setEnd(n.parentNode, n.parentNode.childNodes.indexOf(n) + 1); }
  selectNode(n) { this.setStartBefore(n); this.setEndAfter(n); }
  selectNodeContents(n) { this.setStart(n, 0); this.setEnd(n, n.childNodes.length); }
  collapse(toStart) { toStart ? this.setEnd(this.startContainer, this.startOffset) : this.setStart(this.endContainer, this.endOffset); }
  createContextualFragment(html) {
    const holder = g.document.createElement("div"), out = g.document.createDocumentFragment();
    holder.innerHTML = html;
    for (const n of holder.childNodes) out.appendChild(n);
    return out;
  }
  getBoundingClientRect() { const n = this.startContainer; return (n.nodeType === 1 ? n : n.parentElement)?.getBoundingClientRect() ?? new g.DOMRect(); }
  getClientRects() { return [this.getBoundingClientRect()]; }
  cloneRange() { return Object.assign(new Range(), this); }
  detach() {}
}
g.Range = Range;
const selection = { rangeCount: 0, isCollapsed: true, type: "None", anchorNode: null, focusNode: null, toString: () => "", removeAllRanges() {}, addRange() {}, getRangeAt: () => new Range(), collapse() {} };
g.getSelection = () => selection;
g.DOMParser = class DOMParser {
  parseFromString(text) {
    const doc = g.document.implementation.createHTMLDocument();
    const source = String(text), body = /<body[^>]*>([\s\S]*?)(<\/body>|$)/i.exec(source);
    doc.body.innerHTML = body ? body[1] : source;
    const title = /<title[^>]*>([\s\S]*?)<\/title>/i.exec(source);
    if (title) doc.head.appendChild(g.document.createElement("title")).textContent = title[1];
    doc.getElementById = (id) => doc.documentElement.querySelector("#" + CSS.escape(id));
    return doc;
  }
};
g.XMLSerializer = class XMLSerializer { serializeToString(n) { return n.outerHTML ?? n.documentElement?.outerHTML ?? n.textContent; } };
g.CSSStyleSheet = class CSSStyleSheet {
  constructor() { this.cssRules = []; }
  insertRule(rule, at = 0) { this.cssRules.splice(at, 0, { cssText: String(rule) }); return at; }
  deleteRule(at) { this.cssRules.splice(at, 1); }
  replaceSync() {}
  replace() { return Promise.resolve(this); }
};

// ---- document ----
const all = (sel) => function () { return this.querySelectorAll(sel); };
for (const [name, sel] of [["forms", "form"], ["images", "img"], ["links", "a[href],area[href]"], ["scripts", "script"]]) define(Document.prototype, name, all(sel));
define(Document.prototype, "activeElement", function () { return this.body; });
define(Document.prototype, "scrollingElement", function () { return this.documentElement; });
define(Document.prototype, "styleSheets", () => []);
define(Document.prototype, "currentScript", function () { return this.querySelector("script[data-rz-running]"); });
for (const [name, value] of [["visibilityState", "visible"], ["hidden", false], ["referrer", ""], ["compatMode", "CSS1Compat"], ["characterSet", "UTF-8"], ["charset", "UTF-8"], ["contentType", "text/html"], ["fullscreenElement", null], ["doctype", null]])
  define(Document.prototype, name, () => value);
define(Document.prototype, "domain", () => g.location.hostname);
define(Document.prototype, "fonts", () => ({ ready: Promise.resolve(), status: "loaded", load: () => Promise.resolve([]), check: () => true, add() {}, addEventListener() {}, forEach() {} }));
Object.assign(Document.prototype, {
  importNode: (node, deep) => node.cloneNode(deep),
  adoptNode: (node) => (node.remove(), node),
  createTreeWalker: (root, show, filter) => new TreeWalker(root, show, filter),
  createNodeIterator: (root, show, filter) => new TreeWalker(root, show, filter),
  createRange: () => new Range(),
  createEvent: () => new Event(""),
  getElementsByName(n) { return this.querySelectorAll('[name="' + String(n).replace(/["\\]/g, "\\$&") + '"]'); },
  elementFromPoint() { return this.body; },
  hasFocus: () => true,
  execCommand: () => false,
  getSelection: () => selection,
});

// ---- window ----
Object.assign(g.performance, {
  timeOrigin: Date.now(), mark: (name) => ({ name, startTime: rz("now"), duration: 0 }), measure: (name) => ({ name, startTime: 0, duration: 0 }),
  clearMarks() {}, clearMeasures() {}, getEntries: () => [], getEntriesByType: () => [], getEntriesByName: () => [],
  timing: { navigationStart: Date.now() }, addEventListener() {},
});
g.PerformanceObserver = class PerformanceObserver { observe() {} disconnect() {} takeRecords() { return []; } };
g.PerformanceObserver.supportedEntryTypes = [];
g.ResizeObserver = class ResizeObserver {
  constructor(callback) { this.callback = callback; this.targets = new Set(); }
  observe(target) {
    this.targets.add(target);
    setTimeout(() => {
      if (!this.targets.has(target)) return;
      const r = target.getBoundingClientRect(), size = [{ inlineSize: r.width, blockSize: r.height }];
      this.callback([{ target, contentRect: r, borderBoxSize: size, contentBoxSize: size }], this);
    }, 0);
  }
  unobserve(target) { this.targets.delete(target); }
  disconnect() { this.targets.clear(); }
};
g.screen = { get width() { return innerWidth; }, get height() { return innerHeight; }, get availWidth() { return innerWidth; }, get availHeight() { return innerHeight; }, colorDepth: 24, pixelDepth: 24, orientation: { type: "landscape-primary", addEventListener() {} } };
Object.defineProperty(g, "outerWidth", { get: () => innerWidth });
Object.defineProperty(g, "outerHeight", { get: () => innerHeight });
g.origin = undefined;
Object.defineProperty(g, "origin", { configurable: true, get: () => g.location.origin });
g.isSecureContext = true;
g.focus = g.blur = g.print = g.stop = () => {};
g.open = () => null;
g.close = () => {};
Object.assign(g.navigator, { sendBeacon: () => true, vendor: "", maxTouchPoints: 0, hardwareConcurrency: 4, doNotTrack: null, webdriver: false, plugins: [], mimeTypes: [], javaEnabled: () => false });
Object.assign(g, { MutationObserver: g.MutationObserver, TreeWalker, XMLDocument: Document, HTMLDocument: Document, CharacterData: Text });

// Shadow trees are kept detached: scripts can fill them, but only the light
// DOM is drawn.
Element.prototype.attachShadow = function (init) {
  if (this._shadow) throw new Error("NotSupportedError");
  const root = g.document.createDocumentFragment();
  Object.setPrototypeOf(root, g.ShadowRoot.prototype);
  Object.assign(root, { host: this, mode: (init && init.mode) || "open", adoptedStyleSheets: [] });
  this._shadow = root;
  return root;
};
define(Element.prototype, "shadowRoot", function () { return this._shadow && this._shadow.mode === "open" ? this._shadow : null; });
define(g.ShadowRoot.prototype, "innerHTML", () => "", function (v) {
  const holder = g.document.createElement("div");
  holder.innerHTML = v;
  this.replaceChildren(...holder.childNodes);
});
Element.prototype.attachInternals = function () {
  return { shadowRoot: this.shadowRoot, form: null, states: new Set(), setFormValue() {}, setValidity() {}, checkValidity: () => true, reportValidity: () => true };
};

// ---- interface objects ----
// Type checks for objects Rhyzen already hands out. APIs that do not exist
// (workers, IndexedDB, WebGL, WebAssembly) are left undefined on purpose, so
// that sites take their fallback.
{
  const kind = (name, test) => { g[name] ??= class { static [Symbol.hasInstance](v) { return v != null && test(v); } }; };
  const collection = (v) => Array.isArray(v) || (typeof v === "object" && typeof v.length === "number" && typeof v.item === "function");
  for (const name of ["NodeList", "HTMLCollection", "HTMLFormControlsCollection", "HTMLOptionsCollection", "RadioNodeList", "FileList", "StyleSheetList"]) kind(name, collection);
  kind("DOMTokenList", (v) => typeof v.add === "function" && typeof v.toggle === "function");
  kind("NamedNodeMap", (v) => typeof v.getNamedItem === "function");
  kind("CSSStyleDeclaration", (v) => typeof v.setProperty === "function" && typeof v.getPropertyValue === "function");
  kind("DOMStringMap", (v) => typeof v === "object");
  kind("Window", (v) => v === g);
  kind("Storage", (v) => v === g.localStorage || v === g.sessionStorage);
  kind("Navigator", (v) => v === g.navigator);
  kind("Location", (v) => v === g.location);
  kind("History", (v) => v === g.history);
  kind("Screen", (v) => v === g.screen);
  kind("Performance", (v) => v === g.performance);
  kind("Crypto", (v) => v === g.crypto);
  kind("CustomElementRegistry", (v) => v === g.customElements);
  kind("DocumentType", (v) => v.nodeType === 10);
  kind("Attr", (v) => v.ownerElement !== undefined && typeof v.name === "string");
  for (const [name, tags] of Object.entries({
    HTMLBRElement: "br", HTMLBaseElement: "base", HTMLDListElement: "dl", HTMLDataElement: "data", HTMLDataListElement: "datalist",
    HTMLEmbedElement: "embed", HTMLFieldSetElement: "fieldset", HTMLHRElement: "hr", HTMLHeadingElement: "h1 h2 h3 h4 h5 h6",
    HTMLLegendElement: "legend", HTMLMapElement: "map", HTMLMenuElement: "menu", HTMLMeterElement: "meter", HTMLModElement: "ins del",
    HTMLOListElement: "ol", HTMLObjectElement: "object", HTMLOptGroupElement: "optgroup", HTMLOutputElement: "output",
    HTMLPictureElement: "picture", HTMLPreElement: "pre", HTMLProgressElement: "progress", HTMLQuoteElement: "blockquote q",
    HTMLSourceElement: "source", HTMLTableCellElement: "td th", HTMLTableRowElement: "tr", HTMLTableSectionElement: "thead tbody tfoot",
    HTMLTimeElement: "time", HTMLTitleElement: "title", HTMLTrackElement: "track", SVGSVGElement: "svg", SVGGraphicsElement: "svg g path circle rect",
  })) {
    const set = new Set(tags.split(" "));
    kind(name, (v) => v instanceof Element && set.has(v.localName));
  }
  g.DOMException ??= class DOMException extends Error {
    constructor(message = "", name = "Error") {
      super(message);
      Object.defineProperty(this, "name", { configurable: true, writable: true, value: name });
      this.code = { IndexSizeError: 1, HierarchyRequestError: 3, NotFoundError: 8, NotSupportedError: 9, InvalidStateError: 11, SyntaxError: 12, SecurityError: 18, AbortError: 20, QuotaExceededError: 22, TimeoutError: 23, DataCloneError: 25 }[name] ?? 0;
    }
  };
  for (const [name, value] of Object.entries({ name: "", status: "", closed: false, length: 0, frameElement: null, opener: null, screenX: 0, screenY: 0, crossOriginIsolated: false })) {
    if (!(name in g)) g[name] = value;
  }
  g.frames ??= g;
}

// ---- select and option ----
{
  const options = (s) => [...s.querySelectorAll("option")];
  const extend = (name, descriptor) => { if (!(name in Element.prototype)) Object.defineProperty(Element.prototype, name, { configurable: true, ...descriptor }); };
  extend("options", { get() { return this.localName === "select" || this.localName === "datalist" ? options(this) : undefined; } });
  extend("selectedOptions", { get() { if (this.localName !== "select") return undefined; const all = options(this); const chosen = all.filter((o) => o.selected); return chosen.length || this.hasAttribute("multiple") ? chosen : all.slice(0, 1); } });
  extend("selectedIndex", {
    get() { if (this.localName !== "select") return undefined; const all = options(this); const at = all.findIndex((o) => o.selected); return at >= 0 ? at : all.length ? 0 : -1; },
    set(v) { if (this.localName === "select") options(this).forEach((o, i) => o.toggleAttribute("selected", i === Number(v))); },
  });
  extend("add", { writable: true, value(option, before) { this.insertBefore(option, (typeof before === "number" ? options(this)[before] : before) ?? null); } });
  extend("text", { get() { return this.textContent; }, set(v) { this.textContent = v; } });
}

// ---- streams ----
// Without backpressure: chunks queue until they are read.
{
  class ReadableStream {
    constructor(source = {}) {
      this._queue = []; this._waiting = []; this._state = "open"; this._reader = null; this._source = source; this._pulling = false;
      const stream = this;
      this._controller = {
        get desiredSize() { return 1 - stream._queue.length; },
        enqueue(chunk) {
          if (stream._state !== "open") throw new TypeError("stream is not open");
          const next = stream._waiting.shift();
          next ? next.resolve({ done: false, value: chunk }) : stream._queue.push(chunk);
        },
        close() { if (stream._state === "open") { stream._state = "closed"; stream._waiting.splice(0).forEach((w) => w.resolve({ done: true, value: undefined })); } },
        error(reason) { if (stream._state === "open") { stream._state = "errored"; stream._error = reason; stream._queue.length = 0; stream._waiting.splice(0).forEach((w) => w.reject(reason)); } },
      };
      this._started = Promise.resolve(source.start?.(this._controller));
      this._started.catch((e) => this._controller.error(e));
    }
    get locked() { return this._reader !== null; }
    _read() {
      if (this._queue.length) return Promise.resolve({ done: false, value: this._queue.shift() });
      if (this._state === "closed") return Promise.resolve({ done: true, value: undefined });
      if (this._state === "errored") return Promise.reject(this._error);
      const result = new Promise((resolve, reject) => this._waiting.push({ resolve, reject }));
      this._pull();
      return result;
    }
    _pull() {
      if (this._pulling || !this._source.pull) return;
      this._pulling = true;
      this._started.then(() => this._state === "open" && this._source.pull(this._controller)).then(
        () => { this._pulling = false; if (this._waiting.length) this._pull(); },
        (e) => this._controller.error(e),
      );
    }
    getReader() {
      if (this._reader) throw new TypeError("stream is locked");
      const stream = this;
      const reader = {
        read() { return stream._reader === reader ? stream._read() : Promise.reject(new TypeError("reader was released")); },
        releaseLock() { if (stream._reader === reader) stream._reader = null; },
        cancel(reason) { return stream._cancel(reason); },
        get closed() { return stream._started.then(() => undefined); },
      };
      return (this._reader = reader);
    }
    _cancel(reason) {
      this._queue.length = 0;
      this._controller.close();
      return Promise.resolve(this._source.cancel?.(reason)).then(() => undefined);
    }
    cancel(reason) { return this.locked ? Promise.reject(new TypeError("stream is locked")) : this._cancel(reason); }
    async pipeTo(destination) {
      const reader = this.getReader(), writer = destination.getWriter();
      try {
        for (;;) {
          const { done, value } = await reader.read();
          if (done) break;
          await writer.write(value);
        }
        await writer.close();
      } catch (e) {
        await writer.abort(e);
        throw e;
      } finally {
        reader.releaseLock();
      }
    }
    pipeThrough({ writable, readable }) { this.pipeTo(writable).catch(() => {}); return readable; }
    tee() {
      const reader = this.getReader(), ends = [];
      const pull = () => reader.read().then(({ done, value }) => ends.forEach((c) => (done ? c.close() : c.enqueue(value))));
      return [0, 1].map(() => new ReadableStream({ start: (c) => { ends.push(c); }, pull }));
    }
    async *[Symbol.asyncIterator]() {
      const reader = this.getReader();
      try {
        for (;;) {
          const { done, value } = await reader.read();
          if (done) return;
          yield value;
        }
      } finally {
        reader.releaseLock();
      }
    }
  }
  class WritableStream {
    constructor(sink = {}) { this._sink = sink; this._tail = Promise.resolve(sink.start?.(this)); }
    getWriter() {
      const then = (step) => (this._tail = this._tail.then(step));
      return {
        ready: Promise.resolve(),
        write: (chunk) => then(() => this._sink.write?.(chunk, this)),
        close: () => then(() => this._sink.close?.()),
        abort: (reason) => Promise.resolve(this._sink.abort?.(reason)),
        releaseLock() {},
      };
    }
  }
  class TransformStream {
    constructor(transformer = {}) {
      let out;
      this.readable = new ReadableStream({ start: (c) => { out = c; } });
      const controller = { enqueue: (chunk) => out.enqueue(chunk), error: (e) => out.error(e), terminate: () => out.close() };
      this.writable = new WritableStream({
        start: () => transformer.start?.(controller),
        write: (chunk) => (transformer.transform ? transformer.transform(chunk, controller) : controller.enqueue(chunk)),
        close: async () => { await transformer.flush?.(controller); out.close(); },
        abort: (e) => out.error(e),
      });
    }
  }
  g.ReadableStream = ReadableStream;
  g.WritableStream = WritableStream;
  g.TransformStream = TransformStream;
  g.TextDecoderStream = class TextDecoderStream extends TransformStream {
    constructor(label) {
      // A character split between two chunks is held back for the next one.
      const decoder = new g.TextDecoder(label);
      let rest = new Uint8Array(0);
      super({
        transform(chunk, c) {
          const bytes = new Uint8Array(rest.length + chunk.byteLength);
          bytes.set(rest);
          bytes.set(ArrayBuffer.isView(chunk) ? new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength) : new Uint8Array(chunk), rest.length);
          let end = bytes.length, start = end - 1;
          while (start >= 0 && end - start < 4 && (bytes[start] & 0xc0) === 0x80) start--;
          const lead = bytes[start];
          const need = lead >= 0xf0 ? 4 : lead >= 0xe0 ? 3 : lead >= 0xc0 ? 2 : 1;
          if (start >= 0 && end - start < need) end = start;
          rest = bytes.slice(end);
          if (end) c.enqueue(decoder.decode(bytes.subarray(0, end)));
        },
        flush(c) { if (rest.length) c.enqueue(decoder.decode(rest)); },
      });
      this.encoding = "utf-8";
    }
  };
  g.TextEncoderStream = class TextEncoderStream extends TransformStream {
    constructor() {
      const encoder = new g.TextEncoder();
      super({ transform(chunk, c) { c.enqueue(encoder.encode(String(chunk))); } });
      this.encoding = "utf-8";
    }
  };
  // The whole body has arrived by now, so it comes as one chunk.
  Object.defineProperty(Response.prototype, "body", {
    configurable: true,
    get() {
      if (this._empty) return null;
      this._stream ??= new ReadableStream({
        start: (c) => { this.bodyUsed = true; if (this._body) c.enqueue(new g.TextEncoder().encode(this._body)); c.close(); },
      });
      return this._stream;
    },
  });
}
