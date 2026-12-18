// `tr` of the page, for the tests that run a part of it.
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const page = readFileSync(new URL('../../src/api/ui/index.html', import.meta.url), 'utf8');
const start = page.indexOf('function tr(');
const source = page.slice(start, page.indexOf('\n        }\n', start) + 11);

/// With `texts` as the translations.
export const trIn = (texts) => vm.runInNewContext(`(${source})`, { TEXTS: texts });

/// In English.
export const tr = trIn({});

/// The status-line helper of the page, to run in the context of a test.
const sayStart = page.indexOf('function sayOn(');
const sayIn = page.indexOf('function sayIn(');
export const sayInSource = page.slice(sayStart, page.indexOf('\n        }\n', sayIn) + 11);
