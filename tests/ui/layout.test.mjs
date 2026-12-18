// Where the sidebar's sections sit on a narrow screen: moved in the
// document, so the keyboard goes through them in the order they are seen.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { world, pageText } from './world.mjs';

function layout() {
  const w = world();
  const el = (id) => w.doc.getElementById(id);
  const tree = w.node();
  const sidebar = w.node({ className: 'sidebar' });
  const main = w.node({ className: 'main' });
  const more = el('sidebar-more');
  const list = el('device-list');
  // As the DOM does: an element is in one place, after() puts it next.
  const detach = (node) => { if (node.parent) node.parent.children = node.parent.children.filter((c) => c !== node); };
  for (const node of [sidebar, main, more, list]) {
    node.after = (other) => { detach(other); const at = node.parent.children.indexOf(node); node.parent.children.splice(at + 1, 0, other); other.parent = node.parent; };
  }
  const append = sidebar.append.bind(sidebar);
  sidebar.append = (...c) => { c.forEach(detach); append(...c); };
  tree.append(sidebar, main);
  sidebar.append(list, more);
  w.doc.querySelector = (selector) => ({ '.layout > .main': main, '.layout > .sidebar': sidebar }[selector] ?? null);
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
  // Moving a node takes the focus away from it.
  const after = l.main.after;
  l.main.after = (other) => { l.doc.activeElement = l.doc.body; after(other); };
  field.focus = function () { l.doc.activeElement = this; };
  l.ctx.placeSidebarMore(true);
  assert.equal(l.doc.activeElement, field);
});

test('the page places them on load and whenever the width crosses 800px', () => {
  assert.match(pageText, /const narrow = matchMedia\('\(max-width: 800px\)'\);\s*placeSidebarMore\(narrow\.matches\);\s*narrow\.addEventListener\('change', \(e\) => placeSidebarMore\(e\.matches\)\);/);
});
