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

function extractApiFunction(name, nextName) {
  const start = source.indexOf(`export async function ${name}`);
  const end = source.indexOf(`export async function ${nextName}`, start);
  assert.ok(start >= 0 && end > start, `${name} range not found`);
  return source.slice(start, end).replace(/\bexport\s+/g, '');
}

const queryApiSource = [
  extractApiFunction('getQueryCountAndSum', 'getLibraryVisibleCounts'),
  extractApiFunction('getQueryTimeLine', 'getQueryFiles'),
  extractApiFunction('getQueryFiles', 'getFilesByIds'),
  extractApiFunction('getGroupedFilePosition', 'getGroupFileIds'),
  extractApiFunction('getQueryFileIds', 'getQueryFilePosition'),
  extractApiFunction('getQueryFilePosition', 'listCollections'),
].join('\n');

function createQueryApi(invoke) {
  const errors = [];
  const api = new Function(
    'invoke',
    'console',
    `${queryApiSource}\nreturn { getQueryCountAndSum, getQueryTimeLine, getQueryFiles, getGroupedFilePosition, getQueryFileIds, getQueryFilePosition };`,
  )(invoke, { error: (...args) => errors.push(args) });
  return { ...api, errors };
}

test('query APIs forward requestId only when provided and keep legacy calls unchanged', async () => {
  const calls = [];
  const api = createQueryApi(async (command, args) => {
    calls.push({ command, args });
    return [{ id: 1 }];
  });
  const params = { sortType: 0 };
  await api.getQueryFiles(params, 0, 50, 'content-files-1');
  await api.getQueryFiles(params, 0, 50);
  await api.getQueryCountAndSum(params, 'content-count-2');
  await api.getQueryCountAndSum(params);
  await api.getQueryFileIds(params, 'content-fileIds-3');
  await api.getQueryFileIds(params);
  await api.getGroupedFilePosition(params, 7, 'content-position-4');
  await api.getGroupedFilePosition(params, 7);
  await api.getQueryTimeLine(params, 'content-timeline-5');
  await api.getQueryTimeLine(params);
  await api.getQueryFilePosition(params, 9, 'content-filePosition-6');
  await api.getQueryFilePosition(params, 9);
  assert.deepEqual(calls, [
    { command: 'get_query_files', args: { params, offset: 0, limit: 50, requestId: 'content-files-1' } },
    { command: 'get_query_files', args: { params, offset: 0, limit: 50 } },
    { command: 'get_query_count_and_sum', args: { params, requestId: 'content-count-2' } },
    { command: 'get_query_count_and_sum', args: { params } },
    { command: 'get_query_file_ids', args: { params, requestId: 'content-fileIds-3' } },
    { command: 'get_query_file_ids', args: { params } },
    { command: 'get_grouped_file_position', args: { params, fileId: 7, requestId: 'content-position-4' } },
    { command: 'get_grouped_file_position', args: { params, fileId: 7 } },
    { command: 'get_query_time_line', args: { params, requestId: 'content-timeline-5' } },
    { command: 'get_query_time_line', args: { params } },
    { command: 'get_query_file_position', args: { params, fileId: 9, requestId: 'content-filePosition-6' } },
    { command: 'get_query_file_position', args: { params, fileId: 9 } },
  ]);
});

test('query APIs return null for cancelled queries and swallow errors', async () => {
  const cancelled = createQueryApi(async () => null);
  assert.equal(await cancelled.getQueryFiles({}, 0, 50, 'content-files-1'), null);
  assert.equal(await cancelled.getQueryCountAndSum({}, 'content-count-2'), null);
  assert.equal(await cancelled.getQueryFileIds({}, 'content-fileIds-3'), null);
  assert.equal(await cancelled.getGroupedFilePosition({}, 1, 'content-position-4'), null);
  const failing = createQueryApi(async () => { throw new Error('boom'); });
  assert.equal(await failing.getQueryFiles({}, 0, 50, 'content-files-5'), null);
  assert.equal(await failing.getQueryCountAndSum({}, 'content-count-6'), null);
  assert.equal(await failing.getQueryFileIds({}, 'content-fileIds-7'), null);
  assert.equal(await failing.getGroupedFilePosition({}, 1, 'content-position-8'), undefined);
  assert.equal(failing.errors.length, 4);
});
