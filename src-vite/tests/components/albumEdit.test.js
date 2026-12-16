// AlbumEdit fallback coverage for T24: DedupPane needs more than 200 lines of
// API/store/event stubs, so this covers the album create/edit validation paths
// instead, as allowed by the round-seven plan.
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createI18n } from 'vue-i18n';

const { api, listen, openFolderDialog } = vi.hoisted(() => ({
  api: {
    countFolder: vi.fn(),
    getAlbumScanCounts: vi.fn(),
    getQueryCountAndSum: vi.fn(),
    getAlbum: vi.fn(),
    getAllAlbums: vi.fn(),
    listAlbumSubfolders: vi.fn(),
    listenIndexProgress: vi.fn(),
    listenIndexFinished: vi.fn(),
  },
  listen: vi.fn(),
  openFolderDialog: vi.fn(),
}));

vi.mock('@/common/api', () => api);
vi.mock('@tauri-apps/api/event', () => ({ listen }));
vi.mock('@/common/utils', () => ({
  formatFileSize: vi.fn(() => '1 KB'),
  formatTimestamp: vi.fn(() => '2026-01-01 00:00'),
  openFolderDialog,
  getFolderName: (path) => String(path).split(/[\\/]/).filter(Boolean).pop() || '',
  isWithinRootPath: (child, root) => child === root || child.startsWith(`${root}/`) || child.startsWith(`${root}\\`),
}));
vi.mock('@/stores/uiStore', () => ({
  useUIStore: () => ({ pushInputHandler: vi.fn(), removeInputHandler: vi.fn(), isInputActive: vi.fn(() => true) }),
}));

import AlbumEdit from '@/components/AlbumEdit.vue';
import { libConfig } from '@/common/config';

const messages = {
  msgbox: { ok: 'OK', cancel: 'Cancel' },
  tooltip: { album_exists: 'Album already exists', album_nested: 'Album is nested' },
  album: {
    relink: { action: 'Relink', unavailable_hint: 'Unavailable' },
    edit: {
      title_add: 'Add album',
      title: 'Edit album',
      tab_general: 'General',
      tab_exclusions: 'Exclusions',
      file_types_required: 'Pick at least one file type',
      images: 'Images',
      raw: 'RAW',
      videos: 'Videos',
    },
  },
};

const ModalDialogStub = { props: ['title', 'scrollable', 'inert', 'positionKey'], emits: ['cancel'], template: '<div><slot /></div>' };

function mountDialog(props = {}) {
  const i18n = createI18n({ legacy: false, locale: 'en', missingWarn: false, fallbackWarn: false, messages: { en: messages } });
  return mount(AlbumEdit, {
    props: { albumId: 0, initialFolderPath: '/photos/trip', busy: false, ...props },
    global: {
      plugins: [i18n],
      stubs: {
        ModalDialog: ModalDialogStub,
        AlbumRelinkDialog: true,
        TButton: true,
        InfoTooltip: true,
        SearchInput: true,
      },
    },
  });
}

function buttonByText(wrapper, text) {
  return wrapper.findAll('button').find((button) => button.text().trim() === text);
}

describe('AlbumEdit', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    libConfig._libraryId = 'lib-x';
    Object.values(api).forEach((mock) => mock.mockReset());
    listen.mockReset().mockResolvedValue(() => {});
    openFolderDialog.mockReset().mockResolvedValue(null);
    api.countFolder.mockResolvedValue([0, 0, 0, 0, 0, 3, 1024]);
    api.getAlbumScanCounts.mockResolvedValue({ skippedCount: 0, skippedSize: 0, failedCount: 0, failedSize: 0 });
    api.getQueryCountAndSum.mockResolvedValue([0, 0]);
    api.getAlbum.mockResolvedValue(null);
    api.getAllAlbums.mockResolvedValue([]);
    api.listAlbumSubfolders.mockResolvedValue([]);
    api.listenIndexProgress.mockResolvedValue(() => {});
    api.listenIndexFinished.mockResolvedValue(() => {});
  });

  it('creates a new album from the selected folder with default filters', async () => {
    const wrapper = mountDialog();
    await flushPromises();
    expect(wrapper.find('input[type="text"]:not([readonly])').element.value).toBe('trip');

    await buttonByText(wrapper, 'OK').trigger('click');
    await flushPromises();
    expect(api.getAllAlbums).toHaveBeenCalledTimes(1);
    const ok = wrapper.emitted('ok');
    expect(ok).toHaveLength(1);
    expect(ok[0].slice(0, 7)).toEqual([
      '/photos/trip',
      'trip',
      '',
      true,
      { fileTypes: 7, smallImageFilter: 0, excludedFolders: [] },
      false,
      true,
    ]);
  });

  it('refuses a new album whose folder already belongs to an existing album', async () => {
    api.getAllAlbums.mockResolvedValue([{ path: '/photos/trip' }]);
    const wrapper = mountDialog();
    await flushPromises();
    await buttonByText(wrapper, 'OK').trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('Album already exists');
    expect(wrapper.emitted('ok')).toBeUndefined();
  });

  it('refuses a new album nested inside an existing album path', async () => {
    api.getAllAlbums.mockResolvedValue([{ path: '/photos' }]);
    const wrapper = mountDialog();
    await flushPromises();
    await buttonByText(wrapper, 'OK').trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('Album is nested');
    expect(wrapper.emitted('ok')).toBeUndefined();
  });

  it('disables OK and reports the missing file type when every type is excluded', async () => {
    const wrapper = mountDialog();
    await flushPromises();
    await buttonByText(wrapper, 'Exclusions').trigger('click');
    for (const value of ['1', '4', '2']) {
      const checkbox = wrapper.find(`input[type="checkbox"][value="${value}"]`);
      await checkbox.setValue(true);
    }
    await flushPromises();

    expect(wrapper.text()).toContain('Pick at least one file type');
    expect(buttonByText(wrapper, 'OK').attributes('disabled')).toBeDefined();
  });

  it('submits only the remaining file types and can be cancelled', async () => {
    const wrapper = mountDialog();
    await flushPromises();
    await buttonByText(wrapper, 'Exclusions').trigger('click');
    await wrapper.find('input[type="checkbox"][value="1"]').setValue(true);
    await flushPromises();
    await buttonByText(wrapper, 'OK').trigger('click');
    await flushPromises();
    const ok = wrapper.emitted('ok');
    expect(ok).toHaveLength(1);
    expect(ok[0][4]).toEqual({ fileTypes: 6, smallImageFilter: 0, excludedFolders: [] });

    const other = mountDialog();
    await flushPromises();
    await buttonByText(other, 'Cancel').trigger('click');
    expect(other.emitted('cancel')).toHaveLength(1);
  });
});
