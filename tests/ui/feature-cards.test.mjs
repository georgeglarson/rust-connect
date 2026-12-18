// The Settings tab: one card per feature, in groups.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';
import { world, red, queueSource, functions } from './world.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');

// The spec's "Settings tab groups" table: each plugin and what is in its card.
const TABLE = {
  share: ['receive_folder', 'receive_files', 'open_links'],
  clipboard: ['clipboard_send', 'clipboard_send_passwords', 'clipboard_receive', 'clipboard_max_mb'],
  sftp: ['mount_files'],
  notification: [],
  sendnotifications: ['notify_icon', 'notify_text', 'notify_lasting_only', 'notify_away_only', 'notify_min_urgency'],
  telephony: ['call_popup'],
  pausemusic: ['call_ringing_pause', 'call_ringing_volume', 'call_talking_pause', 'call_talking_volume', 'call_talking_microphone', 'call_resume'],
  sms: [],
  contacts: ['contacts_from'],
  mmtelephony: [],
  mpris: ['show_players', 'share_players'],
  systemvolume: [],
  findmyphone: [],
  findthisdevice: ['ring_sound', 'ring_until_found'],
  mousepad: [],
  remotekeyboard: [],
  shareinputdevicesremote: [],
  digitizer: [],
  virtualmonitor: [],
  'screensaver-inhibit': [],
  shareinputdevices: ['screen_edge'],
  presenter: ['presenter_pointer'],
  lock: ['unlock_computer'],
  runcommand: [],
  remotecommands: [],
  battery: ['battery_low', 'battery_full', 'battery_at'],
  connectivity: [],
  ping: [],
};
const GROUPS = [
  ['sharing', 'Sharing', ['share', 'clipboard', 'sftp']],
  ['notifications', 'Notifications', ['notification', 'sendnotifications']],
  ['calls', 'Calls and messages', ['telephony', 'pausemusic', 'sms', 'contacts', 'mmtelephony']],
  ['media', 'Media and sound', ['mpris', 'systemvolume', 'findmyphone', 'findthisdevice']],
  ['input', 'Mouse, keyboard and screen', ['mousepad', 'remotekeyboard', 'shareinputdevicesremote', 'digitizer', 'virtualmonitor', 'screensaver-inhibit', 'shareinputdevices', 'presenter', 'lock']],
  ['commands', 'Commands', ['runcommand', 'remotecommands']],
  ['status', 'Status', ['battery', 'connectivity', 'ping']],
];

// The page's table of features and its groups.
const tables = page.slice(page.indexOf('const FEATURES = {'), page.indexOf('function showSetup('));
const known = vm.runInNewContext(`${tables}; ({ FEATURES, FEATURE_GROUPS, groupFor })`, { tr });

const pane = page.slice(page.indexOf('id="pane-settings"'), page.indexOf('id="pane-files"'));
const cards = [...pane.matchAll(/<section class="feature" data-feature="([\w-]+)"[^>]*>([\s\S]*?)<\/section>/g)];

test('every known feature is in exactly one group', () => {
  const listed = known.FEATURE_GROUPS.flatMap((g) => g.features);
  assert.deepEqual([...listed].sort(), Object.keys(known.FEATURES).sort());
  assert.equal(new Set(listed).size, listed.length);
  assert.deepEqual(JSON.parse(JSON.stringify(known.FEATURE_GROUPS)),
    GROUPS.map(([id, label, features]) => ({ id, label, features })));
  assert.equal(known.groupFor('clipboard'), 'sharing');
  assert.equal(known.groupFor('newthing'), 'other');
});

test('a long description does not squeeze the title, and a long title does not overflow', () => {
  const css = page.match(/<style>([\s\S]*?)<\/style>/)[1];
  assert.match(css, /\.feature-title\s*\{[^}]*flex-shrink:\s*0/);
  assert.match(css, /\.feature-title\s*\{[^}]*max-width:\s*100%/);
});

test('the page has the groups, in order, each card once', () => {
  const titles = [...pane.matchAll(/<h3 class="group-title">([^<]*)<\/h3>/g)].map((m) => m[1]);
  assert.deepEqual(titles, [...GROUPS.map((g) => g[1]), 'Other']);
  assert.deepEqual(cards.map((c) => c[1]), GROUPS.flatMap((g) => g[2]));
  assert.deepEqual(cards.map((c) => c[1]).sort(), Object.keys(TABLE).sort());
  assert.ok(!pane.includes('id="features"'));
  assert.equal(pane.match(/id="settings-status"/g).length, 1);
  assert.ok(pane.indexOf('id="settings-status"') < pane.indexOf('class="group-title"'));
});

test('each setting sits in its feature\'s card', () => {
  for (const [plugin, settings] of Object.entries(TABLE)) {
    const card = cards.find((c) => c[1] === plugin)[2];
    const inCard = [...card.matchAll(/data-setting="(\w+)"/g)].map((m) => m[1]);
    assert.deepEqual(inCard, settings, plugin);
  }
  const markup = page.slice(page.indexOf('</style>'), page.indexOf('<script'));
  const all = [...markup.matchAll(/data-setting="(\w+)"/g)].map((m) => m[1]);
  assert.equal(all.length, Object.values(TABLE).flat().length, 'one field, one place');
  const files = page.slice(page.indexOf('id="pane-files"'), page.indexOf('id="pane-volume"'));
  assert.ok(!files.includes('mount_files'));
});

test('the lists live in their cards, and each card has a switch with a name and a status line', () => {
  const body = (plugin) => cards.find((c) => c[1] === plugin)[2];
  assert.match(body('sendnotifications'), /id="notify-apps"/);
  for (const id of ['offered-commands', 'new-command-name', 'new-command', 'ready-made-commands']) {
    assert.match(body('runcommand'), new RegExp(`id="${id}"`));
  }
  for (const [plugin, card] of cards.map((c) => [c[1], c[2]])) {
    assert.match(card, /<label class="feature-title"><input type="checkbox" class="switch"[^>]*> <b class="feature-name">/, plugin);
    const id = `about-${plugin}`;
    assert.ok(card.includes(`aria-describedby="${id}"`) && card.includes(`<span class="feature-about" id="${id}">`), plugin);
    assert.match(card, /<p class="card-status" role="status"><\/p>\s*$/, plugin);
    assert.equal(card.includes('<fieldset class="feature-options"'), TABLE[plugin].length > 0 || plugin === 'runcommand', plugin);
  }
});

// Enough of a page for the cards.
class El {
  constructor(tag, dataset = {}) { Object.assign(this, { tag, dataset, kids: [], parent: null, style: {}, textContent: '', className: '', disabled: false }); }
  append(...c) { for (const k of c) { const node = typeof k === 'string' ? Object.assign(new El('#text'), { textContent: k }) : k; node.parent = this; this.kids.push(node); } }
  replaceChildren(...c) { this.kids = []; this.append(...c); }
  remove() { if (this.parent) this.parent.kids = this.parent.kids.filter((k) => k !== this); this.parent = null; }
  setAttribute(name, value) { this[`attr_${name}`] = value; }
  removeAttribute(name) { delete this[`attr_${name}`]; }
  matches(sel) {
    if (sel.startsWith('[')) { const key = sel.slice(1, -1).replace(/^data-/, ''); return key in this.dataset; }
    const [, tag, cls] = sel.match(/^(\w*)\.?([\w-]*)$/);
    return (!tag || tag === this.tag) && (!cls || this.className.split(' ').includes(cls));
  }
  all(sel) { return this.kids.flatMap((k) => [...(k.matches(sel) ? [k] : []), ...k.all(sel)]); }
  querySelectorAll(sel) { return this.all(sel); }
  querySelector(sel) { return this.all(sel)[0] ?? null; }
  closest(sel) { for (let n = this; n; n = n.parent) if (n.matches(sel)) return n; return null; }
}
const el = (tag, className, ...kids) => { const e = new El(tag); e.className = className ?? ''; e.append(...kids); return e; };

function build() {
  const root = el('div');
  const byId = { 'settings-status': el('p') };
  for (const [id, , features] of GROUPS) {
    const group = el('div', '', el('h3', 'group-title'));
    group.dataset.group = id;
    for (const f of features) {
      const card = el('section', 'feature', el('label', 'feature-title', el('input', 'switch'), el('b', 'feature-name')),
        el('span', 'feature-about'), el('fieldset', 'feature-options'), el('p', 'card-status'));
      card.dataset.feature = f;
      card.style.display = 'none';
      group.append(card);
    }
    group.style.display = 'none';
    root.append(group);
  }
  const other = el('div', '', el('h3', 'group-title'));
  other.dataset.group = 'other';
  other.style.display = 'none';
  root.append(other);
  byId['group-other'] = other;
  const puts = [];
  const ctx = vm.createContext({
    tr,
    AbortSignal,
    currentDeviceId: 'a',
    fetchAPI: async (...a) => { puts.push(a); return { data: { plugins: [] } }; },
    document: {
      getElementById: (id) => byId[id] ??= el('div'),
      createElement: (tag) => new El(tag),
      querySelectorAll: (sel) => root.all(sel),
      querySelector: (sel) => root.all(sel)[0] ?? null,
    },
  });
  vm.runInContext(`${sayInSource}\n${tables}\n${queueSource}\nlet scrollToCommands = false;\n${page.slice(page.indexOf('function statusFor('), page.indexOf('// The box that shows a password'))}${page.slice(page.indexOf('// A card for a plugin that has'), page.indexOf('// The dialog opens on the computer'))}`, ctx);
  return { ctx, root, other, puts, card: (name) => root.all('[data-feature]').find((c) => c.dataset.feature === name) };
}

test('an unknown plugin gets a card under Other', () => {
  const { ctx, other, root } = build();
  ctx.showFeatures([{ name: 'newthing', enabled: true }]);
  const made = other.all('[data-feature]');
  assert.deepEqual(made.map((c) => c.dataset.feature), ['newthing']);
  assert.equal(other.style.display, '');
  assert.equal(made[0].querySelector('.feature-name').textContent, 'newthing');
  assert.equal(made[0].querySelector('input.switch').checked, true);
  assert.equal(made[0].querySelector('input.switch').attr_aria_describedby ?? made[0].querySelector('input.switch')['attr_aria-describedby'], 'about-newthing');
  assert.equal(made[0].querySelector('.feature-about').id, 'about-newthing');
  assert.equal(made[0].querySelector('.card-status').attr_role, 'status');
  assert.deepEqual(root.all('[data-group]').filter((g) => g.style.display === '').length, 1);
  // Reported again, it is not made twice; gone, Other hides.
  ctx.showFeatures([{ name: 'newthing', enabled: true }]);
  assert.equal(other.all('[data-feature]').length, 1);
  ctx.showFeatures([]);
  assert.equal(other.style.display, 'none');
});

test('a feature that is off keeps its options usable, and showing it writes nothing', () => {
  const { ctx, card, puts, root } = build();
  ctx.showFeatures(Object.keys(TABLE).map((name) => ({ name, enabled: false })));
  for (const options of root.all('fieldset')) assert.equal(options.disabled, false, options.parent.dataset.feature);
  assert.equal(card('clipboard').querySelector('input.switch').checked, false);
  ctx.showFeatures([{ name: 'clipboard', enabled: true }]);
  assert.equal(card('clipboard').querySelector('.feature-options').disabled, false);
  assert.deepEqual(puts, []);
});

test('with notifications from this computer off, an application exception and "only while locked" are sent', async () => {
  const { ctx, card, puts } = build();
  ctx.showFeatures([{ name: 'sendnotifications', enabled: false }]);
  const options = card('sendnotifications').querySelector('.feature-options');
  assert.equal(options.disabled, false, 'the options can be changed');
  Object.assign(ctx, { showSettings() {}, lockSettings() {}, markRefused() {}, loadNotifyApps: async () => {} });
  vm.runInContext(functions('enableField', 'accepted', 'saveSettings', 'kept', 'saveNotifyApp'), ctx);
  const away = Object.assign(new El('input'), { type: 'checkbox', checked: true });
  const pattern = Object.assign(new El('input'), { type: 'text', value: 'spam' });
  options.append(away, pattern);
  await ctx.saveSettings({ notify_away_only: away.checked }, away);
  await ctx.saveNotifyApp('mail', { except: pattern.value }, pattern);
  const sent = puts.filter(([method]) => method === 'PUT').map(([, path, body]) => [path, body]);
  assert.deepEqual(JSON.parse(JSON.stringify(sent)), [
    ['/devices/a/settings', { notify_away_only: true }],
    ['/devices/a/settings', { notify_apps: { mail: { except: 'spam' } } }],
  ]);
  assert.equal(card('sendnotifications').querySelector('input.switch').checked, false, 'the switch stays off');
});

test('a feature the daemon does not report has no card shown, nor an empty group', () => {
  const { ctx, card, root } = build();
  ctx.showFeatures([{ name: 'clipboard', enabled: true }, { name: 'battery', enabled: true }]);
  const shown = root.all('[data-feature]').filter((c) => c.style.display === '').map((c) => c.dataset.feature);
  assert.deepEqual(shown, ['clipboard', 'battery']);
  assert.equal(card('clipboard').querySelector('.feature-name').textContent, 'Clipboard');
  assert.equal(card('clipboard').querySelector('.feature-about').textContent, 'What is copied on one can be pasted on the other');
  const groups = root.all('[data-group]').filter((g) => g.style.display === '').map((g) => g.dataset.group);
  assert.deepEqual(groups, ['sharing', 'status']);
});

test('a switch reports in its own card, and a refusal puts it back', async () => {
  const { ctx, card } = build();
  ctx.showFeatures([{ name: 'clipboard', enabled: true }]);
  const box = card('clipboard').querySelector('input.switch');
  const status = card('clipboard').querySelector('.card-status');
  box.checked = false;
  const asked = [];
  ctx.fetchAPI = async (...a) => { asked.push(a.slice(0, 3)); return {}; };
  await ctx.switchFeature('clipboard', box);
  assert.deepEqual(JSON.parse(JSON.stringify(asked)), [['PUT', '/devices/a/plugins/clipboard', { enabled: false }]]);
  assert.equal(box.disabled, false);
  assert.deepEqual([status.textContent, card('clipboard').querySelector('.feature-options').disabled], ['Saved', false]);
  ctx.fetchAPI = async () => { throw new Error('read-only'); };
  box.checked = true;
  await ctx.switchFeature('clipboard', box);
  assert.deepEqual([box.checked, status.textContent, card('clipboard').querySelector('.feature-options').disabled], [false, 'read-only', false]);
  assert.equal(box.disabled, false);
});

test('a switch used by keyboard has its focus after the save', async () => {
  const w = world();
  const box = w.node({ checked: true });
  w.doc.activeElement = box;
  w.ctx.statusFor = () => w.node();
  w.ctx.fetchAPI = async () => { w.doc.activeElement = w.doc.body; return {}; };
  w.run('switchFeature');
  await w.ctx.switchFeature('ping', box);
  assert.equal(w.doc.activeElement, box);
  assert.equal(box.disabled, false);
});

test('a switch that was not in use does not take the focus', async () => {
  const w = world();
  const box = w.node({ checked: true });
  w.ctx.statusFor = () => w.node();
  w.ctx.fetchAPI = async () => ({});
  w.run('switchFeature');
  await w.ctx.switchFeature('ping', box);
  assert.equal(w.doc.activeElement, w.doc.body);
});

test('a switch that was refused says so in red, and a later Saved clears it', async () => {
  const w = world();
  const status = w.node();
  w.ctx.statusFor = () => status;
  const box = w.node({ checked: true });
  w.run('switchFeature');
  await w.ctx.switchFeature('ping', box);
  assert.equal(status.textContent, 'it said no');
  assert.ok(red(status));
  w.ctx.fetchAPI = async () => ({});
  await w.ctx.switchFeature('ping', box);
  assert.equal(status.textContent, 'Saved');
  assert.ok(!red(status));
});

test('a plugin list that cannot be read is said at the top of Settings', async () => {
  const w = world();
  w.run('loadFeatures');
  await w.ctx.loadFeatures();
  assert.equal(w.els['settings-status'].textContent, 'it said no');
  assert.ok(red(w.els['settings-status']));
});

// ---- the review panel's fix wave

test('a switch refused after another device was selected leaves that device alone', async () => {
  const w = world();
  const box = w.node({ checked: true });
  const options = w.node();
  box.closest = () => ({ querySelector: () => options });
  w.ctx.statusFor = () => w.node();
  let fail;
  w.ctx.fetchAPI = () => new Promise((_, no) => { fail = no; });
  w.run('switchFeature');
  const switching = w.ctx.switchFeature('ping', box);
  assert.equal(box.disabled, true);
  // The device list moves on: B is selected, and its own reset frees the switches.
  w.ctx.currentDeviceId = 'b';
  w.ctx.document.querySelectorAll = (s) => (s === '[data-feature] input.switch' ? [box] : []);
  Object.assign(w.ctx, { lockSettings() {}, showFeatures() {}, showSettings() {} });
  vm.runInContext('let scrollToCommands = false;', w.ctx);
  w.run('resetSettings');
  w.ctx.resetSettings();
  assert.equal(box.disabled, false, 'the reset frees the switch');
  assert.equal(box.saving, false, 'and a refresh of the list may set it');
  // Its turn in the queue comes a moment later.
  while (!fail) await new Promise((r) => setImmediate(r));
  fail(new Error('no'));
  await switching;
  assert.equal(box.checked, true, 'not flipped back');
  assert.equal(box.disabled, false);
  assert.equal(options.disabled, false);
});

test('a switch granted after another device was selected does not touch the options', async () => {
  const w = world();
  const box = w.node({ checked: false });
  const options = w.node();
  box.closest = () => ({ querySelector: () => options });
  w.ctx.statusFor = () => w.node();
  w.ctx.fetchAPI = async () => { w.ctx.currentDeviceId = 'b'; return {}; };
  w.run('switchFeature');
  await w.ctx.switchFeature('ping', box);
  assert.equal(options.disabled, false);
});

test('a late failure from the first visit to a device leaves the second visit alone', async () => {
  const w = world();
  const box = w.node({ checked: true });
  box.closest = () => null;
  w.ctx.statusFor = () => w.node();
  let fail;
  w.ctx.fetchAPI = () => new Promise((_, no) => { fail = no; });
  vm.runInContext('let scrollToCommands = false;', w.ctx);
  Object.assign(w.ctx, { lockSettings() {}, showFeatures() {}, showSettings() {} });
  w.run('switchFeature', 'resetSettings');
  const switching = w.ctx.switchFeature('ping', box);
  // A to B and back to A: the reset of the second visit frees and sets the switch.
  w.ctx.resetSettings();
  box.checked = false;
  // Its turn in the queue comes a moment later.
  while (!fail) await new Promise((r) => setImmediate(r));
  fail(new Error('no'));
  await switching;
  assert.equal(box.checked, false, 'the fresh state is not flipped');
});

// ---- one save at a time

test('a switch being saved keeps its state and its lock through a refresh of the list', async () => {
  const { ctx, card } = build();
  ctx.showFeatures([{ name: 'clipboard', enabled: true }]);
  const box = card('clipboard').querySelector('input.switch');
  const options = card('clipboard').querySelector('.feature-options');
  let answer;
  ctx.fetchAPI = () => new Promise((r) => { answer = r; });
  box.checked = false;
  const switching = ctx.switchFeature('clipboard', box);
  // A Settings visit or another client reads the list before the answer.
  ctx.showFeatures([{ name: 'clipboard', enabled: true }]);
  assert.equal(box.checked, false, 'what the person chose stays');
  assert.equal(box.disabled, true, 'still locked while it is saved');
  assert.equal(options.disabled, false, 'its options as they were');
  while (!answer) await new Promise((r) => setImmediate(r));
  answer({});
  await switching;
  assert.deepEqual([box.checked, box.disabled, options.disabled], [false, false, false]);
});

test('a switch of an Other card being saved survives a refresh of the list', async () => {
  const { ctx, other } = build();
  ctx.showFeatures([{ name: 'newthing', enabled: true }]);
  const box = other.all('[data-feature]')[0].querySelector('input.switch');
  let answer;
  ctx.fetchAPI = () => new Promise((r) => { answer = r; });
  box.checked = false;
  const switching = ctx.switchFeature('newthing', box);
  ctx.showFeatures([{ name: 'newthing', enabled: true }]);
  const now = other.all('[data-feature]')[0].querySelector('input.switch');
  assert.equal(now, box, 'the card is kept, not built again');
  assert.deepEqual([box.checked, box.disabled], [false, true]);
  while (!answer) await new Promise((r) => setImmediate(r));
  answer({});
  await switching;
  assert.equal(box.disabled, false);
});

test('a switch clears its card line when it starts', async () => {
  const { ctx, card } = build();
  ctx.showFeatures([{ name: 'clipboard', enabled: true }]);
  const box = card('clipboard').querySelector('input.switch');
  const status = card('clipboard').querySelector('.card-status');
  status.textContent = 'read-only';
  let answer;
  ctx.fetchAPI = () => new Promise((r) => { answer = r; });
  box.checked = false;
  const switching = ctx.switchFeature('clipboard', box);
  assert.equal(status.textContent, '');
  while (!answer) await new Promise((r) => setImmediate(r));
  answer({});
  await switching;
  assert.equal(status.textContent, 'Saved');
});

test('a switch sends what it was turned to, even if another device is shown before its turn', async () => {
  const { ctx, card } = build();
  ctx.showFeatures([{ name: 'clipboard', enabled: true }]);
  const box = card('clipboard').querySelector('input.switch');
  // A request ahead of it in the queue.
  let release;
  ctx.queueAPI(() => new Promise((r) => { release = r; }));
  const sent = [];
  ctx.fetchAPI = async (method, path, body) => { sent.push([path, body]); return {}; };
  box.checked = false;
  const switching = ctx.switchFeature('clipboard', box);
  // Device B is selected, and its list shows the switch on.
  ctx.currentDeviceId = 'b';
  box.checked = true;
  while (!release) await new Promise((r) => setImmediate(r));
  release();
  await switching;
  assert.deepEqual(JSON.parse(JSON.stringify(sent)), [['/devices/a/plugins/clipboard', { enabled: false }]]);
});
