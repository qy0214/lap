import ts from 'typescript';
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
const source = readFileSync(new URL('../src/components/Content.vue', import.meta.url), 'utf8')
  .replace(/\r\n/g, '\n');
const body = source.slice(source.indexOf('const getSidebarQueryCountAndSum ='), source.indexOf('async function getSearchSidebarCountAndSum'));
test('sidebar query and collection totals ignore browser file type and browser filters without changing the content query', async () => {
  for (const kind of ['query', 'collection']) {
    for (const mask of [0, 2, 4, 5]) {
      const params = { searchFileType: mask, searchFolder: '/photos', tagId: 3 };
      let received;
      const deps = { currentQuerySource: { value: kind }, currentQueryParams: { value: params },
        currentCollectionId: { value: 42 }, currentSmartQueryParams: { value: null },
        getCurrentQueryCountAndSum: () => {},
        getCollectionCountAndSum: (id, p) => { assert.equal(id, 42); received = p; },
        getQueryCountAndSum: p => { received = p; } };
      const fn = new Function(...Object.keys(deps), body + ';return getSidebarQueryCountAndSum;')(...Object.values(deps));
      await fn();
      assert.deepEqual(received, { ...params, searchFileType: 0, browserFilters: {} });
      assert.equal(params.searchFileType, mask);
      assert.equal('browserFilters' in params, false);
    }
  }
});

test('search sidebar count queries All and deduplicates text and visual matches', async () => {
  const start = source.indexOf('async function getSearchSidebarCountAndSum');
  const body = source.slice(start, source.indexOf('async function refreshRequestedSidebarCount', start));
  const text = { searchFileType: 2, searchFileName: 'cat' };
  const image = { fileType: 2, searchText: 'cat' };
  const deps = {
    currentQueryParams: { value: text }, currentImageSearchParams: { value: image },
    getMediaItemSize: file => Number(file?.size ?? 0) + Number(file?.companion_size ?? 0),
    imageSearchLanguageUnsupported: { value: false }, passesAlbumFilters: f => f.id !== 4,
    searchScopeCountAndSum: null, config: { main: { sidebarIndex: 1 } }, libConfig: { library: { item: 'all-files' } },
    SIDEBAR: { LIBRARY: 0 }, LIB_ITEM: { SUBJECTS: 'subjects' },
    getQueryFileIds: async p => {
      assert.equal(p.searchFileType, 0);
      assert.deepEqual(p.browserFilters, {});
      return [1, 2];
    },
    getFilesSizeSum: async ids => {
      assert.deepEqual([...ids].sort(), [1, 2]);
      return 30;
    },
    searchSimilarImages: async p => { assert.equal(p.fileType, 0); return [{ id: 2, size: 20 }, { id: 3, size: 30 }, { id: 4, size: 40 }]; },
  };
  const fn = new Function(...Object.keys(deps), ts.transpile(body, { target: ts.ScriptTarget.ES2022 }) + ';return getSearchSidebarCountAndSum;')(...Object.values(deps));
  assert.deepEqual(await fn(), [3, 60]);
  assert.equal(text.searchFileType, 2);
  assert.equal(image.fileType, 2);
});

test('the Subjects library counts only visual matches and failed queries keep the previous total', async () => {
  const start = source.indexOf('async function getSearchSidebarCountAndSum');
  const body = source.slice(start, source.indexOf('async function refreshRequestedSidebarCount', start));
  const build = deps => new Function(...Object.keys(deps), ts.transpile(body, { target: ts.ScriptTarget.ES2022 })
    + ';return getSearchSidebarCountAndSum;')(...Object.values(deps));
  const base = {
    currentQueryParams: { value: { searchFileType: 0 } },
    currentImageSearchParams: { value: { fileType: 0 } },
    getMediaItemSize: file => Number(file?.size ?? 0),
    imageSearchLanguageUnsupported: { value: false }, passesAlbumFilters: () => true,
    searchScopeCountAndSum: null, config: { main: { sidebarIndex: 0 } }, libConfig: { library: { item: 'subjects' } },
    SIDEBAR: { LIBRARY: 0 }, LIB_ITEM: { SUBJECTS: 'subjects' },
  };

  let textQueries = 0;
  const subjects = build({
    ...base,
    getQueryFileIds: async () => { textQueries++; return []; },
    getFilesSizeSum: async () => { throw new Error('no ids, no sum query'); },
    searchSimilarImages: async () => [{ id: 2, size: 20 }, { id: 3, size: 30 }],
  });
  assert.deepEqual(await subjects(), [2, 50]);
  assert.equal(textQueries, 0);

  const failed = build({ ...base, getQueryFileIds: async () => [], searchSimilarImages: async () => null });
  assert.equal(await failed(), null);

  let sharedCalls = 0;
  const shared = build({
    ...base,
    searchScopeCountAndSum: () => { sharedCalls++; return [7, 70]; },
    getQueryFileIds: async () => [],
    searchSimilarImages: async () => [],
  });
  assert.deepEqual(await shared(), [7, 70]);
  assert.equal(sharedCalls, 1);
});
