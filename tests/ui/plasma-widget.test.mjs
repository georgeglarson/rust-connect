// What the Plasma widget asks over D-Bus and makes of the answers.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';

const at = '../../packaging/plasma/io.github.georgeglarson.RustConnect/contents/';
const { ask, watched, pathOf, plain } = await import(new URL(`${at}code/devices.mjs`, import.meta.url));
const interfaces = readFileSync(new URL('../../src/api/dbus/kde-interfaces.txt', import.meta.url), 'utf8');

const bytes = (text) => Array.from(new TextEncoder().encode(text));
const PHONE = '/modules/kdeconnect/devices/phone';
const all = {
  [PHONE]: { name: 'Phone' },
  [`${PHONE}/battery`]: { hasBattery: true, charge: 61, isCharging: false, iconName: 'battery-060' },
  [`${PHONE}/clipboard`]: { isAutoShareDisabled: true },
  [`${PHONE}/connectivity_report`]: {
    iconName: 'network-mobile-80', cellularNetworkType: 'LTE', cellularNetworkStrength: 3,
    subscriptionsJson: '[{"name":"Work","networkType":"5G","signalStrength":4},{"networkType":"LTE","signalStrength":1}]',
  },
  [`${PHONE}/remotecommands`]: { canAddCommand: true, commands: bytes('{"b":{"name":"Ünlock","command":"u"},"a":{"name":"Lock","command":"l"}}') },
  [`${PHONE}/notifications/7`]: { appName: 'Mail', title: 'Hi', text: 'there', hasIcon: false, iconPath: '', dismissable: true, replyId: 'r' },
};
const plugins = ['battery', 'clipboard', 'connectivity_report', 'remotecommands', 'notifications', 'share', 'findmyphone'];

/// A bus where `answers` come before the usual ones.
function bus(answers = {}) {
  const asked = [];
  const usual = {
    devices: () => ['phone'],
    loadedPlugins: () => plugins.map((name) => `kdeconnect_${name}`),
    activeNotifications: () => ['7'],
    GetAll: (path) => all[path],
  };
  const call = async (path, iface, member, given, signature) => {
    asked.push([path, iface, member, given, signature]);
    const answer = (answers[member] ?? usual[member])?.(path, given);
    if (answer === undefined && member === 'GetAll') throw new Error(`nothing at ${path}`);
    return answer;
  };
  return { asked, ...ask(call) };
}

test('an answer is taken out of what Plasma puts it in', () => {
  const answer = { charge: { value: 61 }, names: ['a', { value: 'b' }], on: true, none: null, deep: { x: { value: 1 }, y: 2 } };
  assert.deepEqual(plain(answer), { charge: 61, names: ['a', 'b'], on: true, none: null, deep: { x: 1, y: 2 } });
  assert.equal(plain(undefined), undefined);
});

test('it keeps to what the JavaScript of Plasma knows', () => {
  const files = ['code', 'ui'].flatMap((dir) => readdirSync(new URL(`${at}${dir}/`, import.meta.url)).map((file) => `${dir}/${file}`));
  assert.ok(files.length > 5);
  for (const file of files) {
    const source = readFileSync(new URL(at + file, import.meta.url), 'utf8');
    assert.doesNotMatch(source, /\.(flatMap|flat|at|replaceAll)\(|\basync\b|\bawait\b/, file);
  }
});

test('what a device says of itself is all there', async () => {
  const { here, paired } = await bus().devices();
  assert.equal(paired, 1);
  assert.deepEqual(here, [{
    id: 'phone', name: 'Phone',
    battery: { charge: 61, charging: false, icon: 'battery-060' },
    signal: { icon: 'network-mobile-80', text: 'Work: 5G 4/4 · SIM 2: LTE 1/4' },
    commands: [{ key: 'a', name: 'Lock', command: 'l' }, { key: 'b', name: 'Ünlock', command: 'u' }],
    canAddCommand: true, canType: false, canSendClipboard: true, canShare: true, canRing: true,
    canBrowse: false, hasMessages: false, monitor: null,
    notifications: [{ id: '7', app: 'Mail', title: 'Hi', text: 'there', icon: '', dismissable: true, repliable: true }],
  }]);
});

test('what went away meanwhile does not keep the rest from being shown', async () => {
  const gone = bus({
    devices: () => ['phone', 'gone'],
    activeNotifications: () => ['7', '8'],
    GetAll: (path) => path.endsWith('/battery') ? undefined : all[path],
  });
  const { here, paired } = await gone.devices();
  assert.equal(paired, 2);
  assert.deepEqual(here.map((one) => one.id), ['phone']);
  assert.equal(here[0].battery, null);
  assert.equal(here[0].notifications.length, 1);
});

test('commands that are no JSON, or no text, are none', async () => {
  for (const commands of [bytes('nope'), [255]]) {
    const odd = bus({ GetAll: (path) => path.endsWith('commands') ? { commands } : all[path] });
    assert.deepEqual((await odd.devices()).here.map((one) => one.commands), [[]]);
  }
});

test('an id that is no path has the one the daemon gives it', () => {
  assert.equal(pathOf('a-b.c'), '/modules/kdeconnect/devices/a_b_c');
});

test('files that cannot be opened say why', async () => {
  const no = (why) => bus({ startBrowsing: () => false, getMountError: () => why }).browse('phone');
  assert.equal(await no('no sshfs'), 'no sshfs');
  assert.notEqual(await no(''), '');
  assert.equal(await bus({ startBrowsing: () => true }).browse('phone'), '');
});

test('a monitor that does not start says why', async () => {
  const why = { requestVirtualMonitor: () => false, GetAll: () => ({ lastError: 'no krfb' }) };
  assert.equal(await bus(why).monitor('phone', true), 'no krfb');
  assert.equal(await bus({ requestVirtualMonitor: () => true }).monitor('phone', true), '');
  const off = bus();
  assert.equal(await off.monitor('phone', false), '');
  assert.equal(off.asked[0][2], 'stop');
});

/// kde-interfaces.txt as { interface: { method: [signatures], ... } }.
function known() {
  const found = {};
  let now;
  for (const line of interfaces.split('\n')) {
    if (/^org\./.test(line)) now = found[line.trim()] = { methods: new Set(), signals: new Set() };
    const method = /^ +method (\w+)(\(.*\)) -> /.exec(line);
    const signal = /^ +signal (\w+)\(/.exec(line);
    if (method) now.methods.add(`${method[1]}${method[2]}`);
    if (signal) now.signals.add(signal[1]);
  }
  return found;
}

test('everything it calls is there, with those arguments', async () => {
  const calls = bus();
  await calls.devices();
  await calls.share('phone', ['file:///a', 'file:///a', 'file:///b']);
  assert.deepEqual(calls.asked.at(-1)[3], [['file:///a', 'file:///b']]);
  for (const what of ['ring', 'sendClipboard', 'browse', 'messages', 'editCommands']) await calls[what]('phone');
  await calls.run('phone', 'a');
  await calls.dismiss('phone', '7');
  await calls.reply('phone', '7', 'yes');
  await calls.type('phone', 65, 0, 'a');
  await calls.monitor('phone', false);
  await calls.monitor('phone', true).catch(() => {});
  const there = known();
  for (const [path, iface, member, , signature] of calls.asked) {
    if (member === 'GetAll') continue;
    const wanted = `${member}${signature || '()'}`;
    assert.ok(there[iface]?.methods.has(wanted), `${iface} ${wanted}`);
    if (iface.startsWith('org.kde.kdeconnect.device.')) {
      const last = iface.endsWith('.notification') ? 'notifications/7' : iface.split('.').at(-1);
      assert.equal(path, `${PHONE}/${last}`);
    }
  }
});

test('it has a handler for each signal of what it listens to', () => {
  const listener = readFileSync(new URL(`${at}ui/Listener.qml`, import.meta.url), 'utf8');
  const handled = new Set(Array.from(listener.matchAll(/function dbus(\w+)\(/g), (m) => m[1]));
  const there = known();
  const said = new Set(watched([{ id: 'phone', notifications: [{ id: '7' }] }]).flatMap(({ iface }) => [...there[iface].signals]));
  assert.deepEqual([...handled].sort(), [...said].sort());
  // Its text may change while its number stays.
  assert.ok(watched([{ id: 'phone', notifications: [{ id: '7' }] }]).some(({ path }) => path === `${PHONE}/notifications/7`));
});
