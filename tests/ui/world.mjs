// A stand-in document and the page's own functions, for the tests that run
// a part of it. `node --test tests/ui/*.test.mjs`
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';

export const pageText = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
export const markup = pageText.slice(0, pageText.indexOf('<script'));
export const script = pageText.slice(pageText.indexOf('<script'));
const page = pageText;
export const functions = (...names) => names.map((name) => {
  const start = page.search(new RegExp(`(async )?function ${name}\\(`));
  assert.ok(start >= 0, name);
  return page.slice(start, page.indexOf('\n        }\n', start) + 11);
}).join('\n');

// Puts nodes under a parent, as the DOM does: out of where they were.
function adopt(doc, parent, nodes) {
  for (const child of nodes) {
    if (!child || typeof child !== 'object') continue;
    // A moved node loses the focus.
    if (child.parent && child.contains?.(doc.activeElement)) doc.activeElement = doc.body;
    if (child.parent) child.parent.children = child.parent.children.filter((c) => c !== child);
    child.parent = parent;
  }
  return nodes;
}

// An element as far as the page uses one; `focus` moves the document's focus.
export function node(doc, extra = {}) {
  const classes = new Set();
  const el = {
    style: {}, dataset: {}, children: [], textContent: '', value: '', disabled: false,
    classList: { add: (name) => classes.add(name), remove: (name) => classes.delete(name), toggle: (name, on) => { if (on) classes.add(name); else classes.delete(name); }, contains: (name) => classes.has(name) },
    // As the DOM does: a node is in one place, so adding it moves it. It is
    // taken out first: `children` is a new list after that.
    append(...c) { const moved = adopt(doc, this, c); this.children.push(...moved); },
    prepend(...c) { const moved = adopt(doc, this, c); this.children.unshift(...moved); },
    after(...c) { const p = this.parent; if (!p) return; const moved = adopt(doc, p, c); p.children.splice(p.children.indexOf(this) + 1, 0, ...moved); },
    get parentElement() { return this.parent ?? null; },
    appendChild(c) { this.append(c); },
    replaceChildren(...c) {
      if (this.children.some((child) => child.contains?.(doc.activeElement))) doc.activeElement = doc.body;
      for (const child of this.children) if (typeof child === 'object') child.parent = null;
      this.children = [];
      this.append(...c);
    },
    remove() {
      if (this.contains(doc.activeElement)) doc.activeElement = doc.body;
      if (this.parent) this.parent.children = this.parent.children.filter((child) => child !== this);
      this.parent = null;
    },
    contains(other) { return other === this || this.children.some((child) => child.contains?.(other)); },
    focus() { doc.activeElement = this; },
    setAttribute(name, value) { this[name] = value; },
    removeAttribute(name) { delete this[name]; },
    closest: () => null,
    ...extra,
  };
  return el;
}
// The one queue every read and write of the settings waits in, and the
// count of visits its answers are checked against: run once in a context
// before the functions that use them.
const queueAt = page.indexOf('// One queue for the daemon');
export const queueSource = 'let settingsResets = 0;\n'
  + page.slice(queueAt, page.indexOf('\n        }\n', page.indexOf('function queueAPI(')) + 11);

// What a device is and where it stands, as the page says them, and shownAs:
// run in a context, after any tr it should use is in place.
export const deviceTables = page.slice(page.indexOf('const DEVICE_TYPES = {'), page.indexOf("// Where each plugin's card sits"));

export function world(extra = {}) {
  const doc = {};
  doc.body = node(doc);
  doc.activeElement = doc.body;
  const els = {};
  doc.getElementById = (id) => (els[id] ??= node(doc));
  doc.createElement = () => node(doc);
  doc.querySelector = () => null;
  doc.querySelectorAll = () => [];
  const ctx = vm.createContext({
    tr, currentDeviceId: 'd', logEvent() {}, setTimeout, AbortSignal, document: doc,
    fetchAPI: async () => { throw new Error('it said no'); },
    pendingAdds: new Map(), // the page's own, beside addCommand
    ...extra,
  });
  let queued = false;
  const run = (...names) => {
    const queue = queued ? '' : queueSource;
    queued = true;
    vm.runInContext(`${queue}\n${sayInSource}\n${functions(...names)}`, ctx);
  };
  return { doc, els, ctx, node: (more) => node(doc, more), run };
}
// What a request the daemon never answered ends with.
export const timedOut = () => new Error('The daemon did not answer in 30 seconds.');
export const red = (el) => el.classList.contains('error');

export function commandWorld() {
  const w = world();
  const card = w.node();
  const status = w.node();
  card.querySelector = () => status;
  const button = () => w.node({ tagName: 'BUTTON', closest: (s) => (s === '[data-feature]' ? card : null) });
  const puts = [];
  w.ctx.fetchAPI = async (method, path, body) => { if (method === 'PUT') puts.push(body); return { data: {} }; };
  Object.assign(w.ctx, { showSettings() {}, lockSettings() {}, loadCommands: async () => {}, crypto });
  w.run('statusFor', 'enableField', 'markRefused', 'accepted', 'putBack', 'saveSettings', 'saveCommand', 'addCommand');
  return { ...w, status, button, puts };
}

export function appsWorld() {
  const w = world();
  w.run('showNotifyApps', 'saveNotifyApp', 'loadNotifyApps', 'beingUsed', 'accepted');
  vm.runInContext('function enterSaves() {}', w.ctx);
  w.ctx.fetchAPI = async () => ({ data: { apps: [{ name: 'mail', send: true }, { name: 'chat', send: true, except: 'x' }] } });
  const list = w.doc.getElementById('notify-apps');
  return { ...w, list };
}
export const rowOf = (list, app) => list.children.find((row) => row.app === app);
