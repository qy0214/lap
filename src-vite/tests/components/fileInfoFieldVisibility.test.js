import { beforeEach, describe, expect, it, vi } from 'vitest';
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createI18n } from 'vue-i18n';

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn(async () => ({})) }));
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@/components/MapView.vue', () => ({ default: { name: 'MapView', template: '<div />' } }));
vi.mock('@/common/api', () => ({
  getAllTags: async () => [],
  getTagsForFile: async () => [],
  applyTagsToFiles: async () => [],
  editFileMetadata: async () => ({}),
  editCaptureMetadata: async () => ({}),
  renameFile: async () => ({}),
  editImage: async () => ({}),
  getFileCollections: async () => [],
  getFileInfo: async () => null,
  getMotionPhotoVideoPath: async () => null,
  revealPath: async () => undefined,
  getFacesForFile: async () => [],
  getPersonThumbnail: async () => null,
  isCloudOnlyFile: async () => false,
  getAlbum: async () => null,
}));

import FileInfo from '@/components/FileInfo.vue';
import { config } from '@/common/config';

function mountFileInfo(fileInfo) {
  const i18n = createI18n({
    legacy: false,
    locale: 'en',
    missingWarn: false,
    fallbackWarn: false,
    messages: {
      en: {
        file_info: { name: 'Name', size: 'Size', album_name: 'Album', file: 'File' },
      },
    },
  });
  return mount(FileInfo, {
    props: { fileInfo },
    global: {
      plugins: [i18n],
      stubs: {
        PanelHeader: true,
        FileInfoFieldsDialog: true,
        Breadcrumb: true,
        DatePicker: true,
        TButton: true,
        FavoriteRatingControl: true,
        ImageHistogram: true,
        MapView: true,
        ImageNavigator: true,
      },
    },
  });
}

describe('FileInfo field visibility', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    config.infoPanel.hideEmptyFields = true;
    config.infoPanel.fields = ['file.name', 'file.size', 'file.album_name'];
  });

  it('keeps a zero size visible while still hiding empty values', () => {
    const wrapper = mountFileInfo({
      id: 1,
      name: 'zero.jpg',
      album_name: '',
      size: 0,
      file_type: 1,
      file_path: '/photos/zero.jpg',
    });

    // 0 is a real value: hiding "empty" fields must not swallow it.
    expect(wrapper.text()).toContain('0 KB');
    // An empty album name is what hideEmptyFields is for.
    expect(wrapper.text()).not.toContain('Album');
  });

  it('drops a field the user has unchecked without touching the others', async () => {
    const wrapper = mountFileInfo({
      id: 1,
      name: 'zero.jpg',
      size: 0,
      file_type: 1,
      file_path: '/photos/zero.jpg',
    });
    expect(wrapper.text()).toContain('0 KB');

    config.infoPanel.fields = ['file.name'];
    await wrapper.vm.$nextTick();
    expect(wrapper.text()).not.toContain('0 KB');
  });

  it('renders an empty field again when the user turns hideEmptyFields off', async () => {
    config.infoPanel.hideEmptyFields = false;
    const wrapper = mountFileInfo({
      id: 1,
      name: 'zero.jpg',
      size: 0,
      file_type: 1,
      file_path: '/photos/zero.jpg',
    });
    expect(wrapper.text()).toContain('0 KB');
    expect(wrapper.text()).toContain('Album');
  });
});
