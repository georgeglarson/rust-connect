// The Settings tab, run against the function in the shipped page.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';
import { world, appsWorld, rowOf, red, commandWorld, markup } from './world.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');

// The form's fields, as the page has them.
const fields = [...page.matchAll(/<(?:input type="(\w+)"|select)[^>]*? data-setting="(\w+)"/g)];

function open(fetchAPI, hostname = 'localhost') {
  const els = {};
  // A field sits in a card whose status line is els['status-<name>'].
  const card = (name) => ({ querySelector: () => (els['status-' + name] ??= {}) });
  const set = Object.fromEntries(fields.map(([, type, name]) => [name, {
    type, value: '', dataset: { setting: name }, closest: (selector) => (selector === '[data-feature]' ? card(name) : null),
    setAttribute(n, v) { this[`attr_${n}`] = String(v); }, removeAttribute(n) { delete this[`attr_${n}`]; },
  }]));
  const ctx = vm.createContext({
    tr,
    AbortSignal,
    currentDeviceId: 'a',
    fetchAPI,
    location: { hostname },
    document: {
      getElementById: (id) => (els[id] ??= id === 'group-other' ? { querySelectorAll: () => [], append() {} } : {}),
      querySelectorAll: (selector) => (selector === '[data-setting]' ? Object.values(set) : selector === '.read-lock' ? [(els['settings-form'] ??= {})] : []),
      querySelector: (selector) => set[selector.match(/"(\w+)"/)[1]],
    },
  });
  const start = page.indexOf('// One queue for the daemon');
  const end = page.indexOf('async function refreshDeviceState(');
  vm.runInContext(sayInSource + page.slice(page.indexOf('const FEATURES = {'), page.indexOf('function showSetup(')) + page.slice(start, end), ctx);
  return { ctx, els, set, save: ctx.saveSettings, reset: ctx.resetSettings };
}
const settings = (o) => ({ data: { receive_folder: null, clipboard_send: true, clipboard_send_passwords: true, ...o } });

// Every setting the daemon knows has a field, and a field changes its own.
test('the form has every setting, and each field saves the one it shows', () => {
  const rust = readFileSync(new URL('../../src/plugins/device_settings.rs', import.meta.url), 'utf8');
  const struct = rust.match(/pub struct DeviceSettings \{([^}]*)\}/)[1];
  // The applications and the commands have lists of their own.
  const known = [...struct.matchAll(/pub (\w+):/g)].map((m) => m[1]).filter((name) => !['notify_apps', 'commands'].includes(name));
  assert.deepEqual(fields.map((f) => f[2]).sort(), known.sort());
  const saved = [...page.matchAll(/<(?:input|select)[^>]*? data-setting="(\w+)"[^]*?saveSettings\(\{ (\w+):/g)];
  assert.equal(saved.length, known.length);
  for (const [, shown, changed] of saved) assert.equal(changed, shown);
});

// As a browser does: what a field holds is text.
const asText = (field) => {
  let text = '';
  Object.defineProperty(field, 'value', { get: () => text, set: (v) => { text = String(v); } });
};

test('a number changed elsewhere is shown, and what is no number goes back', async () => {
  let at = 80;
  const { ctx, set, save } = open(async () => settings({ battery_at: at }));
  asText(set.battery_at);
  await save(null);
  at = 70;
  await save({ battery_low: true });
  assert.equal(set.battery_at.value, '70');
  set.battery_at.value = '';
  assert.equal(ctx.isNumber(set.battery_at), false);
  assert.equal(set.battery_at.value, '70');
  set.battery_at.value = '0';
  assert.equal(ctx.isNumber(set.battery_at), true);
  const numbers = [...page.matchAll(/<input type="number"[^>]*onchange="([^"]*)"/g)];
  for (const [, changed] of numbers) assert.match(changed, /^if \(isNumber\(this\)\) /);
});

test('the tab shows what the daemon holds', async () => {
  const { els, set, save } = open(async (method, path) => {
    assert.deepEqual([method, path], ['GET', '/devices/a/settings']);
    return settings({ receive_folder: '/data/s21', clipboard_send: false });
  });
  await save(null);
  assert.equal(set.receive_folder.value, '/data/s21');
  assert.equal(set.clipboard_send.checked, false);
  assert.equal(set.clipboard_send_passwords.disabled, true, 'nothing is sent, so nothing to choose');
});

test('a refused folder says why beside it and stays to be corrected', async () => {
  const { els, set, save } = open(async () => { throw new Error('cannot write to "/x"'); });
  set.receive_folder.value = '/x';
  await save({ receive_folder: '/x' }, set.receive_folder);
  assert.equal(els['status-receive_folder'].textContent, 'cannot write to "/x"');
  assert.ok(!set.receive_folder.disabled);
  assert.equal(set.receive_folder.value, '/x');
  assert.ok(!els['settings-form']?.disabled);
});

test('a box that was not saved goes back', async () => {
  const { els, set, save } = open(async (method) => {
    if (method === 'PUT') throw new Error('no');
    return settings();
  });
  set.clipboard_send_passwords.checked = false;
  await save({ clipboard_send_passwords: false }, set.clipboard_send_passwords);
  assert.equal(set.clipboard_send_passwords.checked, true);
  assert.equal(els['status-clipboard_send_passwords'].textContent, 'no');
});

test('a choice that was not saved goes back', async () => {
  const { set, save } = open(async (method) => {
    if (method === 'PUT') throw new Error('no');
    return settings({ notify_min_urgency: 'low' });
  });
  await save(null);
  set.notify_min_urgency.value = 'critical';
  await save({ notify_min_urgency: 'critical' }, set.notify_min_urgency);
  assert.equal(set.notify_min_urgency.value, 'low');
  assert.equal(set.notify_min_urgency.disabled, false);
});

test('two reads of the applications are answered in order, the later shown last', async () => {
  const waiting = [];
  const { ctx } = open(() => new Promise((answer) => waiting.push(answer)));
  const shown = [];
  ctx.showNotifyApps = (apps) => shown.push(apps);
  const both = [ctx.loadNotifyApps(), ctx.loadNotifyApps()];
  while (!waiting.length) await tick();
  assert.equal(waiting.length, 1, 'the second waits for the first answer');
  waiting[0]({ data: { apps: ['old'] } });
  while (waiting.length < 2) await tick();
  waiting[1]({ data: { apps: ['new'] } });
  await Promise.all(both);
  assert.deepEqual(shown, [['old'], ['new']]);
});

test('an answer for another phone is not shown', async () => {
  let answer;
  const { ctx, els, set, save, reset } = open(() => new Promise((f) => { answer = f; }));
  const loading = save(null);
  ctx.currentDeviceId = 'b';
  reset();
  while (!answer) await tick();
  answer(settings({ receive_folder: '/data/a' }));
  await loading;
  assert.equal(set.receive_folder.value, '');
  assert.equal(els['settings-form'].disabled, true);
});

test('nothing can be edited until the settings are read', async () => {
  const { els, set, save, reset } = open(async (method) => {
    assert.equal(els['settings-form'].disabled, true, method);
    return settings({ receive_folder: '/data/a' });
  });
  await save(null);
  assert.equal(els['settings-form'].disabled, false);
  reset();
  assert.equal(els['settings-form'].disabled, true);
  assert.equal(set.receive_folder.value, '');
});

test('a save locks only the field it saves', async () => {
  let during;
  const { els, set, save } = open(async () => {
    during = [els['settings-form'].disabled, set.clipboard_send.disabled, set.battery_low.disabled];
    return settings({ clipboard_send: true });
  });
  els['settings-form'] = { disabled: false };
  await save({ clipboard_send: true }, set.clipboard_send);
  assert.deepEqual(during, [false, true, undefined]);
  assert.equal(set.clipboard_send.disabled, false);
});

test('two quick saves both land and leave nothing locked', async () => {
  const waiting = [];
  const { els, set, save } = open(() => new Promise((answer) => waiting.push(answer)));
  els['settings-form'] = { disabled: false };
  const first = save({ clipboard_send: true }, set.clipboard_send);
  const second = save({ battery_low: true }, set.battery_low);
  while (!waiting.length) await tick();
  waiting[0](settings({ clipboard_send: true, battery_low: false }));
  await first;
  while (waiting.length < 2) await tick();
  waiting[1](settings({ clipboard_send: true, battery_low: true }));
  await second;
  assert.deepEqual([set.clipboard_send.disabled, set.battery_low.disabled], [false, false]);
  assert.equal(els['settings-form'].disabled, false);
  assert.equal(set.battery_low.checked, true, 'the latest answer is shown');
  assert.equal(els['status-clipboard_send'].textContent, 'Saved', 'a save that landed says so');
  assert.equal(els['status-battery_low'].textContent, 'Saved');
});

test('a save whose answer is thrown away still frees its field', async () => {
  const waiting = [];
  const { set, save } = open(async (method) => (method === 'GET' ? settings() : new Promise((answer, fail) => waiting.push(fail))));
  const first = save({ clipboard_send: true }, set.clipboard_send);
  const second = save({ battery_low: true }, set.battery_low);
  while (!waiting.length) await tick();
  waiting[0](new Error('no'));
  // The read after the refusal waits behind the second save.
  while (waiting.length < 2) await tick();
  waiting[1](new Error('no'));
  await Promise.all([first, second]);
  assert.deepEqual([set.clipboard_send.disabled, set.battery_low.disabled], [false, false]);
});

test('only a save that Enter started puts the keyboard back', async () => {
  const { ctx, set, save } = open(async () => settings());
  const focused = [];
  ctx.document.activeElement = null;
  ctx.document.body = {};
  set.battery_low.focus = (o) => focused.push(JSON.parse(JSON.stringify(o)));
  await save({ battery_low: true }, set.battery_low);
  assert.deepEqual(focused, [], 'a click or Tab is not given focus back');
  set.battery_low.enterSave = true;
  await save({ battery_low: true }, set.battery_low);
  assert.deepEqual(focused, [{ preventScroll: true }]);
  await save({ battery_low: true }, set.battery_low);
  assert.equal(focused.length, 1, 'the mark is used up');
  set.battery_low.enterSave = true;
  ctx.document.activeElement = set.clipboard_send;
  await save({ battery_low: true }, set.battery_low);
  assert.equal(focused.length, 1, 'focus that went elsewhere stays there');
});

test('a box used by keyboard keeps the focus through its save, one used otherwise does not', async () => {
  const { ctx, set, save } = open(async () => settings());
  const focused = [];
  ctx.document.body = {};
  set.battery_low.focus = (o) => focused.push(JSON.parse(JSON.stringify(o)));
  set.battery_low.type = 'checkbox';
  // The browser drops focus to the body when the field is disabled.
  const answer = save({ battery_low: true }, set.battery_low);
  ctx.document.activeElement = ctx.document.body;
  await answer;
  assert.equal(focused.length, 0, 'it was not the one with focus when it began');
  ctx.document.activeElement = set.battery_low;
  const kept = save({ battery_low: true }, set.battery_low);
  ctx.document.activeElement = ctx.document.body;
  await kept;
  assert.deepEqual(focused, [{ preventScroll: true }]);
  // A text field saved without Enter never gets it.
  set.ring_sound.focus = () => focused.push('text');
  ctx.document.activeElement = set.ring_sound;
  const typed = save({ ring_sound: 'x' }, set.ring_sound);
  ctx.document.activeElement = ctx.document.body;
  await typed;
  assert.equal(focused.length, 1);
});

test('Enter saves a changed text field by leaving it, and does nothing for an unchanged one', () => {
  const { ctx, set } = open(async () => settings());
  let blurs = 0;
  let marked;
  const field = { value: 'a', shown: 'a', blur() { blurs++; marked = this.enterSave; } };
  ctx.enterSaves(field);
  assert.equal(blurs, 0);
  field.value = 'b';
  ctx.enterSaves(field);
  assert.equal(blurs, 1);
  assert.equal(marked, true, 'marked while its change fires');
  assert.equal(field.enterSave, false);
});

test('saved and errors show beside the field', async () => {
  let refuse = false;
  const { els, set, save } = open(async () => {
    if (refuse) throw new Error('not allowed');
    return settings();
  });
  await save({ battery_low: true }, set.battery_low);
  assert.equal(els['status-battery_low'].textContent, 'Saved');
  refuse = true;
  await save({ battery_low: true }, set.battery_low);
  assert.equal(els['status-battery_low'].textContent, 'not allowed');
  assert.equal(els['settings-status']?.textContent || '', '', 'not on the line at the top');
});

test('with no card around a field the one line at the top says it', async () => {
  const { els, set, save } = open(async () => settings());
  set.battery_low.closest = () => null;
  await save({ battery_low: true }, set.battery_low);
  assert.equal(els['settings-status'].textContent, 'Saved');
});

test('text fields save on change and on Enter, and no Save button saves a setting', () => {
  for (const name of ['receive_folder', 'ring_sound']) {
    const tag = page.match(new RegExp(`<input[^>]*data-setting="${name}"[^>]*>`))[0];
    assert.match(tag, new RegExp(`onchange="saveSettings\\(\\{ ${name}: this\\.value\\.trim\\(\\) \\}, this\\)"`));
    assert.match(tag, /onkeydown="if \(event\.key === 'Enter'\) enterSaves\(this, event\)"/);
  }
  const name = page.match(/<input[^>]*id="computer-name"[^>]*>/)[0];
  assert.match(name, /onchange="saveComputer\(\{ name: this\.value\.trim\(\) \}, this\)"/);
  assert.match(name, /onkeydown="if \(event\.key === 'Enter'\) enterSaves\(this, event\)"/);
  for (const [button] of page.matchAll(/<button[^>]*>/g)) {
    assert.doesNotMatch(button, /saveSettings\(|saveComputer\(\{ name|saveNotifyApp\(/, button);
  }
});

test('settings that cannot be read cannot be edited', async () => {
  const { els, set, save } = open(async () => { throw new Error('no answer'); });
  await save(null);
  assert.equal(els['settings-form'].disabled, true);
  assert.equal(els['settings-status'].textContent, 'no answer');
});

test('the folder can be chosen on the screen of this computer only', async () => {
  const calls = [];
  let chosen = '/data/new';
  const { ctx, els } = open(async (method, path, change) => {
    calls.push([method, path]);
    if (path === '/computer/choose-folder') return { data: { folder: chosen } };
    assert.equal(change.receive_folder, '/data/new');
    return settings(change);
  });
  assert.equal(els['choose-folder'].hidden, false);
  await ctx.chooseFolder();
  assert.deepEqual(calls, [['POST', '/computer/choose-folder'], ['PUT', '/devices/a/settings']]);
  assert.equal(ctx.document.querySelector('[data-setting="receive_folder"]').value, '/data/new', 'the field shows what was chosen');
  chosen = null;
  await ctx.chooseFolder();
  assert.equal(calls.length, 3, 'a closed dialog changes nothing');
  assert.equal(els['choose-folder'].disabled, false);
  for (const [host, hidden] of [['127.0.0.1', false], ['[::1]', false], ['192.168.1.2', true]]) {
    assert.equal(open(async () => {}, host).els['choose-folder'].hidden, hidden, host);
  }
});

test('a folder chosen for another phone is not saved', async () => {
  const calls = [];
  const { ctx } = open(async (method) => {
    calls.push(method);
    ctx.currentDeviceId = 'b';
    return { data: { folder: '/data/new' } };
  });
  await ctx.chooseFolder();
  assert.deepEqual(calls, ['POST']);
});

test('why no folder was chosen is not said of another phone', async () => {
  for (const other of [false, true]) {
    const { ctx, els } = open(async () => {
      if (other) ctx.currentDeviceId = 'b';
      throw new Error('no dialog');
    });
    await ctx.chooseFolder();
    assert.equal(els['status-receive_folder']?.textContent || '', other ? '' : 'no dialog');
  }
});

test('the sound can be tried', async () => {
  const { ctx, els } = open(async (method, path) => {
    assert.deepEqual([method, path], ['POST', '/devices/a/settings/ring-sound/play']);
    return { data: { ringing: true } };
  });
  await ctx.tryRingSound();
  assert.equal(els['status-ring_sound'].textContent, 'Playing the saved sound');
});

test('saving one setting keeps what is typed in another, and shows what changed elsewhere', async () => {
  let ring = '/old.ogg';
  const { set, save } = open(async (method, path, change) => settings({ receive_folder: '/data', ring_sound: ring, battery_at: 80, ...change }));
  await save(null);
  assert.equal(set.battery_at.value, '80');
  set.ring_sound.value = '/half/typ';
  // A number half typed is kept the same way.
  set.battery_at.value = '7';
  set.receive_folder.value = '/data/new';
  await save({ receive_folder: '/data/new' }, set.receive_folder);
  assert.equal(set.receive_folder.value, '/data/new');
  assert.equal(set.ring_sound.value, '/half/typ');
  assert.equal(set.battery_at.value, '7');
  await save(null);
  assert.equal(set.ring_sound.value, '/half/typ', 'a read keeps it too');
  // Put back as it was, it is shown as the daemon has it again.
  set.ring_sound.value = '/old.ogg';
  ring = '/by/cli.ogg';
  await save({ call_resume: true });
  assert.equal(set.ring_sound.value, '/by/cli.ogg');
  assert.equal(set.call_resume.checked, true);
});

test('applications are listed as text, and changed one by one', async () => {
  const calls = [];
  let refuse = false;
  const { ctx, els } = open(async (method, path, change) => {
    calls.push([method, path, change]);
    if (method === 'PUT' && refuse) throw new Error('not a regular expression');
    if (path.endsWith('notify-apps')) return { data: { apps: [{ name: '<b>x', send: true, except: null }] } };
    return settings();
  });
  const made = () => ({ append(...c) { this.children = c; }, setAttribute() {}, removeAttribute() {} });
  ctx.document.createElement = made;
  els['notify-apps'] = { children: [], get rows() { return this.children; }, append(...rows) { this.children.push(...rows); } };
  await ctx.loadNotifyApps();
  const [label, pattern, ...more] = els['notify-apps'].rows[0].children;
  assert.deepEqual(more, [], 'no Save button beside the exception');
  const [box, name] = label.children;
  assert.equal(name, ' <b>x');
  assert.equal(box.checked, true);
  calls.length = 0;
  box.checked = false;
  await box.onchange();
  const put = (change) => ['PUT', '/devices/a/settings', { notify_apps: { '<b>x': change } }];
  assert.equal(JSON.stringify(calls[0]), JSON.stringify(put({ send: false })));
  assert.equal(calls.at(-1)[1], '/devices/a/settings/notify-apps');
  // What is typed survives the box beside it, and a save shows what is kept.
  const shown = els['notify-apps'].rows[0].children;
  shown[1].value = 'half';
  await shown[0].children[0].onchange();
  const [, again] = els['notify-apps'].rows[0].children;
  assert.equal(again.value, 'half');
  let blurred = 0;
  again.blur = () => blurred++;
  again.onkeydown({ key: 'a' });
  again.onkeydown({ key: 'Enter' });
  assert.equal(blurred, 1, 'Enter leaves the field, which saves it once');
  await again.onchange();
  assert.equal(els['notify-apps'].rows[0].children[1].value, '');
  calls.length = 0;
  refuse = true;
  pattern.value = '(';
  await pattern.onchange();
  assert.equal(JSON.stringify(calls[0]), JSON.stringify(put({ except: '(' })));
  assert.equal(pattern.disabled, false);
  assert.ok(!calls.some(([, path]) => path.endsWith('notify-apps')), 'what was typed stays');
});

test('commands are listed, added, changed and removed', async () => {
  const puts = [];
  let refuse = false;
  const { ctx, els } = open(async (method, path, change) => {
    if (method === 'PUT') puts.push(change.commands);
    if (method === 'PUT' && refuse) throw new Error('a command needs a name');
    if (!path.endsWith('/commands')) return settings();
    return { data: {
      commands: [
        { key: 'k1', name: '<b>Backup', command: 'backup', shared: false },
        { key: 'lock', name: 'Lock', command: 'lockit', shared: true },
      ],
      ready_made: [{ name: 'Suspend', command: 'systemctl suspend' }],
    } };
  });
  ctx.document.createElement = () => ({ append(...c) { this.children = c; }, setAttribute() {}, removeAttribute() {} });
  ctx.crypto = globalThis.crypto;
  for (const id of ['offered-commands', 'ready-made-commands']) {
    els[id] = { replaceChildren(...rows) { this.children = rows; } };
  }
  await ctx.loadCommands();
  const [own, shared] = els['offered-commands'].children;
  assert.match(shared.textContent, /^Lock: lockit/);
  assert.equal(shared.children, undefined, 'nothing to edit');
  const [name, command, save, remove] = own.children;
  assert.deepEqual([name.value, command.value], ['<b>Backup', 'backup']);
  command.value = 'backup --all';
  await save.onclick();
  await remove.onclick();
  const plain = (v) => JSON.parse(JSON.stringify(v));
  assert.deepEqual(plain(puts), [{ k1: { name: '<b>Backup', command: 'backup --all' } }, { k1: null }]);

  // A common one is filled in, not added.
  ctx.fillInCommand({ selectedIndex: 1 });
  assert.equal(els['new-command-name'].value, 'Suspend');
  assert.equal(puts.length, 2);
  refuse = true;
  await ctx.addCommand();
  assert.equal(els['new-command'].value, 'systemctl suspend', 'what was refused stays');
  assert.equal(els['settings-form'].disabled, false);
  refuse = false;
  await ctx.addCommand();
  assert.equal(els['new-command'].value, '');
  const [key, entry] = Object.entries(plain(puts.at(-1)))[0];
  assert.match(key, /^[0-9a-f]{32}$/);
  assert.deepEqual(entry, { name: 'Suspend', command: 'systemctl suspend' });
});

// A page of commands, with the daemon's part played here.
function commands(list, fetchAPI) {
  const page = open(async (method, path, change) => {
    const answer = await fetchAPI?.(method, path, change);
    if (answer) return answer;
    for (const [key, entry] of Object.entries(change?.commands ?? {})) list.set(key, entry);
    if (!path.endsWith('/commands')) return settings();
    return { data: { commands: [...list].map(([key, c]) => ({ key, ...c, shared: false })), ready_made: [] } };
  });
  // A text area has its lines end in \n, whatever it was given.
  page.ctx.document.createElement = (kind) => ({
    kind,
    append(...c) { this.children = c; },
    setAttribute() {}, removeAttribute() {},
    get value() { return this.text; },
    set value(text) { this.text = kind === 'textarea' ? text.replaceAll('\r\n', '\n') : text; },
  });
  page.ctx.crypto = globalThis.crypto;
  for (const id of ['offered-commands', 'ready-made-commands']) {
    page.els[id] = { replaceChildren(...rows) { this.children = rows; } };
  }
  return { ...page, rows: () => page.els['offered-commands'].children.map((row) => row.children) };
}

test('a command of several lines keeps them when only its name changes', async () => {
  const script = 'cd /srv\n\n  make # all\n';
  const list = new Map([['k', { name: 'Build', command: script }]]);
  const { ctx, rows } = commands(list);
  await ctx.loadCommands();
  const [name, command, save] = rows()[0];
  assert.equal(command.kind, 'textarea');
  name.value = 'Build it';
  await save.onclick();
  assert.deepEqual({ ...list.get('k') }, { name: 'Build it', command: script });
  assert.match(page, /<textarea id="new-command"/);
});

test('saving one command keeps what is typed in another', async () => {
  const list = new Map([['a', { name: 'A', command: 'a' }], ['b', { name: 'B', command: 'b' }]]);
  const { ctx, rows } = commands(list);
  await ctx.loadCommands();
  rows()[0][1].value = 'a --half';
  rows()[1][0].value = 'B ';
  rows()[1][1].value = 'b --all';
  await rows()[1][2].onclick();
  assert.deepEqual(rows().map((row) => row[1].value), ['a --half', 'b --all']);
  // One that was not touched is not taken for edited.
  list.set('b', { name: 'B', command: 'one\r\ntwo' });
  await ctx.loadCommands();
  // The one that was saved shows what is kept from now on.
  assert.equal(rows()[1][0].value, 'B');
  list.set('b', { name: 'B', command: 'by the cli' });
  await ctx.loadCommands();
  assert.deepEqual(rows().map((row) => row[1].value), ['a --half', 'by the cli']);
});

test('two reads of the commands are answered in order, the later shown last', async () => {
  const answers = [];
  const { ctx, rows } = commands(new Map(), () => new Promise((answer) => answers.push(answer)));
  const list = (name) => ({ data: { commands: [{ key: 'k', name, command: 'x', shared: false }], ready_made: [] } });
  const loads = [ctx.loadCommands(), ctx.loadCommands()];
  while (!answers.length) await tick();
  answers[0](list('old'));
  while (answers.length < 2) await tick();
  answers[1](list('new'));
  await Promise.all(loads);
  assert.equal(rows()[0][0].value, 'new');
});

test('a command typed while the last one is added stays', async () => {
  const { ctx, els } = commands(new Map(), (method) => {
    if (method === 'GET') els['new-command'].value = 'next';
  });
  for (const id of ['new-command-name', 'new-command']) els[id] = { value: 'x' };
  await ctx.addCommand();
  assert.equal(els['new-command'].value, 'next');
});

test('a link to the commands of a device opens them once, and scrolls when their card is there', () => {
  const opened = [];
  const { ctx } = open(async () => settings());
  Object.assign(ctx, {
    TABS: [{ id: 'core' }, { id: 'settings' }],
    location: { hash: '#commands=b', pathname: '/ui/' },
    history: { replaceState: (a, b, to) => { opened.push(to); ctx.location.hash = ''; } },
    selectDevice: async (id) => { opened.push(id); },
    switchTab: (tab, button) => opened.push(tab, button),
  });
  const was = ctx.document.querySelectorAll;
  ctx.document.querySelectorAll = (selector) => (selector === '.tab' || selector === '#plugin-tabs .tab' ? ['first', 'second'] : was(selector));
  const getElementById = ctx.document.getElementById;
  ctx.document.getElementById = (id) => (id === 'commands-heading' ? { scrollIntoView: () => opened.push('seen') } : getElementById(id));
  ctx.openLinked([{ id: 'a' }]);
  assert.deepEqual(opened, [], 'not a device here');
  ctx.openLinked([{ id: 'a' }, { id: 'b' }]);
  ctx.openLinked([{ id: 'a' }, { id: 'b' }]);
  assert.deepEqual(opened, ['/ui/', 'b', 'settings', 'second'], 'nothing to scroll to yet');
  ctx.showFeatures([{ name: 'share', enabled: true }]);
  assert.deepEqual(opened.slice(4), [], 'no commands card reported');
  ctx.openLinked([{ id: 'b' }]);
  assert.equal(opened.includes('seen'), false);
});

test('the commands card is scrolled to once it is shown, not before', () => {
  const opened = [];
  const { ctx } = open(async () => settings());
  Object.assign(ctx, {
    TABS: [{ id: 'settings' }],
    location: { hash: '#commands=b', pathname: '/ui/' },
    history: { replaceState: () => { ctx.location.hash = ''; } },
    selectDevice: async () => ctx.resetSettings(),
    switchTab: () => {},
  });
  const getElementById = ctx.document.getElementById;
  ctx.document.getElementById = (id) => (id === 'commands-heading' ? { scrollIntoView: () => opened.push('seen') } : getElementById(id));
  const was = ctx.document.querySelectorAll;
  ctx.document.querySelectorAll = (selector) => (selector === '#plugin-tabs .tab' ? ['x'] : was(selector));
  ctx.openLinked([{ id: 'b' }]);
  assert.deepEqual(opened, []);
  ctx.showFeatures([{ name: 'runcommand', enabled: true }]);
  assert.deepEqual(opened, ['seen']);
  ctx.showFeatures([{ name: 'runcommand', enabled: true }]);
  assert.deepEqual(opened, ['seen'], 'once');
});

test('a failed read of the settings leaves the switches of the plugins alone', async () => {
  const { ctx, els, save } = open(async () => { throw new Error('no'); });
  await save(null);
  assert.equal(els['settings-form'].disabled, true, 'settings stay shut');
  assert.equal(els['settings-status'].textContent, 'no');
  // The lock reaches only what is marked for it.
  const queried = [];
  const was = ctx.document.querySelectorAll;
  ctx.document.querySelectorAll = (selector) => { queried.push(selector); return was(selector); };
  await save(null);
  assert.ok(queried.includes('.read-lock'));
  const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
  const pane = page.slice(page.indexOf('id="pane-settings"'), page.indexOf('id="pane-files"'));
  assert.ok(!pane.includes('<fieldset id="settings-form"'));
  for (const card of pane.split('<section class="feature"').slice(1)) {
    const head = card.slice(0, card.includes('<fieldset') ? card.indexOf('<fieldset') : undefined);
    assert.match(head, /class="switch"/, 'the switch is before any fieldset of its card');
  }
});

test('a link to a new message passes on who it is for and how it begins', async () => {
  const written = [];
  const { ctx } = open(async () => settings());
  Object.assign(ctx, {
    location: { hash: '#write=b/%2B1555%2C%2B1556/a%2Fb%20%26c', pathname: '/ui/' },
    history: { replaceState: () => { ctx.location.hash = ''; } },
    selectDevice: async (id) => { written.push(id); ctx.currentDeviceId = id; },
    writeSms: (...message) => written.push(...message),
  });
  ctx.openLinked([{ id: 'b' }]);
  await tick();
  assert.deepEqual(written, ['b', '+1555,+1556', 'a/b &c']);
});

// The cards and their switches are in feature-cards.test.mjs; here, which answer is shown.
test('what the daemon reports for the device is shown as cards', async () => {
  const asked = [];
  const plugins = [{ name: 'share', enabled: true }];
  const { ctx } = open(async (...a) => { asked.push(a); return { data: { plugins } }; });
  const shown = [];
  ctx.showFeatures = (list) => shown.push(list);
  await ctx.loadFeatures();
  assert.deepEqual(asked.map((a) => a.slice(0, 2)), [['GET', '/devices/a/plugins']]);
  assert.deepEqual(shown, [plugins]);
});

test('the switches of a device that is not selected any more are not shown', async () => {
  const { ctx } = open(async () => { ctx.currentDeviceId = 'b'; return { data: { plugins: [] } }; });
  const shown = [];
  ctx.showFeatures = (list) => shown.push(list);
  await ctx.loadFeatures();
  assert.deepEqual(shown, []);
});

test('a device change clears what every card said', () => {
  const { ctx, reset } = open(async () => ({}));
  const lines = [{ textContent: 'Saved' }, { textContent: 'read-only' }];
  const was = ctx.document.querySelectorAll;
  ctx.document.querySelectorAll = (selector) => (selector === '.card-status' ? lines : was(selector));
  reset();
  assert.deepEqual(lines.map((l) => l.textContent), ['', '']);
});

test('the Files tab no longer reads settings', () => {
  const files = page.slice(page.indexOf("if (tabId === 'files')"), page.indexOf("if (tabId === 'settings')"));
  assert.ok(files.length > 0 && files.length < 200, files);
  assert.doesNotMatch(files, /saveSettings\(/);
});

test('the settings read does not wipe what the plugin list said', async () => {
  const w = world();
  let answer;
  w.ctx.fetchAPI = (method, path) => (path.endsWith('/plugins') ? Promise.reject(new Error('plugins down')) : new Promise((r) => { answer = r; }));
  Object.assign(w.ctx, { showSettings() {}, lockSettings() {} });
  w.run('statusFor', 'enableField', 'saveSettings', 'kept', 'loadFeatures');
  const features = w.ctx.loadFeatures();
  const read = w.ctx.saveSettings(null);
  await features;
  assert.equal(w.els['settings-status'].textContent, 'plugins down');
  answer({ data: {} });
  await read;
  assert.equal(w.els['settings-status'].textContent, 'plugins down');
  assert.ok(red(w.els['settings-status']));
});

test('entering Settings clears the line once, before the reads', () => {
  assert.match(page, /if \(tabId === 'settings'\) \{ sayIn\('settings-status', ''\); loadFeatures\(\); saveSettings\(null\);/);
});

test('a rebuild puts the focus back on the pattern that had it', () => {
  const w = appsWorld();
  w.ctx.showNotifyApps([{ name: 'mail', send: true }, { name: 'chat', send: true }]);
  w.doc.activeElement = rowOf(w.list, 'chat').pattern;
  w.ctx.showNotifyApps([{ name: 'mail', send: true }, { name: 'chat', send: true }]);
  assert.equal(w.doc.activeElement, rowOf(w.list, 'chat').pattern);
});

test('a rebuild puts the focus back on the box that had it', () => {
  const w = appsWorld();
  w.ctx.showNotifyApps([{ name: 'mail', send: true }, { name: 'chat', send: true }]);
  w.doc.activeElement = rowOf(w.list, 'mail').box;
  w.ctx.showNotifyApps([{ name: 'mail', send: false }, { name: 'chat', send: true }]);
  assert.equal(w.doc.activeElement, rowOf(w.list, 'mail').box);
});

test('focus elsewhere is not taken by a rebuild', () => {
  const w = appsWorld();
  w.ctx.showNotifyApps([{ name: 'mail', send: true }]);
  const other = w.node();
  w.doc.activeElement = other;
  w.ctx.showNotifyApps([{ name: 'mail', send: true }]);
  assert.equal(w.doc.activeElement, other);
});

test('a save that dropped the focus to the page gets it back on the same control', async () => {
  const w = appsWorld();
  w.ctx.showNotifyApps([{ name: 'mail', send: true }, { name: 'chat', send: true }]);
  for (const which of ['box', 'pattern']) {
    const control = rowOf(w.list, 'chat')[which];
    w.doc.activeElement = control;
    w.ctx.saveSettings = async () => { w.doc.activeElement = w.doc.body; return true; };
    await w.ctx.saveNotifyApp('chat', {}, which === 'pattern' ? control : undefined, which === 'box' ? control : undefined);
    assert.equal(w.doc.activeElement, rowOf(w.list, 'chat')[which], which);
  }
});

// ---- the review panel's fix wave: races between saves

const tick = () => new Promise((r) => setImmediate(r));

test('an Add with a save queued behind it still reloads the list and clears its fields', async () => {
  const w = commandWorld();
  const add = w.button();
  const box = w.button();
  w.els['new-command-name'] = w.node({ value: 'Lights' });
  w.els['new-command'] = w.node({ value: 'off' });
  let release;
  const held = new Promise((r) => { release = r; });
  const puts = [];
  let loads = 0;
  w.ctx.loadCommands = async () => { loads++; };
  w.ctx.fetchAPI = async (method, path, body) => {
    if (method === 'PUT') { puts.push(body); if (body.commands) await held; }
    return { data: {} };
  };
  const adding = w.ctx.addCommand(add);
  while (!puts.length) await tick();
  const saving = w.ctx.saveSettings({ battery_low: true }, box);
  release();
  await Promise.all([adding, saving]);
  assert.equal(puts.filter((p) => p.commands).length, 1);
  assert.equal(loads, 1);
  assert.equal(w.els['new-command-name'].value, '');
  assert.equal(w.els['new-command'].value, '');
});

test('a save for a device that is no longer open counts as nothing', async () => {
  const w = commandWorld();
  w.ctx.fetchAPI = async () => { w.ctx.currentDeviceId = 'other'; return { data: {} }; };
  assert.equal(await w.ctx.saveSettings({ battery_low: true }, w.button()), undefined);
});

// ---- the review panel's fix wave: the keyboard

function enterWorld() {
  const w = commandWorld();
  w.run('enterSaves');
  return w;
}

test('Enter during a composition does not save', () => {
  const w = enterWorld();
  let blurred = false;
  const field = w.node({ value: 'x', shown: '', blur() { blurred = true; } });
  w.ctx.enterSaves(field, { isComposing: true });
  assert.equal(blurred, false);
  w.ctx.enterSaves(field, { isComposing: false });
  assert.equal(blurred, true);
});

test('every Enter handler passes the event', () => {
  const script = page.slice(page.indexOf('<script'));
  assert.equal([...page.matchAll(/enterSaves\(this\)/g)].length, 0);
  assert.equal([...page.matchAll(/enterSaves\(\w+, event\)/g)].length >= 4, true);
  assert.doesNotMatch(script, /enterSaves\(\w+\)(?!\s*\{)/);
});

test('a refused text save is tried again with Enter, and the focus stays', async () => {
  const w = enterWorld();
  let refuse = true;
  const puts = [];
  w.ctx.fetchAPI = async (method, path, body) => {
    if (method === 'PUT') { puts.push(body); if (refuse) throw new Error('not allowed'); }
    return { data: {} };
  };
  const field = w.node({ type: 'text', value: '/nope', shown: '/nope', blur() { throw new Error('blurred'); } });
  field.onchange = () => w.ctx.saveSettings({ receive_folder: field.value }, field);
  w.doc.activeElement = field;
  await w.ctx.saveSettings({ receive_folder: '/nope' }, field);
  assert.equal(puts.length, 1);
  refuse = false;
  w.ctx.enterSaves(field, {});
  await tick();
  await tick();
  assert.equal(puts.length, 2);
  assert.equal(w.doc.activeElement, field);
  assert.equal(field.refused, false);
  // After that, an unchanged field does nothing on Enter.
  w.ctx.enterSaves(field, {});
  await tick();
  assert.equal(puts.length, 2);
});

// ---- the re-review follow-ups

test('a refusal answered after a slow success on the same card line stays red', async () => {
  const w = commandWorld();
  const x = w.button();
  const y = w.button();
  let release;
  const slow = new Promise((r) => { release = r; });
  w.ctx.fetchAPI = async (method, path, body) => {
    if (method !== 'PUT') return { data: {} };
    if ('battery_low' in body) { await slow; return { data: {} }; }
    throw new Error('not allowed');
  };
  const first = w.ctx.saveSettings({ battery_low: true }, x);
  const second = w.ctx.saveSettings({ battery_full: true }, y);
  release();
  await Promise.all([first, second]);
  assert.equal(w.status.textContent, 'not allowed');
  assert.ok(red(w.status));
  // A later success is a newer word and clears it.
  w.ctx.fetchAPI = async () => ({ data: {} });
  await w.ctx.saveSettings({ battery_full: true }, y);
  assert.equal(w.status.textContent, 'Saved');
});

test('a refused text edited and then entered saves once more, not twice', async () => {
  const w = enterWorld();
  const puts = [];
  let refuse = true;
  w.ctx.fetchAPI = async (method, path, body) => {
    if (method === 'PUT') { puts.push(body); if (refuse) throw new Error('no'); }
    return { data: {} };
  };
  const field = w.node({ type: 'text', value: '/nope', shown: '/old' });
  field.onchange = () => w.ctx.saveSettings({ receive_folder: field.value }, field);
  await w.ctx.saveSettings({ receive_folder: '/nope' }, field);
  refuse = false;
  field.value = '/better';
  // A browser fires change on blur once per edit.
  let committed = '/nope';
  field.blur = () => { if (field.value !== committed) { committed = field.value; field.onchange(); } };
  w.ctx.enterSaves(field, {});
  await tick();
  field.blur();
  await tick();
  await tick();
  assert.equal(puts.length, 2);
  assert.equal(puts[1].receive_folder, '/better');
});

test('a refusal that arrives after another device was selected leaves no mark, and a reset clears marks', async () => {
  const w = enterWorld();
  w.ctx.fetchAPI = async () => { w.ctx.currentDeviceId = 'other'; throw new Error('no'); };
  const field = w.node({ type: 'text', value: 'x', shown: '' });
  await w.ctx.saveSettings({ receive_folder: 'x' }, field);
  assert.notEqual(field.refused, true);
  field.refused = true;
  field.refusedValue = 'x';
  Object.assign(w.ctx, { lockSettings() {}, showFeatures() {}, showSettings() {} });
  w.doc.querySelectorAll = (s) => (s === '[data-setting]' ? [field] : []);
  vm.runInContext('let scrollToCommands = false;', w.ctx);
  w.run('resetSettings');
  w.ctx.resetSettings();
  assert.equal(field.refused, false);
});

// ---- one save at a time: every write waits in one queue

test('a second save is not sent until the first is answered', async () => {
  const waiting = [];
  const sent = [];
  const { els, set, save } = open((method, path, change) => {
    sent.push(Object.keys(change ?? {}));
    return new Promise((answer) => waiting.push(answer));
  });
  els['settings-form'] = { disabled: false };
  const first = save({ clipboard_send: true }, set.clipboard_send);
  const second = save({ battery_low: true }, set.battery_low);
  await tick();
  await tick();
  assert.deepEqual(sent, [['clipboard_send']], 'the second waits for the first answer');
  assert.equal(set.battery_low.disabled, true, 'its field is locked meanwhile');
  waiting[0](settings({ clipboard_send: true, battery_low: false }));
  await first;
  for (let i = 0; i < 5 && sent.length < 2; i++) await tick();
  assert.deepEqual(sent, [['clipboard_send'], ['battery_low']]);
  waiting[1](settings({ clipboard_send: true, battery_low: true }));
  await second;
  assert.equal(set.battery_low.checked, true, 'the last answer is shown');
  assert.deepEqual([set.clipboard_send.disabled, set.battery_low.disabled], [false, false]);
  assert.equal(els['settings-form'].disabled, false);
});

test('a refused folder keeps its text and its red line when another setting is saved last', async () => {
  const { els, set, save } = open(async (method, path, change) => {
    if (change && 'receive_folder' in change) throw new Error('cannot write to "/x"');
    return settings({ receive_folder: '/data', battery_at: 70 });
  });
  asText(set.receive_folder);
  asText(set.battery_at);
  const line = world().node();
  els['status-receive_folder'] = line;
  await save(null);
  assert.equal(set.receive_folder.value, '/data');
  set.receive_folder.value = '/x';
  const folder = save({ receive_folder: '/x' }, set.receive_folder);
  const box = save({ battery_low: true }, set.battery_low);
  await Promise.all([folder, box]);
  assert.equal(set.receive_folder.value, '/x', 'the refused text stays to be corrected');
  assert.ok(set.receive_folder.refused, 'and stays marked: the daemon did not keep it');
  assert.equal(line.textContent, 'cannot write to "/x"');
  assert.ok(red(line));
  assert.equal(set.battery_at.value, '70', "the other field shows the daemon's value");
});

test('a failure and then a success queued on one card: the line ends on Saved', async () => {
  const w = commandWorld();
  const pending = [];
  w.ctx.fetchAPI = (method, path, body) => new Promise((done, fail) => pending.push(() => (
    body && 'battery_low' in body ? fail(new Error('not allowed')) : done({ data: {} }))));
  const both = Promise.allSettled([
    w.ctx.saveSettings({ battery_low: true }, w.button()),
    w.ctx.saveSettings({ battery_full: true }, w.button()),
  ]);
  let over = false;
  both.then(() => { over = true; });
  // The daemon answers the newest request it holds; the queue has only
  // one out at a time, so they are answered in the order sent.
  while (!over) {
    await tick();
    pending.pop()?.();
  }
  assert.equal(w.status.textContent, 'Saved');
  assert.ok(!red(w.status));
});

test('every read and write of the settings goes through the one queue', () => {
  const script = page.slice(page.indexOf('<script'));
  assert.doesNotMatch(script, /\?\s*'(PUT|GET)'/, 'a method chosen at run time cannot be checked');
  const starts = [...script.matchAll(/function (\w+)\(/g)];
  const sites = [...script.matchAll(/fetchAPI\('(GET|PUT)', ([^,)]+)/g)].map((m) => {
    const fn = starts.filter((f) => f.index < m.index).at(-1);
    return { at: m.index, fn: fn[1], from: fn.index, arg: m[2] };
  });
  // The settings of a device and its plugins, and this computer's; the
  // ringing banner reads /computer for whether it rings, not for the form.
  const settingsRead = ({ arg, fn }) => /settings|plugins/.test(arg) || arg === "'/computer'" || (arg === 'path' && fn === 'saveSettings');
  const queued = sites.filter(settingsRead).filter(({ fn }) => fn !== 'askRinging');
  assert.deepEqual(queued.map(({ fn }) => fn), [
    'saveSettings', 'saveSettings', 'saveSettings', 'loadFeatures', 'switchFeature', 'loadNotifyApps', 'loadCommands',
    'askComputer', 'saveComputer', 'saveComputer', 'saveComputer',
  ]);
  // The request is the job itself, so nothing can run between its turn and
  // it; or, for a change of this computer, it is made inside its job with
  // the read that follows a failure.
  for (const { at, fn } of queued) {
    const line = script.slice(at, script.indexOf('\n', at));
    if (script.slice(0, at).endsWith('queueAPI((signal) => ')) {
      assert.match(line, /^fetchAPI\('(GET|PUT)', .*, signal\)\)/, 'it can be given up on');
      continue;
    }
    const job = script.lastIndexOf('queueAPI(', at);
    assert.equal(fn, 'saveComputer', script.slice(at - 40, at + 60));
    assert.ok(script.startsWith('queueAPI(async (signal) => {', job) && at - job < 600, script.slice(at - 40, at + 60));
    assert.match(line, /^fetchAPI\('(GET|PUT)', .*, (signal|AbortSignal\.timeout\(QUEUE_TIMEOUT_MS\))\)/, 'it can be given up on');
  }
});

test('a refusal of text that was edited while it was out leaves no refused mark', async () => {
  const w = enterWorld();
  let fail;
  w.ctx.fetchAPI = (method) => (method === 'PUT' ? new Promise((_, no) => { fail = no; }) : Promise.resolve({ data: {} }));
  const field = w.node({ type: 'text', value: '/x', shown: '/old' });
  const saving = w.ctx.saveSettings({ receive_folder: '/x' }, field);
  while (!fail) await tick();
  field.value = '/y';
  fail(new Error('cannot write to "/x"'));
  await saving;
  assert.notEqual(field.refused, true, 'what is in the field now was never sent');
  assert.equal(w.els['settings-status'].textContent, 'cannot write to "/x"');
});

// ---- one queue for reads and writes: every answer that still belongs is shown

test('another phone selected while a save waits: its settings show and the form opens', async () => {
  let release;
  const { ctx, els, set, save, reset } = open(async (method, path) => {
    if (method === 'PUT') return new Promise((r) => { release = () => r(settings({ receive_folder: '/a' })); });
    return settings({ receive_folder: path.includes('/b/') ? '/b' : '/a' });
  });
  const saving = save({ battery_low: true }, set.battery_low);
  while (!release) await tick();
  ctx.currentDeviceId = 'b';
  reset();
  const reading = save(null);
  release();
  await Promise.all([saving, reading]);
  assert.equal(set.receive_folder.value, '/b');
  assert.equal(els['settings-form'].disabled, false);
});

test('a refused box goes back even when a switch is saved after it', async () => {
  let on = true;
  const { ctx, set, save } = open(async (method, path, change) => {
    if (method === 'PUT' && path.endsWith('/settings')) throw new Error('read-only');
    if (method === 'PUT') return {};
    return settings({ clipboard_send: on });
  });
  await save(null);
  set.clipboard_send.checked = false;
  const refused = save({ clipboard_send: false }, set.clipboard_send);
  const box = { checked: true, closest: () => null };
  const switching = ctx.switchFeature('ping', box);
  await Promise.all([refused, switching]);
  for (let i = 0; i < 5; i++) await tick();
  assert.equal(set.clipboard_send.checked, true);
});

test('a read queued before a save is shown first, and the save then shows the saved value', async () => {
  const state = { battery_low: false };
  const pending = [];
  const { set, save } = open((method, path, change) => {
    if (method === 'PUT') Object.assign(state, change);
    const answer = settings({ ...state });
    return new Promise((r) => pending.push(() => r(answer)));
  });
  const reading = save(null);
  set.battery_low.checked = true;
  const saving = save({ battery_low: true }, set.battery_low);
  let over = false;
  Promise.all([reading, saving]).then(() => { over = true; });
  // The daemon answers the newest request it holds; the queue has only
  // one out at a time, so they are answered in the order sent.
  while (!over) {
    await tick();
    pending.pop()?.();
  }
  assert.equal(set.battery_low.checked, true);
});

test('a save from an earlier visit paints nothing in the next one', async () => {
  let release;
  const { els, set, save, reset } = open(async (method) => {
    if (method === 'PUT') return new Promise((r) => { release = () => r(settings({ battery_low: true })); });
    return settings();
  });
  await save(null);
  const saving = save({ battery_low: true }, set.battery_low);
  while (!release) await tick();
  // To another phone and back to this one.
  reset();
  set.battery_low.checked = false;
  release();
  await saving;
  assert.equal(els['status-battery_low']?.textContent ?? '', '');
  assert.equal(set.battery_low.checked, false);
  assert.equal(els['settings-form'].disabled, true, 'left to the read of the new visit');
});

// ---- panel round 3

test('a typed exception survives a redraw of the list in the same field, and leaving it saves it', async () => {
  const w = appsWorld();
  w.ctx.showNotifyApps([{ name: 'mail', send: true }, { name: 'chat', send: true, except: 'x' }]);
  const pattern = rowOf(w.list, 'chat').pattern;
  pattern.value = 'x|y';
  // A save of another row redraws the list meanwhile.
  w.ctx.showNotifyApps([{ name: 'mail', send: false }, { name: 'chat', send: true, except: 'x' }, { name: 'new', send: true }]);
  assert.equal(rowOf(w.list, 'chat').pattern, pattern, 'the same field');
  assert.equal(pattern.value, 'x|y');
  assert.equal(rowOf(w.list, 'mail').box.checked, false);
  assert.ok(rowOf(w.list, 'new'));
  const puts = [];
  w.ctx.saveSettings = async (change) => { puts.push(change); return true; };
  await pattern.onchange();
  assert.equal(JSON.stringify(puts), JSON.stringify([{ notify_apps: { chat: { except: 'x|y' } } }]));
  w.ctx.showNotifyApps([{ name: 'chat', send: true, except: 'x|y' }]);
  assert.equal(rowOf(w.list, 'mail'), undefined, 'a row no longer listed goes');
  assert.equal(rowOf(w.list, 'chat').pattern, pattern);
});

test('after two Enter saves in a row only the newer takes the keyboard back, and nothing does for another phone', async () => {
  const w = enterWorld();
  const answers = [];
  w.ctx.fetchAPI = () => new Promise((r) => answers.push(() => r({ data: {} })));
  const field = (name) => {
    const f = w.node({ type: 'text', value: '', shown: '' });
    f.onchange = () => w.ctx.saveSettings({ [name]: f.value }, f);
    // Leaving a changed field fires its change; the page has the focus then.
    f.blur = () => { w.doc.activeElement = w.doc.body; f.onchange(); };
    return f;
  };
  const one = field('receive_folder');
  const two = field('ring_sound');
  one.focus();
  one.value = '/a';
  w.ctx.enterSaves(one, {});
  two.focus();
  two.value = '/b.ogg';
  w.ctx.enterSaves(two, {});
  while (!answers.length) await tick();
  answers.shift()();
  while (!answers.length) await tick();
  assert.notEqual(w.doc.activeElement, one, 'the first answer leaves the keyboard alone');
  answers.shift()();
  for (let i = 0; i < 5; i++) await tick();
  assert.equal(w.doc.activeElement, two);
  // Another phone is selected before the answer.
  one.focus();
  one.value = '/c';
  w.ctx.enterSaves(one, {});
  w.ctx.currentDeviceId = 'other';
  while (!answers.length) await tick();
  answers.shift()();
  for (let i = 0; i < 5; i++) await tick();
  assert.equal(w.doc.activeElement, w.doc.body);
});

test('a request the daemon never answers gives up after 30 seconds, says so in red, and the queue moves on', async () => {
  const w = commandWorld();
  const calls = [];
  const signals = [];
  let release;
  const answer = { status: 200, ok: true, headers: { get: () => 'application/json' }, json: async () => ({ data: {} }) };
  Object.assign(w.ctx, {
    apiKey: 'k', API_BASE: '', localStorage: { removeItem() {} }, showSetup() {},
    AbortSignal: { timeout: (ms) => { const c = new AbortController(); signals.push({ ms, c }); return c.signal; } },
    // The first request is never answered; a real fetch gives up when its signal does.
    fetch: (url, opts) => new Promise((done, no) => {
      calls.push(url);
      if (calls.length === 2) release = () => done(answer);
      else if (calls.length > 2) done(answer);
      else opts.signal?.addEventListener('abort', () => no(opts.signal.reason));
    }),
  });
  w.run('fetchAPI');
  const first = w.ctx.saveSettings({ battery_low: true }, w.button());
  const second = w.ctx.saveSettings({ battery_full: true }, w.button());
  for (let i = 0; i < 5; i++) await tick();
  assert.equal(calls.length, 1, 'the second waits');
  assert.equal(signals[0]?.ms, 30000);
  signals[0].c.abort(new DOMException('signal timed out', 'TimeoutError'));
  for (let i = 0; i < 20 && calls.length < 2; i++) await tick();
  assert.equal(calls.length, 2, 'the next one in the queue is sent');
  assert.equal(w.status.textContent, 'The daemon did not answer in 30 seconds.');
  assert.ok(red(w.status));
  release();
  assert.equal(await first, false);
  assert.equal(await second, true);
});

// ---- the follow-up to #184: put-back after a refused or failed write

test('a refused number shows the value the daemon confirmed', async () => {
  const { set, save, els } = open(async (method) => {
    if (method === 'PUT') throw new Error('battery_at must be under 100');
    return settings({ battery_at: 80 });
  });
  asText(set.battery_at);
  await save(null);
  set.battery_at.value = '100';
  assert.equal(await save({ battery_at: 100 }, set.battery_at), false);
  assert.equal(set.battery_at.value, '80');
  assert.equal(els['status-battery_at'].textContent, 'battery_at must be under 100');
});

test('a choice and a box go back to what the daemon confirmed when the read after the refusal fails too', async () => {
  let up = true;
  const { set, save } = open(async (method) => {
    if (!up || method === 'PUT') throw new Error('gone');
    return settings({ notify_min_urgency: 'low', notify_icon: true });
  });
  await save(null);
  up = false;
  set.notify_min_urgency.value = 'critical';
  await save({ notify_min_urgency: 'critical' }, set.notify_min_urgency);
  assert.equal(set.notify_min_urgency.value, 'low');
  set.notify_icon.checked = false;
  await save({ notify_icon: false }, set.notify_icon);
  assert.equal(set.notify_icon.checked, true);
});

test('a box put back by another answer is not turned over when the read after its refusal fails', async () => {
  const answers = [];
  const { set, save } = open((method, path, body) => new Promise((ok, no) => answers.push({ method, body, ok, no })));
  const next = async () => { while (!answers.length) await tick(); return answers.shift(); };
  const reading = save(null);
  (await next()).ok(settings({ clipboard_send: true }));
  await reading;
  set.clipboard_send.checked = false;
  const refused = save({ clipboard_send: false }, set.clipboard_send);
  const other = save({ notify_icon: true }, set.notify_icon);
  (await next()).no(new Error('read-only'));
  // The other save is answered with what the daemon holds: the box is on.
  (await next()).ok(settings({ clipboard_send: true, notify_icon: true }));
  await other;
  // The read after the refusal fails.
  (await next()).no(new Error('gone'));
  await refused;
  assert.equal(set.clipboard_send.checked, true);
});

test('a number saves on Enter, like text, and keeps the keyboard', async () => {
  for (const name of ['clipboard_max_mb', 'battery_at']) {
    const tag = page.match(new RegExp(`<input type="number"[^>]*data-setting="${name}"[^>]*>`))[0];
    assert.match(tag, /onkeydown="if \(event\.key === 'Enter'\) enterSaves\(this, event\)"/, name);
  }
  const { ctx, set, save } = open(async () => settings({ battery_at: 80 }));
  const field = set.battery_at;
  asText(field);
  await save(null);
  ctx.document.body = {};
  field.focus = () => { ctx.document.activeElement = field; };
  // Leaving a changed field fires its change; the page has the focus then.
  let saving;
  field.blur = () => { ctx.document.activeElement = ctx.document.body; saving = save({ battery_at: Number(field.value) }, field); };
  field.focus();
  field.value = '30';
  ctx.enterSaves(field, {});
  await saving;
  assert.equal(ctx.document.activeElement, field);
});

test('a save clears its card line when it starts, and a refused field is marked invalid until it is saved', async () => {
  const answers = [];
  const { set, save, els } = open((method) => new Promise((ok, no) => answers.push({ method, ok, no })));
  const next = async () => { while (!answers.length) await tick(); return answers.shift(); };
  const line = (els['status-receive_folder'] = { textContent: 'cannot write', classList: { on: true, toggle(n, v) { this.on = v; } } });
  const field = set.receive_folder;
  field.value = '/x';
  const first = save({ receive_folder: '/x' }, field);
  assert.deepEqual([line.textContent, line.classList.on], ['', false], 'cleared before the answer');
  (await next()).no(new Error('cannot write to "/x"'));
  (await next()).ok(settings());
  await first;
  assert.equal(field['attr_aria-invalid'], 'true');
  field.value = '/y';
  const second = save({ receive_folder: '/y' }, field);
  assert.equal(line.textContent, '');
  (await next()).ok(settings({ receive_folder: '/y' }));
  await second;
  assert.equal(field['attr_aria-invalid'], undefined);
  assert.equal(line.textContent, 'Saved');
});

test('a box toggled while an Enter save waits takes the keyboard, not the older Enter save', async () => {
  const answers = [];
  const { ctx, set, save } = open(() => new Promise((ok) => answers.push(() => ok(settings()))));
  const next = async () => { while (!answers.length) await tick(); answers.shift()(); };
  ctx.document.body = {};
  const focusable = (field) => { field.focus = () => { ctx.document.activeElement = field; }; return field; };
  const folder = focusable(set.receive_folder);
  const box = focusable(set.receive_files);
  folder.value = '/a';
  folder.enterSave = true;
  ctx.document.activeElement = ctx.document.body;
  const first = save({ receive_folder: '/a' }, folder);
  // Tab to the box and press Space: it locks, and the page has the focus.
  box.focus();
  const second = save({ receive_files: true }, box);
  ctx.document.activeElement = ctx.document.body;
  await next();
  await first;
  assert.equal(ctx.document.activeElement, ctx.document.body, 'the older save leaves the keyboard alone');
  await next();
  await second;
  assert.equal(ctx.document.activeElement, box);
});

// ---- round 2 after #185

test('an application box whose save and the reads after it fail goes back to what the daemon said', async () => {
  const w = appsWorld();
  Object.assign(w.ctx, { showSettings() {}, lockSettings() {} });
  w.run('statusFor', 'enableField', 'markRefused', 'accepted', 'putBack', 'saveSettings', 'kept');
  w.ctx.fetchAPI = async () => ({ data: { apps: [{ name: 'mail', send: true }] } });
  await w.ctx.loadNotifyApps();
  const box = rowOf(w.list, 'mail').box;
  assert.equal(box.checked, true);
  w.ctx.fetchAPI = async () => { throw new Error('gone'); };
  box.checked = false;
  await box.onchange();
  assert.equal(box.checked, true);
});

test('a refused field typed back to what is saved, or shown again, is no longer marked invalid', async () => {
  let refuse = true;
  const { ctx, set, save } = open(async (method, path, body) => {
    if (method === 'PUT' && refuse) throw new Error('cannot write to "/x"');
    return settings({ receive_folder: '/a' });
  });
  await save(null);
  const field = set.receive_folder;
  assert.equal(field.value, '/a');
  field.value = '/x';
  await save({ receive_folder: '/x' }, field);
  assert.equal(field['attr_aria-invalid'], 'true');
  // Typed back to what is saved.
  field.value = '/a';
  ctx.typedBack(field);
  assert.equal(field['attr_aria-invalid'], undefined);
  assert.equal(field.refused, false);
  // Every input of the page is watched.
  assert.match(page, /document\.addEventListener\('input', \(event\) => typedBack\(event\.target\)\);/);
  // Refused again, then shown by a read once it holds what is saved.
  field.value = '/x';
  await save({ receive_folder: '/x' }, field);
  field.value = '/a';
  await save(null);
  assert.equal(field['attr_aria-invalid'], undefined);
});

test('Enter in an emptied number puts it back and keeps the keyboard there', async () => {
  const { ctx, set, save } = open(async () => settings({ battery_at: 80 }));
  const field = set.battery_at;
  asText(field);
  await save(null);
  ctx.document.body = {};
  field.focus = () => { ctx.document.activeElement = field; };
  let saves = 0;
  // As the page's markup has it: no number, no save.
  field.blur = () => {
    ctx.document.activeElement = ctx.document.body;
    if (ctx.isNumber(field)) { saves++; save({ battery_at: Number(field.value) }, field); }
  };
  field.focus();
  field.value = '';
  ctx.enterSaves(field, {});
  assert.equal(saves, 0);
  assert.equal(field.value, '80');
  assert.equal(ctx.document.activeElement, field);
});

// ---- Chinese review: the clipboard size line

test('the clipboard size line ends at the size, and who takes files is a help line of its own', () => {
  assert.match(markup, /class="w-6rem"> MB, a copied picture 100 MB at most<\/label><\/p>\s*<p id="clipboard-size-hint" class="hint">Computers only; phones take text\.<\/p>/);
  assert.match(markup, /data-setting="clipboard_max_mb"[^>]*aria-describedby="clipboard-size-hint"/);
  assert.doesNotMatch(markup, /computers only; phones take text\)/);
});

// ---- Panel 2: a setting the daemon kept after its save failed

test('a folder whose save failed but which the daemon kept is shown as saved', async () => {
  let failed = false;
  const { set, els, save } = open(async (method, path, change) => {
    if (method === 'PUT') { failed = true; throw new Error('The daemon did not answer in time'); }
    return settings({ receive_folder: failed ? '/data/new' : '/data/old' });
  });
  await save();
  set.receive_folder.value = ' /data/new ';
  await save({ receive_folder: '/data/new' }, set.receive_folder);
  assert.equal(set.receive_folder.value, '/data/new');
  assert.equal(set.receive_folder.shown, '/data/new');
  assert.ok(!set.receive_folder.refused);
  assert.equal(set.receive_folder['attr_aria-invalid'], undefined);
  assert.equal(els['status-receive_folder'].textContent, 'Saved');
});

test('a folder emptied and timed out, which the daemon cleared, counts as saved', async () => {
  let failed = false;
  const { set, els, save } = open(async (method) => {
    if (method === 'PUT') { failed = true; throw new Error('The daemon did not answer in time'); }
    // The daemon holds no folder: null, for the "" that was sent.
    return settings({ receive_folder: failed ? null : '/data/old' });
  });
  await save();
  set.receive_folder.value = '';
  assert.equal(await save({ receive_folder: '' }, set.receive_folder), true);
  assert.equal(els['status-receive_folder'].textContent, 'Saved');
});

// A save on one card whose answer is given by hand, with the card's line.
function cardSaves(answer) {
  const w = commandWorld();
  w.ctx.fetchAPI = async (method, path, body) => answer(method, path, body);
  return w;
}
const timedOut = () => new Error('The daemon did not answer in time');

test('a size kept after a timeout does not overwrite a later failure on the same card line', async () => {
  const w = cardSaves((method, path, body) => {
    if (body && 'clipboard_max_mb' in body) throw timedOut();
    if (body && 'clipboard_send' in body) throw new Error('not allowed');
    return { data: { clipboard_max_mb: 5, clipboard_send: true } };
  });
  const size = w.ctx.saveSettings({ clipboard_max_mb: 5 }, w.button());
  const send = w.ctx.saveSettings({ clipboard_send: false }, w.button());
  assert.equal(await size, true, 'the size was kept');
  assert.equal(await send, false);
  assert.equal(w.status.textContent, 'not allowed');
  assert.ok(red(w.status));
});

test('a command added and timed out that the daemon kept empties the form, reloads the list, and is not added twice', async () => {
  let held = {};
  const w = cardSaves((method, path, body) => {
    if (method === 'PUT') {
      w.puts.push(body);
      Object.assign(held, body.commands);
      throw timedOut();
    }
    return { data: { commands: held } };
  });
  const reloads = [];
  w.ctx.loadCommands = async () => { reloads.push('commands'); };
  const add = w.button();
  w.els['new-command-name'] = w.node({ value: 'Lights' });
  w.els['new-command'] = w.node({ value: 'off' });
  await w.ctx.addCommand(add);
  assert.equal(w.els['new-command-name'].value, '');
  assert.equal(w.els['new-command'].value, '');
  assert.deepEqual(reloads, ['commands']);
  assert.equal(w.status.textContent, 'Saved');
  await w.ctx.addCommand(add);
  assert.equal(w.puts.filter((put) => Object.values(put.commands).some((c) => c?.name === 'Lights')).length, 1);
});

test('a command removed and timed out that the daemon removed counts as saved', async () => {
  const w = cardSaves((method) => {
    if (method === 'PUT') throw timedOut();
    // Gone: absent, for the null that was sent.
    return { data: { commands: {} } };
  });
  w.ctx.loadCommands = async () => {};
  assert.equal(await w.ctx.saveCommand('k', null, [], w.button()), true);
});

test('an exception for an application, timed out and kept, is taken and the list read again', async () => {
  const w = cardSaves((method) => {
    if (method === 'PUT') throw timedOut();
    return { data: { notify_apps: { chat: { send: true, except: 'otp' } } } };
  });
  const reloads = [];
  w.ctx.loadNotifyApps = async () => { reloads.push('apps'); };
  w.run('saveNotifyApp');
  const pattern = w.node({ type: 'text', value: 'otp', closest: () => w.button().closest('[data-feature]') });
  await w.ctx.saveNotifyApp('chat', { except: 'otp' }, pattern);
  assert.equal(pattern.shown, 'otp');
  assert.deepEqual(reloads, ['apps']);
});
