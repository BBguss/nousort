// Runs settings.html against a pretend backend, under Node, without a browser:
//   node --test crates/nousort/tests/page/page.test.cjs
// It checks what a user can do on the pages and which commands reach the app.
// How it looks, and WebView2 itself, still need a look on Windows.
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { doc, El, read, fire, warnings } = require("./dom.cjs");

const PAGE = path.join(__dirname, "../../assets/ui/settings.html");
const HOME = "C:\\Users\\u\\";
const NOW = Math.floor(Date.now() / 1000);
// A file name is untrusted text: it must never become part of the page.
const EVIL = "<img src=x onerror=alert(1)>&\"'.pdf";

const rule = (id, r) => Object.assign({ id, enabled: true, exts: [], size: "any", created: "any", modified: "any", action: "move", conflict: "number" }, r);
function state() {
  return {
    version: "0.2.0", lang: "en", section: null,
    config: {
      settings: { remove: "recycle_bin", stable_secs: 10, skip_open: true, skip_projects: true, skip_exts: ["part", "tmp"], check_dest_dupes: true, dup_action: "remove", scan_schedule: "weekly",
        notify: "summary", autostart: true, language: "auto", project_markers: [".git"], scan_exclusions: ["node_modules"], journal_days: 30 },
      folders: [{ path: "{Downloads}", mode: "automatic", subfolders: false, added_at: 1 }, { path: "{Desktop}", mode: "manual", subfolders: false, added_at: 1 }],
      rules: [
        rule(1, { exts: ["pdf"], name_glob: "*invoice*|*receipt*", dest: "{Documents}\\Invoices\\{yyyy}" }),
        rule(2, { category: "images", size: { greater_than: 5242880 }, modified: { older_than: 1 }, dest: "{Pictures}\\Sorted", action: "copy", rename: "{yyyy}-{name}" }),
        rule(3, { category: "installers", created: { newer_than: 14 }, sources: ["downloads.example.com"], folders: ["{Downloads}"], dest: "{Downloads}\\Installers" }),
        rule(4, { name_glob: "keep*", name_regex: "\\d+$", enabled: false }),
        rule(5, { category: "pdf", dest: "D:\\" + EVIL })
      ]
    },
    resolved: { folders: [HOME + "Downloads", HOME + "Desktop"], dests: [HOME + "Documents\\Invoices\\{yyyy}", HOME + "Pictures\\Sorted", HOME + "Downloads\\Installers", null, "D:\\" + EVIL] },
    known: { Downloads: HOME + "Downloads", Desktop: HOME + "Desktop", Documents: HOME + "Documents", Pictures: HOME + "Pictures", Videos: HOME + "Videos", Music: HOME + "Music", Profile: "C:\\Users\\u" },
    engine: {
      moved_today: 3, moved_from_today: 1, dupes_today: 1, freed_today: 2048, review_count: 5, skipped_today: 0, paused_until: null, review_rev: 1, warnings: ["A " + EVIL], hold: null, waiting: [{ rule: 3, dest: "E:\\Films", full: false }],
      folders: [{ path: HOME + "Downloads", mode: "automatic", subfolders: false, watching: true, error: null }, { path: HOME + "Desktop", mode: "manual", subfolders: false, watching: false, error: "gone" }],
      recent: [{ time: NOW - 60, name: EVIL, from: HOME + "Downloads", to: HOME + "Documents\\" + EVIL, result: { kind: "moved" } },
        { time: NOW - 90, name: "a.zip", from: HOME + "Downloads", to: null, result: { kind: "failed", reason: "in use" } }],
      review: [
        { path: HOME + "Desktop\\" + EVIL, source_folder: HOME + "Desktop", size: 9000, dest: HOME + "Documents\\PDF", duplicate_of: null, checked: true, reason: null, dest_by_user: null },
        { path: HOME + "Downloads\\copy.pdf", source_folder: HOME + "Downloads", size: 9000, dest: HOME + "Documents\\PDF", duplicate_of: HOME + "Documents\\PDF\\copy.pdf", checked: true, reason: null, dest_by_user: null },
        { path: HOME + "Downloads\\what.xyz", source_folder: HOME + "Downloads", size: 0, dest: null, duplicate_of: null, checked: false, reason: "No rule fits", dest_by_user: null },
        { path: HOME + "Downloads\\photo.jpg", source_folder: HOME + "Downloads", size: 700, dest: HOME + "Pictures", name: "2026 photo.jpg", action: "copy", duplicate_of: null, checked: true, reason: null, dest_by_user: null },
        { path: HOME + "Downloads\\setup.exe", source_folder: HOME + "Downloads", size: 800, dest: null, action: "clean_up", duplicate_of: null, checked: false, reason: "Old installer: unchanged for 90 days", dest_by_user: null }]
    },
    notes: [], tokens: ["yyyy", "MM", "ext", "category", "source", "taken:yyyy", "taken:yyyy-MM"], sandbox: false,
    paths: { config: "C:\\c\\config.toml", log: "C:\\c\\nousort.log" }, suggestions: [{ spec: "{Pictures}\\Screenshots", path: HOME + "Pictures\\Screenshots" }], drives: [{ root: "C:\\", label: "System", kind: "fixed", used_bytes: 5e10 }, { root: "E:\\", label: "", kind: "removable", used_bytes: 5e8 }],
    scan: { running: false, files: 20, phase: null, step: null, percent: 100, started: null, time: NOW - 5000, drives: ["C:\\"], error: null,
      groups: [[{ path: "C:\\a\\" + EVIL, size: 500000, modified: 5 }, { path: "C:\\b\\x.pdf", size: 500000, modified: 9 }]] },
    dialog: null,
    categories: [["pdf", ["pdf"]], ["images", ["jpg", "png"]], ["videos", ["mp4"]], ["audio", ["mp3"]], ["office", ["docx"]], ["text", ["txt"]], ["archives", ["zip"]], ["installers", ["exe", "msi"]], ["keys", ["pem"]]].map(([id, exts]) => ({ id, exts }))
  };
}
const plan = (rows, more) => Object.assign({ total: rows.length, groups: rows.length ? [{ dir: HOME + "Documents\\Bills", count: rows.length, rows }] : [], review: 0, duplicates: 0, staying: [], taken: 0, taken_by: [], young: 0, partial: false }, more);

const row = (time, r) => Object.assign({ id: { session: 1, time, place: 0 }, action: "moved", from: HOME + "Downloads\\f" + time + ".pdf", to: HOME + "Documents\\PDF\\f" + time + ".pdf", size: 10, category: "pdf", undone: false, can_undo: true, now: "ok" }, r);
/** Two sessions with every kind of action and every state a file can be in. */
function book() {
  const E = "E:\\Backup\\b.pdf";
  const rows = [
    row(9, { from: HOME + "Downloads\\" + EVIL }), row(8, { action: "copied", to: E }), row(7, { action: "copied", to: E, now: "no_drive" }), row(6, { now: "changed" }), row(5, { now: "gone" }),
    row(4, { action: "copied", now: "no_original" }), row(3, { action: "recycled" }), row(2, { action: "deleted", can_undo: false }), row(1, { undone: true, can_undo: false })
  ];
  const old = [row(20, { action: "cleanedup", to: null }), row(21, { action: "folderremoved", to: null, from: HOME + "Downloads\\empty" })];
  for (const r of old) r.id.session = 2;
  return { session_count: 40, total: 60, sessions: [
    { session: 1, first: NOW - 100, last: NOW - 50, moved: 4, copied: 3, removed: 3, bytes: 9, undone: 1, left: 8, matches: 10, rows, from: null, to: null },
    { session: 2, first: NOW - 90000, last: NOW - 90000, moved: 0, copied: 0, removed: 2, bytes: 9, undone: 0, left: 2, matches: 2, rows: old, from: HOME + "Downloads", to: null }] };
}
const span = (from, by) => ({ from, total: Object.values(by).reduce((n, c) => Object.fromEntries(Object.keys(n).map(k => [k, n[k] + c[k]])), { moved: 0, copied: 0, removed: 0, freed: 0 }), by_category: by });
/** Twelve weeks, the best one with 1200 files, this week with 3. */
function weeks() {
  const n = (moved, copied, freed) => ({ moved, copied, removed: freed ? 1 : 0, freed });
  const w = Array.from({ length: 12 }, (_, i) => { const d = new Date(Date.UTC(2026, 9, 5 + 7 * i)); return span(d.toISOString().slice(0, 10), i === 4 ? { images: n(1000, 200, 0), other: n(0, 0, 3 * 1024 ** 3) } : i === 11 ? { pdf: n(2, 1, 1024 ** 2) } : {}); });
  return { today: w[11], weeks: w, all: w[4] };
}
/** The question of the app before files or folders go to the Recycle Bin. */
const ask = (items, kind) => ({ kind, permanent: false, files: items.length, folders: kind === "folders" ? items.length : 0, bytes: items.reduce((n, x) => n + x.size, 0), nonce: 7,
  list: { items: items.slice(0, 5).map(x => ({ name: x.path.split("\\").pop(), dir: HOME, size: x.size })), more: Math.max(0, items.length - 5), total: items.length } });
/** The page, freshly loaded, with a backend that answers from `answers`. */
function open(answers) {
  doc.root.kids = []; doc.ls = {}; doc.focused = null; doc.layout = null; warnings.length = 0;
  read(fs.readFileSync(PAGE, "utf8"), doc.root);
  const S = state(), sent = [], problems = new Set();
  const app = Object.assign({
    get_state: () => S,
    save_config: ({ config }) => { S.config = config; return S; },
    test_rule: () => ({ maybe: [[2, ["size", "age"]]], hit: { position: 5, dest: "x", name: EVIL }, resolved: HOME + "Documents\\Bills" }),
    rule_check: () => null,
    rule_plan: () => plan([{ path: HOME + "Downloads\\" + EVIL, size: 9000, step: "move", name: EVIL + ".new", why: null }, { path: HOME + "Downloads\\b.pdf", size: 10, step: "remove_duplicate", name: null, why: null }],
      { taken: 2, taken_by: [1], young: 1, staying: [["Destination " + EVIL, 1]], partial: true }),
    rules_plan: ({ rules }) => {
      const one = (step, to, name) => ({ path: HOME + "Downloads\\" + name, size: 10, step, name: to, why: null }), bill = rules.findIndex(r => r.id === 1), last = rules.findIndex(r => r.id === 5);
      const of = i => i === bill ? plan([one("move", null, "invoice " + EVIL), one("move", "receipt (2).pdf", "receipt.pdf")], { renamed: 1 })
        : i === last ? Object.assign(plan(Array.from({ length: 50 }, (_, k) => one(k ? "move" : "review", null, "p" + k + ".pdf")), { review: 1, duplicates: 2, taken: 2, taken_by: [bill + 1], staying: [["Destination " + EVIL, 3]] }), { total: 60,
          groups: Array.from({ length: 8 }, (_, k) => ({ dir: "D:\\" + EVIL + k, count: k ? 5 : 25, rows: k > 4 ? [] : Array.from({ length: 10 }, (_, j) => one(k + j ? "move" : "review", null, "p" + k + j + ".pdf")) })) }) : plan([]);
      return { rules: rules.map((_, i) => of(i)), files: 72, partial: false, unmatched: Object.assign(plan([one("stay", null, "odd " + EVIL)]), { total: 7, groups: [{ dir: HOME + "Downloads", count: 7, rows: [one("stay", null, "odd " + EVIL)] }] }) };
    },
    history: ({ query: q, rows }) => { const b = book(); if (q.session) b.sessions = b.sessions.filter(s => s.session === q.session); for (const s of b.sessions) s.rows = s.rows.slice(0, rows); return b; },
    stats: () => weeks(),
    presets: ({ rules }) => {
      const of = (id, name, list) => ({ id, name, about: "About " + name, rules: list, have: rules.filter(r => r.preset === id).map(r => r.id), missing: rules.some(r => r.preset === id) ? [] : list });
      return [of("photos", "Photos", [{ exts: ["jpg"], dest: "{Pictures}\\{taken:yyyy}", preset: "photos" }, { category: "videos", name_glob: "vid*", dest: "{Videos}\\x", preset: "photos" }].map(r => rule(0, Object.assign(r, { enabled: false })))),
        of("papers", "Papers " + EVIL, [rule(0, { category: "pdf", name_glob: EVIL, dest: "{Documents}\\Papers", enabled: false, preset: "papers" })])];
    },
    suggest_rule: () => [{ why: 'The names contain "' + EVIL + '"', rule: rule(0, { exts: ["pdf"], name_glob: "*bill*", dest: "{Documents}\\Bill" }) }, { why: "All are .pdf files", rule: rule(0, { exts: ["pdf"], dest: "{Documents}\\PDF" }) }],
    pick_files: () => [HOME + "Desktop\\" + EVIL, "E:\\in"],
    sort_plan: ({ paths }) => ({ partial: true, counts: [{ step: "move", files: 1, bytes: 1 }, { step: "copy", files: 1, bytes: 1 }, { step: "remove_duplicate", files: 1, bytes: 1 }, { step: "review", files: 1, bytes: 1 }, { step: "stay", files: 5, bytes: 1 }],
      files: [["move", HOME + "Documents\\PDF\\new " + EVIL], ["copy", HOME + "Pictures\\1.pdf"], ["remove_duplicate", null], ["review", null], ["stay", null], ["stay", null], ["stay", null]].map(([step, to], i) => ({ path: i ? "E:\\in\\" + i + ".pdf" : paths[0], size: 10, step, rule: null, to, duplicate_of: null, why: step === "stay" ? "Why " + EVIL : null })), unmatched: ["E:\\in\\4.pdf"] }),
    review_decide: ({ picks }) => {
      const old = S.engine.review.filter(i => i.action === "clean_up" && picks.some(x => x.path === i.path && x.choice === "accept"));
      return { refused: [], confirm: old.length ? ask(old, "cleanup") : null };
    },
    large_files: ({ root }) => { if (root.startsWith("D:")) throw "Folder not found"; return { files: [{ size: root.length * 1e8, path: root + "\\" + EVIL, modified: NOW - 9e6, category: null, stays: root.endsWith("Desktop") ? "Because " + EVIL : null }], count: root.endsWith("Desktop") ? 300 : 1, bytes: 1, partial: false }; },
    empty_folders: ({ root }) => ({ folders: [{ path: root + "\\" + EVIL.replace(/\W/g, ""), inside: 2 }, { path: root + "\\old", inside: 0 }], partial: false }),
    clean_up: ({ files, folders }) => ({ confirm: ask((files || []).concat((folders || []).map(path => ({ path, size: 0 }))), files ? "cleanup" : "folders") }),
    thumbnail: ({ path }) => path.endsWith(".jpg") ? "data:image/bmp;base64,AAAA" : null,
    pick_folder: () => ({ spec: "{Documents}\\Picked", path: HOME + "Documents\\Picked" }),
    drives: () => S.drives
  }, answers);
  // Time only passes in settle(), which runs what is due next, in order. What
  // takes seconds (hiding a message) never happens.
  const timers = new Map();
  let clock = 0, ids = 0;
  const later = (f, ms) => { if (!(ms > 1000)) timers.set(++ids, { at: clock + (ms || 0), f }); return ids; };
  const media = { matches: false, ls: [], addEventListener(_, f) { this.ls.push(f); } };
  const page = {
    document: doc, console, setTimeout: later, clearTimeout: h => timers.delete(h), setInterval: () => 0, clearInterval() {}, requestAnimationFrame: f => later(f, 0), performance,
    // Everything is on the screen.
    IntersectionObserver: class { constructor(f) { this.f = f; } observe(target) { later(() => this.f([{ target, isIntersecting: true }]), 0); } disconnect() {} },
    addEventListener() {}, matchMedia: () => media, CSS: { escape: s => s.replace(/["\\]/g, "\\$&") },
    ipc: { postMessage: m => {
      const { id, cmd, ...args } = JSON.parse(m);
      sent.push([cmd, args]);
      later(() => {
        try { const v = app[cmd] ? app[cmd](args) : null; page.nousort.onReply(id, true, JSON.parse(JSON.stringify(v ?? null))); }
        catch (e) { if (typeof e !== "string") problems.add(cmd + ": " + e.stack); page.nousort.onReply(id, false, String(e)); }
      }, 0);
    } }
  };
  page.window = page;
  vm.createContext(page);
  vm.runInContext(doc.querySelector("script").textContent + "\n;globalThis.X = { A, ON, T, ui, go, get S() { return S; }, get C() { return C; }, get sec() { return sec; }, get dlg() { return dlg; } };", page, { filename: "settings.html" });
  const $ = s => doc.querySelector(s), $$ = s => doc.querySelectorAll(s);
  const p = {
    page, media, X: page.X, S, sent, problems, app, $, $$,
    /** Wait until the page has nothing left to do. */
    async settle() {
      for (let i = 0; i < 2000; i++) {
        await new Promise(setImmediate);
        const next = [...timers].sort((a, b) => a[1].at - b[1].at || a[0] - b[0])[0];
        if (!next) return;
        timers.delete(next[0]);
        clock = Math.max(clock, next[1].at);
        next[1].f();
      }
      throw new Error("the page never comes to rest");
    },
    async click(s) {
      const e = typeof s === "string" ? $(s) : s;
      assert.ok(e, "not on the page: " + s);
      if (!e.disabled) { fire(e, "pointerdown"); e.focus(); fire(e, "pointerup"); fire(e, "click"); }
      await p.settle();
    },
    async type(s, text) { const e = $(s); assert.ok(e, "not on the page: " + s); e.focus(); e.value = text; e._from = e._to = undefined; fire(e, "input"); fire(e, "change"); await p.settle(); },
    async toggle(s) { const e = $(s); assert.ok(e, "not on the page: " + s); e.focus(); e.checked = !e.checked; fire(e, "input"); fire(e, "change"); await p.settle(); },
    async key(key, more) { const ev = fire(doc.activeElement, "keydown", Object.assign({ key }, more)); fire(doc.activeElement, "keyup", Object.assign({ key }, more)); await p.settle(); return ev; },
    text: s => ($(s) ? $(s).textContent.replace(/\s+/g, " ").trim() : null),
    last: cmd => (sent.filter(x => x[0] === cmd).pop() || [])[1],
    lint: where => { for (const x of lint(p.X)) problems.add(where + ": " + x); }
  };
  return p.settle().then(() => p);
}

/** What must hold on every page: names for all controls, a handler behind each, nothing broken in the text. */
function lint(X) {
  const bad = [], app = doc.getElementById("app"), text = app.textContent, all = app.all();
  for (const w of ["undefined", "NaN", "[object", "null", "Infinity"]) if (text.includes(w)) bad.push("text has " + w + ": " + text.slice(Math.max(0, text.indexOf(w) - 50), text.indexOf(w) + 20));
  for (const e of all) {
    const act = e.at.get("data-act"), on = e.at.get("data-on"), field = ["input", "select", "textarea"].includes(e.tag), html = e.outerHTML.slice(0, 130);
    for (const [k, v] of e.at) if (/undefined|NaN|\[object/.test(v)) bad.push("attribute " + k + "=" + v.slice(0, 60));
    if (e.tag === "img" && e.at.get("src") === "x") bad.push("a file name became HTML");
    if (act && !X.A[act]) bad.push("no handler for " + act);
    if (on && !X.ON[on]) bad.push("no handler for " + on);
    if (e.tag === "button" && !e.textContent.trim() && !e.at.get("aria-label")) bad.push("button without a name: " + html);
    if (e.tag === "button" && !act && !e.at.has("data-dlg") && !e.closest(".dlg")) bad.push("button without an action: " + html);
    if (field && !e.at.get("aria-label") && !e.closest("label") && !all.some(l => l.tag === "label" && l.at.get("for") === e.id)) bad.push("field without a name: " + html);
    if (field && !on && !e.closest(".dlg")) bad.push("field without an action: " + html);
    for (const ref of (e.at.get("aria-describedby") || "").split(" ").filter(Boolean)) if (!doc.getElementById(ref)) bad.push("aria-describedby points nowhere: " + ref);
  }
  const ids = doc.root.all().map(e => e.id).filter(Boolean);
  bad.push(...ids.filter((x, i) => ids.indexOf(x) !== i).map(x => "id twice: " + x), ...warnings.splice(0).map(w => "HTML: " + w));
  return bad;
}
const clean = p => assert.equal([...p.problems].join("\n"), "");

test("both languages have the same strings, and all are used", async () => {
  const p = await open(), { en, id } = p.X.T, source = doc.querySelector("script").textContent, code = source.slice(source.indexOf("let S = null"));
  assert.deepEqual(Object.keys(en).filter(k => !(k in id) && !k.endsWith("_1")), []);
  assert.deepEqual(Object.keys(id).filter(k => !(k in en)), []);
  const args = s => [...new Set(s.match(/\{\d\}/g))].sort().join();
  assert.deepEqual(Object.keys(id).filter(k => args(en[k]) !== args(id[k])), []);
  const built = /^(w|c|cond|tok|ph|st|hf|hold|dy)_/; // t("w_" + …)
  assert.deepEqual(Object.keys(en).filter(k => !built.test(k) && !code.includes('"' + k.replace(/_1$/, "") + '"')), []);
  const used = [...code.matchAll(/\bt\("(\w+)"[,)]/g)].map(m => m[1]);
  assert.deepEqual(used.filter(k => !(k in en)), []);
});

// Between press and release the page stays as it is, but what it shows may change
// underneath: a click belongs to the item it was made on, never to a row number.
test("a click finds its item when the list changed in the meantime", async () => {
  const p = await open(), e = state().engine, D = HOME + "Downloads\\";
  /** Press `el`, let `change` happen, release. */
  const slow = async (el, change, init) => {
    assert.ok(el);
    fire(el, "pointerdown"); el.focus();
    change();
    await p.settle();
    assert.ok(el.isConnected, "nothing is replaced while the button is down");
    fire(el, "pointerup"); fire(el, "click", init);
    if (el.at.has("data-on")) { el.checked = !el.checked; fire(el, "change"); }
    await p.settle();
  };
  const on = () => p.$$("#main [data-row]").filter(r => r.at.get("aria-selected") === "true").map(r => r.dataset.p.split("\\").pop());
  const list = review => p.page.nousort.onState({ engine: Object.assign({}, e, { review, review_rev: ++e.review_rev }) });
  const review = e.review;

  p.X.go("review"); await p.settle();
  await p.click('[data-act="review-none"]');
  const row = name => p.$$("#main [data-row]").find(r => r.dataset.p === name);
  await slow(row(D + "photo.jpg"), () => list(review.slice(2)));
  assert.deepEqual(on(), ["photo.jpg"], "the file that was pressed");
  await slow(row(D + "photo.jpg"), () => list(review.filter(it => it.path !== D + "photo.jpg")));
  assert.deepEqual(on(), [], "it is gone, and nothing else is ticked");
  await slow(row(D + "copy.pdf"), () => list(review.slice(1)), { shiftKey: true });
  assert.ok(on().includes("copy.pdf"));
  list(review); await p.settle();
  // A key pressed on a file that is gone by now does nothing.
  p.$("#main [data-row]").focus();
  fire(row(D + "setup.exe"), "pointerdown");
  list(review.slice(4)); await p.settle();
  fire(doc.activeElement, "keydown", { key: "ArrowDown" });
  fire(p.$("#main"), "pointerup"); await p.settle();
  clean(p);

  // Rules, watched folders and times: another copy of the settings arrives.
  const config = change => { const s = p.S; s.config = JSON.parse(JSON.stringify(s.config)); change(s.config); s.section = null; p.page.nousort.onState(s); };
  const saved = () => p.last("save_config").config;
  p.X.go("rules"); await p.settle();
  await slow(p.$('[data-on="rule-on"][data-r="3"]'), () => config(c => c.rules.splice(0, 1)));
  assert.deepEqual(saved().rules.filter(r => !r.enabled).map(r => r.id), [3, 4]);
  await slow(p.$('[data-act="rule-down"][data-r="3"]'), () => config(c => c.rules.reverse()));
  assert.deepEqual(saved().rules.map(r => r.id), [5, 4, 2, 3]);
  const sent = p.sent.length;
  await slow(p.$('.rowbtn[data-r="3"]'), () => config(c => c.rules.pop()));
  assert.equal(p.X.ui.rv, "list", "a rule that is gone does not open another one");
  await slow(p.$('.rowbtn[data-r="5"]'), () => config(c => c.rules.reverse()));
  assert.equal(p.X.ui.ed.id, 5);
  await p.click('[data-act="ed-back"]');
  assert.equal(p.sent.slice(sent).some(x => x[0] === "save_config"), false);
  assert.equal(p.X.C.rules.map(r => r.id).join(), "2,4,5");
  const lifted = p.$('.rowbtn[data-r="2"]');
  fire(lifted, "pointerdown", { clientY: 100 });
  doc.under = p.$('tr[data-r="4"]');
  fire(lifted, "pointermove", { clientY: 140 });
  config(c => c.rules.unshift(c.rules.pop()));
  await p.settle();
  fire(p.$("#main"), "pointerup"); doc.under = null;
  await p.settle();
  assert.deepEqual(saved().rules.map(r => r.id), [5, 4, 2], "2 was put where 4 is");

  p.X.go("watch"); await p.settle();
  await slow(p.$('[data-act="folder-remove"]'), () => config(c => c.folders.reverse()));
  assert.deepEqual(saved().folders.map(f => f.path), ["{Desktop}"], "Downloads was pressed");
  await slow(p.$('[data-act="folder-mode"][data-v="automatic"]'), () => config(c => c.folders = [{ path: "{Videos}", mode: "manual", subfolders: false, added_at: 1 }]));
  assert.equal(p.S.config.folders[0].mode, "manual");

  p.X.go("settings"); await p.settle();
  const at = (from, to) => ({ from, to });
  config(c => c.settings.schedule = { hours: [at("08:00", "09:00"), at("10:00", "11:00"), at("12:00", "13:00")], quiet: [], hold_on_battery: false });
  await p.settle();
  await slow(p.$$('[data-act="win-del"]')[1], () => config(c => c.settings.schedule.hours.shift()));
  assert.deepEqual(saved().settings.schedule.hours, [at("12:00", "13:00")]);
  clean(p);
});

test("home counts the weeks and shows each number by mouse and keyboard", async () => {
  const p = await open(), { $, $$ } = p;
  assert.equal(p.last("stats").weeks, 12);
  assert.match(p.text("#stats .panel-h"), /1203 files sorted · 3\.0 GB saved/);
  assert.equal($$("#stats .col").length, 12);
  assert.equal($$("#stats .col")[4].at.get("aria-label"), "Week of 2 Nov: 1200 files sorted");
  assert.equal(p.text("#stats .col i b"), "1,200", "only the best week has its number on it");
  assert.deepEqual($$("#stats .gl em").map(e => e.textContent), ["0", "500", "1,000", "1,500"]);
  assert.deepEqual($$("#stats .hb").map(e => e.textContent), ["Images1,200", "PDF3"]);
  $$("#stats .col")[11].focus();
  assert.equal(p.text("#stats .tip"), "3This week so far");
  await p.key("ArrowRight");
  await p.key("Home");
  assert.equal(p.text("#stats .tip"), "0Week of 5 Oct");
  assert.deepEqual($$("#stats .col").filter(e => e.tabIndex === 0).map(e => e.dataset.week), ["0"], "one stop for Tab");
  p.page.nousort.onState({ engine: Object.assign({}, p.S.engine, { moved_today: 4 }) });
  await p.settle();
  assert.equal(doc.activeElement.dataset.week, "0", "a new number does not take the focus away");
  assert.equal(p.sent.filter(x => x[0] === "stats").length, 2, "asked again after something was sorted");
  await p.click('[data-act="metric"][data-v="space"]');
  assert.deepEqual($$("#stats .gl em").map(e => e.textContent), ["0", "1 GB", "2 GB", "3 GB"]);
  assert.deepEqual($$("#stats .hb").map(e => e.textContent), ["Other3.0 GB", "PDF1.0 MB"]);
  await p.click('[data-act="go"][data-v="history"]');
  assert.equal(p.X.sec, "history");
  clean(p);

  const none = await open({ stats: () => ({ today: span("2026-12-25", {}), weeks: weeks().weeks.slice(0, 4), all: span("2026-01-01", {}) }) });
  assert.match(none.text("#stats"), /Nothing was sorted in the last 12 weeks/);
  const broken = await open({ stats: () => { throw "journal is locked"; } });
  assert.match(broken.text("#stats"), /journal is locked/);
  none.lint("no weeks"); clean(none); broken.lint("no numbers"); clean(broken);
});

test("files are sorted once, chosen or dropped, after a look at the plan", async () => {
  const p = await open(), { $, $$ } = p, paths = [HOME + "Desktop\\" + EVIL, "E:\\in"];
  await p.click('[data-act="once-pick"]');
  assert.deepEqual(p.last("sort_plan"), { paths });
  assert.equal(p.text(".dlg h2"), "Sort 4 files once?");
  assert.deepEqual($$(".dlg .facts dd").map(e => e.textContent), ["3", "2", "5"]);
  assert.deepEqual($$(".dlg .files .p").map(e => e.textContent), ["→ Documents\\PDF\\new " + EVIL, "Copy → Pictures", "Already there, the extra copy is removed", "Waits in Review first", "Stays: Why " + EVIL, "Stays: Why " + EVIL]);
  assert.match(p.text(".dlg"), /and 3 more.*1 file waits in Review first.*There are too many files/);
  p.lint("once dialog");
  await p.click('[data-dlg="cancel"]');
  assert.equal(p.last("sort_once"), undefined);

  p.page.nousort.onFiles({ kind: "over" });
  assert.ok($("#drop").classList.contains("over"));
  p.page.nousort.onFiles({ kind: "leave" });
  assert.ok(!$("#drop").classList.contains("over"));
  p.page.nousort.onFiles({ kind: "over" });
  p.page.nousort.onFiles({ kind: "drop", paths });
  assert.ok($("#drop button").disabled, "one question at a time");
  await p.settle();
  assert.ok(!$("#drop").classList.contains("over"));
  p.page.nousort.onFiles({ kind: "drop", paths: ["C:\\other.pdf"] });
  await p.click('[data-dlg="ok"]');
  assert.deepEqual(p.last("sort_once"), { paths });
  assert.match(p.text("#toast"), /Sorting 4 files/);

  p.page.nousort.onFiles({ kind: "over" });
  p.page.nousort.onFiles({ kind: "refused", why: "2001 files are too many <b>at once</b>." });
  await p.settle();
  assert.equal(p.text("#toast"), "2001 files are too many <b>at once</b>.");
  assert.equal(p.sent.filter(x => x[0] === "sort_plan").length, 2, "nothing is looked at");
  assert.ok(!$("#drop").classList.contains("over"));

  p.X.go("settings");
  p.page.nousort.onFiles({ kind: "over" });
  p.page.nousort.onFiles({ kind: "drop", paths });
  await p.settle();
  assert.equal(p.text("#toast"), "Drop files on Home to sort them once.");
  assert.equal(p.sent.filter(x => x[0] === "sort_plan").length, 2);
  clean(p);

  const stay = await open({ sort_plan: () => ({ partial: false, counts: [{ step: "stay", files: 1, bytes: 1 }], files: [{ path: "C:\\a", size: 0, step: "stay", rule: null, to: null, duplicate_of: null, why: "A hidden or system file" }] }) });
  await stay.click('[data-act="once-pick"]');
  assert.equal(stay.text(".dlg h2"), "Nothing to sort");
  assert.equal(stay.$('[data-dlg="ok"]'), null);
  const nothing = await open({ sort_plan: () => ({ partial: false, counts: [], files: [] }) });
  await nothing.click('[data-act="once-pick"]');
  assert.equal(nothing.X.dlg, null);
  assert.equal(nothing.text("#toast"), "There are no files to sort.");
});

test("presets are added on top, switched off, and can be edited", async () => {
  const p = await open(), { $, $$, X } = p;
  p.X.go("rules");
  await p.click('[data-act="presets"]');
  assert.equal(p.last("presets").rules.length, 5);
  assert.deepEqual($$(".pset h2").map(e => e.textContent), ["Photos", "Papers " + EVIL]);
  assert.equal($$(".pset")[0].querySelectorAll(".dest").length, 2, "both rules of the preset are shown");
  await p.click('[data-act="ps-filter"][data-v="docs"]');
  assert.deepEqual($$(".pset h2").map(e => e.textContent), ["Papers " + EVIL]);
  await p.click('[data-act="ps-filter"][data-v="all"]');
  await p.click('[data-act="ps-add"][data-v="photos"]');
  const rules = p.last("save_config").config.rules;
  assert.deepEqual(rules.map(r => [r.id, r.enabled]), [[6, false], [7, false], [1, true], [2, true], [3, true], [4, false], [5, true]]);
  assert.equal(p.text(".pset .chip.ok"), null);
  assert.match(p.text(".pset .pf"), /Added, switched off/);
  assert.equal(doc.activeElement.dataset.act, "ps-edit", "the button that took its place has the focus");
  p.lint("presets with one added");
  await p.click('[data-act="ps-edit"]');
  assert.equal(p.text("h1"), "Edit rule");
  assert.equal($('[data-act="ed-back"]').at.get("aria-label"), "Back to presets");
  await p.click('[data-act="ed-back"]');
  assert.equal(p.text("h1"), "Presets");
  await p.click('[data-act="go"][data-v="rules"]');
  assert.equal(X.ui.rv, "list");
  clean(p);
});

test("a rule from files: chosen, dropped, left over, or picked in Review", async () => {
  const p = await open(), { $, $$, X } = p;
  p.X.go("rules");
  await p.click('[data-act="presets"]');
  await p.click('[data-act="ex-pick"]');
  assert.deepEqual(p.last("suggest_rule").paths, [HOME + "Desktop\\" + EVIL, "E:\\in"]);
  assert.deepEqual($$(".sugg b").map(e => e.textContent), ['The names contain "' + EVIL + '"', "All are .pdf files"]);
  await p.click('[data-act="ex-use"]');
  assert.equal(p.text("h1"), "New rule");
  assert.equal($("#c-dest").value, "Documents\\Bill");
  await p.click('[data-act="ed-save"]');
  assert.deepEqual((({ id, enabled, name_glob, exts, dest }) => ({ id, enabled, name_glob, exts, dest }))(p.last("save_config").config.rules[0]), { id: 6, enabled: true, name_glob: "*bill*", exts: ["pdf"], dest: "{Documents}\\Bill" });

  await p.click('[data-act="presets"]');
  await p.click('[data-act="ex-clear"]');
  assert.equal(doc.activeElement.dataset.act, "ex-pick");
  p.page.nousort.onFiles({ kind: "drop", paths: ["C:\\a.pdf"] });
  await p.settle();
  assert.deepEqual(p.last("suggest_rule").paths, ["C:\\a.pdf"]);

  p.X.go("home");
  await p.click('[data-act="once-pick"]');
  await p.click('[data-dlg="rule"]');
  assert.deepEqual(p.last("suggest_rule").paths, ["E:\\in\\4.pdf"]);
  assert.equal(p.text("h1"), "Presets");

  p.X.go("review");
  await p.click('[data-act="rv-rule"]');
  assert.deepEqual(p.last("suggest_rule").paths, p.S.engine.review.filter(it => it.checked).map(it => it.path));
  clean(p);

  p.app.suggest_rule = () => [];
  await p.click('[data-act="ex-clear"]');
  await p.click('[data-act="ex-pick"]');
  assert.match(p.text("#ex"), /Nothing in common/);
  assert.ok($('#ex [data-act="rule-new"]'));
  p.app.suggest_rule = () => { throw "Choose at least one file"; };
  await p.click('[data-act="ex-clear"]');
  await p.click('[data-act="ex-pick"]');
  assert.equal(p.text("#toast"), "Choose at least one file");
  assert.ok($("#drop"), "back to the start");
});

/** Press every control of every page once, each time starting from that page. */
test("every control does something without an error", { timeout: 300000 }, async () => {
  const p = await open(), { X } = p;
  const pages = { home: "home", watch: "watch", rules: "rules", review: "review", "review as pictures": "review", history: "history", dupes: "dupes", "clean-up off": "clean", "clean-up": "clean", "large files": "clean", "empty folders": "clean", settings: "settings", "settings with times": "settings", "rule 1": "rules", "rule 3": "rules", "new rule": "rules", presets: "rules", "rule from files": "rules" };
  const key = e => e.tag + [...e.at].filter(([k]) => k.startsWith("data-") || k === "id").join("|");
  const controls = root => [...new Set(p.$$(root + " [data-act]").concat(p.$$(root + " [data-on]")).map(key))];
  const find = k => p.$$("#app [data-act]").concat(p.$$("#app [data-on]")).find(e => key(e) === k);
  const start = async name => {
    if (X.dlg) X.dlg.cancel();
    Object.assign(X.ui, { ed: null, menu: null, rv: "list", rvView: name === "review as pictures" ? "grid" : "list" });
    X.go(pages[name]);
    const s = state();
    if (name === "settings with times") {
      s.config.settings.schedule = { hours: [{ days: ["mon", "fri"], from: "08:00", to: "17:00" }, { from: "20:00", to: "24:00" }], quiet: [{ from: "22:00", to: "07:00" }], hold_on_battery: true };
      s.engine.hold = { kind: "quiet_hours", message: "quiet hours", until: NOW + 9000 };
    }
    if (name === "clean-up") s.config.settings.cleanup = { enabled: true, installers: true, archives: false, days: 45 };
    p.page.nousort.onState(s);
    if (pages[name] === "clean") X.A["cl-tab"]({ dataset: { v: { "large files": "large", "empty folders": "empty" }[name] || "old" } });
    if (name === "rule 1") X.A["rule-edit"]({ dataset: { r: "1" } });
    if (name === "rule 3") X.A["rule-edit"]({ dataset: { r: "3" } });
    if (name === "new rule") X.A["rule-new"]();
    X.ui.ex = { paths: [], list: null };
    if (name === "presets" || name === "rule from files") X.A.presets();
    if (name === "rule from files") X.A["ex-pick"]();
    await p.settle();
  };
  const press = async (e, where) => {
    try {
      if (!e.at.has("data-on")) await p.click(e);
      else if (e.type === "checkbox") { e.checked = !e.checked; fire(e, "change"); }
      else { e.focus(); if (e.tag !== "select") e.value += "x"; fire(e, "input"); fire(e, "change"); }
    } catch (x) { p.problems.add(where + ": " + x.stack.split("\n").slice(0, 3).join(" ")); }
    await p.settle();
    p.lint(where);
  };
  for (const name of Object.keys(pages)) {
    await start(name);
    p.lint(name);
    for (const k of controls("#main")) {
      await start(name);
      const e = find(k), where = name + " " + k.slice(0, 70);
      if (!e || e.disabled) continue;
      await press(e, where);
      if (X.ui.menu) for (const m of controls("#main .menu")) { await start(name); await press(find(k), where); if (find(m)) await press(find(m), where + " > " + m); }
      if (X.dlg) for (const b of p.$$(".dlg [data-dlg]").map(b => b.at.get("data-dlg"))) {
        if (!X.dlg) await press(find(k) || e, where);
        const d = X.dlg && p.$('.dlg [data-dlg="' + b + '"]');
        if (d) { fire(d, "click"); await p.settle(); p.lint(where + " > " + b); }
      }
    }
  }
  clean(p);
});

test("a rule keeps everything it has when it is opened and saved", async () => {
  const p = await open(), before = JSON.parse(JSON.stringify(p.S.config.rules));
  p.X.go("rules");
  for (let i = 0; i < before.length; i++) {
    await p.click('#main .rowbtn[data-r="' + (i + 1) + '"]');
    assert.equal(p.text("#title"), "Edit rule");
    await p.click('[data-act="ed-save"]');
    assert.equal(p.$("#main table.rules") !== null, true, "back in the list");
    assert.equal(doc.activeElement.dataset.r, String(i + 1), "the focus is on the saved rule");
  }
  const tidy = r => Object.fromEntries(Object.entries(r).filter(([, v]) => v !== "any").map(([k, v]) => [k, v]).sort());
  assert.deepEqual(p.last("save_config").config.rules.map(tidy), before.map(r => { const x = tidy(r); if (!r.dest) delete x.action; return x; }));
  clean(p);
});

test("a size limit written by hand stays as it is until it is changed", async () => {
  const p = await open(), size = () => p.last("save_config").config.rules[1].size;
  p.S.config.rules[1].size = { greater_than: 5000002 }; // 4.768374 MB, which is one byte less
  p.page.nousort.onState(p.S);
  p.X.go("rules");
  const again = async () => { await p.click('#main .rowbtn[data-r="2"]'); };
  await again();
  await p.type("#c-dest", "Pictures\\Other");
  await p.click('[data-act="ed-save"]');
  assert.deepEqual(size(), { greater_than: 5000002 });
  await again();
  await p.click('[data-act="ed-seg"][data-k="size.op"][data-v="less_than"]');
  await p.click('[data-act="ed-save"]');
  assert.deepEqual(size(), { less_than: 5000002 }, "only the direction was changed");
  await again();
  await p.type("#c-size", "2");
  await p.click('[data-act="ed-save"]');
  assert.deepEqual(size(), { less_than: 2 * 1024 * 1024 });
  clean(p);
});

test("a new rule: fields, conditions, tokens, preview, save", async () => {
  const p = await open();
  p.X.go("rules");
  await p.click('[data-act="rule-new"]');
  assert.equal(doc.activeElement.id, "c-type");
  assert.equal(p.last("rule_plan"), undefined, "nothing to look at yet");
  await p.click('[data-act="ed-save"]');
  assert.equal(p.last("save_config"), undefined);
  assert.equal(doc.activeElement.id, "c-type", "at the first field with a message");
  assert.match(p.text("#err-type"), /Choose a category/);
  assert.match(p.text("#err-dest"), /Choose a folder/);
  await p.type("#c-type", "pdf");
  assert.equal(p.text("#err-type"), "");
  await p.type("#c-name", "*bill?|a.b*");
  await p.toggle('[data-on="ed-regex"]');
  assert.equal(p.$("#c-name").value, "bill.$|^a\\.b");
  await p.toggle('[data-on="ed-regex"]');
  assert.equal(p.$("#c-name").value, "*bill?|a.b*");
  await p.type("#c-dest", "Documents\\Bills\\");
  p.$("#c-dest").setSelectionRange(10, 10);
  await p.click('[data-act="tok"][data-v="{yyyy}"]');
  assert.equal(p.$("#c-dest").value, "Documents\\{yyyy}Bills\\");
  assert.equal(p.$("#tok-name").hidden, true);
  p.$("#c-rename").focus();
  assert.equal(p.$("#tok-name").hidden, false);
  await p.click('[data-act="tok"][data-v="{name}"]');
  assert.equal(p.$("#c-rename").value, "{name}");
  await p.click('[data-act="menu"][data-v="cond"]');
  assert.equal(doc.activeElement.dataset.act, "cond-add", "the menu has the focus");
  await p.key("ArrowDown");
  assert.equal(doc.activeElement.dataset.v, "age");
  await p.key("Escape");
  assert.equal(doc.activeElement.dataset.act, "menu");
  await p.click('[data-act="menu"][data-v="cond"]');
  await p.click('[data-act="cond-add"][data-v="folders"]');
  await p.click('[data-act="ed-folder"][data-v="{Desktop}"]');
  await p.click('[data-act="ed-move"][data-v="1"]');
  assert.match(p.text("#main"), /Position 2 of 6/);
  assert.match(p.text("#ed-prev"), /These 2 files would move/);
  assert.match(p.text("#ed-prev"), /#1 above comes first/);
  const asked = p.last("rule_plan");
  assert.equal(asked.index, 1);
  assert.equal(asked.rules.length, 6);
  await p.click('[data-act="ed-save"]');
  const { rules } = p.last("save_config").config;
  assert.deepEqual(rules[1], { id: 6, enabled: true, exts: [], conflict: "number", category: "pdf", name_glob: "*bill?|a.b*", folders: ["{Downloads}", "{Desktop}"], dest: "{Documents}\\{yyyy}Bills\\", action: "move", rename: "{name}" });
  assert.equal(doc.activeElement.dataset.r, "6");
  clean(p);
});

test("preview all rules: files and folders for each rule, nothing is moved", async () => {
  const p = await open();
  p.X.go("rules");
  // A change that is not saved yet counts.
  p.X.C.rules.reverse();
  await p.click('#main [data-act="plan"]');
  assert.deepEqual(p.last("rules_plan").rules.map(r => r.id), [5, 4, 3, 2, 1]);
  assert.equal(doc.activeElement.id, "title");
  assert.equal(p.text(".facts"), "Sorted61Wait in Review1Stay3No rule fits7");
  const parts = p.$$("#main .plan");
  assert.equal(parts.length, 3, "two rules with files, and the files without a rule");
  const [last, bill, none] = parts.map(x => x.textContent.replace(/\s+/g, " "));
  assert.match(last, /These 60 files would move/);
  assert.match(last, /0 ?25 files/);
  assert.match(last, /and 2 more folders/);
  assert.match(last, /2 files are already there/);
  assert.match(last, /1 file waits in Review first/);
  assert.match(last, /2 other files match, but #5 above comes first/);
  assert.match(last, /3 files that match stay where they are: Destination <img/);
  assert.match(bill, /1 file gets another name/);
  assert.doesNotMatch(bill, /receipt\.pdf/, "files only when asked for");
  assert.match(none, /No rule fits these 7 files/);
  assert.match(p.text("#main .pnotes"), /No files for these rules right now: #3 and #4\. ?Switched off: #2\./);
  p.lint("plan");
  const show = k => `#main [data-act="plan-files"][data-k="${k}"]`;
  await p.click(show(1));
  assert.equal(p.$(show(1)).at.get("aria-expanded"), "true");
  assert.equal(doc.activeElement.dataset.k, "1");
  assert.equal(p.$$("#main .plan")[0].querySelectorAll(".pvrow").length, 50);
  assert.match(p.$$("#main .plan")[0].textContent, /Only the first 50 files are listed/);
  await p.click(show(1));
  assert.equal(p.$$("#main .pvrow").length, 0);
  await p.click(show("none"));
  assert.match(p.$$("#main .plan")[2].textContent, /Only the first 1 files are listed|odd <img/);
  p.lint("plan, files");
  assert.ok(!p.sent.some(x => ["save_config", "sort_once", "tidy"].includes(x[0])), "only looked");
  // From here to a rule, and to a rule for what is left.
  await p.click('#main [data-act="plan-rest"]');
  assert.deepEqual(p.last("suggest_rule").paths, [HOME + "Downloads\\odd " + EVIL]);
  await p.click('#main [data-act="go"][data-v="rules"]');
  assert.equal(p.X.ui.plan, null);
  await p.click('#main [data-act="plan"]');
  await p.click('#main .plan [data-act="rule-edit"][data-r="1"]');
  assert.equal(p.text("#title"), "Edit rule");
  clean(p);
});

test("preview all rules: stopping, leaving and a problem", async () => {
  let answer = () => null;
  const p = await open({ rules_plan: () => answer() });
  p.X.go("rules");
  p.$('#main [data-act="plan"]').focus();
  fire(doc.activeElement, "click");
  assert.ok(p.$('#main [data-act="plan-stop"]'), "it can be stopped while it looks");
  fire(p.$('#main [data-act="plan-stop"]'), "click");
  await p.settle();
  assert.ok(p.last("search_stop"));
  assert.match(p.text("#main"), /Stopped before all files were looked at/);
  answer = () => { throw "Rule 2: " + EVIL; };
  await p.click('#main [data-act="plan"]');
  assert.match(p.text("#main .empty"), /Rule 2: <img/);
  // Leaving the page ends the search.
  const n = p.sent.filter(x => x[0] === "search_stop").length;
  fire(p.$('#main [data-act="plan"]'), "click");
  p.X.go("home");
  await p.settle();
  assert.equal(p.sent.filter(x => x[0] === "search_stop").length, n + 1);
  assert.equal(p.X.sec, "home");
  clean(p);
});

test("what the backend says about a rule shows up at its field", async () => {
  let refuse = null;
  const p = await open({ rule_check: ({ rule: r }) => r.name_regex === "(" ? { field: "regex", message: "Not a valid expression " + EVIL } : null, save_config: () => { if (refuse) throw refuse; return p.S; } });
  p.X.go("rules");
  await p.click('#main .rowbtn[data-r="1"]');
  await p.toggle('[data-on="ed-regex"]');
  await p.type("#c-name", "(");
  assert.equal(p.text("#err-name"), "Not a valid expression " + EVIL);
  assert.equal(p.$("#c-name").at.get("aria-invalid"), "true");
  await p.click('[data-act="ed-save"]');
  assert.equal(p.last("save_config"), undefined);
  assert.equal(doc.activeElement.id, "c-name");
  await p.type("#c-name", "(a)");
  assert.equal(p.$("#c-name").at.get("aria-invalid"), undefined);
  // A save that fails brings the draft back instead of losing it.
  refuse = "disk full";
  await p.click('[data-act="ed-save"]');
  assert.equal(p.$("#c-name").value, "(a)");
  assert.match(p.text("#toast"), /disk full/);
  clean(p);
});

test("leaving a rule with changes asks first", async () => {
  const p = await open();
  p.X.go("rules");
  await p.click('#main .rowbtn[data-r="1"]');
  await p.click('[data-act="ed-back"]');
  assert.equal(p.X.dlg, null, "nothing was changed");
  await p.click('#main .rowbtn[data-r="1"]');
  await p.click('[data-act="ed-seg"][data-v="copy"]');
  await p.click('#nav [data-v="home"]');
  assert.equal(doc.activeElement.dataset.dlg, "cancel");
  await p.click('[data-dlg="cancel"]');
  assert.equal(p.X.sec, "rules");
  await p.click('#nav [data-v="home"]');
  await p.click('[data-dlg="drop"]');
  assert.equal(p.X.sec, "home");
  assert.equal(p.last("save_config"), undefined);
  clean(p);
});

test("rules are reordered with arrows, keys and by dragging", async () => {
  const p = await open(), order = () => p.last("save_config").config.rules.map(r => r.id).join("");
  p.X.go("rules");
  await p.click('[data-act="rule-down"][data-r="1"]');
  assert.equal(order(), "21345");
  assert.equal(doc.activeElement.dataset.r + doc.activeElement.dataset.act, "1rule-down", "the focus moved along");
  p.$('.rowbtn[data-r="1"]').focus();
  await p.key("ArrowUp", { altKey: true });
  assert.equal(order(), "12345");
  assert.equal(doc.activeElement.dataset.r, "1");
  const before = p.sent.length;
  await p.click('[data-act="rule-up"][data-r="1"]');
  assert.equal(p.sent.length, before, "the first rule cannot go up");
  const drag = async (from, to, end) => {
    const row = p.$('.rowbtn[data-r="' + from + '"]');
    fire(row, "pointerdown", { clientY: 100 });
    doc.under = p.$('tr[data-r="' + to + '"]');
    fire(row, "pointermove", { clientY: 140 });
    end();
    doc.under = null;
    fire(row, "click");
    await p.settle();
  };
  await drag(1, 4, () => fire(p.$("#main"), "pointerup"));
  assert.equal(order(), "23415");
  assert.equal(p.X.ui.rv, "list", "dropping does not open the rule");
  const saved = p.sent.length;
  await drag(1, 4, () => fire(p.$("#main"), "keydown", { key: "Escape" }));
  assert.equal(p.sent.length, saved, "Escape cancels");
  clean(p);
});

test("history: what a file can still do, and putting it back", async () => {
  const p = await open();
  await p.click('#nav [data-v="history"]');
  const asked = p.last("history");
  assert.equal(asked.query.text, "");
  assert.ok(asked.query.since < NOW - 28 * 86400 && asked.query.since > NOW - 31 * 86400);
  assert.equal(p.$$("#hist-list .hrow").length, 9, "the newest session is unfolded, the other one is not");
  const says = i => { const r = p.$$("#hist-list .hrow")[i], b = r.querySelector(".hb1 button"); return [r.querySelector(".chip").textContent, b ? b.textContent : ""].join(" / "); };
  assert.deepEqual([0, 1, 2, 3, 4, 5, 6, 7, 8].map(says), ["Moved / Put back", "Copied / Remove copy", "Drive not connected / Try again", "Changed since, stays in place / Show", "Moved or deleted since / ",
    "Original is gone, copy stays / Show", "In the Recycle Bin / Put back", "Deleted permanently / ", "Put back / "]);
  await p.click("#hist-list .hrow .hb1 button");
  assert.deepEqual(p.last("put_back").refs, [{ session: 1, time: 9, place: 0 }]);
  assert.ok(p.$$('#hist-list [data-act="back-session"]').every(b => b.disabled), "one at a time");
  const n = p.sent.filter(x => x[0] === "history").length;
  p.page.nousort.onToast({ title: "Undo: 1 files put back", body: "" });
  await p.settle();
  assert.equal(p.sent.filter(x => x[0] === "history").length, n + 1, "the list is asked for again");
  await p.click('#hist-list [data-act="back-session"][data-v="1"]');
  assert.deepEqual(p.last("put_back_session"), { session: 1 });
  clean(p);
});

test("history: a removal that was interrupted is not called done", async () => {
  const rows = [row(3, { action: "recycled", to: null, unsure: true }), row(2, { action: "deleted", to: null, can_undo: false, unsure: true }), row(1, { action: "recycled", to: null, unsure: true, undone: true, can_undo: false })];
  const p = await open({ history: () => ({ session_count: 1, total: 3, sessions: [{ session: 1, first: NOW, last: NOW, moved: 0, copied: 0, removed: 3, bytes: 9, undone: 1, left: 1, matches: 3, rows, from: null, to: null }] }) });
  p.X.go("history");
  await p.settle();
  const says = p.$$("#hist-list .hrow").map(r => { const b = r.querySelector(".hb1 button"); return [r.querySelector(".chip").textContent, b ? b.textContent : ""].join(" / "); });
  assert.deepEqual(says, ["Interrupted, not known if removed / Put back", "Interrupted, not known if removed / ", "Put back / "]);
  clean(p);
});

test("history: search, filters, period, and the reason of a failure", async () => {
  const p = await open();
  p.X.go("history");
  await p.settle();
  await p.click('[data-act="hist-open"][data-v="1"]');
  assert.equal(p.$$("#hist-list .hrow").length, 0);
  assert.equal(doc.activeElement.dataset.v, "1", "the focus stays");
  await p.type("#hq", "bill");
  assert.equal(p.last("history").query.text, "bill");
  assert.equal(p.$$("#hist-list .hrow").length, 11, "what was found is unfolded");
  assert.equal(doc.activeElement.id, "hq");
  await p.click('[data-act="hist-filter"][data-v="removed"]');
  assert.deepEqual(p.last("history").query.actions, ["recycled", "deleted", "cleanedup", "folderremoved"]);
  await p.click('[data-act="hist-filter"][data-v="back"]');
  assert.equal(p.last("history").query.only_undone, true);
  const d = p.$("#hd");
  d.value = "1"; fire(d, "change");
  await p.settle();
  assert.ok(p.last("history").query.since > NOW - 86400 - 1);
  const e = state().engine, from = HOME + "Downloads\\" + EVIL;
  p.page.nousort.onState({ engine: Object.assign(e, { recent: [{ time: NOW, name: EVIL, from, to: null, result: { kind: "not_undone", reason: "in use" } }] }) });
  await p.settle();
  assert.match(p.text("#hist-list .why"), /Not put back: in use/);
  clean(p);
});

test("history: an answer that fails, and one that comes too late", async () => {
  let answer = () => { throw "no access"; };
  const p = await open({ history: () => answer() });
  p.X.go("history");
  await p.settle();
  assert.match(p.text("#hist-list"), /cannot be read.*no access/);
  answer = () => null;
  p.X.go("home"); p.X.go("history");
  await p.settle();
  assert.match(p.text("#hist-list"), /cannot be read/, "nothing new was said");
  answer = () => ({ sessions: [], session_count: 0, total: 0 });
  await p.type("#hq", "x");
  assert.match(p.text("#hist-list"), /Nothing matches/);
  clean(p);
});

const many = n => Array.from({ length: n }, (_, i) => ({ path: HOME + "Downloads\\" + i + ".bin", source_folder: HOME + "Downloads", size: 1, dest: HOME + "Documents", duplicate_of: null, checked: false, reason: null }));
const picked = p => p.$$("#main [data-row]").map(r => (r.at.get("aria-selected") === "true" ? "x" : "-")).join("");
test("review: the keyboard, the mouse, and what is processed", async () => {
  const p = await open();
  p.X.go("review");
  await p.settle();
  assert.equal(picked(p), "xx-x-");
  assert.deepEqual(p.$$("#main .to").map(e => e.textContent), ["Documents\\PDF", "Recycle Bin (duplicate)", "Skipped", "Copy to Pictures\\2026 photo.jpg", "Recycle Bin (old file)"]);
  assert.equal(p.text("#rv-foot .sum span"), "1 moved · 1 copied · 1 removed · 18 KB");
  const row = i => p.$('#main [data-row="' + i + '"]'), first = row(0);
  first.focus();
  await p.key(" ");
  assert.equal(picked(p), "-x-x-");
  await p.key("ArrowDown");
  assert.equal(doc.activeElement.dataset.row, "1");
  assert.equal(first.isConnected, true, "moving around does not build the list again");
  await p.key("ArrowDown", { shiftKey: true });
  await p.key("ArrowDown", { shiftKey: true });
  await p.key("ArrowDown", { shiftKey: true });
  assert.equal(picked(p), "-x-xx", "a file without a place to go cannot be picked");
  await p.key("Home");
  await p.key("a", { ctrlKey: true });
  assert.equal(picked(p), "xx-xx");
  await p.click('[data-act="review-none"]');
  await p.click(row(0).querySelector(".nm"));
  fire(row(4), "click", { shiftKey: true });
  await p.settle();
  assert.equal(picked(p), "xx-xx");
  const box = row(1).querySelector(".cb");
  fire(box, "click"); box.checked = false; fire(box, "change");
  await p.settle();
  assert.equal(picked(p), "x--xx", "a click on the box counts once");
  await p.click('[data-act="review-process"]');
  assert.deepEqual(p.last("review_decide").picks, [HOME + "Desktop\\" + EVIL, HOME + "Downloads\\photo.jpg", HOME + "Downloads\\setup.exe"].map(path => ({ path, choice: "accept" })));
  clean(p);
});

test("review: another folder for one file and for the selection", async () => {
  const p = await open();
  p.X.go("review");
  await p.settle();
  p.$('#main [data-row="0"]').focus();
  await p.key("c");
  assert.equal(doc.activeElement.dataset.act, "rv-dest", "C opens the folders");
  assert.deepEqual(p.$$("#main .menu button").map(b => b.textContent), ["Pictures\\Sorted", "Downloads\\Installers", "D:\\" + EVIL, "Choose a folder…"]);
  await p.click(p.$$("#main .menu button")[0]);
  assert.deepEqual(p.last("review_set_dest"), { paths: [HOME + "Desktop\\" + EVIL], dest: HOME + "Pictures\\Sorted" });
  await p.click('[data-act="menu"][data-v="dest:*"]');
  await p.click('#rv-bar .menu [data-v=""]');
  assert.deepEqual(p.last("review_set_dest"), { paths: [HOME + "Desktop\\" + EVIL, HOME + "Downloads\\photo.jpg"], dest: HOME + "Documents\\Picked" });
  clean(p);
});

test("review: pictures, long lists, and files that leave the list", async () => {
  const p = await open(), e = state().engine;
  p.X.go("review");
  await p.settle();
  assert.equal(p.$$("#main .thw img").length, 1);
  assert.deepEqual(p.sent.filter(x => x[0] === "thumbnail").map(x => x[1].path.slice(-9)).sort(), [EVIL.slice(-9), "photo.jpg", "\\copy.pdf".slice(-9)].sort(), "only kinds that have a picture");
  const asked = p.sent.length;
  p.X.go("review");
  await p.settle();
  assert.equal(p.sent.length, asked, "pictures are kept");
  doc.layout = { head: 120, row: 59, cols: 1, screen: 600 };
  p.page.nousort.onState({ engine: Object.assign(e, { review: many(1200), review_rev: 2 }) });
  await p.settle();
  p.$('#main [data-row="0"]').focus();
  await p.key("End");
  assert.equal(doc.activeElement.dataset.row, "1199");
  await p.key(" ");
  p.page.nousort.onState({ engine: Object.assign(e, { review: many(1200).filter((_, i) => i !== 1198), review_rev: 3 }) });
  await p.settle();
  assert.equal(doc.activeElement.dataset.p, HOME + "Downloads\\1199.bin", "the keyboard stays on the same file");
  assert.match(p.text("#rv-bar"), /^1 selected/);
  clean(p);
});

test("review: 100,000 files, of which only those on the screen are drawn", async () => {
  const p = await open(), N = 100000, e = state().engine, list = many(N), grid = () => p.$("#rv-grid"), page = () => p.$("#main .content"), rows = () => p.$$("#rv-grid [data-row]");
  const push = async more => { delete e.review; if (more.review_rev) e.review_rev = more.review_rev; p.page.nousort.onState({ engine: Object.assign({}, e, more) }); await p.settle(); };
  const scroll = async top => { page().scrollTop = top; fire(page(), "scroll"); await p.settle(); };
  const file = n => HOME + "Downloads\\" + n + ".bin", at = () => +doc.activeElement.dataset.row;
  /** The rows on the screen are drawn, few others are, and the scroll bar is as long as for all of them. */
  const check = (what, total = N) => {
    const l = doc.layout, lines = Math.ceil(total / l.cols), drawn = rows().map(r => +r.dataset.row), pad = /padding:([\d.]+)px 0 ([\d.]+)px/.exec(grid().at.get("style")).slice(1).map(Number);
    const first = Math.max(0, Math.floor((page().scrollTop - l.head) / l.row)) * l.cols, last = Math.min(total, Math.ceil((page().scrollTop - l.head + l.screen) / l.row) * l.cols) - 1;
    assert.ok(drawn[0] <= first && drawn[drawn.length - 1] >= last, what + ": " + first + "–" + last + " are on the screen, drawn are " + drawn[0] + "–" + drawn[drawn.length - 1]);
    assert.deepEqual(drawn, drawn.map((_, i) => drawn[0] + i), what + ": in order");
    assert.ok(drawn.length <= 40 * l.cols, what + ": " + drawn.length + " rows are drawn");
    assert.equal(pad[0] + Math.ceil(drawn.length / l.cols) * l.row + pad[1], lines * l.row, what + ": the height of all rows");
    assert.equal(p.$$('#main [data-row][tabindex="0"], #rv-grid[tabindex="0"]').length, 1, what + ": one stop for Tab");
  };
  doc.layout = { head: 120, row: 61, cols: 1, screen: 600 };
  p.X.go("review");
  await push({ review: list, review_rev: 2 });
  assert.equal(grid().at.get("aria-rowcount"), String(N));
  check("at the top");

  rows()[0].focus();
  const kept = rows()[9];
  await scroll(500);
  assert.ok(kept.isConnected, "a row that stays is not drawn again");
  await scroll(3e6);
  check("in the middle");
  assert.equal(doc.activeElement.id, "rv-grid", "the file with the focus was scrolled away, the list has it now");
  await push({ moved_today: 9 });
  assert.equal(doc.activeElement.id, "rv-grid");
  await p.key("ArrowDown");
  assert.equal(at(), 1, "from the file it was on");
  check("back with the keyboard");
  await p.key("End");
  assert.equal(at(), N - 1);
  check("at the end");
  await p.key(" ");
  await p.key("ArrowUp", { shiftKey: true });
  await p.key("Home", { shiftKey: true });
  assert.match(p.text("#rv-bar"), /^100000 selected/);
  assert.equal(at(), 0);
  await p.click('[data-act="review-none"]');

  // Only what changed comes along.
  await scroll(50000 * 61);
  const change = (from, c) => ({ review_rev: from + 1, review_changes: Object.assign({ from, rev: from + 1, all: false, removed: [], changed: [], added: [] }, c) });
  await push(change(2, { changed: [Object.assign({}, list[50000], { reason: "In use" })], added: [Object.assign({}, list[0], { path: file("new") })], removed: [file(3), file(N - 1)] }));
  assert.equal(grid().at.get("aria-rowcount"), String(N - 1));
  assert.match(p.$$("#rv-grid .nm").map(x => x.textContent).join(" "), /50000\.bin.*In use/);
  check("after a change", N - 1);
  await p.click(rows()[0].querySelector(".nm")); await p.key("End");
  assert.equal(doc.activeElement.dataset.p, file("new"), "a new file comes last");
  check("a new one", N - 1);
  assert.equal(p.sent.filter(x => x[0] === "get_state").length, 1);
  // A change that does not fit the list on the page: ask for all of it.
  p.app.get_state = () => Object.assign(state(), { engine: Object.assign({}, e, { review: many(3), review_rev: 6 }) });
  p.page.nousort.onState({ engine: Object.assign({}, e, change(4, { removed: [file(1)] })) });
  p.page.nousort.onState({ engine: Object.assign({}, e, change(5, { removed: [file(2)] })) });
  await p.settle();
  assert.equal(p.sent.filter(x => x[0] === "get_state").length, 2, "asked once");
  assert.equal(rows().length, 3);

  // As pictures, several in a line; the real sizes are learned from what was drawn.
  doc.layout = { head: 120, row: 250, cols: 3, screen: 600 };
  await push({ review: list, review_rev: 7 });
  await p.click('[data-act="rv-view"][data-v="grid"]');
  check("pictures");
  await scroll(4e6);
  check("pictures further down");
  await scroll(0);
  rows()[0].focus();
  await p.key("ArrowDown"); await p.key("ArrowRight");
  assert.equal(at(), 4);
  await p.key("End");
  check("the last picture");

  // Much happening at once must not pile up.
  const t0 = process.cpuUsage();
  for (let i = 0; i < 25; i++) { await push(change(7 + i, { removed: [file(i)] })); await p.key("ArrowUp"); }
  const { user } = process.cpuUsage(t0);
  assert.ok(user < 10e6, "25 changes and keys took " + Math.round(user / 1000) + " ms of the processor");
  p.lint("a long list");
  clean(p);
});

test("review: the answer to a saved setting brings only what changed in the list", async () => {
  const p = await open();
  const said = answer => Object.assign(state(), { config: p.S.config, engine: Object.assign({}, p.S.engine, { review: undefined }, answer) });
  const names = () => p.X.S.engine.review.map(i => i.path.split("\\").pop()).join();
  const all = names(), save = async () => { p.X.go("settings"); await p.toggle('#main [data-on="flag"][data-k="autostart"]'); };
  p.app.save_config = () => said({});
  await save();
  assert.ok(p.last("save_config"));
  assert.equal(names(), all, "nothing changed in it");
  const back = Object.assign({}, p.X.S.engine.review[1], { reason: "back" });
  p.app.save_config = () => said({ review_rev: 2, review_changes: { from: 1, rev: 2, all: false, removed: ["photo.jpg", "copy.pdf"].map(n => HOME + "Downloads\\" + n), changed: [], added: [back] } });
  await save();
  assert.equal(names(), all.replace("copy.pdf,", "").replace("photo.jpg,", "") + ",copy.pdf", "a file that left and came back is the last one");
  p.X.go("review");
  await p.settle();
  assert.equal(p.$$("#rv-grid [data-p]").length > 0, true);
  clean(p);
});

test("settings: when to sort", async () => {
  const p = await open(), saved = () => p.last("save_config").config.settings.schedule;
  p.X.go("settings");
  await p.settle();
  assert.match(p.text("#hold-line"), /^Sorting is on.*at any time of day/);
  assert.deepEqual(p.$$('#main [data-on="sch"], #main [data-on="quiet"]').map(e => e.checked), [false, false, false], "all off at first");
  assert.equal(p.$$("#main input[type=time]").length, 0);
  await p.toggle('[data-on="quiet"]');
  assert.deepEqual(saved().quiet, [{ from: "22:00", to: "07:00" }]);
  assert.equal(p.text("#wn-quiet-0"), "until the next day");
  await p.type('[data-on="win"][data-v="to"]', "23:30");
  assert.deepEqual(saved().quiet, [{ from: "22:00", to: "23:30" }]);
  assert.equal(p.text("#wn-quiet-0"), "");
  await p.type('[data-on="win"][data-v="to"]', "");
  assert.deepEqual(saved().quiet, [{ from: "22:00", to: "23:30" }], "a half-typed time is not saved");
  p.page.nousort.onState({ engine: Object.assign(state().engine, { hold: { kind: "quiet_hours", message: "quiet hours", until: null } }) });
  await p.settle();
  assert.match(p.text("#hold-line"), /^On hold · Quiet hours.*wait/, "also while a time field has the focus");
  p.$('#main [data-on="sch"]').focus();
  await p.click('[data-act="sort-when"][data-v="times"]');
  await p.click('[data-act="win-add"][data-k="hours"]');
  assert.equal(saved().hours.length, 2);
  await p.click('[data-act="win-del"][data-k="hours"][data-i="0"]');
  assert.equal(saved().hours.length, 1);
  await p.click('[data-act="sort-when"][data-v="arrive"]');
  await p.toggle('[data-on="sch"][data-k="hold_on_battery"]');
  assert.deepEqual(saved(), { hours: [], quiet: [{ from: "22:00", to: "23:30" }], hold_on_battery: true, hold_in_fullscreen: false });
  clean(p);
});

test("settings: colours and the Explorer entry", async () => {
  const p = await open(), light = () => doc.documentElement.classList.contains("light");
  p.X.go("settings");
  await p.settle();
  const look = v => p.click('[data-k="appearance"][data-v="' + v + '"]');
  assert.equal(p.$('[data-k="appearance"][data-v="dark"]').at.get("aria-pressed"), "true", "dark unless chosen otherwise");
  assert.equal(light(), false);
  await look("light");
  assert.equal(light(), true);
  await look("system");
  assert.deepEqual([light(), p.last("save_config").config.settings.appearance], [false, "system"]);
  p.media.matches = true;
  p.media.ls.forEach(f => f());
  assert.equal(light(), true, "follows Windows");
  await look("dark");
  assert.equal(light(), false);
  await p.toggle('[data-k="explorer_menu"]');
  assert.equal(p.last("save_config").config.settings.explorer_menu, true);
  clean(p);
});

test("a rule that waits for its drive is shown where it matters", async () => {
  const p = await open();
  assert.match(p.text("#main .warn-line"), /^Rule 3 is waiting for drive E:/);
  await p.click('[data-act="show-rule"]');
  assert.equal(p.X.sec, "rules");
  assert.match(p.text("#main tr.sel .chip.warn"), /^Waiting for drive E:$/);
  p.page.nousort.onState({ engine: Object.assign(state().engine, { waiting: [{ rule: 1, dest: "\\\\nas\\films\\x", full: true }], hold: { kind: "battery", message: "", until: null } }) });
  p.X.go("home");
  await p.settle();
  assert.match(p.text("#main .warn-line"), /^Rule 1 is waiting: drive \\\\nas\\films is full/);
  assert.match(p.text("#nav .nav-foot"), /^Waiting for mains power/);
  assert.match(p.text("#main header"), /On hold/);
  clean(p);
});

test("clean-up offers old files, and removes them only after a question", async () => {
  const p = await open();
  p.X.go("clean"); await p.settle();
  assert.equal(p.text("#title"), "Clean-up");
  assert.equal(p.$('[data-on="cl-enable"]').checked, false, "off until the user wants it");
  assert.equal(p.$("#cl-days"), null);
  await p.toggle('[data-on="cl-enable"]');
  assert.deepEqual(p.last("save_config").config.settings.cleanup, { enabled: true, installers: true, archives: true, days: 60 });
  const d = p.$("#cl-days"); d.value = "90"; fire(d, "input"); fire(d, "change"); await p.settle();
  assert.equal(p.last("save_config").config.settings.cleanup.days, 90);
  assert.equal(p.$$("#main .crow").length, 1, "only what the engine suggests as old");
  assert.equal(p.$('#main .crow input').checked, false, "never ticked by itself");
  assert.equal(p.$('[data-act="cl-go"]').disabled, true);
  await p.toggle('#main .crow input');
  assert.equal(p.text('[data-act="cl-go"]'), "Remove 1 file…");
  await p.click('[data-act="cl-go"]');
  assert.deepEqual(p.last("review_decide"), { picks: [{ path: HOME + "Downloads\\setup.exe", choice: "accept" }] });
  assert.match(p.text(".dlg"), /^Move 1 file to the Recycle Bin\?.*setup\.exe/);
  assert.equal(doc.activeElement.dataset.dlg, "cancel");
  assert.equal(p.last("confirm_action"), undefined, "the question comes first");
  await p.click('.dlg [data-dlg="ok"]');
  assert.deepEqual(p.last("confirm_action"), { nonce: 7, recycle: true });
  assert.equal(p.$('#main .crow input').checked, false);
  clean(p);
});

test("clean-up looks in every folder once, one after the other", async () => {
  const p = await open();
  p.X.go("clean"); await p.settle();
  await p.click('[data-act="cl-tab"][data-v="large"]');
  const asked = p.sent.filter(x => x[0] === "large_files").map(x => x[1].root);
  assert.deepEqual(asked.sort(), ["D:\\" + EVIL, HOME + "Desktop", HOME + "Documents\\Invoices", HOME + "Downloads", HOME + "Pictures\\Sorted"].sort(), "Installers is inside Downloads");
  const names = p.$$("#main .crow").map(r => r.querySelector("small").textContent);
  assert.deepEqual(names, ["Documents\\Invoices", "Pictures\\Sorted", "Downloads", "Desktop"], "largest first; the drive that is not there is left out");
  assert.match(p.text("#main"), /The largest 4 of 303/);
  await p.click("#main .crow button");
  assert.equal(p.last("open_path").path, HOME + "Documents\\Invoices\\" + EVIL);
  const boxes = p.$$("#main .crow input");
  assert.deepEqual(boxes.map(x => x.disabled), [false, false, false, true], "one that must stay cannot be ticked");
  assert.match(p.$$("#main .crow")[3].textContent, /Stays: Because <img/);
  assert.equal(p.$('[data-act="cl-all"]'), null, "large files are picked one by one");
  await p.toggle('#main .crow input');
  await p.click('[data-act="cl-go"]');
  const path = HOME + "Documents\\Invoices\\" + EVIL, size = (HOME + "Documents\\Invoices").length * 1e8;
  assert.deepEqual(p.last("clean_up"), { files: [{ path, size, modified: NOW - 9e6 }] }, "as it was listed");
  assert.match(p.text(".dlg"), /Move 1 file to the Recycle Bin/);
  await p.click('.dlg [data-dlg="ok"]');
  assert.equal(p.$$("#main .crow").length, 3);
  // It was open in another program: it is back, with the reason.
  const e = state().engine;
  e.recent = [{ time: Math.floor(Date.now() / 1000) + 1, name: EVIL, from: "\\\\?\\" + path, to: null, result: { kind: "failed", reason: "x" } }, { time: Math.floor(Date.now() / 1000) + 1, name: EVIL, from: path, to: null, result: { kind: "skipped", reason: "File is in use" } }];
  p.page.nousort.onState({ engine: e }); await p.settle();
  assert.equal(p.$$("#main .crow").length, 4);
  assert.match(p.text("#main .crow"), /Stays: File is in use/);
  p.page.nousort.onState({ engine: e }); await p.settle();
  assert.equal(p.$$("#main .crow").length, 4, "only once");
  const mb = p.$("#cl-mb"); mb.value = "5120"; fire(mb, "input"); fire(mb, "change"); await p.settle();
  assert.equal(p.last("large_files").min_size, 5120 * 1048576);
  clean(p);
});

test("a long job shows how far it is on every page, and can be stopped", async () => {
  const p = await open(), e = state().engine, bar = () => p.$("#job"), push = more => { p.page.nousort.onState({ engine: Object.assign({}, e, more) }); return p.settle(); };
  const job = (kind, done, total) => ({ job: { kind, done, total } });
  assert.equal(bar().hidden, true);
  // Over before anybody could read it: nothing flashes up.
  p.page.nousort.onState({ engine: Object.assign({}, e, job("review", 1, 3)) });
  assert.equal(bar().hidden, true);
  p.page.nousort.onState({ engine: e });
  await p.settle();
  assert.equal(bar().hidden, true);
  await push(job("review", 120, 4000));
  assert.equal(bar().hidden, false);
  assert.match(p.text("#job"), /Working through Review.*120 of 4,000.*Stop/);
  p.X.go("rules"); await p.settle();
  assert.equal(p.$('#job [role="progressbar"]').at.get("aria-valuenow"), "120");
  // The button stays the same one while the numbers change, also under a press.
  const stop = p.$('[data-act="job-stop"]');
  stop.focus(); fire(stop, "pointerdown");
  await push(job("review", 200, 4000));
  assert.match(p.text("#job"), /200 of 4,000/);
  fire(stop, "pointerup"); fire(stop, "click"); await p.settle();
  assert.ok(p.sent.some(x => x[0] === "job_stop"));
  p.lint("a job");
  await push(job("duplicates", 1, 9));
  assert.match(p.text("#job"), /Removing duplicates.*1 of 9/);
  await push(job("undo", 2, 9));
  assert.match(p.text("#job"), /Putting files back.*2 of 9.*Stop/);
  p.$('[data-act="job-stop"]').focus();
  await push({});
  assert.equal(bar().hidden, true);
  assert.equal(doc.activeElement.id, "title", "the focus is not lost with the button");
  clean(p);
});

test("clean-up of many: what was left out is looked for again", async () => {
  const many = Array.from({ length: 250 }, (_, i) => ({ path: "D:\\e\\" + i, inside: 0 }));
  let left = many;
  const p = await open({ empty_folders: ({ root }) => ({ folders: root.startsWith("D:") ? left : [], partial: false }) });
  const e = state().engine, push = (from, to, job) => { p.page.nousort.onState({ engine: Object.assign({}, e, { job, recent: many.slice(from, to).reverse().map(x => ({ time: Math.floor(Date.now() / 1000) + 1, name: "x", from: x.path, to: null, result: { kind: "folder_removed" } })) }) }); return p.settle(); };
  const asked = () => p.sent.filter(x => x[0] === "empty_folders").length;
  const removeAll = async () => { await p.click('[data-act="cl-more"]'); await p.click('[data-act="cl-all"]'); await p.click('[data-act="cl-go"]'); await p.click('.dlg [data-dlg="ok"]'); };
  p.X.go("clean"); await p.settle();
  await p.click('[data-act="cl-tab"][data-v="empty"]');
  const once = asked();
  await removeAll();
  assert.equal(p.last("clean_up").folders.length, 250);
  assert.equal(p.$$("#main .crow").length, 0);
  // It waits for another job, then goes on: only the last 50 results come along.
  await push(0, 0, { kind: "review", done: 9, total: 10 });
  await push(0, 50, { kind: "clean_up", done: 90, total: 250 });
  assert.equal(asked(), once, "not while it goes on");
  left = many.slice(110);
  await p.click('[data-act="job-stop"]');
  await push(60, 110, null);
  assert.equal(asked(), 2 * once, "it was stopped: look again");
  assert.equal(p.$("#main .crow input").dataset.p, "D:\\e\\110");
  assert.ok(p.$("#main .crow input").disabled === false);
  await push(60, 110, null);
  assert.equal(asked(), 2 * once, "only once");
  // Stopped before it began.
  left = many.slice(0, 120);
  await p.click('[data-act="cl-check"]');
  const before = asked();
  await removeAll();
  await push(60, 110, { kind: "review", done: 9, total: 10 });
  await p.click('[data-act="job-stop"]');
  await push(60, 110, null);
  assert.equal(asked(), before + once);
  assert.equal(p.$$("#main .crow input").length, 100);
  clean(p);
});

test("a stopped search says that it is not complete", async () => {
  let p; let n = 0;
  p = await open({ large_files: ({ root }) => { n++; p.X.A["cl-stop"](); return { files: [{ size: 6e8, path: root + "\\a.iso", modified: NOW, category: null }], count: 1, bytes: 6e8, partial: true }; } });
  p.X.go("clean"); await p.settle();
  await p.click('[data-act="cl-tab"][data-v="large"]');
  assert.equal(n, 1, "the other folders are not looked at");
  assert.ok(p.sent.some(x => x[0] === "search_stop"));
  assert.match(p.text("#main"), /Not every folder was looked at/);
  assert.equal(p.$$("#main .crow").length, 1, "what was found is shown");
  await p.click('[data-act="cl-check"]');
  assert.equal(n, 2);
  // Leaving the page ends a search.
  p.app.large_files = () => { p.X.go("home"); return { files: [], count: 0, bytes: 0, partial: false }; };
  await p.click('[data-act="cl-check"]');
  assert.equal(p.X.sec, "home");
  assert.equal(p.X.ui.clean.run, null);
  clean(p);
});

test("empty folders go to the Recycle Bin after a question", async () => {
  const p = await open();
  p.X.go("clean"); await p.settle();
  await p.click('[data-act="cl-tab"][data-v="empty"]');
  const all = p.$$("#main .crow").length;
  assert.equal(all, 10);
  assert.equal(p.$$("#main .crow input").some(x => x.checked), false);
  await p.click('[data-act="cl-all"]');
  assert.equal(p.text('[data-act="cl-go"]'), "Remove 10 folders…");
  await p.click('[data-act="cl-all"]');
  await p.toggle("#main .crow input");
  const first = p.$("#main .crow input").dataset.p;
  await p.click('[data-act="cl-go"]');
  assert.deepEqual(p.last("clean_up"), { folders: [first] });
  assert.match(p.text(".dlg"), /Move 1 empty folder to the Recycle Bin/);
  await p.click('.dlg [data-dlg="cancel"]');
  assert.deepEqual(p.last("confirm_cancel"), { nonce: 7 });
  assert.equal(p.$$("#main .crow").length, all);
  await p.click('[data-act="cl-go"]');
  await p.click('.dlg [data-dlg="ok"]');
  assert.deepEqual(p.last("confirm_action"), { nonce: 7, recycle: true });
  assert.equal(p.$$("#main .crow").length, all - 1);
  clean(p);
});

// The page is written anew with every update from the app, so what the user is
// doing at that moment must survive it.
test("the keyboard and the mouse keep their place when the page updates", async () => {
  const p = await open(), on = () => doc.activeElement, at = () => { const d = on().dataset; return on().id === "title" ? "title" : (d.act || d.on) + (d.r === undefined ? "" : ":" + d.r) + (d.v === undefined ? "" : "=" + d.v); };
  const push = async more => { p.page.nousort.onState({ engine: Object.assign(state().engine, more) }); await p.settle(); };

  p.$('.nav-btn[data-v="rules"]').focus();
  await push();
  assert.equal(at(), "go=rules", "a menu entry");
  await p.click('.nav-btn[data-v="rules"]');
  assert.equal(at(), "go=rules", "also after it opened its page");

  p.$('[data-on="rule-on"][data-r="2"]').focus();
  await push();
  assert.equal(at(), "rule-on:2", "a switch");
  await p.toggle('[data-on="rule-on"][data-r="2"]');
  assert.equal(at(), "rule-on:2");
  assert.equal(p.last("save_config").config.rules[1].enabled, false);

  p.$('.rowbtn[data-r="2"]').focus();
  await p.key("ArrowUp", { altKey: true });
  assert.match(p.text("#live"), /number 1 of 5/, "a move is read out");

  // A click takes two steps, and the page must not change between them.
  const b = p.$('[data-act="rule-new"]');
  fire(b, "pointerdown");
  await push({ review_count: 7 });
  assert.ok(p.$("#main").contains(b), "the button is still the same one");
  assert.notEqual(p.text(".count"), "7");
  fire(b, "pointerup"); fire(b, "click");
  await p.settle();
  assert.equal(p.text("#title"), "New rule");
  assert.equal(p.text(".count"), "7", "the update came after the click");

  await p.click('[data-act="ed-back"]');
  if (p.X.dlg) await p.click('[data-dlg="drop"]');
  await p.click('.rowbtn[data-r="3"]');
  await p.click('[data-act="ed-delete"]');
  await p.click('.dlg [data-dlg="ok"]');
  assert.equal(p.last("save_config").config.rules.length, 4);
  assert.equal(at(), "title", "what had the focus is gone");

  p.X.go("watch"); await p.settle();
  await p.click('[data-act="folder-remove"]');
  assert.equal(p.last("save_config").config.folders.length, 1);
  assert.equal(at(), "title", "not on the next folder's Remove");
  p.$('[data-act="folder-mode"][data-v="automatic"]').focus();
  assert.equal(fire(on(), "keydown", { key: "Enter" }).defaultPrevented, false);
  assert.equal(fire(on(), "keydown", { key: "Enter", repeat: true }).defaultPrevented, true, "a key held down presses once");

  assert.equal(p.$("#live").getAttribute("role"), "status");
  assert.equal(p.$("#main").contains(p.$("#live")) || p.$("#nav").contains(p.$("#live")), false, "outside of what is written anew");
  p.page.nousort.onToast("Moved 3 files");
  await p.settle();
  assert.deepEqual([p.text("#live"), p.text("#toast")], ["Moved 3 files", "Moved 3 files"]);

  p.X.go("clean"); await p.settle();
  await p.click('[data-act="cl-tab"][data-v="empty"]');
  await p.toggle("#main .crow input");
  await p.click('[data-act="cl-go"]');
  await push();
  await p.key("Escape");
  assert.equal(p.X.dlg, null);
  assert.equal(at(), "cl-go", "back to where the question came from");
  clean(p);
});
