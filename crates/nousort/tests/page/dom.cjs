// A small stand-in for a browser, enough to run settings.html under Node:
// elements, attributes, events that bubble, focus, and a strict HTML reader that
// reports what a browser would silently repair. No styles, and no layout but for lists.
"use strict";
const VOID = new Set("area base br col embed hr img input link meta source track wbr".split(" "));
const RAW = new Set(["script", "style", "textarea", "title"]);
const warnings = [];

const ENTITIES = { amp: "&", lt: "<", gt: ">", quot: '"', nbsp: "\u00a0", "#39": "'" };
const decode = s => s.replace(/&([\w#]+);/g, (m, k) => { if (!(k in ENTITIES)) warnings.push("unknown entity " + m); return ENTITIES[k] ?? m; });
const encode = s => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

class Text {
  constructor(t) { this.t = t; this.nodeType = 3; }
  get textContent() { return this.t; }
}

class El {
  constructor(tag) {
    Object.assign(this, { nodeType: 1, tag: tag.toLowerCase(), at: new Map(), kids: [], p: null, ls: {}, scrollTop: 0, scrollLeft: 0, style: {} });
  }
  get tagName() { return this.tag.toUpperCase(); }
  get parentElement() { return this.p; }
  getAttribute(n) { return this.at.has(n) ? this.at.get(n) : null; }
  setAttribute(n, v) { this.at.set(n, String(v)); }
  removeAttribute(n) { this.at.delete(n); }
  hasAttribute(n) { return this.at.has(n); }
  get id() { return this.at.get("id") || ""; }
  set id(v) { this.at.set("id", v); }
  get className() { return this.at.get("class") || ""; }
  set className(v) { this.at.set("class", v); }
  get classList() {
    const get = () => new Set(this.className.split(/\s+/).filter(Boolean)), put = s => { this.className = [...s].join(" "); };
    return {
      contains: c => get().has(c),
      add: (...c) => { const s = get(); c.forEach(x => s.add(x)); put(s); },
      remove: (...c) => { const s = get(); c.forEach(x => s.delete(x)); put(s); },
      toggle: (c, force) => { const s = get(), on = force === undefined ? !s.has(c) : !!force; on ? s.add(c) : s.delete(c); put(s); return on; }
    };
  }
  get dataset() {
    const at = this.at, name = n => "data-" + n.replace(/[A-Z]/g, m => "-" + m.toLowerCase());
    return new Proxy({}, {
      get: (_, n) => typeof n === "string" ? at.get(name(n)) : undefined,
      set: (_, n, v) => { at.set(name(n), String(v)); return true; },
      deleteProperty: (_, n) => at.delete(name(n)),
      has: (_, n) => at.has(name(n)),
      ownKeys: () => [...at.keys()].filter(k => k.startsWith("data-")).map(k => k.slice(5).replace(/-(.)/g, (_, c) => c.toUpperCase())),
      getOwnPropertyDescriptor: (_, n) => ({ value: at.get(name(n)), enumerable: true, configurable: true })
    });
  }
  get tabIndex() { return +(this.at.get("tabindex") ?? -1); }
  set tabIndex(v) { this.at.set("tabindex", String(v)); }
  get offsetTop() { return 0; }
  get hidden() { return this.at.has("hidden"); }
  set hidden(v) { v ? this.at.set("hidden", "") : this.at.delete("hidden"); }
  get disabled() { return this.at.has("disabled"); }
  set disabled(v) { v ? this.at.set("disabled", "") : this.at.delete("disabled"); }
  get checked() { return this._checked ?? this.at.has("checked"); }
  set checked(v) { this._checked = !!v; }
  get type() { return this.at.get("type") || (this.tag === "input" ? "text" : ""); }
  get value() {
    if (this._value !== undefined) return this._value;
    if (this.tag === "textarea") return this.textContent;
    if (this.tag !== "select") return this.at.get("value") || "";
    const all = this.querySelectorAll("option"), o = all.find(x => x.at.has("selected")) || all[0];
    return o ? o.at.get("value") ?? o.textContent : "";
  }
  set value(v) { this._value = String(v); }
  get isText() { return this.tag === "textarea" || (this.tag === "input" && ["text", "search", "url", "tel", "password"].includes(this.type)); }
  get selectionStart() { return this.isText ? this._from ?? this.value.length : null; }
  get selectionEnd() { return this.isText ? this._to ?? this.value.length : null; }
  setSelectionRange(a, b) {
    if (!this.isText) throw new Error("setSelectionRange on " + this.type);
    this._from = a; this._to = b;
  }
  get children() { return this.kids.filter(k => k.nodeType === 1); }
  get textContent() { return this.kids.map(k => k.textContent).join(""); }
  set textContent(v) { this.kids = v === "" ? [] : [new Text(String(v))]; }
  get innerHTML() { return this.kids.map(write).join(""); }
  set innerHTML(h) { this.kids.forEach(k => { k.p = null; }); this.kids = []; read(String(h), this); }
  get outerHTML() { return write(this); }
  append(...nodes) {
    for (let x of nodes) {
      if (typeof x === "string") x = new Text(x);
      if (x.p) x.remove();
      x.p = this;
      this.kids.push(x);
    }
  }
  appendChild(n) { this.append(n); return n; }
  remove() { if (this.p) { this.p.kids = this.p.kids.filter(k => k !== this); this.p = null; } }
  contains(n) { for (; n; n = n.p) if (n === this) return true; return false; }
  all() { return this.children.flatMap(k => [k, ...k.all()]); }
  matches(s) { return parseSelector(s).some(c => fits(this, c, c.length - 1)); }
  closest(s) { for (let e = this; e; e = e.p) if (e.matches(s)) return e; return null; }
  querySelectorAll(s) { const c = parseSelector(s); return this.all().filter(e => c.some(x => fits(e, x, x.length - 1))); }
  querySelector(s) { return this.querySelectorAll(s)[0] || null; }
  addEventListener(type, f) { (this.ls[type] = this.ls[type] || []).push(f); }
  removeEventListener(type, f) { this.ls[type] = (this.ls[type] || []).filter(x => x !== f); }
  get isConnected() { let e = this; while (e.p) e = e.p; return e === doc.root; }
  focus() {
    if (!this.isConnected || this.disabled || doc.activeElement === this) return;
    const old = doc.activeElement;
    doc.focused = null;
    if (old && old !== doc.body) fire(old, "focusout");
    doc.focused = this;
    fire(this, "focusin");
  }
  blur() { const had = doc.focused === this; doc.focused = null; if (had) fire(this, "focusout"); }
  scrollIntoView() {}
  insertAdjacentHTML(where, h) {
    const box = new El("div");
    read(String(h), box);
    for (const k of box.kids) k.p = this;
    this.kids = where === "afterbegin" ? [...box.kids, ...this.kids] : [...this.kids, ...box.kids];
  }
  /** Nothing has a place, except the rows of a list when `doc.layout` says so:
   *  { head: pixels above the list, row: height of a line, cols, screen: height of the page }. */
  getBoundingClientRect() {
    const l = doc.layout, box = { top: 0, bottom: 600, left: 0, right: 900, width: 900, height: 600 };
    const list = l && [this, this.p].find(e => e && e.at && e.at.get("role") === "grid");
    if (!list) return box;
    let top = l.head - list.closest(".content").scrollTop;
    if (this !== list) top += +(/padding:([\d.]+)px/.exec(list.at.get("style")) || [0, 0])[1] + Math.floor(list.children.indexOf(this) / l.cols) * l.row;
    return Object.assign(box, { top, bottom: top + l.row, height: l.row });
  }
  get clientHeight() { return doc.layout ? doc.layout.screen : 0; }
  get offsetParent() { return this.p; }
  setPointerCapture() {}
}

function write(n) {
  if (n.nodeType === 3) return encode(n.t);
  const at = [...n.at].map(([k, v]) => " " + k + '="' + v.replace(/&/g, "&amp;").replace(/"/g, "&quot;") + '"').join("");
  return "<" + n.tag + at + ">" + (VOID.has(n.tag) ? "" : n.kids.map(write).join("") + "</" + n.tag + ">");
}

function read(h, root) {
  const open = [root], top = () => open[open.length - 1];
  let i = 0;
  while (i < h.length) {
    if (h[i] !== "<") {
      let j = h.indexOf("<", i);
      if (j < 0) j = h.length;
      top().append(new Text(decode(h.slice(i, j))));
      i = j;
      continue;
    }
    if (h.startsWith("<!--", i)) { i = h.indexOf("-->", i) + 3; continue; }
    if (h.startsWith("<!", i)) { i = h.indexOf(">", i) + 1; continue; }
    if (h[i + 1] === "/") {
      const j = h.indexOf(">", i), name = h.slice(i + 2, j).trim().toLowerCase();
      if (open.length > 1 && top().tag === name) open.pop();
      else {
        warnings.push("</" + name + "> closes <" + top().tag + ">: " + h.slice(Math.max(0, i - 80), j + 1));
        const k = open.map(e => e.tag).lastIndexOf(name);
        if (k > 0) open.length = k;
      }
      i = j + 1;
      continue;
    }
    const m = /^<([a-zA-Z][\w-]*)/.exec(h.slice(i, i + 40));
    if (!m) { warnings.push("stray <: " + h.slice(i, i + 40)); top().append(new Text("<")); i++; continue; }
    const e = new El(m[1]);
    i += m[0].length;
    const attr = /\s*(?:(\/?)>|([^\s=>"'\/]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?)/y;
    let closed = false;
    for (;;) {
      attr.lastIndex = i;
      const a = attr.exec(h);
      if (!a) { warnings.push("bad attributes in <" + m[1] + ">: " + h.slice(i, i + 80)); i = h.indexOf(">", i) + 1; break; }
      i = attr.lastIndex;
      if (a[2] === undefined) { closed = a[1] === "/"; break; }
      if (a[2].includes("<")) warnings.push("odd attribute " + a[2] + " in <" + m[1] + ">");
      if (e.at.has(a[2])) warnings.push("attribute twice: " + a[2] + " in <" + m[1] + ">");
      e.at.set(a[2], decode(a[3] ?? a[4] ?? a[5] ?? ""));
    }
    top().append(e);
    if (closed || VOID.has(e.tag)) continue;
    if (RAW.has(e.tag)) {
      const j = h.toLowerCase().indexOf("</" + e.tag, i), raw = h.slice(i, j);
      e.append(new Text(e.tag === "script" || e.tag === "style" ? raw : decode(raw)));
      i = h.indexOf(">", j) + 1;
      continue;
    }
    open.push(e);
  }
  if (open.length > 1) warnings.push("not closed: " + open.slice(1).map(e => "<" + e.tag + ' class="' + e.className + '">').join(" "));
}

/** "a.b > c, d" → for each alternative the steps [{ child, tests }]. */
const selectors = {};
function parseSelector(s) {
  if (selectors[s]) return selectors[s];
  const alternatives = s.match(/(?:"[^"]*"|\([^)]*\)|[^,])+/g).map(part => {
    const steps = [];
    let r = part.trim();
    while (r) {
      const gap = /^\s*(>?)\s*/.exec(r);
      r = r.slice(gap[0].length);
      const tests = [];
      for (let q; r;) {
        if ((q = /^([a-zA-Z][\w-]*|\*)/.exec(r)) && !tests.length) { const n = q[1].toLowerCase(); tests.push(e => n === "*" || e.tag === n); }
        else if ((q = /^#([\w-]+)/.exec(r))) { const n = q[1]; tests.push(e => e.id === n); }
        else if ((q = /^\.([\w-]+)/.exec(r))) { const n = q[1]; tests.push(e => e.classList.contains(n)); }
        else if ((q = /^\[([\w-]+)(?:=(?:"((?:\\.|[^"])*)"|([^\]]+)))?\]/.exec(r))) {
          const n = q[1], v = (q[2] ?? q[3] ?? null) && (q[2] ?? q[3]).replace(/\\(.)/g, "$1");
          tests.push(e => v === null ? e.at.has(n) : e.at.get(n) === v);
        } else if ((q = /^:not\(([^)]*)\)/.exec(r))) { const n = q[1]; tests.push(e => !e.matches(n)); }
        else if ((q = /^:disabled/.exec(r))) tests.push(e => e.disabled);
        else break;
        r = r.slice(q[0].length);
      }
      if (!tests.length) throw new Error("selector not understood: " + s);
      steps.push({ child: gap[1] === ">", tests });
    }
    return steps;
  });
  return selectors[s] = alternatives;
}
function fits(e, steps, i) {
  if (!e || !steps[i].tests.every(f => f(e))) return false;
  if (i === 0) return true;
  if (steps[i].child) return fits(e.p, steps, i - 1);
  for (let p = e.p; p; p = p.p) if (fits(p, steps, i - 1)) return true;
  return false;
}

const doc = {
  root: new El("#root"), ls: {}, focused: null, hidden: false, layout: null,
  getElementById: id => doc.root.all().find(e => e.id === id) || null,
  querySelector: s => doc.root.querySelector(s),
  querySelectorAll: s => doc.root.querySelectorAll(s),
  createElement: tag => new El(tag),
  addEventListener: (type, f) => { (doc.ls[type] = doc.ls[type] || []).push(f); },
  removeEventListener: (type, f) => { doc.ls[type] = (doc.ls[type] || []).filter(x => x !== f); },
  elementFromPoint: () => doc.under || null,
  get body() { return doc.root.querySelector("body"); },
  get documentElement() { return doc.root.children[0]; },
  get activeElement() { return doc.focused && doc.focused.isConnected ? doc.focused : doc.body; }
};

/** Send an event to `el`; it bubbles up to the document. */
function fire(el, type, init) {
  let stopped = false;
  const ev = Object.assign({ type, target: el, key: "", button: 0, buttons: 1, clientX: 0, clientY: 0, relatedTarget: null, defaultPrevented: false,
    preventDefault() { this.defaultPrevented = true; }, stopPropagation() { stopped = true; }, stopImmediatePropagation() { stopped = true; } }, init);
  for (let e = el; e && !stopped; e = e.p) for (const f of e.ls[type] || []) f.call(e, ev);
  if (!stopped) for (const f of doc.ls[type] || []) f.call(doc, ev);
  return ev;
}

module.exports = { doc, El, read, fire, warnings };
