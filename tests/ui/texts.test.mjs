// What the page says can be said in another language.
// `node --test tests/ui/*.test.mjs`
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { tr, trIn } from './tr.mjs';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');

test('a text has the values where it names them', () => {
  assert.equal(tr('{a} of {b}', { a: '{b}', b: 2 }), '{b} of 2');
  assert.equal(tr('{a} of {toString}', {}), '{a} of {toString}');
  const german = trIn({ 'Sent to {name}': 'An {name} gesendet' });
  assert.equal(german('Sent to {name}', { name: 'x' }), 'An x gesendet');
  assert.equal(german('Other'), 'Other');
});

/// Same in every language, or not for whoever reads the page.
const SAME = new Set([
  'Enter', 'Escape', 'Bearer', 'Content-Type', 'Accept', 'Downloads', 'Rust Connect', 'KDE Connect', 'SIM',
  // The names of keys, that are sent to the device.
  'Tab', 'Backspace', 'Delete', 'Home', 'End',
  // The names of what a player can do, that are sent to the device.
  'Previous', 'Rewind', 'Stop', 'Next', 'None', 'Track', 'Playlist',
  // The names of the events, that are compared with.
  'Battery', 'Ringing', 'Notification',
  // The classes of the elements, and what a link says of itself.
  'status connected', 'status disconnected', 'badge pairreq', 'noopener noreferrer',
  'badge type', 'grow wrap-anywhere', 'muted pre-wrap', 'secondary note-btn', 'log-entry sms-thread',
  'sms-title unread', 'sms-snippet unread', 'bubble sent', 'secondary compact', 'secondary attachment',
  'secondary chip', 'line top', 'row centered', 'meta device-id', 'badge paired', 'badge connected',
  // The log is in English: it is for reports.
  'Global',
]);

const says = (text) => {
  const bare = text.replace(/&\w+;/g, ' ').trim();
  return !SAME.has(bare) && (/\p{L}{2,}[ ,]+(\$\{|\p{L})/u.test(bare) || /^[A-Z][a-z]+(…|\.{3}|:)?$/.test(bare));
};

/// The string literals of `script`, with what comes before each. Those inside
/// `${…}` count for themselves.
function* literals(script) {
  for (let i = 0; i < script.length; i += 1) {
    const two = script.slice(i, i + 2);
    if (two === '//') i = script.indexOf('\n', i);
    else if (two === '/*') i = script.indexOf('*/', i) + 1;
    else if (script[i] === '/' && /[(,=:&|!?{;]\s*$/.test(script.slice(Math.max(0, i - 20), i))) {
      let inSet = false;
      for (i += 1; script[i] !== '/' || inSet; i += 1) {
        if (script[i] === '\\') i += 1;
        else if (script[i] === '[') inSet = true;
        else if (script[i] === ']') inSet = false;
      }
    } else if ('\'"`'.includes(script[i])) {
      const [quote, start] = [script[i], i];
      let text = '';
      for (i += 1; script[i] !== quote; i += 1) {
        if (script[i] === '\\') { text += script[i + 1]; i += 1; }
        else if (quote === '`' && script.startsWith('${', i)) {
          const from = i + 2;
          i = endOf(script, from);
          yield* literals(script.slice(from, i));
          text += '${}';
        } else text += script[i];
      }
      yield { before: script.slice(Math.max(0, start - 60), start), text, isTemplate: quote === '`' };
    }
  }
}

/// Where the `}` is that ends what begins at `from`.
function endOf(script, from) {
  let depth = 0;
  for (let i = from; ; i += 1) {
    if (script[i] === '{') depth += 1;
    else if (script[i] === '}') { if (depth === 0) return i; depth -= 1; }
    else if ('\'"`'.includes(script[i])) {
      const quote = script[i];
      for (i += 1; script[i] !== quote; i += 1) {
        if (script[i] === '\\') i += 1;
        else if (quote === '`' && script.startsWith('${', i)) i = endOf(script, i + 2);
      }
    }
  }
}

test('every text the script shows goes through tr', () => {
  const script = page.slice(page.indexOf("const API_BASE"), page.lastIndexOf('</script>'));
  const missed = [];
  for (const { before, text, isTemplate } of literals(script)) {
    if (/\btr\(\s*$/.test(before) && isTemplate && text.includes('${')) missed.push(`a template cannot be looked up: ${text}`);
    // The log is for reports, which are in English.
    if (/\btr\(\s*$/.test(before) || /logEvent\([^()]*$/.test(before) || /console\.\w+\($/.test(before)) continue;
    const isHtml = /<\/?[a-z][^>]*>/.test(text);
    const shown = isHtml
      ? [...text.matchAll(/>([^<>]+)(?=<|$)|(?:title|placeholder|aria-label|alt)="([^"]*)"/g)].map((m) => m[1] ?? m[2])
      : [text];
    for (const one of shown) if (says(one)) missed.push(one.trim().replace(/\s+/g, ' '));
  }
  assert.deepEqual([...new Set(missed)], []);
});
