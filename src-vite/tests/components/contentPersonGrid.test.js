import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, shallowMount } from '@vue/test-utils';
import { defineComponent, h, nextTick } from 'vue';
import { createPinia, setActivePinia } from 'pinia';
import { createI18n } from 'vue-i18n';

const { invoke, resolveEmpty, resolveNull, getPersonsPage } = vi.hoisted(() => ({
  invoke: vi.fn(async () => null),
  resolveEmpty: async () => [],
  resolveNull: async () => null,
  getPersonsPage: vi.fn(async () => ({ persons: [], has_more: false, total: 0 })),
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
  getPersonsPage,
  hasPersonMergeUndo: async () => false,
  mergePersonsBatch: async () => null,
  undoLastPersonMerge: async () => 0,
}));


import Content from '@/components/Content.vue';
import PersonGrid from '@/components/PersonGrid.vue';
import { config, libConfig } from '@/common/config';
import { SIDEBAR } from '@/common/constants';
import { usePersonBrowse } from '@/composables/usePersonBrowse';
import en from '@/locales/en.json';

// Content drives scrolling through the grid ref, so the stub needs the same
// surface. Everything else about GridView is irrelevant to the cluster grid.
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

function mountContent() {
  const i18n = createI18n({
    legacy: false,
    locale: 'en',
    missingWarn: false,
    fallbackWarn: false,
    messages: { en },
  });
  // Spy on the composer so a test can pin the exact key a label is built from.
  // The template resolves `$t` through the composer at call time, so the spy
  // sees every lookup the rendered tree makes.
  const tSpy = vi.spyOn(i18n.global, 't');
  const wrapper = shallowMount(Content, {
    props: {},
    global: { plugins: [i18n], stubs: { GridView: GridViewStub } },
  });
  return { wrapper, tSpy };
}

// The title-bar button that returns from the photo layer to the cluster grid.
// The tooltip is a translated label, so it must match the English message.
function findBackButton(wrapper) {
  return wrapper.findAll('t-button-stub').find(
    (button) => button.attributes('tooltip') === en.menu.person.back_to_grid,
  );
}

describe('Content cluster grid', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    libConfig._libraryId = 'lib-1';
    libConfig.person = { id: null, name: null };
    config.main.sidebarIndex = SIDEBAR.PERSON;
    usePersonBrowse().reset();
  });

  it('shows the cluster grid instead of the file grid in the people section', async () => {
    const { wrapper } = mountContent();
    await flushPromises();

    expect(wrapper.findComponent(PersonGrid).exists()).toBe(true);
    expect(wrapper.findComponent(GridViewStub).exists()).toBe(false);
  });

  it('shows the file grid and the back button on the photo level', async () => {
    const { wrapper, tSpy } = mountContent();
    await flushPromises();

    usePersonBrowse().openPerson(7, 'Alice');
    await nextTick();
    await flushPromises();

    expect(wrapper.findComponent(PersonGrid).exists()).toBe(false);
    expect(wrapper.findComponent(GridViewStub).exists()).toBe(true);
    expect(findBackButton(wrapper)).toBeTruthy();
    // The label alone is not enough: the people list and the people grid are
    // different actions, so the key itself has to be pinned.
    expect(tSpy).toHaveBeenCalledWith('menu.person.back_to_grid');
  });

  it('returns to the cluster grid when the back button is clicked', async () => {
    const { wrapper } = mountContent();
    await flushPromises();

    usePersonBrowse().openPerson(7, 'Alice');
    await nextTick();
    await flushPromises();

    const backButton = findBackButton(wrapper);
    expect(backButton).toBeTruthy();
    await backButton.trigger('click');
    await nextTick();
    await flushPromises();

    expect(wrapper.findComponent(PersonGrid).exists()).toBe(true);
    expect(wrapper.findComponent(GridViewStub).exists()).toBe(false);
  });
});
