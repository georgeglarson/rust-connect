// Sending files from the page, and what it shows of files on their way, run
// against the functions in the shipped page.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { webcrypto } from 'node:crypto';
import vm from 'node:vm';
import { tr, sayInSource } from './tr.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf('// --- Files ---');
const section = page.slice(start, page.indexOf('// --- Volume ---', start));

const transfer = (over) => ({
  id: 1, device_id: 'a', direction: 'receiving', state: 'running', filename: 'x.jpg',
  files: 1, files_done: 0, files_failed: 0, bytes_done: 0, bytes: 10, ...over,
});

function open({ answer = () => ({ ok: true }), transfers = [], deleteAnswer = answer } = {}) {
  const els = {};
  const element = (tag) => {
    const classes = new Set();
    return {
      tag, style: {}, children: [], textContent: '', classes,
      classList: { add: (name) => classes.add(name), remove: (name) => classes.delete(name), toggle: (name, on) => (on ? classes.add(name) : classes.delete(name)) },
      append(...c) { this.children.push(...c); },
      replaceChildren(...c) { this.children = c; this.textContent = ''; },
    };
  };
  const el = (id) => (els[id] ??= element(id));
  const seen = { posts: [], deleted: [], refreshed: [] };
  const ctx = vm.createContext({
    tr,
    currentDeviceId: 'a', apiKey: 'k', API_BASE: '/api/v1', crypto: webcrypto, URLSearchParams, console,
    fetch: async (url, options) => {
      const query = Object.fromEntries(new URL(url, 'http://x').searchParams);
      seen.posts.push({ url, query, body: options.body });
      return answer(query);
    },
    fetchAPI: async (method, path, body) => {
      if (method === 'POST') { seen.posts.push({ path, body }); return answer(); }
      if (method === 'DELETE') { seen.deleted.push(path); return deleteAnswer(); }
      return { data: { transfers: typeof transfers === 'function' ? transfers(seen) : transfers } };
    },
    logEvent: () => {},
    refreshData: (what) => seen.refreshed.push(what),
    document: { getElementById: el, createElement: element },
  });
  vm.runInContext(`${sayInSource}\n${section}`, ctx);
  const rows = () => el('transfers').children.map((row) => ({
    text: row.children[0].textContent,
    bar: row.children.find((c) => c.tag === 'progress'),
    cancel: row.children.find((c) => c.tag === 'button'),
  }));
  return { ctx, el, seen, rows };
}

const file = (name, size = 5) => ({ name, size, lastModified: 7 });

test('several files go one after the other, as one batch', async () => {
  const p = open();
  p.el('share-open').checked = true;
  await p.ctx.sendFiles([file('a b.txt'), file('c', 0)]);
  assert.equal(p.seen.posts.length, 2);
  const [first, second] = p.seen.posts.map((post) => post.query);
  assert.equal(first.filename, 'a b.txt');
  assert.equal(first.last_modified, '7');
  assert.equal(first.open, 'true');
  assert.deepEqual([first.files, first.total_size], ['2', '5']);
  assert.equal(first.batch.length, 32);
  assert.equal(second.batch, first.batch);
  assert.equal(p.el('transfers-status').textContent, '');
});

test('a failure ends the batch, and says what the daemon knows', async () => {
  const p = open({
    answer: () => { throw new TypeError('NetworkError'); },
    transfers: (seen) => [transfer({ id: 4, batch: seen.posts[0].query.batch, error: 'out of reach' })],
  });
  await p.ctx.sendFiles([file('a'), file('b')]);
  assert.equal(p.seen.posts.length, 1);
  assert.equal(p.el('transfers-status').textContent, 'a was not sent: out of reach');
  assert.deepEqual(p.seen.deleted, ['/transfers/4']);
});

test('a refusal is told as it is', async () => {
  const p = open({ answer: () => ({ ok: false, status: 409, json: async () => ({ error: { message: 'turned off' } }) }) });
  await p.ctx.sendFiles([file('a')]);
  assert.equal(p.el('transfers-status').textContent, 'a was not sent: turned off');
});

test('what the user cancelled needs no message', async () => {
  const p = open({
    answer: () => ({ ok: false, status: 503, json: async () => ({}) }),
    transfers: (seen) => [transfer({ batch: seen.posts[0].query.batch, state: 'cancelled' })],
  });
  await p.ctx.sendFiles([file('a'), file('b')]);
  assert.equal(p.seen.posts.length, 1);
  assert.equal(p.el('transfers-status').textContent, '');
});

test('transfers of this device are listed, the latest first', async () => {
  const p = open({ transfers: [
    transfer({ id: 1, state: 'failed', files: 3, files_done: 2, error: 'gone' }),
    transfer({ id: 2, device_id: 'b' }),
    transfer({ id: 3, direction: 'sending', bytes_done: 4 }),
  ] });
  await p.ctx.loadTransfers();
  const [running, failed, ...none] = p.rows();
  assert.equal(none.length, 0);
  assert.equal(running.text, 'To the device: x.jpg');
  assert.deepEqual([running.bar.value, running.bar.max], [4, 10]);
  running.cancel.onclick();
  assert.deepEqual(p.seen.deleted, ['/transfers/3']);
  assert.equal(failed.text, 'From the device: 3 files, failed, 2 of 3 done, gone');
  assert.ok(!failed.bar && !failed.cancel);
});

test('an answer that comes late does not undo an event', async () => {
  const p = open({ transfers: [transfer({ bytes_done: 2 })] });
  p.ctx.transferChanged(transfer({ bytes_done: 8 }));
  await p.ctx.loadTransfers();
  assert.equal(p.rows()[0].bar.value, 8);
  p.ctx.transferChanged(transfer({ bytes_done: 10, state: 'done', files_done: 1 }));
  await p.ctx.loadTransfers();
  assert.equal(p.rows()[0].text, 'From the device: x.jpg, done');
  // Also when all of it had come already.
  const all = open({ transfers: [transfer({ bytes_done: 10 })] });
  all.ctx.transferChanged(transfer({ bytes_done: 10, state: 'done', files_done: 1 }));
  await all.ctx.loadTransfers();
  assert.equal(all.rows()[0].text, 'From the device: x.jpg, done');
});

test('a late answer about an earlier file of several does not undo the end', async () => {
  const several = (fields) => transfer({ files: 2, ...fields });
  const p = open({ transfers: [several({ filename: 'first.jpg', bytes_done: 2 })] });
  p.ctx.transferChanged(several({ filename: 'second.jpg', bytes_done: 10, state: 'done', files_done: 2 }));
  await p.ctx.loadTransfers();
  assert.equal(p.rows()[0].text, 'From the device: 2 files, done');
});

test('a transfer that comes and goes while the list is loaded stays in it', async () => {
  const p = open({ transfers: () => {
    p.ctx.transferChanged(transfer({ id: 2, state: 'done', files_done: 1 }));
    return [];
  } });
  p.ctx.transferChanged(transfer({ id: 1 }));
  await p.ctx.loadTransfers();
  assert.deepEqual(p.rows().map((row) => row.text), ['From the device: x.jpg, done'], 'the first is of an earlier daemon');
});

test('a transfer that moves on keeps its cancel button', () => {
  const p = open();
  const moves = (over) => { p.ctx.transferChanged(transfer(over)); p.ctx.renderTransfers(); return p.rows(); };
  const [{ cancel }] = moves({ bytes_done: 1 });
  const [later] = moves({ bytes_done: 7 });
  assert.equal(later.cancel, cancel);
  assert.equal(later.bar.value, 7);
  const [over] = moves({ bytes_done: 10, state: 'done', files_done: 1 });
  assert.ok(!over.cancel);
  assert.equal(over.text, 'From the device: x.jpg, done');
});

test('one of unknown size has a bar without a value', async () => {
  const p = open({ transfers: [transfer({ bytes: undefined, bytes_done: 99 })] });
  await p.ctx.loadTransfers();
  assert.equal(p.rows()[0].bar.value, undefined);
});

test('a dropped folder is refused, dropped files are sent', async () => {
  const p = open();
  const drop = (isDirectory) => ({
    preventDefault() {},
    dataTransfer: {
      getData: (kind) => kind === 'text/uri-list' ? 'file:///home/a' : '',
      items: [{ kind: 'file', webkitGetAsEntry: () => ({ isDirectory }) }],
      files: isDirectory ? [] : [file('a')],
    },
  });
  p.ctx.dropFiles(drop(true));
  assert.equal(p.seen.posts.length, 0);
  assert.match(p.el('transfers-status').textContent, /folder/);
  p.ctx.dropFiles(drop(false));
  assert.equal(p.seen.posts.length, 1);
});

test('a link is sent as one, anything else as text', async () => {
  const p = open();
  const send = async (value) => { p.el('share-text').value = value; await p.ctx.sendText(); };
  for (const link of [' https://kde.org/ ', 'MAILTO:a@kde.org', 'tel:+15551234']) await send(link);
  for (const text of ['see https://kde.org', 'https://kde.org\nKDE', 'javascript:x', ' a ']) await send(text);
  const [url, text] = ['/devices/a/share/url', '/devices/a/share/text'];
  assert.deepEqual(p.seen.posts.map((post) => post.path), [url, url, url, text, text, text, text]);
  assert.equal(p.seen.posts[0].body.url, 'https://kde.org/');
  assert.equal(p.seen.posts[6].body.text, ' a ', 'as it was typed');
  assert.equal(p.el('share-text').value, '');
  await send('  ');
  assert.equal(p.seen.posts.length, 7);
});

test('a text that was not sent stays', async () => {
  const p = open({ answer: () => { throw new Error('not connected'); } });
  p.el('share-text').value = 'hello';
  await p.ctx.sendText();
  assert.equal(p.el('share-text').value, 'hello');
  assert.equal(p.el('share-text-status').textContent, 'Not sent: not connected');
});

test('what is typed while a text goes out stays', async () => {
  const p = open({ answer: () => { p.el('share-text').value = 'next'; return {}; } });
  p.el('share-text').value = 'first';
  await p.ctx.sendText();
  assert.equal(p.el('share-text').value, 'next');
});

test('dropped text waits to be sent', () => {
  const p = open();
  p.ctx.dropFiles({ preventDefault() {}, dataTransfer: { items: [], files: [], getData: () => 'https://kde.org/' } });
  assert.equal(p.el('share-text').value, 'https://kde.org/');
  assert.equal(p.seen.posts.length, 0);
});

test('a dropped link may come without any text', () => {
  const p = open();
  const getData = (type) => (type === 'text/uri-list' ? '# a comment\r\nhttps://kde.org/\r\n' : '');
  p.ctx.dropFiles({ preventDefault() {}, dataTransfer: { items: [], files: [], getData } });
  assert.equal(p.el('share-text').value, 'https://kde.org/');
});

test('a dropped link is the link, not the words on it', () => {
  const p = open();
  const getData = (type) => (type === 'text/uri-list' ? 'https://kde.org/' : 'The KDE page');
  p.ctx.dropFiles({ preventDefault() {}, dataTransfer: { items: [], files: [], getData } });
  assert.equal(p.el('share-text').value, 'https://kde.org/');
});

test('what became of a text is not said of another device', async () => {
  for (const fails of [false, true]) {
    const p = open({ answer: () => { p.ctx.currentDeviceId = 'b'; if (fails) throw new Error('no'); return {}; } });
    p.el('share-text').value = 'hello';
    p.el('share-text-status').textContent = '';
    await p.ctx.sendText();
    assert.equal(p.el('share-text-status').textContent, '');
    assert.equal(p.el('share-text').value, 'hello');
  }
});

const mounted = { data: { opened: true, mount_state: 'unmounted' } };

test('the files are one click away, each folder too', async () => {
  const p = open({ answer: () => mounted });
  await p.ctx.browseFiles();
  assert.equal(p.seen.posts[0].path, '/devices/a/sftp/browse');
  assert.deepEqual({ ...p.seen.posts[0].body }, { open: true, folder: null });
  assert.equal(p.el('sftp-status').textContent, '');
  assert.deepEqual(p.seen.refreshed, ['sftp']);

  const folders = [{ name: '<b>SD</b>', path: '/run/SD' }, { name: 'Phone', path: '/run/Phone' }];
  p.ctx.renderFiles({ mounted: true, folders });
  const rows = p.el('sftp-info').children;
  assert.deepEqual(rows.map((row) => row.children[0].textContent), ['<b>SD</b>', 'Phone']);
  rows[1].children[1].onclick();
  assert.equal(p.seen.posts[1].body.folder, 'Phone');
  p.ctx.renderFiles({ mounted: false });
  assert.equal(p.el('sftp-info').textContent, '');
});

test('why there are no files is said, for the device it is about', async () => {
  const no = () => { throw new Error('No storage locations configured'); };
  const p = open({ answer: no });
  const asked = p.ctx.browseFiles();
  assert.equal(p.el('browse-files').disabled, true);
  await asked;
  assert.equal(p.el('sftp-status').textContent, 'No storage locations configured');
  assert.equal(p.el('browse-files').disabled, false);

  const other = open({ answer: () => { other.ctx.currentDeviceId = 'b'; return no(); } });
  await other.ctx.browseFiles();
  assert.equal(other.el('sftp-status').textContent, 'Asking the device…', 'cleared with the pane');
  assert.deepEqual(other.seen.refreshed, []);

  const late = open({ answer: () => { late.ctx.currentDeviceId = 'b'; return mounted; } });
  await late.ctx.browseFiles();
  assert.deepEqual(late.seen.refreshed, [], 'another device is shown');

  const busy = open({ answer: () => {
    busy.ctx.currentDeviceId = 'b';
    busy.el('browse-files').disabled = true; // The other one is being asked.
    return mounted;
  } });
  await busy.ctx.browseFiles();
  assert.equal(busy.el('browse-files').disabled, true, 'that is not over');
});

test('files in use stay mounted, and the page says so', async () => {
  for (const mount_state of ['failed', 'mounted']) {
    const p = open({ answer: () => ({ data: { mount_state } }) });
    await p.ctx.unmountFiles();
    assert.deepEqual(p.seen.deleted, ['/devices/a/sftp/mount']);
    assert.match(p.el('sftp-status').textContent, /Still in use/);
  }
});

test('the drop area shows when files are over it', () => {
  const p = open();
  const event = { preventDefault() {} };
  p.ctx.dragFiles(event, true);
  assert.ok(p.el('share-drop').classes.has('over'));
  p.ctx.dragFiles(event, false);
  assert.ok(!p.el('share-drop').classes.has('over'));
});

test('a failed cancel says why in the transfers line, for the device it is about', async () => {
  const p = open({ transfers: [transfer({ id: 3, direction: 'sending' })], deleteAnswer: () => { throw new Error('too late'); } });
  await p.ctx.loadTransfers();
  await p.rows()[0].cancel.onclick();
  assert.equal(p.el('transfers-status').textContent, 'too late');
  assert.ok(p.el('transfers-status').classes.has('error'));
  p.el('transfers-status').textContent = '';
  p.ctx.currentDeviceId = 'b';
  await p.rows()[0].cancel.onclick();
  assert.equal(p.el('transfers-status').textContent, '');
});

test('a failed send is not told in the pane of another device', async () => {
  const p = open({ answer: () => { p.ctx.currentDeviceId = 'b'; throw new TypeError('NetworkError'); } });
  await p.ctx.sendFiles([file('a')]);
  assert.equal(p.el('transfers-status').textContent, '');
});
