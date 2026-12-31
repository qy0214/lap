import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  CoalescedRefresh,
  CoalescedUpdater,
  ContentQueryActivation,
  ContentQueryCoordinator,
  GroupedQueryCoordinator,
  folderViewQueryParams,
  hasFolderSyncChanges,
  isContentQueryReady,
  queryFingerprint,
} from '../src/common/queryOrchestrator.js';

const tick = () => new Promise(resolve => setImmediate(resolve));
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

test('queryFingerprint is stable and ignores randomSeed', () => {
  const a = queryFingerprint({ groupBy: 1, sortType: 0, randomSeed: 11, filter: { b: 2, a: 1 } });
  const b = queryFingerprint({ filter: { a: 1, b: 2 }, sortType: 0, groupBy: 1, randomSeed: 99 });
  assert.equal(a, b);
  assert.notEqual(a, queryFingerprint({ groupBy: 1, sortType: 1, filter: { a: 1, b: 2 } }));
});

test('GroupedQueryCoordinator shares an in-flight request for the same fingerprint', async () => {
  const calls = [];
  const blockers = [];
  const coordinator = new GroupedQueryCoordinator({
    fetchGroupedRows: (params, offset, limit, requestId) => {
      calls.push({ params, offset, limit, requestId });
      const blocker = deferred();
      blockers.push(blocker);
      return blocker.promise;
    },
    cancelQuery: () => {},
  });
  const params = { groupBy: 1, searchFolder: '/photos/A' };
  const first = coordinator.request(params, 0, 50);
  const second = coordinator.request({ ...params, randomSeed: 77 }, 0, 50);
  assert.equal(first, second);
  assert.equal(calls.length, 1);
  blockers[0].resolve({ rows: [1] });
  assert.deepEqual(await first, { rows: [1] });
  assert.deepEqual(calls[0].requestId, 'grouped-1');
});

test('GroupedQueryCoordinator cancels the previous fingerprint and drops stale results', async () => {
  const calls = [];
  const blockers = [];
  const events = [];
  const coordinator = new GroupedQueryCoordinator({
    fetchGroupedRows: (params, offset, limit, requestId) => {
      events.push(`fetch:${requestId}`);
      calls.push({ params, offset, limit, requestId });
      const blocker = deferred();
      blockers.push(blocker);
      return blocker.promise;
    },
    cancelQuery: (requestId) => { events.push(`cancel:${requestId}`); },
  });
  const oldRequest = coordinator.request({ groupBy: 1, searchFolder: '/old' }, 0, 50);
  const newRequest = coordinator.request({ groupBy: 1, searchFolder: '/new' }, 0, 50);
  assert.deepEqual(events, ['fetch:grouped-1', 'cancel:grouped-1', 'fetch:grouped-2']);
  blockers[1].resolve({ rows: ['new'] });
  assert.deepEqual(await newRequest, { rows: ['new'] });
  blockers[0].resolve({ rows: ['old'] });
  assert.equal(await oldRequest, null);
});

test('GroupedQueryCoordinator allows concurrent slices of the same query', async () => {
  const calls = [];
  const blockers = [];
  const cancelled = [];
  const coordinator = new GroupedQueryCoordinator({
    fetchGroupedRows: (params, offset, limit, requestId) => {
      calls.push({ offset, limit, requestId });
      const blocker = deferred();
      blockers.push(blocker);
      return blocker.promise;
    },
    cancelQuery: (id) => cancelled.push(id),
  });
  const first = coordinator.request({ groupBy: 1 }, 0, 50);
  const second = coordinator.request({ groupBy: 1 }, 50, 50);
  assert.equal(calls.length, 2);
  assert.deepEqual(cancelled, []);
  blockers[0].resolve({ rows: [0] });
  blockers[1].resolve({ rows: [1] });
  assert.deepEqual(await Promise.all([first, second]), [{ rows: [0] }, { rows: [1] }]);
});

test('GroupedQueryCoordinator cancelAll cancels in-flight queries and ignores late results', async () => {
  const blockers = [];
  const cancelled = [];
  const coordinator = new GroupedQueryCoordinator({
    fetchGroupedRows: () => {
      const blocker = deferred();
      blockers.push(blocker);
      return blocker.promise;
    },
    cancelQuery: (id) => cancelled.push(id),
  });
  const pending = coordinator.request({ groupBy: 1 }, 0, 50);
  coordinator.cancelAll();
  assert.deepEqual(cancelled, ['grouped-1']);
  blockers[0].resolve({ rows: ['late'] });
  assert.equal(await pending, null);
});

test('CoalescedRefresh merges repeated schedules for the same key into one final run', async () => {
  const runs = [];
  const refresher = new CoalescedRefresh((key, reason) => { runs.push([key, reason]); }, { debounceMs: 20 });
  refresher.schedule('folder-a', 'first');
  refresher.schedule('folder-a', 'second');
  await sleep(60);
  assert.deepEqual(runs, [['folder-a', 'second']]);
});

test('CoalescedRefresh keeps different keys independent and coalesces a running refresh', async () => {
  const runs = [];
  const blockers = [];
  const refresher = new CoalescedRefresh(async (key, reason) => {
    runs.push([key, reason]);
    const blocker = deferred();
    blockers.push(blocker);
    await blocker.promise;
  }, { debounceMs: 5 });
  refresher.schedule('a', 'a1');
  refresher.schedule('b', 'b1');
  await sleep(30);
  assert.deepEqual(runs.sort(), [['a', 'a1'], ['b', 'b1']]);
  // Scheduling while running queues exactly one follow-up with the latest reason.
  refresher.schedule('a', 'a2');
  refresher.schedule('a', 'a3');
  blockers[0].resolve();
  blockers[1].resolve();
  await sleep(20);
  assert.equal(runs.filter(([key]) => key === 'a').length, 2);
  assert.deepEqual(runs.filter(([key]) => key === 'a')[1], ['a', 'a3']);
  blockers[2].resolve();
  await sleep(10);
});

test('ContentQueryActivation waits for library initialization and hydrates exactly once', () => {
  const calls = [];
  const activation = new ContentQueryActivation((reason) => calls.push(reason));
  const libConfig = { _initialized: false, album: { id: 18, folderId: 12121, folderPath: 'D:/library/Folder18/Trip' } };
  assert.equal(isContentQueryReady(libConfig), false);
  assert.equal(activation.request(isContentQueryReady(libConfig)), false);
  assert.deepEqual(calls, []);
  libConfig._initialized = true;
  assert.equal(activation.hydrate(isContentQueryReady(libConfig)), true);
  assert.deepEqual(calls, ['hydrated']);
  assert.equal(activation.hydrate(isContentQueryReady(libConfig)), false);
  assert.deepEqual(calls, ['hydrated']);
});

test('restored folder view builds a folder-scoped query instead of an empty global query', () => {
  const libConfig = {
    _initialized: true,
    album: { id: 18, folderId: 12121, folderPath: 'D:/library/Folder18/Trip', selected: false },
  };
  let queryParams = null;
  const activation = new ContentQueryActivation(() => {
    queryParams = folderViewQueryParams(libConfig.album.folderPath, false);
  });
  activation.request(isContentQueryReady(libConfig));
  assert.deepEqual(queryParams, { searchFolder: 'D:/library/Folder18/Trip' });
  assert.deepEqual(folderViewQueryParams('D:/library/A', true), { searchAllSubfolders: 'D:/library/A' });
});

test('hasFolderSyncChanges reflects catalog changes and not metadata-only sync', () => {
  assert.equal(hasFolderSyncChanges({ current_folder_changed: false, new_file_count: 0 }), false);
  assert.equal(hasFolderSyncChanges({ current_folder_changed: true }), true);
  assert.equal(hasFolderSyncChanges({ current_folder_changed: false, updated_file_count: 1 }), false);
  assert.equal(hasFolderSyncChanges({ new_file_count: 2 }), true);
  assert.equal(hasFolderSyncChanges({ rename_count: 1 }), true);
  assert.equal(hasFolderSyncChanges(null), false);
});

test('Content.vue wires initialization gate, query coordinator and coalesced folder refreshes', () => {
  const source = readFileSync(new URL('../src/components/Content.vue', import.meta.url), 'utf8');
  assert.ok(source.includes('new GroupedQueryCoordinator'));
  assert.ok(source.includes('isContentQueryReady(libConfig)'));
  assert.ok(source.includes('contentQueryActivation.hydrate(true)'));
  assert.ok(source.includes('groupedQueryCoordinator.cancelAll()'));
  assert.ok(source.includes('new CoalescedRefresh'));
  assert.ok(source.includes('hasFolderSyncChanges(syncResult)'));
  assert.ok(source.includes('cancelFolderRefreshers()'));
});

function createContentCoordinator(overrides = {}) {
  const calls = { files: [], count: [], fileIds: [], position: [], cancelled: [] };
  const blockers = { files: [], count: [], fileIds: [], position: [] };
  const coordinator = new ContentQueryCoordinator({
    fetchFiles: (params, offset, limit, requestId) => {
      calls.files.push({ params, offset, limit, requestId });
      const blocker = deferred();
      blockers.files.push(blocker);
      return blocker.promise;
    },
    fetchCount: (params, requestId) => {
      calls.count.push({ params, requestId });
      const blocker = deferred();
      blockers.count.push(blocker);
      return blocker.promise;
    },
    fetchFileIds: (params, requestId) => {
      calls.fileIds.push({ params, requestId });
      const blocker = deferred();
      blockers.fileIds.push(blocker);
      return blocker.promise;
    },
    fetchPosition: (params, fileId, requestId) => {
      calls.position.push({ params, fileId, requestId });
      const blocker = deferred();
      blockers.position.push(blocker);
      return blocker.promise;
    },
    cancelQuery: (requestId) => { calls.cancelled.push(requestId); },
    ...overrides,
  });
  return { coordinator, calls, blockers };
}

test('ContentQueryCoordinator single-flights identical slices and shares a generation across offsets', async () => {
  const { coordinator, calls, blockers } = createContentCoordinator();
  const params = { sortType: 0, searchFolder: '/photos/A' };
  const first = coordinator.requestFiles(params, 0, 50);
  const second = coordinator.requestFiles({ ...params, randomSeed: 7 }, 0, 50);
  assert.equal(first, second);
  assert.equal(calls.files.length, 1);
  const third = coordinator.requestFiles(params, 50, 50);
  assert.equal(calls.files.length, 2);
  assert.equal(calls.files[0].requestId, 'content-files-1');
  assert.equal(calls.files[1].requestId, 'content-files-2');
  assert.deepEqual(calls.cancelled, []);
  blockers.files[0].resolve([{ id: 1 }]);
  blockers.files[1].resolve([{ id: 2 }]);
  assert.deepEqual(await Promise.all([first, third]), [[{ id: 1 }], [{ id: 2 }]]);
});

test('ContentQueryCoordinator cancels the previous fingerprint and drops stale results', async () => {
  const events = [];
  const blockers = [];
  const { coordinator } = createContentCoordinator({
    fetchFiles: (params, offset, limit, requestId) => {
      events.push(`fetch:${requestId}`);
      const blocker = deferred();
      blockers.push(blocker);
      return blocker.promise;
    },
    cancelQuery: (requestId) => {
      events.push(`cancel:${requestId}`);
      return Promise.reject(new Error('cancel failed'));
    },
  });
  const oldRequest = coordinator.requestFiles({ searchFolder: '/old' }, 0, 50);
  const newRequest = coordinator.requestFiles({ searchFolder: '/new' }, 0, 50);
  assert.deepEqual(events, [
    'fetch:content-files-1',
    'cancel:content-files-1',
    'fetch:content-files-2',
  ]);
  blockers[1].resolve([{ id: 'new' }]);
  assert.deepEqual(await newRequest, [{ id: 'new' }]);
  blockers[0].resolve([{ id: 'old' }]);
  assert.equal(await oldRequest, null);
});

test('ContentQueryCoordinator survives a throwing cancelQuery', async () => {
  const blockers = [];
  const { coordinator } = createContentCoordinator({
    fetchFiles: (params, offset, limit, requestId) => {
      const blocker = deferred();
      blockers.push(blocker);
      return blocker.promise;
    },
    cancelQuery: () => { throw new Error('sync cancel failure'); },
  });
  const oldRequest = coordinator.requestFiles({ searchFolder: '/old' }, 0, 50);
  const newRequest = coordinator.requestFiles({ searchFolder: '/new' }, 0, 50);
  blockers[1].resolve(['fresh']);
  assert.deepEqual(await newRequest, ['fresh']);
  blockers[0].resolve(['stale']);
  assert.equal(await oldRequest, null);
});

test('ContentQueryCoordinator single-flights count and file id queries and cancels stale ones', async () => {
  const { coordinator, calls, blockers } = createContentCoordinator();
  const params = { sortType: 0 };
  const countA = coordinator.requestCount(params);
  const countB = coordinator.requestCount({ ...params, randomSeed: 3 });
  assert.equal(countA, countB);
  assert.equal(calls.count.length, 1);
  const idsA = coordinator.requestFileIds(params);
  const idsB = coordinator.requestFileIds({ ...params, randomSeed: 9 });
  assert.equal(idsA, idsB);
  assert.equal(calls.fileIds.length, 1);
  assert.equal(calls.count[0].requestId, 'content-count-1');
  assert.equal(calls.fileIds[0].requestId, 'content-fileIds-2');
  blockers.count[0].resolve([5, 10]);
  blockers.fileIds[0].resolve([1, 2]);
  assert.deepEqual(await countA, [5, 10]);
  assert.deepEqual(await idsA, [1, 2]);

  const staleCount = coordinator.requestCount(params);
  const nextCount = coordinator.requestCount({ ...params, tagId: 7 });
  assert.deepEqual(calls.cancelled, [calls.count[1].requestId]);
  blockers.count[2].resolve([99, 99]);
  blockers.count[1].resolve([1, 1]);
  assert.equal(await staleCount, null);
  assert.deepEqual(await nextCount, [99, 99]);

  const pendingIds = coordinator.requestFileIds({ ...params, tagId: 7 });
  coordinator.cancelAll();
  assert.ok(calls.cancelled.includes(calls.fileIds[1].requestId));
  blockers.fileIds[1].resolve(['late']);
  assert.equal(await pendingIds, null);
  const reissued = coordinator.requestFileIds({ ...params, tagId: 7 });
  assert.equal(calls.fileIds.length, 3);
  blockers.fileIds[2].resolve(['fresh']);
  assert.deepEqual(await reissued, ['fresh']);
});

test('ContentQueryCoordinator cancels a stale grouped position lookup', async () => {
  const { coordinator, calls, blockers } = createContentCoordinator();
  const first = coordinator.requestPosition({ groupBy: 2 }, 42);
  const second = coordinator.requestPosition({ groupBy: 3 }, 42);
  assert.deepEqual(calls.cancelled, [calls.position[0].requestId]);
  blockers.position[1].resolve(12);
  blockers.position[0].resolve(3);
  assert.equal(await first, null);
  assert.equal(await second, 12);
});

test('CoalescedUpdater defaults to a 125ms debounce and merges bursts per key', async () => {
  const runs = [];
  const updater = new CoalescedUpdater((key, reason) => { runs.push([key, reason]); });
  assert.equal(updater.debounceMs, 125);
  updater.schedule('view-a', 'first');
  updater.schedule('view-a', 'second');
  await sleep(60);
  assert.deepEqual(runs, []);
  await sleep(110);
  assert.deepEqual(runs, [['view-a', 'second']]);
  updater.cancel();
});

test('CoalescedUpdater keeps keys independent, queues a follow-up while running and honours cancel', async () => {
  const runs = [];
  const blockers = [];
  const updater = new CoalescedUpdater(async (key, reason) => {
    runs.push([key, reason]);
    await new Promise(resolve => blockers.push(resolve));
  }, { debounceMs: 5 });
  updater.schedule('a', 'a1');
  updater.schedule('b', 'b1');
  await sleep(30);
  assert.deepEqual(runs.slice().sort(), [['a', 'a1'], ['b', 'b1']]);
  updater.schedule('a', 'a2');
  updater.schedule('a', 'a3');
  blockers[0]();
  blockers[1]();
  await sleep(20);
  const aRuns = runs.filter(([key]) => key === 'a');
  assert.equal(aRuns.length, 2);
  assert.deepEqual(aRuns[1], ['a', 'a3']);
  blockers[2]();
  await sleep(10);

  updater.schedule('c', 'c1');
  updater.cancel('c');
  await sleep(30);
  assert.equal(runs.filter(([key]) => key === 'c').length, 0);
  updater.cancel();
});

test('Content.vue routes foreground queries through ContentQueryCoordinator and coalesces event refreshes', () => {
  const source = readFileSync(new URL('../src/components/Content.vue', import.meta.url), 'utf8');
  assert.ok(source.includes('new ContentQueryCoordinator'));
  assert.ok(source.includes('contentQueryCoordinator.requestFiles'));
  assert.ok(source.includes('contentQueryCoordinator.requestCount'));
  assert.ok(source.includes('contentQueryCoordinator.requestFileIds'));
  assert.ok(source.includes('contentQueryCoordinator.requestPosition'));
  assert.ok(source.includes('contentQueryCoordinator.cancelAll()'));
  assert.ok(source.includes('new CoalescedUpdater'));
  assert.ok(source.includes('contentEventRefreshUpdater.cancel()'));
  assert.ok(source.includes('libraryTotalRefreshUpdater.cancel()'));
  // A scan-streaming early return must not record the pending view key, or the
  // next real refresh would keep the previous view's rows as "same view".
  const earlyReturn = source.indexOf('queueScanStreamingPull(nextAlbumId, Number(libConfig.index.discovered || 0));');
  const sameView = source.indexOf('const sameViewRefresh = viewKey === lastContentUpdateViewKey;');
  assert.ok(earlyReturn > 0 && sameView > earlyReturn);
  // The refresh key covers the view identity (not just album/folder) so
  // switching library/rating/tag views clears rows instead of preserving them.
  assert.ok(source.includes('(libConfig.library as any).item,'));
  assert.ok(source.includes('libConfig.tag.id, libConfig.tag.multi, libConfig.tag.matchAny, libConfig.tag.selectedIds,'));
});
