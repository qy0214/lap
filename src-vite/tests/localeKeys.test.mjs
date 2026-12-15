import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';

// The shipped locales are plain JSON next to the English source of truth, so a
// renamed or dropped key shows up as a silently missing label for every other
// language. English is authoritative; zh-CN and zh-TW are expected to be
// complete, the rest are ratcheted: a locale may never fall further behind the
// English key set than the baseline recorded here (shrink it when you fill keys
// in, never grow it).
const DIR = new URL('../src/locales/', import.meta.url);

function flatten(object, prefix = '', out = {}) {
  for (const [key, value] of Object.entries(object)) {
    const path = prefix ? `${prefix}.${key}` : key;
    if (value && typeof value === 'object' && !Array.isArray(value)) flatten(value, path, out);
    else out[path] = true;
  }
  return out;
}

function keysOf(locale) {
  return flatten(JSON.parse(fs.readFileSync(new URL(`${locale}.json`, DIR), 'utf8')));
}

const cache = new Map();
const keysFor = (locale) => {
  if (!cache.has(locale)) cache.set(locale, keysOf(locale));
  return cache.get(locale);
};

const english = keysFor('en');
const missing = (locale) => {
  const localized = keysFor(locale);
  return Object.keys(english).filter((key) => !(key in localized));
};

const BASELINE = {
  ar: 74, cs: 110, de: 110, es: 110, fr: 110, hu: 110, it: 110, ja: 110, ko: 110,
  nl: 110, pl: 110, pt: 110, ru: 110, tr: 124, uk: 110, vi: 110,
};

test('Chinese locales carry every English key', () => {
  assert.deepEqual(missing('zh-CN'), []);
  assert.deepEqual(missing('zh-TW'), []);
});

test('no locale falls further behind the English key set than its baseline', () => {
  for (const [locale, allowed] of Object.entries(BASELINE)) {
    const gaps = missing(locale);
    assert.ok(
      gaps.length <= allowed,
      `${locale}.json is missing ${gaps.length} keys, baseline allows ${allowed}: ${gaps.slice(0, 5).join(', ')}`,
    );
  }
});
