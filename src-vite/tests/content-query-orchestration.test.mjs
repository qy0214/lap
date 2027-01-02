import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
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
import { createVirtualFileSlots } from '../src/common/virtualSlots.js';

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
  assert.ok(source.includes('contentQueryCoordinator.requestTimeline'));
  assert.ok(source.includes('contentQueryCoordinator.requestSidebarCount'));
  assert.ok(source.includes('contentQueryCoordinator.requestFilePosition'));
  assert.ok(source.includes('contentQueryCoordinator.requestSearchTextFiles'));
  assert.ok(source.includes('contentQueryCoordinator.requestOverview'));
  assert.ok(source.includes('contentQueryCoordinator.requestSearchTextFileIds'));
  assert.ok(source.includes('contentQueryCoordinator.cancelAll()'));
  assert.ok(source.includes('new CoalescedUpdater'));
  assert.ok(source.includes('contentEventRefreshUpdater.cancel()'));
  assert.ok(source.includes('libraryTotalRefreshUpdater.cancel()'));
  // A scan-streaming early return must not record the pending view key, or the
  // next real refresh would keep the previous view's rows as "same view".
  const earlyReturn = source.indexOf('queueScanStreamingPull(nextAlbumId, Number(libConfig.index.discovered || 0));');
  const sameView = source.indexOf('const sameViewRefresh = viewKey === lastContentUpdateViewKey;');
  assert.ok(earlyReturn > 0 && sameView > earlyReturn);
  // The refresh key covers the view identity (library/rating/tag/album/...).
  assert.ok(source.includes("(libConfig.library as any).item"));
  assert.ok(source.includes('libConfig.tag.id'));
  assert.ok(source.includes('libConfig.tag.multi'));
  assert.ok(source.includes('libConfig.tag.matchAny'));
  assert.ok(source.includes('Array.isArray(tagIds) ? tagIds.join'));
  // Round3: shallow list refs, sparse slots and explicit fingerprint watchers.
  assert.ok(source.includes('const fileList = shallowRef<any[]>([])'));
  assert.ok(source.includes('const groupedRows = shallowRef<any[]>([])'));
  assert.ok(source.includes("from '@/common/virtualSlots'"));
  assert.ok(source.includes('contentViewIdentityKey'));
  assert.ok(!source.includes('JSON.stringify({\n    libraryId: libConfig._libraryId'));
  assert.ok(source.includes('browserFiltersKey.value'));
  assert.ok(source.includes('currentQueryParamsKey.value'));
});


test('ContentQueryCoordinator covers timeline, sidebar count, file position and search text channels', async () => {
  const calls = { timeline: [], sidebar: [], filePosition: [], searchText: [] };
  const blockers = { timeline: [], sidebar: [], filePosition: [], searchText: [] };
  const cancelled = [];
  const coordinator = new ContentQueryCoordinator({
    fetchFiles: () => Promise.resolve([]),
    fetchCount: () => Promise.resolve([0, 0]),
    fetchFileIds: () => Promise.resolve([]),
    fetchTimeline: (params, requestId) => {
      calls.timeline.push({ params, requestId });
      const blocker = deferred();
      blockers.timeline.push(blocker);
      return blocker.promise;
    },
    fetchSidebarCount: (params, requestId) => {
      calls.sidebar.push({ params, requestId });
      const blocker = deferred();
      blockers.sidebar.push(blocker);
      return blocker.promise;
    },
    fetchFilePosition: (params, fileId, requestId) => {
      calls.filePosition.push({ params, fileId, requestId });
      const blocker = deferred();
      blockers.filePosition.push(blocker);
      return blocker.promise;
    },
    fetchSearchTextFiles: (params, requestId) => {
      calls.searchText.push({ params, requestId });
      const blocker = deferred();
      blockers.searchText.push(blocker);
      return blocker.promise;
    },
    cancelQuery: (requestId) => { cancelled.push(requestId); },
  });
  const params = { sortType: 0, searchFolder: '/a' };
  const timelineA = coordinator.requestTimeline(params);
  const timelineB = coordinator.requestTimeline({ ...params, randomSeed: 5 });
  assert.equal(timelineA, timelineB);
  assert.equal(calls.timeline.length, 1);
  const countA = coordinator.requestSidebarCount({ ...params, searchFileType: 0 });
  const posA = coordinator.requestFilePosition(params, 42);
  const posB = coordinator.requestFilePosition({ ...params, randomSeed: 99 }, 42);
  assert.equal(posA, posB);
  const textA = coordinator.requestSearchTextFiles({ searchFileName: 'cat' });
  blockers.timeline[0].resolve([{ year: 2024, month: 1, date: 1, position: 0 }]);
  blockers.sidebar[0].resolve([10, 100]);
  blockers.filePosition[0].resolve(3);
  blockers.searchText[0].resolve([{ id: 1 }]);
  assert.deepEqual(await timelineA, [{ year: 2024, month: 1, date: 1, position: 0 }]);
  assert.deepEqual(await countA, [10, 100]);
  assert.equal(await posA, 3);
  assert.deepEqual(await textA, [{ id: 1 }]);

  // Overview and text-id channels share the same single-flight/cancel rules.
  let overviewCalls = 0;
  const overviewRequests = [];
  const overviewCoordinator = new ContentQueryCoordinator({
    fetchFiles: () => Promise.resolve([]),
    fetchCount: () => Promise.resolve([0, 0]),
    fetchFileIds: () => Promise.resolve([]),
    fetchOverview: (p, requestId) => {
      overviewCalls++;
      overviewRequests.push(requestId);
      return Promise.resolve([1, 10, []]);
    },
    fetchSearchTextFileIds: (p, requestId) => Promise.resolve([requestId]),
  });
  const ovA = overviewCoordinator.requestOverview({ sortType: 0 });
  const ovB = overviewCoordinator.requestOverview({ sortType: 0, randomSeed: 3 });
  assert.equal(ovA, ovB);
  assert.equal(overviewCalls, 1);
  assert.deepEqual(await ovA, [1, 10, []]);
  const textIds = await overviewCoordinator.requestSearchTextFileIds({ searchFileName: 'cat' });
  assert.equal(textIds[0].startsWith('content-searchTextFileIds-'), true);

  // A new fingerprint cancels the previous request and drops its stale result.
  const stale = coordinator.requestTimeline({ ...params, sortType: 1 });
  const fresh = coordinator.requestTimeline({ ...params, sortType: 2 });
  assert.deepEqual(cancelled, [calls.timeline[1].requestId]);
  blockers.timeline[2].resolve([{ year: 2023, month: 1, date: 1, position: 0 }]);
  blockers.timeline[1].resolve([{ year: 2020, month: 1, date: 1, position: 0 }]);
  assert.equal(await stale, null);
  assert.deepEqual(await fresh, [{ year: 2023, month: 1, date: 1, position: 0 }]);
});

test('createVirtualFileSlots stores placeholders sparsely and behaves like an array', () => {
  const slots = createVirtualFileSlots(100000);
  assert.equal(Array.isArray(slots), true);
  assert.equal(slots.length, 100000);
  assert.equal(slots[0], null);
  assert.equal(slots.filter(Boolean).length, 0);
  slots[50000] = { id: 7, name: 'a.jpg' };
  slots[99999] = { id: 9, name: 'b.jpg' };
  assert.deepEqual(slots.filter(Boolean).map(item => item.id), [7, 9]);
  assert.deepEqual(slots.slice(49999, 50002).map(item => item?.id ?? null), [null, 7, null]);
  assert.equal(slots.findIndex(item => item?.id === 9), 99999);
  slots.splice(0, 1);
  assert.equal(slots.length, 99999);
  assert.equal(slots[49999]?.id, 7);
  slots.push({ id: 11 });
  assert.equal(slots.length, 100000);
  assert.equal(slots[99999]?.id, 11);
  slots.pop();
  assert.equal(slots.length, 99999);
  assert.equal(slots[99999], undefined);
  assert.equal(slots[99998]?.id, 9);
  assert.deepEqual([...slots].filter(Boolean).map(item => item.id), [7, 9]);
});
test('virtual slots normalize non-integer and non-finite lengths', () => {
  const fractional = createVirtualFileSlots(12.9);
  assert.equal(fractional.length, 12);
  fractional[12] = { id: 1 };
  assert.equal(fractional.length, 13);
  fractional.length = 3.7;
  assert.equal(fractional.length, 3);
  assert.equal(fractional[12], undefined);
  const invalid = createVirtualFileSlots(Number.NaN);
  assert.equal(invalid.length, 0);
  invalid.length = Number.POSITIVE_INFINITY;
  assert.equal(invalid.length, 0);
});

test('average-color and scroll-prefetch frontend wiring is complete', () => {
  const api = readFileSync(new URL('../src/common/api.js', import.meta.url), 'utf8');
  assert.match(api, /export async function getThumbnailAvgColors\(fileIds\)/);
  assert.match(api, /invoke\('get_thumbnail_avg_colors', \{ fileIds \}\)/);

  const utils = readFileSync(new URL('../src/common/utils.ts', import.meta.url), 'utf8');
  assert.match(utils, /if \(prefetch\) params\.set\('prefetch', '1'\)/);

  const content = readFileSync(new URL('../src/components/Content.vue', import.meta.url), 'utf8');
  assert.match(content, /getThumbnailAvgColors,/);
  assert.match(content, /function scheduleAvgColorHydration\(files: any\[\]\)/);
  assert.match(content, /function scheduleThumbPrefetch\(startIndex: number, endIndex: number\)/);
  assert.match(content, /scheduleThumbPrefetch\(startIndex, endIndex\);/);
  assert.match(content, /getThumbUrl\(Number\(file\.id\), bustCache \|\| forceRegenerate, thumbnailSize, Number\(file\.modified_at \|\| 0\), prefetch\)/);
  assert.match(content, /file\.avgColor = Number\(color\);/);
  // A cancelled smart-album overview must not clear the current rows.
  const smart = content.slice(content.indexOf('async function getSmartFileList'), content.indexOf('let contentUpdateSeq'));
  assert.match(smart, /\/\/ null means the query was cancelled\/superseded[\s\S]*?return;\s*\}\s*\} catch/);
  // Grouped initialization must not iterate the sparse fileList proxy.
  assert.match(content, /const loadedFiles = groupedRows\.value/);
  assert.doesNotMatch(content, /getFileListThumb\(fileList\.value\)/);
  assert.match(content, /if \(thumbPrefetchTimer\) \{ clearTimeout\(thumbPrefetchTimer\); thumbPrefetchTimer = null; \}/);
});

test('grid view terminates its layout worker and seeks time buckets by binary search', () => {
  const grid = readFileSync(new URL('../src/components/GridView.vue', import.meta.url), 'utf8');
  assert.match(grid, /layoutWorker\.terminate\(\);/);
  assert.match(grid, /layoutWorker\.onerror =/);
  assert.match(grid, /if \(requestId === workerDispatchedKey\) workerDispatchedKey = '';/);
  assert.match(grid, /const ascending = dateKey\(buckets\[0\]\) <= dateKey\(buckets\[buckets\.length - 1\]\)/);

  const viteConfig = readFileSync(new URL('../vite.config.js', import.meta.url), 'utf8');
  assert.doesNotMatch(viteConfig, /__dirname/);
  assert.match(viteConfig, /fileURLToPath\(new URL\('\.\/src', import\.meta\.url\)\)/);
});

test('settings maintenance confirm dialogs route through the Rust 2.8 dialog message command', () => {
  const caps = JSON.parse(
    readFileSync(new URL('../../src-tauri/capabilities/default.json', import.meta.url), 'utf8')
  );
  assert.ok(caps.windows.includes('settings'), 'settings window must receive the default capability');
  assert.ok(caps.permissions.includes('dialog:default'));
  // tauri-plugin-dialog 2.8.4 registers only open/save/message; allow-ask and
  // allow-confirm are deprecated aliases of allow-message and never grant
  // plugin:dialog|ask / plugin:dialog|confirm invoked by frontend 2.6.0.
  assert.ok(caps.permissions.includes('dialog:allow-ask'));
  assert.ok(caps.permissions.includes('dialog:allow-confirm'));

  const compat = readFileSync(new URL('../src/common/dialogCompat.js', import.meta.url), 'utf8');
  assert.match(compat, /invoke\('plugin:dialog\|message'/);
  assert.match(compat, /buttons: 'YesNo'/);
  assert.match(compat, /buttons: 'OkCancel'/);
  assert.match(compat, /return result === 'Yes'/);
  assert.match(compat, /return result === 'Ok'/);

  const consumers = [
    '../src/views/Settings.vue',
    '../src/components/AlbumFolder.vue',
    '../src/components/Content.vue',
    '../src/views/ImageViewer.vue',
  ];
  for (const rel of consumers) {
    const src = readFileSync(new URL(rel, import.meta.url), 'utf8');
    assert.doesNotMatch(src, /import \{[^}]*\bask\b[^}]*\} from '@tauri-apps\/plugin-dialog'/);
    assert.match(src, /import \{ ask \} from '@\/common\/dialogCompat'/);
  }

  const settings = readFileSync(new URL('../src/views/Settings.vue', import.meta.url), 'utf8');
  for (const fn of ['applyPrune', 'clearThumbnails', 'optimizeCatalogDatabase']) {
    const start = settings.indexOf(`async function ${fn}`);
    assert.ok(start >= 0, `${fn} must exist`);
    const body = settings.slice(start, start + 700);
    assert.match(body, /await ask\(/, `${fn} must confirm through the dialog bridge`);
  }
});

test('settings changes broadcast the events consumed by the main window', () => {
  const viewer = readFileSync(new URL('../src/components/MediaViewer.vue', import.meta.url), 'utf8');
  assert.match(viewer, /void tauriEmit\('settings-slideShowInterval-changed', index\)/);

  const apps = readFileSync(new URL('../src/components/ExternalAppsDialog.vue', import.meta.url), 'utf8');
  assert.match(apps, /void tauriEmit\('settings-externalApps-changed', externalApps\)/);
  assert.match(apps, /void tauriEmit\('settings-externalApps-changed', config\.settings\.externalApps\)/);
});

test('album scan persists a file-level resume cursor and exposes a resume action', () => {
  const api = readFileSync(new URL('../src/common/api.js', import.meta.url), 'utf8');
  assert.match(api, /invoke\('get_scan_resume_state', \{ albumId \}\)/);

  const albumList = readFileSync(new URL('../src/components/AlbumList.vue', import.meta.url), 'utf8');
  assert.match(albumList, /getScanResumeState/);
  assert.match(albumList, /canResumeScan \? t\('face_index\.resume'\)/);

  const tCmds = readFileSync(new URL('../../src-tauri/src/t_cmds.rs', import.meta.url), 'utf8');
  assert.match(tCmds, /pub fn get_scan_resume_state/);

  const resume = readFileSync(new URL('../../src-tauri/src/t_scan_resume.rs', import.meta.url), 'utf8');
  assert.match(resume, /RESUME_STATE_VERSION/);
  assert.match(resume, /mark_file_processed/);

  const utils = readFileSync(new URL('../../src-tauri/src/t_utils.rs', import.meta.url), 'utf8');
  assert.match(utils, /persist_scan_resume\(/);
  assert.match(utils, /if !traversal_errors \{\s*if let Err\(error\) = crate::t_sqlite::AlbumScanCheckpoint::clear/);
  assert.doesNotMatch(utils, /let needs_full_existing_refresh = crate::metadata::xmp::is_xmp_import_enabled\(\)\s*\|\|/);
});

test('github performance plan OPT-G1..G10 is wired through backend, frontend and gates', () => {
  const root = new URL('../../', import.meta.url);
  const rust = (rel) => readFileSync(new URL(`src-tauri/src/${rel}`, root), 'utf8');

  // G1 + G5: progress coalescer with terminal guarantee and window visibility gate
  const coalescer = rust('t_progress_coalescer.rs');
  assert.match(coalescer, /LAP_PROGRESS_THROTTLE_MS/);
  assert.match(coalescer, /pub\(crate\) fn should_emit/);
  assert.match(coalescer, /if terminal \|\| phase_changed/);
  const gate = rust('t_window_gate.rs');
  assert.match(gate, /LAP_VISIBILITY_GATE/);
  assert.match(gate, /pub fn handle_window_event/);
  const utils = rust('t_utils.rs');
  assert.match(utils, /t_progress_coalescer::emit\(/);
  const lib = rust('lib.rs');
  assert.match(lib, /t_window_gate::handle_window_event\(window, event\)/);

  // G2 + G4 + G8: direct-to-edge DCT scaling, decode budget, dynamic bucket caps, cache tier eviction
  const image = rust('t_image.rs');
  assert.match(image, /let turbo_target = thumbnail_size;/);
  assert.match(image, /MAX_FULL_DECODE_PIXELS/);
  assert.match(image, /LAP_DECODE_LEGACY/);
  const queue = rust('t_thumb_queue.rs');
  assert.match(queue, /LAP_THUMB_WORKERS/);
  assert.match(queue, /fn bucket_cap\(priority: ThumbPriority, interactive_active: bool\)/);
  assert.match(queue, /pub\(crate\) fn queue_depth/);
  // Fresh imports must not pay a second metadata refresh or sit behind old
  // ScanRefresh backlog rows; the unified scan uses a thumbnail-only job.
  assert.match(queue, /ScanThumbnail \{/);
  const utilsJob = utils;
  assert.match(utilsJob, /ThumbnailJobKind::ScanThumbnail \{/);
  const sqliteTake = rust('t_sqlite.rs');
  assert.match(sqliteTake, /ORDER BY created_at DESC, file_id ASC/);
  const video = rust('t_video.rs');
  assert.match(video, /fn run_video_future/);
  assert.match(video, /fn video_sync_runtime/);
  const pipeline = rust('t_sqlite/scan_pipeline.rs');
  assert.match(pipeline, /cores\.clamp\(1, 8\)/);
  const store = rust('t_thumb_store.rs');
  assert.match(store, /LAP_THUMB_CACHE_LIMIT/);
  assert.match(store, /ORDER BY tier DESC, last_used ASC/);
  assert.match(store, /thumbs_tier_lru ON thumbs\(tier DESC, last_used ASC\)/);

  // G3 + G9 + G10: foreground read busy timeout, checkpoint backoff, scan yield, perf snapshot
  const sqlite = rust('t_sqlite.rs');
  assert.match(sqlite, /FOREGROUND_READ_BUSY_TIMEOUT/);
  assert.match(sqlite, /pub\(crate\) fn foreground\(&self\)/);
  const maintenance = rust('t_sqlite/maintenance.rs');
  assert.match(maintenance, /CHECKPOINT_BACKOFF_STEPS_MS/);
  assert.match(maintenance, /pub fn checkpoint_busy_events/);
  assert.match(utils, /observed_children/);
  const perf = rust('t_perf.rs');
  assert.match(perf, /pub fn get_perf_snapshot/);
  assert.match(perf, /progressSuppressed|progress_suppressed/);
  const api = readFileSync(new URL('../src/common/api.js', import.meta.url), 'utf8');
  assert.match(api, /invoke\('get_perf_snapshot'\)/);
  assert.match(lib, /t_perf::get_perf_snapshot/);

  // G6: rAF coalesced ResizeObserver + worker crash fallback
  const grid = readFileSync(new URL('../src/components/GridView.vue', import.meta.url), 'utf8');
  assert.match(grid, /requestAnimationFrame\(applyViewport\)/);
  assert.match(grid, /layoutWorkerDisabled = true/);
  assert.match(grid, /setTimeout\(\(\) => \{[\s\S]*?\}, 100\)/);

  // G3/G10 gate scripts and frozen baseline
  const explain = readFileSync(new URL('.verify/explain-snapshot.py', root), 'utf8');
  assert.match(explain, /MATERIALIZE/);
  assert.match(explain, /SCAN primary_file/);
  const baseline = JSON.parse(readFileSync(new URL('.verify/explain-baseline.json', root), 'utf8'));
  assert.equal(baseline.violations.length, 0);
  const bench = readFileSync(new URL('.verify/bench-100k-synthetic.py', root), 'utf8');
  assert.match(bench, /100_000/);
});

test('album import entrypoint reachability and real telemetry are audited', () => {
  const root = new URL('../../', import.meta.url);
  execFileSync('python', [fileURLToPath(new URL('.verify/audit12-pipeline-reachability.py', root))], {
    cwd: fileURLToPath(root),
    stdio: 'pipe',
  });
  const report = JSON.parse(
    readFileSync(new URL('.verify/audit12-pipeline-reachability.json', root), 'utf8')
  );
  assert.equal(report.violations.length, 0);
  assert.equal(report.checks.entrypoint_uses_unified_pipeline, true);
  assert.equal(report.checks.no_legacy_per_file_calls, true);
  assert.equal(report.checks.no_blocking_precount, true);
  assert.equal(report.checks.single_pass_child_discovery, true);
  assert.equal(report.checks.telemetry_on_unified_pipeline, true);
  assert.equal(report.checks.lazy_inode_probe, true);
  assert.equal(report.checks.resume_writes_per_directory, true);
  assert.equal(report.checks.windowed_throughput_telemetry, true);
  assert.equal(report.checks.windowed_throughput_within_threshold, true);
});

test('scan progress shows added count against accurate total without legacy JPEG reparse', () => {
  const root = new URL('../../', import.meta.url);
  const utils = readFileSync(new URL('src-tauri/src/t_utils.rs', root), 'utf8');
  assert.match(utils, /lap-scan-total/);
  assert.match(utils, /count_folder_files_cancellable\(/);
  assert.match(utils, /explicit_refresh\s*&&\s*ftype == 1/);
  const content = readFileSync(new URL('src-vite/src/components/Content.vue', root), 'utf8');
  assert.match(content, /Number\(libConfig\.index\.total \|\| 0\) > Number\(libConfig\.index\.discovered \|\| 0\)/);
});
