// The Settings tab, run against the function in the shipped page.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');

// The form's fields, as the page has them.
const fields = [...page.matchAll(/<(?:input type="(\w+)"|select)[^>]*? data-setting="(\w+)"/g)];

function open(fetchAPI) {
  const els = {};
  const set = Object.fromEntries(fields.map(([, type, name]) => [name, { type, dataset: { setting: name } }]));
  const ctx = vm.createContext({
    currentDeviceId: 'a',
    fetchAPI,
    document: {
      getElementById: (id) => (els[id] ??= {}),
      querySelectorAll: () => Object.values(set),
      querySelector: (selector) => set[selector.match(/"(\w+)"/)[1]],
    },
  });
  const start = page.indexOf('let settingsSeq = 0;');
  const end = page.indexOf('async function refreshDeviceState(');
  vm.runInContext(page.slice(start, end), ctx);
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
  const saved = [...page.matchAll(/data-setting="(\w+)"[^]*?saveSettings\(\{ (\w+):/g)];
  assert.equal(saved.length, known.length);
  for (const [, shown, changed] of saved) assert.equal(changed, shown);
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

test('a refused folder says why and stays to be corrected', async () => {
  const { els, set, save } = open(async () => { throw new Error('cannot write to "/x"'); });
  set.receive_folder.value = '/x';
  await save({ receive_folder: '/x' });
  assert.equal(els['settings-status'].textContent, 'cannot write to "/x"');
  assert.equal(set.receive_folder.value, '/x');
  assert.equal(els['settings-form'].disabled, false);
});

test('a box that was not saved goes back', async () => {
  const { els, set, save } = open(async (method) => {
    if (method === 'PUT') throw new Error('no');
    return settings();
  });
  set.clipboard_send_passwords.checked = false;
  await save({ clipboard_send_passwords: false });
  assert.equal(set.clipboard_send_passwords.checked, true);
  assert.equal(els['settings-status'].textContent, 'no');
});

test('a choice that was not saved goes back', async () => {
  const { set, save } = open(async (method) => {
    if (method === 'PUT') throw new Error('no');
    return settings({ notify_min_urgency: 'low' });
  });
  await save(null);
  set.notify_min_urgency.value = 'critical';
  await save({ notify_min_urgency: 'critical' });
  assert.equal(set.notify_min_urgency.value, 'low');
});

test('a list of applications read before a change is not shown after it', async () => {
  const waiting = [];
  const { ctx } = open(() => new Promise((answer) => waiting.push(answer)));
  const shown = [];
  ctx.showNotifyApps = (apps) => shown.push(apps);
  const both = [ctx.loadNotifyApps(), ctx.loadNotifyApps()];
  waiting[1]({ data: { apps: ['new'] } });
  waiting[0]({ data: { apps: ['old'] } });
  await Promise.all(both);
  assert.deepEqual(shown, [['new']]);
});

test('an answer for another phone is not shown', async () => {
  let answer;
  const { ctx, els, set, save, reset } = open(() => new Promise((f) => { answer = f; }));
  const loading = save(null);
  ctx.currentDeviceId = 'b';
  reset();
  answer(settings({ receive_folder: '/data/a' }));
  await loading;
  assert.equal(set.receive_folder.value, '');
  assert.equal(els['settings-form'].disabled, true);
});

test('nothing can be edited until the settings are read, or while a change is sent', async () => {
  const { els, set, save, reset } = open(async (method) => {
    assert.equal(els['settings-form'].disabled, true, method);
    return settings({ receive_folder: '/data/a' });
  });
  await save(null);
  assert.equal(els['settings-form'].disabled, false);
  await save({ clipboard_send: true });
  assert.equal(els['settings-form'].disabled, false);
  reset();
  assert.equal(els['settings-form'].disabled, true);
  assert.equal(set.receive_folder.value, '');
});

test('settings that cannot be read cannot be edited', async () => {
  const { els, set, save } = open(async () => { throw new Error('no answer'); });
  await save(null);
  assert.equal(els['settings-form'].disabled, true);
  assert.equal(els['settings-status'].textContent, 'no answer');
});

test('the sound can be tried', async () => {
  const { ctx, els } = open(async (method, path) => {
    assert.deepEqual([method, path], ['POST', '/devices/a/settings/ring-sound/play']);
    return { data: { ringing: true } };
  });
  await ctx.tryRingSound();
  assert.equal(els['settings-status'].textContent, 'Playing the saved sound');
});

test('saving one setting keeps what is typed in another, and shows what changed elsewhere', async () => {
  let ring = '/old.ogg';
  const { set, save } = open(async (method, path, change) => settings({ receive_folder: '/data', ring_sound: ring, ...change }));
  await save(null);
  set.ring_sound.value = '/half/typ';
  await save({ receive_folder: '/data/new' });
  assert.equal(set.receive_folder.value, '/data/new');
  assert.equal(set.ring_sound.value, '/half/typ');
  await save(null);
  assert.equal(set.ring_sound.value, '/old.ogg');
  ring = '/by/cli.ogg';
  await save({ call_mute: true });
  assert.equal(set.ring_sound.value, '/by/cli.ogg');
  assert.equal(set.call_mute.checked, true);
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
  const made = () => ({ append(...c) { this.children = c; } });
  ctx.document.createElement = made;
  els['notify-apps'] = { replaceChildren(...rows) { this.rows = this.children = rows; } };
  await ctx.loadNotifyApps();
  const [label, pattern, button] = els['notify-apps'].rows[0].children;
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
  const [, again, saveAgain] = els['notify-apps'].rows[0].children;
  assert.equal(again.value, 'half');
  await saveAgain.onclick();
  assert.equal(els['notify-apps'].rows[0].children[1].value, '');
  calls.length = 0;
  refuse = true;
  pattern.value = '(';
  await button.onclick();
  assert.equal(JSON.stringify(calls[0]), JSON.stringify(put({ except: '(' })));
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
  ctx.document.createElement = () => ({ append(...c) { this.children = c; } });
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

test('a link to the commands of a device opens them once', () => {
  const opened = [];
  const { ctx } = open(async () => settings());
  Object.assign(ctx, {
    TABS: [{ id: 'core' }, { id: 'settings' }],
    location: { hash: '#commands=b', pathname: '/ui/' },
    history: { replaceState: (a, b, to) => { opened.push(to); ctx.location.hash = ''; } },
    selectDevice: (id) => opened.push(id),
    switchTab: (tab, button) => opened.push(tab, button),
  });
  ctx.document.querySelectorAll = () => ['first', 'second'];
  ctx.document.getElementById = () => ({ scrollIntoView: () => opened.push('seen') });
  ctx.openLinkedCommands([{ id: 'a' }]);
  assert.deepEqual(opened, [], 'not a device here');
  ctx.openLinkedCommands([{ id: 'a' }, { id: 'b' }]);
  ctx.openLinkedCommands([{ id: 'a' }, { id: 'b' }]);
  assert.deepEqual(opened, ['/ui/', 'b', 'settings', 'second', 'seen']);
});
