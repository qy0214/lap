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
  reclusterScenes: vi.fn(async () => [0, 0]),
  cancelSceneIndex: vi.fn(async () => null),
  renameScenario: vi.fn(async () => null),
  confirmScenario: vi.fn(async () => null),
  listenSceneProgress: vi.fn(async () => () => {}),
  listenSceneFinished: vi.fn(async () => () => {}),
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
  getPersonsPage,
  getScenarioClusters: async () => [],
  reclusterScenes: async () => [0, 0],
  cancelSceneIndex: async () => null,
  renameScenario: async () => null,
  confirmScenario: async () => null,
  listenSceneProgress: async () => () => {},
  listenSceneFinished: async () => () => {},
  hasPersonMergeUndo: async () => false,
  mergePersonsBatch: async () => null,
  undoLastPersonMerge: async () => 0,
}));


import Content from '@/components/Content.vue';
import PersonGrid from '@/components/PersonGrid.vue';
import ScenarioGrid from '@/components/ScenarioGrid.vue';
import Breadcrumb from '@/components/Breadcrumb.vue';
import { useSceneBrowse } from '@/composables/useSceneBrowse';
import FilterPanel from '@/components/FilterPanel.vue';
import TButton from '@/components/TButton.vue';
import ToolbarSearch from '@/components/ToolbarSearch.vue';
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
      scrollItemToTop() {},
      refreshLayout() {},
      cancelPointerDrag() {},
      getNextItemIndex() { return 0; },
      getColumnCount() { return 1; },
      getContainerWidth() { return 0; },
      getScrollMetrics() { return { clientHeight: 0 }; },
      // The view focus is remembered while the photo level is on screen, so
      // the stub needs the same surface as the real grid.
      getVisibleAnchorFileId() { return 0; },
      isItemVisibleAtScrollTop() { return false; },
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

// A toolbar button, found by its translated tooltip.
function toolbarButton(wrapper, tooltip) {
  return wrapper
    .findAllComponents(TButton)
    .find((button) => button.props('tooltip') === tooltip);
}

// The content area reloads its file list on a timer, so the title bar only
// shows the section name after that tick.
async function waitForContentUpdate() {
  await new Promise((resolve) => setTimeout(resolve, 30));
  await flushPromises();
}

describe('Content cluster grid', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    libConfig._libraryId = 'lib-1';
    libConfig._initialized = true;
    libConfig.person = { id: null, name: null };
    config.main.sidebarIndex = SIDEBAR.PERSON;
    usePersonBrowse().reset();
    useSceneBrowse().backToGrid();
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

  it('hides the file controls on the cluster grid but keeps the map toggle', async () => {
    const { wrapper } = mountContent();
    await flushPromises();

    // The cluster grid shows no file list, so the file controls would
    // operate on a list that is not on screen.
    expect(wrapper.findComponent(ToolbarSearch).exists()).toBe(false);
    expect(wrapper.findComponent(FilterPanel).exists()).toBe(false);
    expect(toolbarButton(wrapper, en.settings.grid.size)).toBeFalsy();
    expect(toolbarButton(wrapper, en.info_panel.bulk_actions)).toBeFalsy();
    expect(toolbarButton(wrapper, en.info_panel.dedup.title)).toBeFalsy();
    expect(toolbarButton(wrapper, en.toolbar.tooltip.info)).toBeFalsy();
    // The map view is a global setting, so its toggle stays reachable.
    expect(toolbarButton(wrapper, en.sidebar.map)).toBeTruthy();
  });

  it('shows the file controls on the photo level', async () => {
    const { wrapper } = mountContent();
    await flushPromises();

    usePersonBrowse().openPerson(7, 'Alice');
    await nextTick();
    await flushPromises();

    expect(wrapper.findComponent(ToolbarSearch).exists()).toBe(true);
    expect(wrapper.findComponent(FilterPanel).exists()).toBe(true);
    expect(toolbarButton(wrapper, en.settings.grid.size)).toBeTruthy();
    expect(toolbarButton(wrapper, en.info_panel.bulk_actions)).toBeTruthy();
    expect(toolbarButton(wrapper, en.info_panel.dedup.title)).toBeTruthy();
    expect(toolbarButton(wrapper, en.toolbar.tooltip.info)).toBeTruthy();
    expect(toolbarButton(wrapper, en.sidebar.map)).toBeTruthy();
  });

  it('titles the cluster grid with the section name', async () => {
    const { wrapper } = mountContent();
    await flushPromises();
    await waitForContentUpdate();

    // The grid shows every cluster, so the title says "People" - not
    // "All files" and not an empty title bar.
    const breadcrumb = wrapper.findComponent(Breadcrumb);
    expect(breadcrumb.exists()).toBe(true);
    expect(breadcrumb.props('items')[0].label).toBe(en.sidebar.people);
  });

  it('opens a scene cluster on the photo layer from the scenes section', async () => {
    const { wrapper } = mountContent();
    await flushPromises();
    config.main.sidebarIndex = SIDEBAR.SCENE;
    await nextTick();
    await flushPromises();

    const scenarioGrid = wrapper.findComponent(ScenarioGrid);
    expect(scenarioGrid.exists()).toBe(true);
    scenarioGrid.vm.$emit('open-scenario', { id: 3, name: '海滩', photo_count: 4 });
    await nextTick();
    await flushPromises();

    // The grid must uncover the photo layer, or the click loads the scene
    // photos behind a grid that never goes away.
    expect(wrapper.findComponent(ScenarioGrid).exists()).toBe(false);
    expect(wrapper.findComponent(GridViewStub).exists()).toBe(true);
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
