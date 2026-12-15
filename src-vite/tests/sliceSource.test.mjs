import test from 'node:test';
import assert from 'node:assert/strict';
import { compileTemplate, readSource, sliceBetween } from './helpers/sliceSource.mjs';

test('a slice of a TypeScript block is transpiled so it can be evaluated', () => {
  const source = [
    'const before = 1;',
    '// BLOCK_BEGIN',
    'const typed: number = 1 + 1;',
    '// BLOCK_END',
    'const after = 2;',
  ].join('\n');
  const code = sliceBetween(source, '// BLOCK_BEGIN', '// BLOCK_END', { file: 'Example.vue' });
  assert.doesNotMatch(code, /: number/);
  assert.equal(new Function(`${code}; return typed;`)(), 2);
});

test('a missing anchor names the file and the anchor instead of slicing an empty string', () => {
  const source = 'const present = 1;';
  assert.throws(
    () => sliceBetween(source, 'const absent =', undefined, { file: 'Moved.vue' }),
    /Moved\.vue: start anchor not found: "const absent ="/,
  );
  assert.throws(
    () => sliceBetween(source, 'const present = 1;', 'const alsoAbsent =', { file: 'Moved.vue' }),
    /Moved\.vue: end anchor not found after the start anchor: "const alsoAbsent ="/,
  );
});

test('template compilation refuses TS assertions and points at the script function', () => {
  assert.throws(
    () => compileTemplate('<input @input="onMetadataInput($event.target as HTMLInputElement)">', { file: 'FileInfo.vue' }),
    /FileInfo\.vue: template expressions cannot use TS assertions \("as HTMLInputElement"\)/,
  );
  assert.throws(
    () => compileTemplate('<div>{{ value as string }}</div>', { file: 'FileInfo.vue' }),
    /template expressions cannot use TS assertions/,
  );
  // A cast-free template compiles, and plain text mentioning "as" is not an assertion.
  assert.doesNotThrow(() => compileTemplate("<div>{{ formatAs('x') }}</div>"));
  assert.doesNotThrow(() => compileTemplate('<input @input="onMetadataInput($event)">'));
});

test('reading a source file normalises CRLF so the anchors stay put', async () => {
  const source = await readSource(new URL('../src/components/FileInfo.vue', import.meta.url));
  assert.doesNotMatch(source, /\r\n/);
});
