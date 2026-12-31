import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const source = readFileSync(new URL('../src/common/api.js', import.meta.url), 'utf8');
const start = source.indexOf('export async function getGroupedQueryRows');
const end = source.indexOf('export async function getGroupedFilePosition', start);
const groupedApiSource = source.slice(start, end).replace(/\bexport\s+/g, '');

function createApi(invoke) {
  const errors = [];
  const api = new Function(
    'invoke',
    'console',
    'libConfig',
    `${groupedApiSource}\nreturn { getGroupedQueryRows, cancelQuery };`,
  )(invoke, { error: (...args) => errors.push(args) }, { _libraryId: 'lib-a' });
  return { ...api, errors };
}

test('getGroupedQueryRows forwards params, offset, limit and requestId', async () => {
  const calls = [];
  const api = createApi(async (command, args) => {
    calls.push({ command, args });
    return { total_row_count: 1, rows: [] };
  });
  const params = { groupBy: 1, folderSort: 0 };
  const result = await api.getGroupedQueryRows(params, 10, 20, 'req-1');
  assert.deepEqual(result, { total_row_count: 1, rows: [] });
  assert.deepEqual(calls, [{
    command: 'get_grouped_query_rows',
    args: { params, offset: 10, limit: 20, requestId: 'req-1' },
  }]);
});

test('getGroupedQueryRows keeps requestId optional and returns null for cancelled queries', async () => {
  const calls = [];
  const api = createApi(async (command, args) => {
    calls.push({ command, args });
    return null;
  });
  const result = await api.getGroupedQueryRows({ groupBy: 1 }, 0, 50);
  assert.equal(result, null);
  assert.equal(calls[0].args.requestId, null);
});

test('cancelQuery invokes the backend cancel command with the requestId', async () => {
  const calls = [];
  const api = createApi(async (command, args) => {
    calls.push({ command, args });
  });
  await api.cancelQuery('req-9');
  await api.cancelQuery('');
  assert.deepEqual(calls, [{ command: 'cancel_query', args: { requestId: 'req-9' } }]);
});

test('cancelQuery and grouped query errors are swallowed and logged', async () => {
  const api = createApi(async () => { throw new Error('boom'); });
  assert.equal(await api.getGroupedQueryRows({ groupBy: 1 }, 0, 10, 'req-2'), null);
  await api.cancelQuery('req-2');
  assert.equal(api.errors.length, 2);
});
