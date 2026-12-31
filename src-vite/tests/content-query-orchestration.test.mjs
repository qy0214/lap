import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  CoalescedRefresh,
  ContentQueryActivation,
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
