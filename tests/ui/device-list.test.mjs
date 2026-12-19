// The device list in the sidebar, used with the keyboard as well as the mouse.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import vm from 'node:vm';
import { world, deviceTables } from './world.mjs';

const DEVICES = [
  { id: 'aaaaaaaa1', name: 'Phone', state: 'connected', device_type: 'phone' },
  { id: 'bbbbbbbb2', name: 'Tablet', state: 'connected', device_type: 'tablet' },
];

// The list as renderDevices makes it, with selectDevice drawing it again
// as the page's own does through loadDevices.
function list(devices = DEVICES, extra = {}) {
  const w = world(extra);
  const make = w.doc.createElement;
  w.doc.createElement = () => {
    const el = make();
    const on = {};
    el.addEventListener = (type, fn) => { on[type] = fn; };
    el.fire = (type, event) => on[type]?.(event);
    el.attrs = {};
    el.setAttribute = (name, value) => { el.attrs[name] = String(value); };
    el.removeAttribute = (name) => { delete el.attrs[name]; };
    el.getAttribute = (name) => el.attrs[name] ?? null;
    return el;
  };
  w.doc.createTextNode = (text) => ({ textContent: text });
  const selected = [];
  Object.assign(w.ctx, {
    currentDeviceId: null,
    isPairing: () => false,
    renderDeviceDetails() {},
    selectDevice: (id) => { selected.push(id); w.ctx.currentDeviceId = id; w.ctx.renderDevices(devices); },
  });
  vm.runInContext(deviceTables, w.ctx);
  w.run('renderDevices');
  w.ctx.renderDevices(devices);
  const rows = () => w.els['device-list'].children;
  return { ...w, rows, selected };
}
const key = (key) => {
  const event = { key, prevented: false, preventDefault() { event.prevented = true; } };
  return event;
};

test('each device row is a button the keyboard reaches', () => {
  const { rows } = list();
  for (const row of rows()) {
    assert.equal(row.tabIndex, 0);
    assert.equal(row.getAttribute('role'), 'button');
  }
});

test('Enter selects a device row on its press, Space on its release, and a held key selects once', () => {
  const { rows, selected } = list();
  rows()[1].fire('keydown', key('Enter'));
  assert.deepEqual(selected, ['bbbbbbbb2']);
  rows()[1].fire('keydown', { ...key('Enter'), repeat: true });
  assert.deepEqual(selected, ['bbbbbbbb2'], 'a held Enter does not select again');
  const space = key(' ');
  rows()[0].fire('keydown', space);
  assert.equal(space.prevented, true, 'Space does not scroll the page');
  const held = { ...key(' '), repeat: true };
  rows()[0].fire('keydown', held);
  assert.deepEqual(selected, ['bbbbbbbb2'], 'Space selects on its release');
  rows()[0].fire('keyup', key(' '));
  assert.deepEqual(selected, ['bbbbbbbb2', 'aaaaaaaa1']);
  const tab = key('Tab');
  rows()[1].fire('keydown', tab);
  rows()[1].fire('keyup', key('Tab'));
  assert.deepEqual(selected, ['bbbbbbbb2', 'aaaaaaaa1'], 'other keys do nothing');
  assert.equal(tab.prevented, false);
});

test('a click still selects a device row', () => {
  const { rows, selected } = list();
  rows()[1].fire('click');
  assert.deepEqual(selected, ['bbbbbbbb2']);
});

test('the selected row is marked current, and only that one', () => {
  const { rows } = list();
  assert.deepEqual(rows().map((r) => r.getAttribute('aria-current')), [null, null]);
  rows()[0].fire('keydown', key('Enter'));
  assert.deepEqual(rows().map((r) => r.getAttribute('aria-current')), ['true', null]);
  rows()[1].fire('click');
  assert.deepEqual(rows().map((r) => r.getAttribute('aria-current')), [null, 'true']);
});

test('a row that had the focus keeps it when the list is drawn again', () => {
  const { rows, doc } = list();
  rows()[1].focus();
  rows()[1].fire('click');
  assert.equal(doc.activeElement, rows()[1]);
  rows()[1].fire('keydown', key('Enter'));
  assert.equal(doc.activeElement, rows()[1]);
  // Focus elsewhere is not taken.
  const other = {};
  doc.activeElement = other;
  rows()[0].fire('click');
  assert.equal(doc.activeElement, other);
});

// ---- Chinese review: the badges are said in the page's language

test('a device row says its type and state in the page language, styled by the raw state', () => {
  const w = list(DEVICES, { tr: (text) => `«${text}»` });
  // 'unknown' is what the daemon says of a device that did not say.
  const kinds = [['phone', 'Phone'], ['tablet', 'Tablet'], ['desktop', 'Desktop'], ['laptop', 'Laptop'], ['tv', 'TV'], ['unknown', 'Unknown']];
  const states = [['paired', 'Paired'], ['connected', 'Connected'], ['disconnected', 'Disconnected']];
  // Said, but with no class of their own.
  const plain = [['discovered', 'Discovered'], ['pairing', 'Pairing']];
  const devices = kinds.map(([type], i) => ({ id: `d${i}`, name: 'x', device_type: type, state: states[i % 3][0] }));
  // What the page does not know (a page kept open against a newer daemon)
  // is shown as it came, with no class of its own.
  devices.push({ id: 'u', name: 'x', device_type: 'toaster', state: 'Glowing' });
  w.ctx.renderDevices(devices);
  const badges = (row) => row.children[2].children;
  w.rows().slice(0, kinds.length).forEach((row, i) => {
    const [type, state] = badges(row);
    assert.equal(type.textContent, `«${kinds[i][1]}»`);
    assert.equal(type.className, 'badge type');
    assert.equal(state.textContent, `«${states[i % 3][1]}»`);
    assert.equal(state.className, `badge ${states[i % 3][0]}`);
  });
  w.ctx.renderDevices(plain.map(([state], i) => ({ id: `p${i}`, name: 'x', device_type: 'phone', state })));
  w.rows().forEach((row, i) => {
    const state = badges(row)[1];
    assert.equal(state.textContent, `«${plain[i][1]}»`);
    assert.equal(state.className, 'badge');
  });
  w.ctx.renderDevices(devices);
  const [type, state] = badges(w.rows()[kinds.length]);
  assert.equal(type.textContent, 'toaster');
  assert.equal(state.textContent, 'Glowing');
  assert.equal(state.className, 'badge');
});

test('a device row marks its ID line, which a narrow screen hides', () => {
  const { rows } = list();
  assert.equal(rows()[0].children[1].className, 'meta device-id');
});

test('rows whose devices have the same name are marked, so a narrow screen shows their IDs', () => {
  const devices = [
    { id: 'a1', name: 'Pixel', state: 'connected', device_type: 'phone' },
    { id: 'b2', name: 'Tablet', state: 'connected', device_type: 'tablet' },
    { id: 'c3', name: 'Pixel', state: 'paired', device_type: 'phone' },
    // With no name, a device is listed by its ID.
    { id: 'Tablet', state: 'paired', device_type: 'tablet' },
  ];
  const { rows } = list(devices);
  assert.deepEqual(rows().map((row) => row.className.split(' ').includes('same-name')), [true, true, true, true]);
  // Names a page shows alike are the same: spaces at the ends are not seen,
  // and several in a row are one.
  const alike = ['Pixel', 'Pixel ', 'My  phone', 'My phone', 'Myphone'].map((name, i) => ({ id: `n${i}`, name, state: 'paired', device_type: 'phone' }));
  const { rows: spaced } = list(alike);
  assert.deepEqual(spaced().map((row) => row.className.split(' ').includes('same-name')), [true, true, true, true, false]);
  const { rows: alone } = list(devices.slice(0, 2));
  assert.deepEqual(alone().map((row) => row.className), ['device-item', 'device-item']);
});
