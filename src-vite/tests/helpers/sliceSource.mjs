/**
 * Helpers for the tests that pull one block out of a component and evaluate it.
 *
 * These tests read `.vue`/`.ts` files as text and run a slice through
 * `new Function`, which is the only way to check component-local logic without
 * mounting the whole component. That trick has three traps, all of them hit
 * while the type gates were being added:
 *
 * 1. A slice of a `<script lang="ts">` block is TypeScript, so it must be
 *    transpiled before `new Function` can parse it.
 * 2. A moved anchor used to produce `slice(-1, -1)` — an empty string that
 *    evaluates to nothing and fails far from the cause. Anchor lookups now
 *    throw with the file name and the anchor text.
 * 3. A template expression cannot carry a TS assertion: `compile()` parses it
 *    as JavaScript, so `$event.target as HTMLInputElement` breaks the render.
 *    `compileTemplate` rejects it and points at the script function instead.
 */
import { readFile } from 'node:fs/promises';
import assert from 'node:assert/strict';
import { compile } from 'vue';
import ts from 'typescript';

/**
 * Read a source file with LF line endings.
 *
 * Every anchor below is written against the LF form, and a Windows checkout
 * with `core.autocrlf` set would otherwise shift them.
 */
export async function readSource(url) {
  return (await readFile(url, 'utf8')).replace(/\r\n/g, '\n');
}

/**
 * Slice `source` between two anchors.
 *
 * `endAnchor` is optional (slice to the end of the file). The result is
 * transpiled for eval unless `transpile: false`, which is what callers that
 * embed the slice in a larger transpiled block need.
 */
export function sliceBetween(source, startAnchor, endAnchor, { file = 'source', transpile = true } = {}) {
  const start = source.indexOf(startAnchor);
  assert.ok(start >= 0, `${file}: start anchor not found: ${JSON.stringify(startAnchor)}`);
  let end = source.length;
  if (endAnchor !== undefined) {
    end = source.indexOf(endAnchor, start + startAnchor.length);
    assert.ok(end > start, `${file}: end anchor not found after the start anchor: ${JSON.stringify(endAnchor)}`);
  }
  const slice = source.slice(start, end);
  return transpile ? ts.transpile(slice, { target: ts.ScriptTarget.ES2022 }) : slice;
}

/** Template expressions that carry a value: `{{ … }}`, `:prop` / `@event` / `v-*` / `#slot`. */
function templateExpressions(template) {
  const expressions = [];
  for (const match of template.matchAll(/\{\{([\s\S]*?)\}\}/g)) expressions.push(match[1]);
  for (const match of template.matchAll(/(?:\s(?:[@:#]|v-)[\w:.-]*)="([^"]*)"/g)) expressions.push(match[1]);
  return expressions;
}

/**
 * Compile a Vue template for `createSSRApp`, refusing TS assertions first.
 *
 * The cast belongs in the script (`onMetadataInput(event) { … }`), where
 * `vue-tsc` can check it; in a template it throws `compile()` off and the test
 * dies with a syntax error that says nothing about the cause.
 */
export function compileTemplate(template, { file = 'template' } = {}) {
  for (const expression of templateExpressions(template)) {
    const cast = expression.match(/\bas\s+[A-Za-z_$][\w$]*(\[\])?/);
    assert.equal(
      cast,
      null,
      `${file}: template expressions cannot use TS assertions (${JSON.stringify(cast?.[0])}); ` +
        `move the cast into a script function — ${expression.trim().slice(0, 120)}`,
    );
  }
  return compile(template);
}
