// Web APIs built on the single native entry point `__rz(op, ...args)`.
(function (g) {
"use strict";
const rz = g.__rz;
delete g.__rz;

const wrappers = new Map();
const listeners = new WeakMap();

// ---- events ----
class Event {
  constructor(type, init) {
    this.type = String(type);
    this.bubbles = !!(init && init.bubbles);
    this.cancelable = !!(init && init.cancelable);
    this.defaultPrevented = false;
    this.target = null;
    this.currentTarget = null;
    this.timeStamp = rz("now");
    this._stop = false;
    this._now = false;
  }
  preventDefault() { if (this.cancelable) this.defaultPrevented = true; }
  stopPropagation() { this._stop = true; }
  stopImmediatePropagation() { this._stop = this._now = true; }
}
class CustomEvent extends Event {
  constructor(type, init) { super(type, init); this.detail = init ? init.detail : null; }
}

function report(e) { rz("log", "error", "Uncaught " + (e && e.stack ? e + "\n" + e.stack : String(e))); }

class EventTarget {
  addEventListener(type, fn, options) {
    if (!fn) return;
    let map = listeners.get(this);
    if (!map) listeners.set(this, (map = new Map()));
    let list = map.get(type);
    if (!list) map.set(type, (list = []));
    const capture = options === true || !!(options && options.capture);
    if (!list.some((l) => l.fn === fn && l.capture === capture))
      list.push({ fn, capture, once: !!(options && options.once) });
  }
  removeEventListener(type, fn, options) {
    const list = listeners.get(this)?.get(type);
    if (!list) return;
    const capture = options === true || !!(options && options.capture);
    const i = list.findIndex((l) => l.fn === fn && l.capture === capture);
    if (i >= 0) list.splice(i, 1);
  }
  _handler(type) {
    return this["_on" + type];
  }
  _fire(event, capture) {
    event.currentTarget = this;
    for (const l of [...(listeners.get(this)?.get(event.type) || [])]) {
      if (capture !== null && l.capture !== capture) continue;
      if (l.once) this.removeEventListener(event.type, l.fn, l.capture);
      try {
        typeof l.fn === "function" ? l.fn.call(this, event) : l.fn.handleEvent(event);
      } catch (e) { report(e); }
      if (event._now) return;
    }
    if (capture !== true) {
      const h = this._handler(event.type);
      if (typeof h === "function") {
        try { if (h.call(this, event) === false) event.preventDefault(); } catch (e) { report(e); }
      }
    }
  }
  dispatchEvent(event) {
    event.target = this;
    const path = [];
    for (let n = this._parentTarget(); n; n = n._parentTarget()) path.push(n);
    for (let i = path.length - 1; i >= 0 && !event._stop; i--) path[i]._fire(event, true);
    if (!event._stop) this._fire(event, null);
    if (event.bubbles) for (let i = 0; i < path.length && !event._stop; i++) path[i]._fire(event, false);
    event.currentTarget = null;
    return !event.defaultPrevented;
  }
  _parentTarget() { return null; }
}

const EVENTS = ["click", "input", "change", "submit", "load", "error", "keydown", "keyup", "mouseover", "mouseout",
  "mousedown", "mouseup", "focus", "blur", "scroll", "resize", "popstate", "hashchange", "message", "messageerror"];
function eventProps(proto) {
  for (const name of EVENTS) {
    Object.defineProperty(proto, "on" + name, {
      configurable: true,
      get() { return this._handler(name) || null; },
      set(v) { this["_on" + name] = v; },
    });
  }
}

// ---- nodes ----
function wrap(id) {
  if (id === null || id === undefined) return null;
  let w = wrappers.get(id);
  if (!w) {
    const type = rz("type", id);
    const Class = type === 1 ? (rz("tag", id) === "canvas" ? HTMLCanvasElement : Element)
      : type === 3 ? Text : type === 8 ? Comment : type === 11 ? DocumentFragment : Node;
    w = new Class(id);
    wrappers.set(id, w);
  }
  return w;
}
const wrapAll = (ids) => ids.map(wrap);
const nodeArg = (n) => (n instanceof Node ? n._id : new Text(rz("createText", String(n)))._id);

// The element a custom element's constructor is about to take over.
let upgrading = null;

class Node extends EventTarget {
  constructor(id) {
    super();
    this._id = id ?? upgrading;
    // A constructor that looks its own element up must get itself.
    if (id === undefined && upgrading !== null) wrappers.set(this._id, this);
    upgrading = null;
    // `new MyElement()` makes its own element.
    if (this._id === null) {
      const name = g.customElements?.getName(new.target);
      if (!name) throw new TypeError("Illegal constructor");
      this._id = rz("createElement", name);
      wrappers.set(this._id, this);
      upgraded.add(this);
    }
  }
  get nodeType() { return rz("type", this._id); }
  get nodeName() { const t = this.nodeType; return t === 1 ? this.tagName : t === 3 ? "#text" : t === 8 ? "#comment" : "#document"; }
  get parentNode() { return wrap(rz("rel", this._id, "parent")); }
  get parentElement() { const p = this.parentNode; return p && p.nodeType === 1 ? p : null; }
  get firstChild() { return wrap(rz("rel", this._id, "first")); }
  get lastChild() { return wrap(rz("rel", this._id, "last")); }
  get nextSibling() { return wrap(rz("rel", this._id, "next")); }
  get previousSibling() { return wrap(rz("rel", this._id, "prev")); }
  get nextElementSibling() { let n = this.nextSibling; while (n && n.nodeType !== 1) n = n.nextSibling; return n; }
  get previousElementSibling() { let n = this.previousSibling; while (n && n.nodeType !== 1) n = n.previousSibling; return n; }
  get childNodes() { return wrapAll(rz("children", this._id)); }
  get children() { return this.childNodes.filter((n) => n.nodeType === 1); }
  get firstElementChild() { return this.children[0] || null; }
  get lastElementChild() { const c = this.children; return c[c.length - 1] || null; }
  get childElementCount() { return this.children.length; }
  get ownerDocument() { return g.document; }
  get isConnected() { return rz("connected", this._id); }
  get textContent() { return rz("text", this._id); }
  set textContent(v) { rz("setText", this._id, v === null ? "" : String(v)); }
  get nodeValue() { const t = this.nodeType; return t === 3 || t === 8 ? this.textContent : null; }
  set nodeValue(v) { const t = this.nodeType; if (t === 3 || t === 8) this.textContent = v; }
  _parentTarget() { return this.parentNode || (this._id === 0 ? g : null); }
  appendChild(child) { return this.insertBefore(child, null); }
  insertBefore(child, ref) {
    if (!rz("insert", this._id, child._id, ref ? ref._id : null)) throw new Error("HierarchyRequestError");
    scriptInserted(child);
    return child;
  }
  removeChild(child) {
    if (child.parentNode !== this) throw new Error("NotFoundError");
    rz("remove", child._id);
    return child;
  }
  replaceChild(child, old) { this.insertBefore(child, old); if (child !== old) this.removeChild(old); return old; }
  remove() { rz("remove", this._id); }
  append(...nodes) { for (const n of nodes) this.appendChild(wrap(nodeArg(n))); }
  prepend(...nodes) { const first = this.firstChild; for (const n of nodes) this.insertBefore(wrap(nodeArg(n)), first); }
  before(...nodes) { const p = this.parentNode; if (p) for (const n of nodes) p.insertBefore(wrap(nodeArg(n)), this); }
  after(...nodes) { const p = this.parentNode, next = this.nextSibling; if (p) for (const n of nodes) p.insertBefore(wrap(nodeArg(n)), next); }
  replaceWith(...nodes) { this.before(...nodes); this.remove(); }
  replaceChildren(...nodes) { rz("setText", this._id, ""); this.append(...nodes); }
  hasChildNodes() { return this.firstChild !== null; }
  contains(other) { for (let n = other; n; n = n.parentNode) if (n === this) return true; return false; }
  cloneNode(deep) { return wrap(rz("clone", this._id, !!deep)); }
  querySelectorAll(sel) { return wrapAll(rz("query", this._id, String(sel))); }
  querySelector(sel) { return this.querySelectorAll(sel)[0] || null; }
  getElementsByTagName(tag) { return this.querySelectorAll(tag === "*" ? "*" : String(tag)); }
  getElementsByClassName(names) {
    const sel = String(names).trim().split(/\s+/).filter(Boolean).map((c) => "." + CSS.escape(c)).join("");
    return sel ? this.querySelectorAll(sel) : [];
  }
}
eventProps(Node.prototype);
class Text extends Node {
  get data() { return this.textContent; }
  set data(v) { this.textContent = v; }
}
class Comment extends Text {}
class DocumentFragment extends Node {}

function scriptInserted(node) {
  if (node.nodeType === 1 && node.isConnected) rz("inserted", node._id);
}

const camelToDash = (s) => s.startsWith("--") ? s : s.replace(/[A-Z]/g, (c) => "-" + c.toLowerCase());
function styleProxy(el) {
  const read = () => {
    const map = new Map();
    for (const d of (el.getAttribute("style") || "").split(";")) {
      const i = d.indexOf(":");
      if (i > 0) map.set(d.slice(0, i).trim().toLowerCase(), d.slice(i + 1).trim());
    }
    return map;
  };
  const write = (map) => el.setAttribute("style", [...map].map(([k, v]) => k + ": " + v).join("; "));
  const api = {
    getPropertyValue: (n) => read().get(n) || "",
    setProperty(n, v) { const m = read(); v === "" || v === null ? m.delete(n) : m.set(n, String(v)); write(m); },
    removeProperty(n) { const m = read(); m.delete(n); write(m); },
  };
  return new Proxy(api, {
    get(t, p) {
      if (p in t) return t[p];
      if (typeof p !== "string") return undefined;
      return p === "cssText" ? el.getAttribute("style") || "" : read().get(camelToDash(p)) || "";
    },
    set(t, p, v) {
      p === "cssText" ? el.setAttribute("style", String(v)) : t.setProperty(camelToDash(p), v);
      return true;
    },
  });
}

class ClassList {
  constructor(el) { this.el = el; }
  _get() { return (this.el.getAttribute("class") || "").split(/\s+/).filter(Boolean); }
  _set(l) { this.el.setAttribute("class", l.join(" ")); }
  get length() { return this._get().length; }
  contains(c) { return this._get().includes(c); }
  add(...cs) { const l = this._get(); for (const c of cs) if (!l.includes(c)) l.push(c); this._set(l); }
  remove(...cs) { this._set(this._get().filter((c) => !cs.includes(c))); }
  toggle(c, force) {
    const want = force === undefined ? !this.contains(c) : !!force;
    want ? this.add(c) : this.remove(c);
    return want;
  }
  replace(a, b) { if (!this.contains(a)) return false; this.remove(a); this.add(b); return true; }
  item(i) { return this._get()[i] ?? null; }
  forEach(f, t) { this._get().forEach(f, t); }
  [Symbol.iterator]() { return this._get()[Symbol.iterator](); }
  toString() { return this.el.getAttribute("class") || ""; }
}

class Element extends Node {
  get tagName() { return rz("tag", this._id).toUpperCase(); }
  get localName() { return rz("tag", this._id); }
  _handler(type) {
    const own = this["_on" + type];
    if (own !== undefined) return own;
    const src = this.getAttribute("on" + type);
    return src === null ? undefined : rz("handler", this.getAttribute("nonce"), src);
  }
  getAttribute(n) { return rz("attr", this._id, String(n).toLowerCase()); }
  setAttribute(n, v) { rz("setAttr", this._id, String(n).toLowerCase(), String(v)); }
  removeAttribute(n) { rz("removeAttr", this._id, String(n).toLowerCase()); }
  hasAttribute(n) { return this.getAttribute(n) !== null; }
  toggleAttribute(n, force) {
    const want = force === undefined ? !this.hasAttribute(n) : !!force;
    want ? this.setAttribute(n, "") : this.removeAttribute(n);
    return want;
  }
  getAttributeNames() { return rz("attrNames", this._id); }
  get classList() { return new ClassList(this); }
  get style() { return styleProxy(this); }
  set style(v) { this.setAttribute("style", v); }
  get dataset() {
    const el = this, name = (p) => "data-" + camelToDash(p);
    return new Proxy({}, {
      get: (_, p) => (typeof p === "string" ? el.getAttribute(name(p)) ?? undefined : undefined),
      set: (_, p, v) => (el.setAttribute(name(p), v), true),
      has: (_, p) => el.hasAttribute(name(p)),
      deleteProperty: (_, p) => (el.removeAttribute(name(p)), true),
    });
  }
  get innerHTML() { return rz("html", this._id); }
  set innerHTML(v) { rz("setHtml", this._id, String(v)); }
  get outerHTML() { return rz("outerHtml", this._id); }
  get nonce() { return this.getAttribute("nonce") ?? ""; }
  set nonce(v) { this.setAttribute("nonce", v); }
  get innerText() { return this.textContent; }
  set innerText(v) { this.textContent = v; }
  insertAdjacentHTML(where, html) {
    const t = g.document.createElement(where === "beforebegin" || where === "afterend" ? this.parentNode.localName || "div" : this.localName);
    t.innerHTML = html;
    const nodes = t.childNodes;
    if (where === "beforebegin") this.before(...nodes);
    else if (where === "afterbegin") this.prepend(...nodes);
    else if (where === "beforeend") this.append(...nodes);
    else if (where === "afterend") this.after(...nodes);
  }
  insertAdjacentElement(where, el) {
    if (where === "beforebegin") this.before(el);
    else if (where === "afterbegin") this.prepend(el);
    else if (where === "beforeend") this.append(el);
    else if (where === "afterend") this.after(el);
    return el;
  }
  matches(sel) { return rz("matches", this._id, String(sel)); }
  closest(sel) { for (let n = this; n && n.nodeType === 1; n = n.parentNode) if (n.matches(sel)) return n; return null; }
  getBoundingClientRect() {
    const [x, y, width, height] = rz("rect", this._id);
    return { x, y, width, height, left: x, top: y, right: x + width, bottom: y + height };
  }
  getClientRects() {
    const r = this.getBoundingClientRect();
    return r.width || r.height ? [r] : [];
  }
  get offsetWidth() { return this.getBoundingClientRect().width; }
  get offsetHeight() { return this.getBoundingClientRect().height; }
  get offsetLeft() { return this.getBoundingClientRect().x; }
  get offsetTop() { return this.getBoundingClientRect().y; }
  get clientWidth() { return this.offsetWidth; }
  get clientHeight() { return this.offsetHeight; }
  focus() {}
  blur() {}
  scrollIntoView() {}
  click() {
    if (this.dispatchEvent(new Event("click", { bubbles: true, cancelable: true }))) rz("activate", this._id);
  }
  get value() {
    const t = this.localName;
    if (t === "textarea") return this.getAttribute("value") ?? this.textContent;
    if (t === "select") {
      const o = this.querySelector("option[selected]") || this.querySelector("option");
      return o ? o.getAttribute("value") ?? o.textContent : "";
    }
    return this.getAttribute("value") ?? "";
  }
  set value(v) {
    if (this.localName === "select") {
      for (const o of this.querySelectorAll("option")) o.toggleAttribute("selected", (o.getAttribute("value") ?? o.textContent) === String(v));
    } else this.setAttribute("value", v === null ? "" : v);
  }
  get href() { const h = this.getAttribute("href"); return h === null ? "" : rz("resolve", h) ?? h; }
  set href(v) { this.setAttribute("href", v); }
  get src() { const h = this.getAttribute("src"); return h === null ? "" : rz("resolve", h) ?? h; }
  set src(v) { this.setAttribute("src", v); scriptInserted(this); }
  submit() { rz("submit", this._id); }
}
for (const [prop, attr] of [["id", "id"], ["className", "class"], ["name", "name"], ["type", "type"], ["title", "title"],
  ["rel", "rel"], ["alt", "alt"], ["placeholder", "placeholder"]]) {
  Object.defineProperty(Element.prototype, prop, {
    configurable: true,
    get() { return this.getAttribute(attr) ?? ""; },
    set(v) { this.setAttribute(attr, v); },
  });
}
for (const attr of ["checked", "disabled", "hidden", "selected"]) {
  Object.defineProperty(Element.prototype, attr, {
    configurable: true,
    get() { return this.hasAttribute(attr); },
    set(v) { this.toggleAttribute(attr, !!v); },
  });
}

// ---- canvas 2D (no text, images or gradients yet) ----
class CanvasRenderingContext2D {
  constructor(canvas) {
    this.canvas = canvas;
    this.fillStyle = "#000";
    this.strokeStyle = "#000";
    this.lineWidth = 1;
    this.globalAlpha = 1;
    this._m = [1, 0, 0, 1, 0, 0];
    this._path = [];
    this._stack = [];
  }
  _draw(kind, path, style, width) {
    rz("draw", this.canvas._id, kind, path, String(style), Number(width), Number(this.globalAlpha), ...this._m);
  }
  fillRect(x, y, w, h) { this._draw("fill", ["R", +x, +y, +w, +h], this.fillStyle, 0); }
  clearRect(x, y, w, h) { this._draw("clear", ["R", +x, +y, +w, +h], "#000", 0); }
  strokeRect(x, y, w, h) { this._draw("stroke", ["R", +x, +y, +w, +h], this.strokeStyle, this.lineWidth); }
  beginPath() { this._path = []; }
  moveTo(x, y) { this._path.push("M", +x, +y); }
  lineTo(x, y) { this._path.push("L", +x, +y); }
  quadraticCurveTo(a, b, x, y) { this._path.push("Q", +a, +b, +x, +y); }
  bezierCurveTo(a, b, c, d, x, y) { this._path.push("C", +a, +b, +c, +d, +x, +y); }
  rect(x, y, w, h) { this._path.push("R", +x, +y, +w, +h); }
  arc(x, y, r, a0, a1, ccw) {
    let sweep = a1 - a0;
    const tau = Math.PI * 2;
    if (!ccw) sweep = sweep >= tau ? tau : ((sweep % tau) + tau) % tau;
    else sweep = sweep <= -tau ? -tau : ((sweep % tau) - tau) % tau;
    const steps = Math.max(2, Math.ceil(Math.abs(sweep) / 0.1));
    for (let i = 0; i <= steps; i++) {
      const a = a0 + (sweep * i) / steps;
      this._path.push(i === 0 && this._path.length === 0 ? "M" : "L", x + r * Math.cos(a), y + r * Math.sin(a));
    }
  }
  closePath() { this._path.push("Z"); }
  fill() { this._draw("fill", this._path, this.fillStyle, 0); }
  stroke() { this._draw("stroke", this._path, this.strokeStyle, this.lineWidth); }
  save() { this._stack.push([this.fillStyle, this.strokeStyle, this.lineWidth, this.globalAlpha, [...this._m]]); }
  restore() {
    const s = this._stack.pop();
    if (s) [this.fillStyle, this.strokeStyle, this.lineWidth, this.globalAlpha, this._m] = s;
  }
  setTransform(a, b, c, d, e, f) { this._m = [a, b, c, d, e, f]; }
  resetTransform() { this._m = [1, 0, 0, 1, 0, 0]; }
  transform(a, b, c, d, e, f) {
    const [p, q, r, s, t, u] = this._m;
    this._m = [p * a + r * b, q * a + s * b, p * c + r * d, q * c + s * d, p * e + r * f + t, q * e + s * f + u];
  }
  translate(x, y) { this.transform(1, 0, 0, 1, x, y); }
  scale(x, y) { this.transform(x, 0, 0, y, 0, 0); }
  rotate(a) { this.transform(Math.cos(a), Math.sin(a), -Math.sin(a), Math.cos(a), 0, 0); }
}
class HTMLCanvasElement extends Element {
  // WebGL is not implemented yet, so only "2d" yields a context.
  getContext(kind) {
    if (kind !== "2d") return null;
    return this._ctx || (this._ctx = new CanvasRenderingContext2D(this));
  }
  get width() { return +(this.getAttribute("width") ?? 300); }
  set width(v) { this.setAttribute("width", v); rz("resetCanvas", this._id); }
  get height() { return +(this.getAttribute("height") ?? 150); }
  set height(v) { this.setAttribute("height", v); rz("resetCanvas", this._id); }
}

// ---- document ----
class Document extends Node {
  get nodeType() { return 9; }
  get documentElement() { return this.children[0] || null; }
  get head() { return this.querySelector("head"); }
  get body() { return this.querySelector("body"); }
  get title() { const t = this.querySelector("title"); return t ? t.textContent.trim() : ""; }
  set title(v) {
    let t = this.querySelector("title");
    if (!t) (this.head || this.documentElement).appendChild((t = this.createElement("title")));
    t.textContent = v;
  }
  get cookie() { return rz("cookie"); }
  set cookie(v) { rz("setCookie", String(v)); }
  get URL() { return rz("url"); }
  get documentURI() { return rz("url"); }
  get location() { return g.location; }
  set location(v) { g.location.href = v; }
  get readyState() { return readyState; }
  get defaultView() { return g; }
  get textContent() { return null; }
  getElementById(id) { return wrap(rz("byId", String(id))); }
  createElement(tag) { return wrap(rz("createElement", String(tag))); }
  createElementNS(ns, tag) { return this.createElement(tag); }
  createTextNode(t) { return wrap(rz("createText", String(t))); }
  createComment(t) { return wrap(rz("createComment", String(t))); }
  createDocumentFragment() { return wrap(rz("createFragment")); }
  get implementation() {
    const doc = this;
    return {
      // A detached tree with the parts scripts use to parse markup safely.
      createHTMLDocument(title) {
        const html = doc.createElement("html");
        const head = html.appendChild(doc.createElement("head"));
        const body = html.appendChild(doc.createElement("body"));
        if (title !== undefined) head.appendChild(doc.createElement("title")).textContent = String(title);
        return {
          nodeType: 9,
          documentElement: html,
          head,
          body,
          defaultView: null,
          createElement: (tag) => doc.createElement(tag),
          createElementNS: (ns, tag) => doc.createElement(tag),
          createTextNode: (text) => doc.createTextNode(text),
          createComment: (text) => doc.createComment(text),
          createDocumentFragment: () => doc.createDocumentFragment(),
          querySelector: (s) => html.querySelector(s),
          querySelectorAll: (s) => html.querySelectorAll(s),
          getElementsByTagName: (t) => html.getElementsByTagName(t),
        };
      },
      hasFeature: () => true,
    };
  }
  write(...s) {
    if (!this.body) return;
    const t = this.createElement("body");
    t.innerHTML = s.join("");
    rz("written", t._id);
    this.body.append(...t.childNodes);
  }
  _parentTarget() { return g; }
}
let readyState = "loading";

// ---- timers and tasks ----
let timers = new Map(), nextTimer = 1, seq = 0;
function addTimer(fn, delay, args, repeat) {
  const id = nextTimer++;
  delay = Math.max(repeat ? 4 : 0, +delay || 0);
  timers.set(id, { fn, due: rz("now") + delay, delay, args, repeat, seq: seq++ });
  return id;
}
g.setTimeout = (fn, d, ...a) => addTimer(fn, d, a, false);
g.setInterval = (fn, d, ...a) => addTimer(fn, d, a, true);
g.clearTimeout = g.clearInterval = (id) => { timers.delete(id); };
g.requestAnimationFrame = (fn) => addTimer(() => fn(rz("now")), 16, [], false);
g.cancelAnimationFrame = g.clearTimeout;
g.queueMicrotask = (fn) => { Promise.resolve().then(fn).catch(report); };

// ---- location and history ----
const parts = () => rz("parseUrl", rz("url"));
g.location = {
  get href() { return rz("url"); },
  set href(v) { rz("navigate", String(v), false); },
  assign(v) { rz("navigate", String(v), false); },
  replace(v) { rz("navigate", String(v), true); },
  reload() { rz("reload"); },
  toString() { return rz("url"); },
};
for (const k of ["protocol", "host", "hostname", "port", "pathname", "search", "hash", "origin"]) {
  Object.defineProperty(g.location, k, {
    enumerable: true,
    get() { return parts()[k]; },
    set(v) {
      if (k !== "hash" && k !== "pathname" && k !== "search") return;
      const p = parts();
      p[k] = String(v);
      if (k === "hash" && v && v[0] !== "#") p.hash = "#" + v;
      rz("navigate", p.origin + p.pathname + p.search + p.hash, false);
    },
  });
}
g.history = {
  state: null,
  length: 1,
  pushState(s, _, url) { if (url !== undefined && url !== null) rz("setUrl", String(url)); this.state = s; },
  replaceState(s, t, url) { this.pushState(s, t, url); },
  back() { rz("go", -1); },
  forward() { rz("go", 1); },
  go(n) { rz("go", n | 0); },
};

// ---- URL ----
class URLSearchParams {
  constructor(init = "") {
    this._l = [];
    const dec = (s) => { try { return decodeURIComponent(s.replace(/\+/g, " ")); } catch { return s; } };
    if (typeof init === "string") {
      for (const p of init.replace(/^\?/, "").split("&")) {
        if (!p) continue;
        const i = p.indexOf("=");
        this._l.push(i < 0 ? [dec(p), ""] : [dec(p.slice(0, i)), dec(p.slice(i + 1))]);
      }
    } else for (const [k, v] of Array.isArray(init) ? init : Object.entries(init)) this._l.push([String(k), String(v)]);
  }
  get(k) { const e = this._l.find((e) => e[0] === k); return e ? e[1] : null; }
  getAll(k) { return this._l.filter((e) => e[0] === k).map((e) => e[1]); }
  has(k) { return this._l.some((e) => e[0] === k); }
  append(k, v) { this._l.push([String(k), String(v)]); }
  delete(k) { this._l = this._l.filter((e) => e[0] !== k); }
  set(k, v) { this.delete(k); this.append(k, v); }
  forEach(f) { for (const [k, v] of this._l) f(v, k, this); }
  entries() { return this._l[Symbol.iterator](); }
  [Symbol.iterator]() { return this.entries(); }
  toString() {
    const enc = (s) => encodeURIComponent(s).replace(/%20/g, "+");
    return this._l.map(([k, v]) => enc(k) + "=" + enc(v)).join("&");
  }
}
class URL {
  constructor(url, base) {
    const p = rz("parseUrl", String(url), base === undefined ? null : String(base));
    if (!p) throw new TypeError("Invalid URL: " + url);
    Object.assign(this, p);
    this.searchParams = new URLSearchParams(p.search);
  }
  toString() {
    const q = this.searchParams.toString();
    const auth = this.href.slice(0, this.href.length);
    if (q === new URLSearchParams(this.search).toString()) return auth;
    return this.href.split(/[?#]/)[0] + (q ? "?" + q : "") + this.hash;
  }
}

// ---- fetch ----
const pending = new Map();
let nextFetch = 1;
class Headers {
  constructor(init) {
    this._m = new Map();
    if (init) for (const [k, v] of init instanceof Headers ? init._m : Array.isArray(init) ? init : Object.entries(init)) this.append(k, v);
  }
  append(k, v) { k = String(k).toLowerCase(); this._m.set(k, this._m.has(k) ? this._m.get(k) + ", " + v : String(v)); }
  set(k, v) { this._m.set(String(k).toLowerCase(), String(v)); }
  get(k) { return this._m.get(String(k).toLowerCase()) ?? null; }
  has(k) { return this._m.has(String(k).toLowerCase()); }
  delete(k) { this._m.delete(String(k).toLowerCase()); }
  forEach(f) { this._m.forEach((v, k) => f(v, k, this)); }
  entries() { return this._m.entries(); }
  [Symbol.iterator]() { return this._m.entries(); }
}
class Response {
  constructor(body = "", init = {}) {
    this._empty = body === null;
    this._body = body === null ? "" : String(body);
    this.status = init.status ?? 200;
    this.statusText = init.statusText ?? "";
    this.headers = new Headers(init.headers);
    this.url = init.url ?? "";
    this.bodyUsed = false;
  }
  get ok() { return this.status >= 200 && this.status < 300; }
  text() {
    if (this.bodyUsed) return Promise.reject(new TypeError("body already used"));
    this.bodyUsed = true;
    return Promise.resolve(this._body);
  }
  json() { return this.text().then(JSON.parse); }
  clone() { return new Response(this._body, this); }
}
g.fetch = (input, init = {}) => new Promise((resolve, reject) => {
  const url = typeof input === "string" ? input : input.url ?? input.href ?? String(input);
  const headers = new Headers(init.headers);
  let body = init.body ?? null;
  if (body instanceof URLSearchParams) {
    if (!headers.has("content-type")) headers.set("content-type", "application/x-www-form-urlencoded;charset=UTF-8");
  }
  if (body !== null) {
    body = String(body);
    if (!headers.has("content-type")) headers.set("content-type", "text/plain;charset=UTF-8");
  }
  if (init.signal?.aborted) return reject(new Error("AbortError"));
  const id = nextFetch++;
  pending.set(id, { resolve, reject });
  init.signal?.addEventListener("abort", () => { pending.delete(id); reject(new Error("AbortError")); });
  rz("fetch", id, url, String(init.method || "GET").toUpperCase(), [...headers], body);
});
class AbortSignal extends EventTarget { constructor() { super(); this.aborted = false; } }
class AbortController {
  constructor() { this.signal = new AbortSignal(); }
  abort() { if (!this.signal.aborted) { this.signal.aborted = true; this.signal.dispatchEvent(new Event("abort")); } }
}

class XMLHttpRequest extends EventTarget {
  constructor() {
    super();
    this.readyState = 0; this.status = 0; this.statusText = ""; this.responseText = ""; this.response = "";
    this.responseType = ""; this.responseURL = ""; this.responseXML = null; this.timeout = 0; this.withCredentials = false;
    this.upload = new EventTarget(); this._h = [];
  }
  _handler(t) { return this["on" + t]; }
  open(method, url, async = true) {
    this._sync = !async; this._res = null; this._h = []; this._run = (this._run ?? 0) + 1;
    this.status = 0; this.statusText = ""; this.responseText = ""; this.response = "";
    this._method = method; this._url = url; this._ready(1);
  }
  setRequestHeader(k, v) { this._h.push([String(k), String(v)]); }
  overrideMimeType() {}
  getResponseHeader(k) { return this._res ? this._res.headers.get(k) : null; }
  getAllResponseHeaders() {
    if (!this._res) return "";
    let all = "";
    this._res.headers.forEach((v, k) => { all += k + ": " + v + "\r\n"; });
    return all;
  }
  abort() {
    this._run = (this._run ?? 0) + 1;
    this._abort?.abort();
    if (this.readyState > 0 && this.readyState < 4) this._done("abort");
    this.readyState = 0;
  }
  _ready(s) { this.readyState = s; this.dispatchEvent(new Event("readystatechange")); }
  _done(type) {
    this._ready(4);
    this.dispatchEvent(new Event(type)); this.dispatchEvent(new Event("loadend"));
  }
  _finish(status, statusText, url, text, headers) {
    this._res = { headers };
    this.status = status; this.statusText = statusText; this.responseURL = url; this.responseText = text;
    this.response = this.responseType === "json" ? JSON.parse(text) : text;
  }
  send(body) {
    if (this._sync) {
      const [status, text, raw] = rz("fetch", 0, String(this._url), String(this._method).toUpperCase(), body == null ? null : String(body), this._h);
      const headers = new Headers(raw.split("\r\n").filter(Boolean).map((l) => [l.slice(0, l.indexOf(":")), l.slice(l.indexOf(":") + 2)]));
      this._finish(status, "", rz("resolve", String(this._url)) ?? String(this._url), text, headers);
      this._done("load");
      return;
    }
    const run = this._run;
    this._abort = new AbortController();
    fetch(this._url, { method: this._method, headers: this._h, body, signal: this._abort.signal }).then(async (res) => {
      const text = await res.text();
      if (run !== this._run) return;
      this._finish(res.status, res.statusText, res.url, text, res.headers);
      this._done("load");
    }).catch(() => { if (run === this._run) this._done("error"); });
  }
}
Object.defineProperty(XMLHttpRequest.prototype, "onreadystatechange", { writable: true, value: null });

// ---- WebSocket ----
const sockets = new Map();
let nextSocket = 1;
class WebSocket extends EventTarget {
  constructor(url) {
    super();
    this._id = nextSocket++;
    this.url = rz("resolve", String(url)) ?? String(url);
    this.url = this.url.replace(/^http/, "ws");
    this.readyState = 0;
    rz("wsOpen", this._id, this.url);
    sockets.set(this._id, this);
  }
  _handler(t) { return this["on" + t]; }
  send(data) {
    if (this.readyState === 0) throw new Error("InvalidStateError");
    if (this.readyState === 1) rz("wsSend", this._id, String(data));
  }
  close() { if (this.readyState < 2) { this.readyState = 2; rz("wsClose", this._id); } }
}
Object.assign(WebSocket, { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 });

// ---- storage ----
function storage(kind) {
  const api = {
    getItem: (k) => rz("storageGet", kind, String(k)),
    setItem: (k, v) => { if (!rz("storageSet", kind, String(k), String(v))) throw new Error("QuotaExceededError"); },
    removeItem: (k) => rz("storageRemove", kind, String(k)),
    clear: () => rz("storageClear", kind),
    key: (i) => rz("storageKeys", kind)[i] ?? null,
    get length() { return rz("storageKeys", kind).length; },
  };
  return new Proxy(api, {
    get: (t, p) => (p in t || typeof p !== "string" ? t[p] : t.getItem(p) ?? undefined),
    set: (t, p, v) => (t.setItem(p, v), true),
    deleteProperty: (t, p) => (t.removeItem(p), true),
  });
}
g.localStorage = storage("local");
g.sessionStorage = storage("session");

// ---- window ----
const log = (level) => (...args) => rz("log", level, args.map((a) => {
  if (typeof a === "string") return a;
  if (a instanceof Error) return String(a);
  if (a instanceof Element) return "<" + a.localName + ">";
  try { return JSON.stringify(a) ?? String(a); } catch { return String(a); }
}).join(" "));
const noop = () => {};
g.console = { log: log("log"), info: log("info"), warn: log("warn"), error: log("error"), debug: log("debug"),
  trace: log("debug"), group: noop, groupEnd: noop, table: log("log"), time: noop, timeEnd: noop, assert: (c, ...a) => { if (!c) log("error")("Assertion failed", ...a); } };

// A bare `addEventListener(...)` has no `this`; it means the window.
for (const k of ["addEventListener", "removeEventListener", "dispatchEvent"]) {
  const method = EventTarget.prototype[k];
  g[k] = function (...args) { return method.apply(this ?? g, args); };
}
for (const k of ["_fire", "_parentTarget"]) g[k] = EventTarget.prototype[k];
g._handler = function (type) { return this["_on" + type]; };
eventProps(g);
g.window = g.self = g.globalThis = g.top = g.parent = g;
g.document = new Document(0);

// Everything observed is reported as visible once, so that lazy content loads.
g.IntersectionObserver = class IntersectionObserver {
  constructor(callback) { this.callback = callback; this.targets = new Set(); }
  observe(target) {
    this.targets.add(target);
    setTimeout(() => {
      if (!this.targets.has(target)) return;
      const rect = target.getBoundingClientRect();
      this.callback([{ target, isIntersecting: true, intersectionRatio: 1, boundingClientRect: rect, intersectionRect: rect, time: 0 }], this);
    }, 0);
  }
  unobserve(target) { this.targets.delete(target); }
  disconnect() { this.targets.clear(); }
  takeRecords() { return []; }
};
wrappers.set(0, g.document);
g.navigator = { userAgent: rz("userAgent"), language: "en-US", languages: ["en-US", "en"], onLine: true, cookieEnabled: true, platform: /Windows/.test(rz("userAgent")) ? "Win32" : /Mac OS/.test(rz("userAgent")) ? "MacIntel" : "Linux x86_64" };
Object.defineProperty(g, "innerWidth", { get: () => rz("viewport")[0] });
Object.defineProperty(g, "innerHeight", { get: () => rz("viewport")[1] });
g.devicePixelRatio = 1;
g.scrollX = g.scrollY = g.pageXOffset = g.pageYOffset = 0;
g.scrollTo = g.scroll = g.scrollBy = noop;
g.alert = (m) => rz("log", "alert", String(m ?? ""));
g.confirm = () => false;
g.prompt = () => null;
g.performance = { now: () => rz("now") };
g.matchMedia = (q) => {
  const min = /min-width:\s*(\d+)px/.exec(q), max = /max-width:\s*(\d+)px/.exec(q);
  const matches = (min || max) ? (!min || innerWidth >= +min[1]) && (!max || innerWidth <= +max[1]) : false;
  return { matches, media: q, addListener: noop, removeListener: noop, addEventListener: noop, removeEventListener: noop };
};
g.getComputedStyle = (el) => {
  const o = rz("computed", el._id);
  o.getPropertyValue = (n) => o[n] ?? "";
  return o;
};
const CSS = { escape: (s) => String(s).replace(/[^a-zA-Z0-9_\-\u0080-\uffff]/g, "\\$&"), supports: () => false };
Object.assign(g, { CSS, Event, CustomEvent, EventTarget, Node, Element, HTMLElement: Element, HTMLCanvasElement, Text, Comment,
  Document, DocumentFragment, URL, URLSearchParams, Headers, Response, XMLHttpRequest, WebSocket, AbortController, AbortSignal });

/*WEBAPI*/
// ---- entry points called by the browser ----
// In a worker, the context that started it.
let owner = null;
return {
  dispatch(id, type, bubbles, extra) {
    const target = id === null ? g : wrap(id);
    const event = new Event(type, { bubbles, cancelable: true });
    Object.assign(event, extra);
    return target.dispatchEvent(event);
  },
  ready(state) {
    if (readyState === state) return;
    readyState = state;
    g.document.dispatchEvent(new Event("readystatechange"));
  },
  // Run due timers; returns milliseconds until the next one, or -1.
  tick() {
    const now = rz("now");
    const due = [...timers].filter(([, t]) => t.due <= now).sort((a, b) => a[1].due - b[1].due || a[1].seq - b[1].seq);
    for (const [id, t] of due) {
      if (!timers.has(id)) continue;
      if (t.repeat) t.due = now + t.delay;
      else timers.delete(id);
      try { typeof t.fn === "function" ? t.fn(...t.args) : report("string timers are not supported"); } catch (e) { report(e); }
    }
    let next = -1;
    for (const t of timers.values()) {
      const wait = Math.max(0, t.due - now);
      if (next < 0 || wait < next) next = wait;
    }
    return next;
  },
  fetched(id, error, status, url, headers, body) {
    const p = pending.get(id);
    if (!p) return;
    pending.delete(id);
    error === null ? p.resolve(new Response(body, { status, url, headers })) : p.reject(new TypeError("Failed to fetch: " + error));
  },
  letter(source, data, origin, ids) {
    const ports = ids.map((id) => new MessagePort(id));
    const worker = workers.get(source);
    const event = new g.MessageEvent("message");
    Object.assign(event, { data: decode(data, ports), ports, origin: worker || source === owner ? "" : origin, source: worker || source === owner ? null : windowProxy(source) });
    (worker ?? g).dispatchEvent(event);
  },
  port(id, data, ids) {
    const port = portMap.get(id);
    if (!port) rz("portForward", id, data, ids);
    else if (port._on) port._deliver([data, ids]);
    else port._queue.push([data, ids]);
  },
  frame(parent, top) {
    g.parent = windowProxy(parent);
    g.top = windowProxy(top);
    g.frameElement = null;
  },
  worker(from, name) {
    owner = from;
    for (const k of ["window", "document", "parent", "top", "frames", "frameElement", "localStorage", "sessionStorage", "alert", "confirm", "prompt", "history"]) delete g[k];
    g.name = name;
    g.postMessage = (data, transfer) => postTo(owner, data, "*", transfer);
    g.close = () => rz("close");
    g.importScripts = (...urls) => { for (const u of urls) rz("importScript", String(u)); };
    g.WorkerGlobalScope = g.DedicatedWorkerGlobalScope = class { static [Symbol.hasInstance](v) { return v === g; } };
  },
  workerFailed(id) {
    const worker = workers.get(id);
    workers.delete(id);
    worker?.dispatchEvent(new Event("error"));
  },
  socket(id, kind, data) {
    const s = sockets.get(id);
    if (!s) return;
    const event = new Event(kind);
    if (kind === "open") s.readyState = 1;
    if (kind === "message") event.data = data;
    if (kind === "close") { s.readyState = 3; event.code = data; event.wasClean = data === 1000; sockets.delete(id); }
    s.dispatchEvent(event);
  },
};
})(globalThis);
