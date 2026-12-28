import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';

// The shipped locales are plain JSON next to the English source of truth, so a
// renamed or dropped key shows up as a silently missing label for every other
// language. English is authoritative and every locale must carry every English
// key: the ratchet below is fully wound (0 for all of them), so a locale that
// falls behind fails this gate immediately (shrink it when you fill keys in,
// never grow it).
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
  ar: 0, cs: 0, de: 0, es: 0, fr: 0, hu: 0, it: 0, ja: 0, ko: 0,
  nl: 0, pl: 0, pt: 0, ru: 0, tr: 0, uk: 0, vi: 0,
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

function messageStrings(node, path, out) {
  if (typeof node === 'string') {
    out.push([path, node]);
  } else if (node && typeof node === 'object') {
    for (const [key, value] of Object.entries(node)) {
      messageStrings(value, path ? `${path}.${key}` : key, out);
    }
  }
  return out;
}

test('locale messages escape literal @ (vue-i18n linked-message syntax)', () => {
  for (const file of fs.readdirSync(DIR).filter((name) => name.endsWith('.json'))) {
    const data = JSON.parse(fs.readFileSync(new URL(file, DIR), 'utf8'));
    for (const [path, message] of messageStrings(data, '', [])) {
      // A bare `@` starts a vue-i18n linked message and makes the whole
      // template fail to compile at render time; literal ones use `{'@'}`.
      const stripped = message.replaceAll("{'@'}", '');
      assert.ok(!stripped.includes('@'), `${file} ${path} has an unescaped @: ${message}`);
    }
  }
});
