import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, shallowMount } from '@vue/test-utils';
import { defineComponent, h } from 'vue';
import { createPinia, setActivePinia } from 'pinia';
import { createI18n } from 'vue-i18n';

const { invoke, resolveEmpty, resolveNull } = vi.hoisted(() => ({
  invoke: vi.fn(async () => null),
  resolveEmpty: async () => [],
  resolveNull: async () => null,
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke, Channel: class {} }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@tauri-apps/api/webviewWindow', () => ({
  WebviewWindow: class {
    static getByLabel() { return null; }
  },
  getCurrentWebviewWindow: () => ({ listen: async () => () => {} }),
}));
vi.mock('@tauri-apps/plugin-dialog', () => ({ ask: async () => false, open: async () => null }));

vi.mock('@/common/api', () => ({
  getAlbum: resolveNull,
  getAllAlbums: resolveEmpty,
  recountAlbum: resolveNull,
  getQueryCountAndSum: async () => ({ count: 0, sum: 0 }),
  getQueryTimeLine: resolveEmpty,
  getQueryFiles: resolveEmpty,
  getFilesByIds: resolveEmpty,
  getGroupedQueryRows: resolveEmpty,
  getGroupedFilePosition: resolveNull,
  getGroupFileIds: resolveEmpty,
  getQueryFileIds: resolveEmpty,
  getQueryFilePosition: resolveNull,
  syncAlbumFolderMtimes: resolveNull,
  reconcileRawJpegPairs: resolveNull,
  getSmartQueryCountAndSum: async () => ({ count: 0, sum: 0 }),
  getSmartQueryTimeLine: resolveEmpty,
  getSmartQueryFiles: resolveEmpty,
  getSmartGroupedQueryRows: resolveEmpty,
  getSmartGroupFileIds: resolveEmpty,
  getSmartQueryFileIds: resolveEmpty,
  getSmartQueryFilePosition: resolveNull,
  moveFile: resolveNull,
  moveFileOutsideLibrary: resolveNull,
  copyFile: resolveNull,
  withFileTransferBatch: async () => null,
  batchDeleteFiles: resolveNull,
  getFileThumb: resolveNull,
  getFileThumbById: resolveNull,
  getFileThumbs: resolveEmpty,
  getFileInfo: resolveNull,
  setFileRotate: resolveNull,
  setFileFavorite: resolveNull,
  setFileRating: resolveNull,
  setFileCullingFlag: resolveNull,
  batchUpdateFileMetadata: resolveNull,
  getTagsForFile: resolveEmpty,
  searchSimilarImages: resolveEmpty,
  generateEmbedding: resolveNull,
  getAllTags: resolveEmpty,
  getTagName: resolveNull,
  indexAlbum: resolveNull,
  listenIndexProgress: async () => () => {},
  listenIndexFinished: async () => () => {},
  setAlbumCover: resolveNull,
  setDesktopWallpaper: resolveNull,
  updateFileInfo: resolveNull,
  refreshFileInfo: resolveNull,
  changeVideoThumbnail: resolveNull,
  getSupportedFormatExtensions: resolveEmpty,
  importFiles: resolveNull,
  importUrl: resolveNull,
  importFileBytes: resolveNull,
  getDragPayload: resolveNull,
  importClipboard: resolveNull,
  addFileToDb: resolveNull,
  checkFileExists: async () => false,
  checkFileAccessibility: async () => true,
  isCloudOnlyFile: async () => false,
  selectFolder: resolveNull,
  getFacesForFile: resolveEmpty,
  listenFaceIndexProgress: async () => () => {},
  faceModelPackStatus: async () => ({ fast_installed: true, accurate_installed: true, install_dir: 'C:/tmp', license_url: 'https://example.invalid' }),
  faceModelPackInstall: async () => ({}),
  listenFaceModelPackProgress: async () => () => {},
  openExternalUrl: async () => {},
  openFilesWithApp: resolveNull,
  getAppConfig: async () => ({ last_selected_item_index: -1 }),
  setLastSelectedItemIndex: resolveNull,
  dedupDelete: resolveNull,
  getFolderSearchExcluded: resolveEmpty,
  listCollections: resolveEmpty,
  createCollection: resolveNull,
  addFilesToCollection: resolveNull,
  removeFilesFromCollection: resolveNull,
  getFileCollections: resolveEmpty,
  getCollectionCountAndSum: async () => ({ count: 0, sum: 0 }),
  getCollectionFiles: resolveEmpty,
  getCollectionGroupedQueryRows: resolveEmpty,
  getCollectionGroupFileIds: resolveEmpty,
  getCollectionQueryFileIds: resolveEmpty,
  isDirectoryAccessible: async () => true,
  checkAlbumAccessibility: resolveEmpty,
  addTagToFile: resolveNull,
  saveXmpMetadata: resolveNull,
}));

import Content from '@/components/Content.vue';
import { config, libConfig } from '@/common/config';
import { SIDEBAR } from '@/common/constants';
import en from '@/locales/en.json';

// Content drives scrolling through the grid ref, so the stub needs the same
// surface. Everything else about GridView is irrelevant to the empty state.
const GridViewStub = defineComponent({
  name: 'GridView',
  props: ['contentReady', 'emptyMessage', 'emptyHint', 'fileList', 'querySource'],
  emits: ['visibleRangeUpdate', 'layoutUpdate'],
  setup(_, { expose }) {
    expose({
      scrollToPosition() {},
      getScrollTop() { return 0; },
      scrollToItem() {},
      scrollToRowIndex() {},
      refreshLayout() {},
      cancelPointerDrag() {},
      getNextItemIndex() { return 0; },
      getColumnCount() { return 1; },
    });
    return () => h('div', { class: 'grid-view-stub' });
  },
});

function mountContent(props) {
  const i18n = createI18n({
    legacy: false,
    locale: 'en',
    missingWarn: false,
    fallbackWarn: false,
    messages: { en },
  });
  return shallowMount(Content, {
    props,
    global: { plugins: [i18n], stubs: { GridView: GridViewStub } },
  });
}

describe('Content empty state', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    libConfig._libraryId = 'lib-1';
    libConfig._initialized = true;
    config.main.sidebarIndex = SIDEBAR.ALBUM;
  });

  it('shows the welcome screen only once the parent says the library is empty', async () => {
    const wrapper = mountContent({ libraryEmpty: true });
    await flushPromises();

    expect(wrapper.find('welcome-stub').exists()).toBe(true);
    expect(wrapper.findComponent(GridViewStub).exists()).toBe(false);
  });

  it('never falls back to the welcome screen for a populated library', async () => {
    const wrapper = mountContent({ libraryEmpty: false });
    const grid = wrapper.findComponent(GridViewStub);
    // Before the first query returns, the grid must not be told the catalog is ready.
    expect(grid.props('contentReady')).toBe(false);

    await flushPromises();

    expect(wrapper.find('welcome-stub').exists()).toBe(false);
    expect(wrapper.findComponent(GridViewStub).exists()).toBe(true);
  });
});
