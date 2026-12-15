import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { computed, nextTick, reactive, ref, watch } from 'vue';
import ts from 'typescript';

// Favorites are owned by the unified browser filter panel; config.search.favoritesOnly is the
// legacy flag that migrates into browserFilters.favorite.
const source = readFileSync(new URL('../src/components/Content.vue', import.meta.url), 'utf8')
  .replace(/\r\n/g, '\n');
const between = (start, end) => source.slice(source.indexOf(start), source.indexOf(end, source.indexOf(start)));
const fileTypeHelpers = between('const FILE_TYPE_IMAGE =', 'const emptyFilesMessage =');
const filterState = between('const activeFileTypeMask =', 'const handleSortTypeSelect =');
const SIDEBAR = { LIBRARY: 0, ALBUM: 1, SMART_ALBUM: 2, SEARCH: 3, TAG: 4 };

function fixture({ favoritesOnly = false, sidebarIndex = SIDEBAR.ALBUM, streaming = false, fakeWatch = true } = {}) {
  const config = reactive({
    search: { fileType: 0, favoritesOnly, sortType: 0, sortOrder: 0 },
    settings: {},
    main: { sidebarIndex },
  });
  const browserFilters = reactive({ favorite: -1, rating: -1, culling: -1, tags: -1, ratingOp: 'gte' });
  const tempViewMode = ref('none');
  const isScanStreamingMode = ref(streaming);
  const focusCalls = [];
  const deps = {
    config, browserFilters, tempViewMode, isScanStreamingMode, SIDEBAR, ref, computed,
    watch: fakeWatch ? () => {} : watch,
    rememberFocusedFileForPresentationRefresh: () => focusCalls.push(1),
  };
  const api = new Function(...Object.keys(deps), ts.transpile(fileTypeHelpers + filterState, {
    target: ts.ScriptTarget.ES2022,
  }) + ';return {normalizeFileTypeMask, activeFileTypeMask, isFavoritesFilterDisabled, activeFavoritesOnly, setBrowserFileType};')(
    ...Object.values(deps),
  );
  return { ...deps, ...api, focusCalls };
}

test('media type selection normalizes masks and never clears the independent favorite filter', () => {
  const f = fixture();
  f.browserFilters.favorite = 1;
  f.setBrowserFileType(5);
  assert.equal(f.config.search.fileType, 5);
  assert.equal(f.browserFilters.favorite, 1);
  assert.equal(f.activeFileTypeMask.value, 5);
  assert.equal(f.focusCalls.length, 1);
  f.setBrowserFileType(0);
  assert.equal(f.config.search.fileType, 0);
  assert.equal(f.browserFilters.favorite, 1);
  f.setBrowserFileType(7);
  assert.equal(f.config.search.fileType, 0);
  assert.equal(f.normalizeFileTypeMask(4), 4);
  assert.equal(f.normalizeFileTypeMask(-3), 0);
});

test('legacy favorites flag is disabled inside temporary views, smart albums and streaming scans', () => {
  const f = fixture({ favoritesOnly: true });
  assert.equal(f.activeFavoritesOnly.value, true);
  for (const mode of ['similar', 'person', 'album']) {
    f.tempViewMode.value = mode;
    assert.equal(f.isFavoritesFilterDisabled.value, true, mode);
    assert.equal(f.activeFavoritesOnly.value, false, mode);
  }
  f.tempViewMode.value = 'none';
  assert.equal(f.activeFavoritesOnly.value, true);
  f.config.main.sidebarIndex = SIDEBAR.SMART_ALBUM;
  assert.equal(f.activeFavoritesOnly.value, false);
  f.config.main.sidebarIndex = SIDEBAR.ALBUM;
  f.isScanStreamingMode.value = true;
  assert.equal(f.activeFavoritesOnly.value, false);
  f.isScanStreamingMode.value = false;
  assert.equal(f.activeFavoritesOnly.value, true);
});

test('legacy favorites-only state migrates into the browser favorite filter', async () => {
  const f = fixture({ fakeWatch: false });
  assert.equal(f.browserFilters.favorite, -1);
  f.config.search.favoritesOnly = true;
  await nextTick();
  assert.equal(f.browserFilters.favorite, 1);
  assert.equal(f.config.search.favoritesOnly, false);
});

test('ordinary and collection query snapshots include the independent Favorite condition', async () => {
  const config = { search: { fileType: 5, favoritesOnly: true, sortType: 0, sortOrder: 0 }, settings: {} };
  const deps = { config, activeFavoritesOnly: ref(true), currentQueryParams: ref({}),
    currentQuerySource: ref('query'), currentCollectionId: ref(null), currentSmartQueryParams: ref(null),
    currentSearchFileIds: ref([]), createRandomSeed: () => 1, categorySortForGroup: () => 0,
    effectiveGroupBy: ref(0), hasActiveToolbarSearch: ref(false) };
  const queryStart = between('async function getFileList(', "  if (sourceContext?.source === 'smart') {");
  const collectionStart = between('async function getCollectionFileList(', '  isLoading.value = true;');
  const api = new Function(...Object.keys(deps), ts.transpile(queryStart + '}\n' + collectionStart + '}\n',
    { target: ts.ScriptTarget.ES2022 }) + ';return {getFileList, getCollectionFileList};')(...Object.values(deps));
  await api.getFileList({ searchFolder: '/photos' }, 1);
  assert.equal(deps.currentQueryParams.value.isFavorite, true);
  assert.equal(deps.currentQueryParams.value.searchFileType, 5);
  assert.equal(deps.currentQueryParams.value.searchFolder, '/photos');
  await api.getCollectionFileList(42, 1);
  assert.equal(deps.currentQuerySource.value, 'collection');
  assert.equal(deps.currentQueryParams.value.isFavorite, true);
  assert.equal(deps.currentQueryParams.value.searchFileType, 5);
});

test('favorite filtering composes with the other browser filters instead of replacing them', () => {
  const module = ts.transpile(
    readFileSync(new URL('../src/common/browserFilters.ts', import.meta.url), 'utf8')
      .replace(/\r\n/g, '\n')
      .replace(/^import[\s\S]*?from ['"][^'"]+['"];?\n/gm, '')
      .replace(/export /g, ''),
    { target: ts.ScriptTarget.ES2022 },
  );
  const { passesBrowserFilters } = new Function('reactive', `${module};return {passesBrowserFilters};`)(reactive);
  const file = { is_favorite: 1, rating: 3, culling_flag: 1, has_tags: true };
  const filters = { favorite: 1, rating: -1, culling: -1, tags: -1, ratingOp: 'gte' };
  assert.equal(passesBrowserFilters(file, filters), true);
  filters.rating = 5;
  assert.equal(passesBrowserFilters(file, filters), false);
  filters.rating = 3;
  filters.tags = 0;
  assert.equal(passesBrowserFilters(file, filters), false);
  filters.tags = -1;
  filters.favorite = 0;
  assert.equal(passesBrowserFilters(file, filters), false);
  filters.favorite = -1;
  assert.equal(passesBrowserFilters({ ...file, is_favorite: 0 }, filters), true);
});
