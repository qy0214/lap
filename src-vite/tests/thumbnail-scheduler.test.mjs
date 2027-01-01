import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import ts from 'typescript';
import { createThumbnailScheduler } from '../src/common/thumbnailScheduler.js';

const tick = () => new Promise(resolve => setImmediate(resolve));
function backend() {
  const calls = [];
  let active = 0;
  let maxActive = 0;
  const load = payloads => new Promise((resolve, reject) => {
    active++;
    maxActive = Math.max(maxActive, active);
    calls.push({ payloads, finish(result = payloads.map(p => p.id)) { active--; resolve(result); },
      fail() { active--; reject(new Error('read failed')); } });
  });
  return { calls, load, get maxActive() { return maxActive; } };
}

test('overlapping requests share batches and one global concurrency cap', async () => {
  const io = backend();
  const scheduler = createThumbnailScheduler({ loadBatch: io.load, priority: () => 0 });
  const first = Array.from({ length: 40 }, (_, id) => scheduler.request(String(id), 'size-512', { id }));
  const duplicate = scheduler.request('0', 'size-512', { id: 0 });
  assert.equal(duplicate, first[0]);
  await tick();
  assert.equal(io.calls.length, 4);
  assert.ok(io.calls.every(call => call.payloads.length <= 4));
  for (let index = 0; index < 10; index++) {
    io.calls[index].finish();
    await tick();
  }
  assert.equal(io.maxActive, 4);
  assert.equal(io.calls.flatMap(call => call.payloads).length, 40);
  assert.deepEqual(await Promise.all(first), Array.from({ length: 40 }, (_, id) => id));
});

test('a new viewport discards queued old work and promotes visible items over prefetch', async () => {
  const io = backend();
  const retained = new Set([0, 1, 2, 3]);
  let visible = 0;
  const scheduler = createThumbnailScheduler({ loadBatch: io.load, concurrency: 1, batchSize: 1,
    priority: p => retained.has(p.id) ? p.id === visible ? 0 : 1 : null });
  const running = scheduler.request('0', 'same', { id: 0 });
  await tick();
  const old = scheduler.request('1', 'same', { id: 1 });
  const prefetch = scheduler.request('2', 'same', { id: 2 });
  const next = scheduler.request('3', 'same', { id: 3 });
  retained.delete(1);
  visible = 3;
  scheduler.refresh();
  assert.equal(await old, undefined);
  io.calls[0].finish();
  await tick();
  assert.equal(io.calls[1].payloads[0].id, 3);
  io.calls[1].finish();
  await tick();
  assert.equal(io.calls[2].payloads[0].id, 2);
  io.calls[2].finish();
  await Promise.all([running, prefetch, next]);
});

for (const explicitFirst of [false, true]) {
  test(`equal-priority explicit demand survives scrolling (${explicitFirst ? 'explicit' : 'grid'} first)`, async () => {
    const io = backend();
    let visible = true;
    const scheduler = createThumbnailScheduler({ loadBatch: io.load, concurrency: 1, batchSize: 1,
      priority: payload => !payload.viewportBound || visible ? 0 : null });
    const blocker = scheduler.request('blocker', 'same', { id: 0, viewportBound: false });
    await tick();
    const demands = [
      { id: 1, viewportBound: explicitFirst ? false : true },
      { id: 1, viewportBound: explicitFirst ? true : false },
    ];
    const first = scheduler.request('selected', 'same', demands[0]);
    const second = scheduler.request('selected', 'same', demands[1]);
    assert.equal(first, second);
    visible = false;
    scheduler.refresh();
    io.calls[0].finish();
    await tick();
    assert.equal(io.calls[1].payloads[0].viewportBound, false);
    io.calls[1].finish();
    assert.deepEqual(await Promise.all([blocker, first, second]), [0, 1, 1]);
    assert.equal(io.calls.length, 2);
  });
}

test('context invalidation between slot reservation and dispatch skips IPC and releases the slot', async () => {
  const io = backend();
  let context = 'old';
  const scheduler = createThumbnailScheduler({ loadBatch: io.load, concurrency: 1,
    priority: payload => payload.context === context ? 0 : null });
  const old = scheduler.request('old:1', 'old', { id: 1, context: 'old' });
  queueMicrotask(() => { context = 'new'; scheduler.refresh(); });
  assert.equal(await old, undefined);
  await tick();
  assert.equal(io.calls.length, 0);
  const next = scheduler.request('new:1', 'new', { id: 1, context: 'new' });
  await tick();
  io.calls[0].finish();
  assert.equal(await next, 1);
});

test('dispatch filters invalidated batch items without shifting result mapping', async () => {
  const io = backend();
  const valid = new Set([1, 2]);
  const scheduler = createThumbnailScheduler({ loadBatch: io.load, concurrency: 1,
    priority: payload => valid.has(payload.id) ? 0 : null });
  const first = scheduler.request('1', 'same', { id: 1 });
  const second = scheduler.request('2', 'same', { id: 2 });
  queueMicrotask(() => { valid.delete(1); scheduler.refresh(); });
  await tick();
  assert.deepEqual(io.calls[0].payloads.map(payload => payload.id), [2]);
  io.calls[0].finish();
  assert.deepEqual(await Promise.all([first, second]), [undefined, 2]);
});

test('disposing after reservation but before dispatch never sends IPC', async () => {
  const io = backend();
  const scheduler = createThumbnailScheduler({ loadBatch: io.load, priority: () => 0 });
  const pending = scheduler.request('1', 'same', { id: 1 });
  queueMicrotask(() => scheduler.dispose());
  assert.equal(await pending, undefined);
  await tick();
  assert.equal(io.calls.length, 0);
});

test('synchronous dispatch failure rejects callers and permits retry', async () => {
  let fail = true;
  const scheduler = createThumbnailScheduler({ priority: () => 0, concurrency: 1,
    loadBatch: payloads => { if (fail) throw new Error('dispatch failed'); return payloads.map(p => p.id); } });
  await assert.rejects(scheduler.request('1', 'same', { id: 1 }), /dispatch failed/);
  fail = false;
  assert.equal(await scheduler.request('1', 'same', { id: 1 }), 1);
});

test('batches keep different size/library policies separate and failures can retry', async () => {
  const io = backend();
  const scheduler = createThumbnailScheduler({ loadBatch: io.load, priority: () => 0, concurrency: 1 });
  const first = scheduler.request('old:1', 'old', { id: 1 });
  const rejected = assert.rejects(first, /read failed/);
  const other = scheduler.request('new:1', 'new', { id: 1 });
  await tick();
  assert.equal(io.calls[0].payloads.length, 1);
  io.calls[0].fail();
  await rejected;
  await tick();
  io.calls[1].finish();
  await other;
  const retry = scheduler.request('old:1', 'old', { id: 1 });
  await tick();
  io.calls[2].finish();
  assert.equal(await retry, 1);
});

test('disposing drops queued work while allowing running requests to finish', async () => {
  const io = backend();
  const scheduler = createThumbnailScheduler({ loadBatch: io.load, priority: () => 0, concurrency: 1, batchSize: 1 });
  const running = scheduler.request('0', 'same', { id: 0 });
  const queued = scheduler.request('1', 'same', { id: 1 });
  await tick();
  scheduler.dispose();
  assert.equal(await queued, undefined);
  assert.equal(await scheduler.request('2', 'same', { id: 2 }), undefined);
  io.calls[0].finish();
  assert.equal(await running, 0);
  await tick();
  assert.equal(io.calls.length, 1);
});

// Exercise the actual Content.vue adapter with delayed IPC, including grouped rows.
const source = await readFile(new URL('../src/components/Content.vue', import.meta.url), 'utf8');
const apiSource = await readFile(new URL('../src/common/api.js', import.meta.url), 'utf8');
const batchApiSource = apiSource.slice(apiSource.indexOf('export async function getFileThumbs('),
  apiSource.indexOf('// get file info', apiSource.indexOf('export async function getFileThumbs(')))
  .replace('export ', '');
const batchApi = invoke => new Function('invoke', 'getRawDisplayOptions',
  batchApiSource + '; return getFileThumbs;')(invoke, () => ({}));

test('production batch API propagates IPC errors and rejects malformed responses', async () => {
  const failure = new Error('Error while fetching offline thumbnail');
  await assert.rejects(batchApi(async () => { throw failure; })([{ fileId: 1 }], 512), error => error === failure);
  for (const response of [[], [null, null], undefined]) {
    await assert.rejects(batchApi(async () => response)([{ fileId: 1 }], 512), /Invalid thumbnail batch response/);
  }
  assert.deepEqual(await batchApi(async () => [null])([{ fileId: 1 }], 512), [null]);
  let args;
  await batchApi(async (command, payload) => { args = payload; return [null]; })([{ fileId: 1 }], 512, true);
  assert.deepEqual(args, { files: [{ fileId: 1 }], thumbnailSize: 512,
    rawDisplayOptions: {}, forceRegenerate: true });
});


const adapter = ts.transpile(source.slice(source.indexOf('// Track current thumbnail request'),
  source.indexOf('// Open the image viewer window')), { target: ts.ScriptTarget.ES2022 });
function gridFixture(grouped = false) {
  const files = Array.from({ length: 300 }, (_, id) => ({ id: id + 1, file_path: `${id}.jpg`, modified_at: 1 }));
  const rows = { value: grouped ? files.flatMap((file, index) => [
    ...(index % 10 === 0 ? [{ type: 'group', id: `group-${index}` }] : []),
    { type: 'item', file, file_index: index },
  ]) : files };
  const range = { start: 0, end: 3 };
  let dispose;
  const library = { _libraryId: 'test' };
  const api = new Function('config', 'gridRows', 'visibleItemCount', 'lastVisibleRange', 'isItemRow',
    'isRealFileItem', 'onBeforeUnmount', 'getThumbUrl', 'thumbnailPlaceholder', 'libConfig', 'fileList', 'makeReactiveListItem',
    adapter + '; return { getFileListThumb, invalidateThumbnailRequests, refreshThumbnailViewport, invalidateRawThumbnailPolicy, preserveLoadedThumbnails };')(
    { settings: { thumbnailSize: 512 } }, rows, { value: 4 }, range, row => row?.type === 'item',
    file => file && !file.isPlaceholder && typeof file.id === 'number', callback => { dispose = callback; },
    (id, bustCache, size, version) => !id || id <= 0 ? '' : `thumb://localhost/${library._libraryId}/${id}?size=${size}`
      + (version ? `&v=${version}` : '') + (bustCache ? '&t=1' : ''),
    'placeholder', library, { value: files }, item => item);
  return { ...api, files, rows, range, library, dispose: () => dispose() };
}

test('Content grid assigns thumbnail protocol URLs without IPC data URLs', async () => {
  const grid = gridFixture();
  await grid.getFileListThumb(grid.files.slice(0, 4));
  for (const file of grid.files.slice(0, 4)) {
    assert.equal(file.thumbnail, `thumb://localhost/test/${file.id}?size=512&v=1`);
    assert.equal(file.rawThumbnailStale, false);
  }
  grid.dispose();
});

test('viewport-bound loads skip offscreen files until the viewport reaches them', async () => {
  const grid = gridFixture();
  const outside = grid.files[250];
  await grid.getFileListThumb([outside]);
  assert.equal(outside.thumbnail, undefined);
  await grid.getFileListThumb([outside], { viewportBound: false });
  assert.match(outside.thumbnail, /\/251\?size=512/);
  grid.dispose();
});

test('cache-busting refreshes rebuild the URL with the new file version', async () => {
  const grid = gridFixture();
  const file = grid.files[0];
  await grid.getFileListThumb([file]);
  const initial = file.thumbnail;
  file.modified_at = 2;
  await grid.getFileListThumb([file]);
  assert.equal(file.thumbnail, initial, 'already checked files are not reassigned');
  await grid.getFileListThumb([file], { bustCache: true });
  assert.match(file.thumbnail, /\/1\?size=512&v=2&t=1$/);
  grid.dispose();
});

test('leaving and re-entering the viewport re-checks loaded files once', async () => {
  const grid = gridFixture();
  const file = grid.files[0];
  file.thumbnail = 'old-thumbnail';
  await grid.getFileListThumb([file]);
  assert.equal(file.thumbnail, `thumb://localhost/test/1?size=512&v=1`);
  grid.range.start = 200; grid.range.end = 204;
  grid.refreshThumbnailViewport();
  grid.range.start = 0; grid.range.end = 3;
  grid.refreshThumbnailViewport();
  file.thumbnail = 'old-again';
  await grid.getFileListThumb([file]);
  assert.equal(file.thumbnail, `thumb://localhost/test/1?size=512&v=1`);
  grid.dispose();
});

test('RAW policy changes request one repair URL per file and library, including after row replacement', async () => {
  const grid = gridFixture();
  grid.invalidateRawThumbnailPolicy();
  const seen = [];
  for (const [id, library] of [[1001, 'test'], [1002, 'test'], [1001, 'test'], [1001, 'another-library']]) {
    grid.invalidateThumbnailRequests(); // Album navigation does not lose the policy revision.
    grid.library._libraryId = library;
    const file = { id, file_type: 3, file_path: '/another-album/photo.raw', modified_at: 1 };
    grid.files[0] = file;
    await grid.getFileListThumb([file]);
    seen.push(file.thumbnail);
  }
  assert.match(seen[0], /\/test\/1001\?.*repair=true$/);
  assert.match(seen[1], /\/test\/1002\?.*repair=true$/);
  assert.match(seen[2], /^thumb:\/\/localhost\/test\/1001\?size=512&v=1$/);
  assert.match(seen[3], /another-library\/1001\?.*repair=true$/);
  grid.dispose();
});

test('thumbnail decoding failures request one repair for protocol and base64 cache sources', async () => {
  const source = await readFile(new URL('../src/components/Thumbnail.vue', import.meta.url), 'utf8');
  const start = source.indexOf('function retryThumbnail()');
  const end = source.indexOf('// Robust ResizeObserver', start);
  assert.ok(start >= 0 && end > start);
  for (const src of ['thumb://localhost/lib/1', 'data:image/jpeg;base64,broken']) {
    const calls = [];
    const thumbnailSrc = { value: src };
    const build = new Function('thumbnailSrc', 'getThumbUrl', 'props', 'config', 'isThumbnailLoaded',
      `let thumbnailRetryCount = 0; ${source.slice(start, end)}; return retryThumbnail;`);
    const retry = build(thumbnailSrc, (...args) => { calls.push(args); return 'thumb://localhost/lib/1?t=123'; },
      { file: { id: 1, modified_at: 2 } }, { settings: { thumbnailSize: 512 } }, { value: true });
    retry(); retry();
    assert.equal(calls.length, 1);
    assert.match(thumbnailSrc.value, /repair=true/);
  }
});

test('thumbnail-only repair clears frontend caches without fetching file info or reloading the original', async () => {
  const anchor = source.indexOf("unlistenThumbnailReady = await listen('thumbnail_ready'");
  const start = source.indexOf('async (event:', anchor);
  const end = source.indexOf('\n  });', start);
  assert.ok(anchor >= 0 && start > anchor && end > start);
  const callback = ts.transpile(`const handler = ${source.slice(start, end + 4)}; return handler;`,
    { target: ts.ScriptTarget.ES2022 });
  const file = { id: 1, file_path: '/original.jpg', thumbnail: 'corrupt', size: 12 };
  const cleared = [];
  const loaded = [];
  const revision = { value: 3 };
  const deps = {
    libConfig: { _libraryId: 'library' }, config: { settings: { thumbnailSize: 512 } },
    fileList: { value: [file] }, selectedItemIndex: { value: 0 },
    totalFileSize: { value: 12 }, fileInfoRevision: revision,
    clearCachedThumbnailDataUrl: (...args) => cleared.push(args),
    getFileListThumb: (...args) => loaded.push(args),
    getFileInfo: () => { throw new Error('Thumbnail repair must not fetch file info'); },
    nextTick: () => { throw new Error('Thumbnail repair must not reload the original'); },
    fileListIndexDirty: true,
    rebuildFileListIndexes: () => {},
    fileListIndexById: new Map([[1, 0]]),
    companionPrimaryByVideoId: new Map(),
  };
  const handler = new Function(...Object.keys(deps), callback)(...Object.values(deps));
  await handler({ payload: { library_id: 'library', file_ids: [1], invalidate: true, metadata_changed: false } });
  assert.deepEqual(cleared, [[1, 512]]);
  assert.equal(loaded.length, 1);
  assert.equal(loaded[0][0][0], file);
  assert.deepEqual(loaded[0][1], { bustCache: true });
  assert.equal(file.rawThumbnailStale, true);
  assert.equal(file.file_path, '/original.jpg');
  assert.equal(revision.value, 3);
  assert.equal(deps.totalFileSize.value, 12);
});

test('preserveLoadedThumbnails keeps protocol URLs across row replacement', () => {
  const grid = gridFixture();
  grid.files[0].thumbnail = 'thumb://localhost/test/1?size=512&v=1';
  const [kept, fresh] = grid.preserveLoadedThumbnails([
    { id: 1, file_path: '0.jpg' },
    { id: 2, file_path: '1.jpg' },
  ]);
  assert.equal(kept.thumbnail, 'thumb://localhost/test/1?size=512&v=1');
  assert.equal(fresh.thumbnail, undefined);
  grid.dispose();
});

test('grouped rows resolve the viewport priority from the item file', async () => {
  const grid = gridFixture(true);
  const targetIndex = grid.rows.value.findIndex(row => row.file?.id === 201);
  grid.range.start = targetIndex;
  grid.range.end = targetIndex;
  grid.refreshThumbnailViewport();
  await grid.getFileListThumb([grid.files[200]]);
  assert.match(grid.files[200].thumbnail, /\/201\?/);
  await grid.getFileListThumb([grid.files[1]]);
  assert.equal(grid.files[1].thumbnail, undefined);
  grid.dispose();
});

test('explicit offscreen loads assign URLs without widening the viewport', async () => {
  const grid = gridFixture();
  const file = grid.files[299];
  await grid.getFileListThumb([file], { viewportBound: false });
  assert.match(file.thumbnail, /\/300\?size=512&v=1$/);
  grid.dispose();
});

test('rawThumbnailStale forces a fresh URL assignment after a checked load', async () => {
  const grid = gridFixture();
  const file = grid.files[0];
  await grid.getFileListThumb([file]);
  file.thumbnail = 'stale-old';
  file.rawThumbnailStale = true;
  await grid.getFileListThumb([file]);
  assert.equal(file.thumbnail, 'thumb://localhost/test/1?size=512&v=1');
  assert.equal(file.rawThumbnailStale, false);
  grid.dispose();
});

test('invalid ids fall back to the placeholder instead of a broken protocol URL', async () => {
  const grid = gridFixture();
  const file = { id: 0, file_path: 'invalid.jpg', modified_at: 1 };
  await grid.getFileListThumb([file], { viewportBound: false });
  assert.equal(file.thumbnail, 'placeholder');
  grid.dispose();
});
