// Where the sidebar's sections sit on a narrow screen: moved in the
// document, so the keyboard goes through them in the order they are seen.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import vm from 'node:vm';
import { world, pageText } from './world.mjs';

function layout() {
  const w = world();
  const el = (id) => w.doc.getElementById(id);
  const tree = w.node();
  const sidebar = w.node({ className: 'sidebar' });
  const main = w.node({ className: 'main' });
  const more = el('sidebar-more');
  const list = el('device-list');
  tree.append(sidebar, main);
  sidebar.append(list, more);
  w.doc.querySelector = (selector) => ({ '.layout': tree, '.layout > .main': main, '.layout > .sidebar': sidebar }[selector] ?? null);
  w.run('placeSidebarMore');
  return { ...w, tree, sidebar, main, more, list };
}

test('on a narrow screen the sidebar\'s sections come after the device pane, and go back when it is wide', () => {
  const l = layout();
  l.ctx.placeSidebarMore(true);
  assert.deepEqual(l.tree.children, [l.sidebar, l.main, l.more]);
  assert.deepEqual(l.sidebar.children, [l.list]);
  l.ctx.placeSidebarMore(false);
  assert.deepEqual(l.tree.children, [l.sidebar, l.main]);
  assert.deepEqual(l.sidebar.children, [l.list, l.more]);
});

test('a field in a moved section keeps the keyboard', () => {
  const l = layout();
  const field = l.node();
  l.more.append(field);
  field.focus();
  l.ctx.placeSidebarMore(true);
  assert.deepEqual(l.tree.children, [l.sidebar, l.main, l.more]);
  assert.equal(l.doc.activeElement, field);
});

test('sections already where they belong are left alone, focus and all', () => {
  for (const narrow of [true, false]) {
    const l = layout();
    l.ctx.placeSidebarMore(narrow);
    const field = l.node();
    l.more.append(field);
    field.focus();
    const moves = [];
    for (const parent of [l.tree, l.sidebar]) {
      for (const verb of ['append', 'prepend']) { const was = parent[verb]; parent[verb] = (...c) => { moves.push(verb); was.call(parent, ...c); }; }
    }
    const after = l.main.after;
    l.main.after = (...c) => { moves.push('after'); after.call(l.main, ...c); };
    field.focus = () => moves.push('focus');
    l.ctx.placeSidebarMore(narrow);
    assert.deepEqual(moves, [], narrow ? 'narrow' : 'wide');
    assert.equal(l.doc.activeElement, field);
  }
});

test('the page places them on load and whenever the width crosses 800px', () => {
  // The lines of the page's start that watch the width.
  const from = pageText.indexOf("const narrow = matchMedia('(max-width: 800px)');");
  const to = pageText.indexOf('\n', pageText.indexOf("narrow.addEventListener('change'", from));
  assert.ok(from >= 0 && to > from);
  for (const wide of [true, false]) {
    const l = layout();
    const width = { matches: !wide, listeners: [], addEventListener(type, fn) { if (type === 'change') this.listeners.push(fn); } };
    l.ctx.matchMedia = (query) => { assert.equal(query, '(max-width: 800px)'); return width; };
    vm.runInContext(`{ ${pageText.slice(from, to)} }`, l.ctx);
    const after = wide ? [l.sidebar, l.main] : [l.sidebar, l.main, l.more];
    assert.deepEqual(l.tree.children, after, 'placed on load');
    for (const fn of width.listeners) fn({ matches: wide });
    const crossed = wide ? [l.sidebar, l.main, l.more] : [l.sidebar, l.main];
    assert.deepEqual(l.tree.children, crossed, 'placed again when the width crosses');
  }
});
