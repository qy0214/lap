import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createI18n } from 'vue-i18n';

const { api, tauriEmit, listen } = vi.hoisted(() => ({
  api: {
    getAllTags: vi.fn(),
    createTag: vi.fn(),
    getTagSelectionCounts: vi.fn(),
    applyTagsToFiles: vi.fn(),
  },
  tauriEmit: vi.fn(),
  listen: vi.fn(),
}));

vi.mock('@/common/api', () => api);
vi.mock('@tauri-apps/api/event', () => ({ emit: tauriEmit, listen }));
vi.mock('@/common/config', () => ({
  libConfig: { _libraryId: 'lib-x', tag: { id: 0, multi: false, selectedIds: [], recentIds: [] } },
}));
vi.mock('@/common/utils', () => ({
  formatSelectionDialogHeader: (title) => ({ title, subtitle: '2 files' }),
}));
vi.mock('@/common/toast', () => ({
  useToast: () => ({ success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn() }),
}));
vi.mock('@/stores/uiStore', () => ({
  useUIStore: () => ({ pushInputHandler: vi.fn(), removeInputHandler: vi.fn(), isInputActive: vi.fn(() => true) }),
}));

import TaggingDialog from '@/components/TaggingDialog.vue';

const messages = {
  msgbox: { ok: 'OK', cancel: 'Cancel', new_tag: { title: 'New tag' } },
  tag: {
    edit_tag: 'Edit tags',
    invalid_name: 'Invalid tag name',
    name_exists: 'Tag name already exists',
    name_save_failed: 'Saving tag failed',
    load_failed: 'Failed to load tags',
    not_found: 'No tags',
    no_recent_tags: 'No recent tags',
    no_selected_tags: 'No selected tags',
    show_selected_only: 'Show selected only',
  },
  menu: { tag: { search: 'Search tags' } },
  assign_tags: { recent_link: 'Recent' },
  tooltip: { loading: 'Loading' },
};

const ModalDialogStub = {
  props: ['title', 'subtitle', 'positionKey'],
  emits: ['cancel'],
  template: '<div><slot name="title-actions" /><slot /></div>',
};
const VirtualScrollStub = {
  name: 'VirtualScroll',
  props: ['items', 'itemSize', 'geometry', 'contentHeight', 'pinnedIndex'],
  methods: { scrollToPosition() {} },
  template: '<div class="virtual-scroll-stub"><template v-for="(item, index) in items" :key="item.id"><slot :item="item" :index="index" /></template></div>',
};
const SearchInputStub = {
  name: 'SearchInput',
  props: ['modelValue', 'placeholder'],
  emits: ['update:modelValue'],
  data() {
    return { input: null };
  },
  methods: {
    focus() {},
    blur() {},
    clear() { this.$emit('update:modelValue', ''); },
  },
  template: '<div><input ref="input" :value="modelValue" /></div>',
};
const TagNameInputStub = {
  name: 'TagNameInput',
  props: ['initialName', 'saving', 'error', 'compact'],
  emits: ['save', 'cancel', 'clear-error'],
  template: '<div class="tag-name-input-stub" />',
};

function mountDialog(props = {}) {
  const i18n = createI18n({ legacy: false, locale: 'en', missingWarn: false, fallbackWarn: false, messages: { en: messages } });
  return mount(TaggingDialog, {
    props: { fileIds: [11, 12], positionKey: 'tagging', fileName: 'a.jpg', ...props },
    global: {
      plugins: [i18n],
      stubs: {
        ModalDialog: ModalDialogStub,
        VirtualScroll: VirtualScrollStub,
        SearchInput: SearchInputStub,
        TagNameInput: TagNameInputStub,
      },
    },
  });
}

function buttonByText(wrapper, text) {
  return wrapper.findAll('button').find((button) => button.text().trim() === text);
}

const tags = [
  { id: 1, name: 'Travel', parent_id: null, path: 'Travel' },
  { id: 2, name: 'Work', parent_id: null, path: 'Work' },
];

describe('TaggingDialog', () => {
  beforeEach(() => {
    Object.values(api).forEach((mock) => mock.mockReset());
    tauriEmit.mockReset().mockResolvedValue(undefined);
    listen.mockReset().mockResolvedValue(() => {});
    api.getAllTags.mockResolvedValue(tags);
    api.getTagSelectionCounts.mockResolvedValue([]);
    api.applyTagsToFiles.mockResolvedValue({ updated: 2 });
    api.createTag.mockResolvedValue({ id: 3, name: 'Family', parent_id: null, path: 'Family' });
  });

  it('shows current tag state and treats OK without changes as cancel', async () => {
    api.getTagSelectionCounts.mockResolvedValue([{ tag_id: 1, count: 2 }]);
    const wrapper = mountDialog();
    await flushPromises();

    expect(api.getAllTags).toHaveBeenCalledWith(0);
    expect(api.getTagSelectionCounts).toHaveBeenCalledWith([11, 12]);
    expect(wrapper.text()).toContain('Travel');
    expect(wrapper.text()).toContain('Work');
    expect(wrapper.find('#dialog-tag-1 input[type="checkbox"]').element.checked).toBe(true);
    expect(wrapper.find('#dialog-tag-2 input[type="checkbox"]').element.checked).toBe(false);

    await buttonByText(wrapper, 'OK').trigger('click');
    await flushPromises();
    expect(api.applyTagsToFiles).not.toHaveBeenCalled();
    expect(wrapper.emitted('cancel')).toHaveLength(1);
  });

  it('adds a newly checked tag when OK is pressed', async () => {
    const wrapper = mountDialog();
    await flushPromises();
    await wrapper.find('#dialog-tag-1 input[type="checkbox"]').setValue(true);
    await flushPromises();

    await buttonByText(wrapper, 'OK').trigger('click');
    await flushPromises();
    expect(api.applyTagsToFiles).toHaveBeenCalledWith([11, 12], [1], []);
    const ok = wrapper.emitted('ok');
    expect(ok).toHaveLength(1);
    expect(ok[0][0]).toEqual({ updated: 2 });
    expect(ok[0][1]).toBeNull();
  });

  it('removes an initially checked tag when it is unchecked', async () => {
    api.getTagSelectionCounts.mockResolvedValue([{ tag_id: 1, count: 2 }]);
    const wrapper = mountDialog();
    await flushPromises();
    await wrapper.find('#dialog-tag-1 input[type="checkbox"]').setValue(false);
    await flushPromises();

    await buttonByText(wrapper, 'OK').trigger('click');
    await flushPromises();
    expect(api.applyTagsToFiles).toHaveBeenCalledWith([11, 12], [], [1]);
    expect(wrapper.emitted('ok')).toHaveLength(1);
  });

  it('validates new tag names before creating and adds the created tag on OK', async () => {
    api.getAllTags.mockResolvedValueOnce(tags).mockResolvedValue([
      ...tags,
      { id: 3, name: 'Family', parent_id: null, path: 'Family' },
    ]);
    const wrapper = mountDialog();
    await flushPromises();

    const newTag = wrapper.findAll('button').find((button) => button.text().includes('New tag'));
    await newTag.trigger('click');
    await flushPromises();
    let editor = wrapper.findComponent(TagNameInputStub);
    expect(editor.exists()).toBe(true);

    editor.vm.$emit('save', 'travel');
    await flushPromises();
    expect(api.createTag).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('Tag name already exists');

    editor.vm.$emit('save', '   ');
    await flushPromises();
    expect(api.createTag).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('Invalid tag name');

    editor.vm.$emit('save', 'Family');
    await flushPromises();
    expect(api.createTag).toHaveBeenCalledWith('Family', null);
    expect(tauriEmit).toHaveBeenCalledWith('tags-changed', expect.any(Object));

    await buttonByText(wrapper, 'OK').trigger('click');
    await flushPromises();
    expect(api.applyTagsToFiles).toHaveBeenCalledWith([11, 12], [3], []);
  });

  it('blocks editing and reports the failure when the tag catalog cannot be loaded', async () => {
    api.getAllTags.mockRejectedValue(new Error('catalog unavailable'));
    const wrapper = mountDialog();
    await flushPromises();

    expect(wrapper.text()).toContain('Failed to load tags');
    expect(buttonByText(wrapper, 'OK').attributes('disabled')).toBeDefined();
    const newTag = wrapper.findAll('button').find((button) => button.text().includes('New tag'));
    expect(newTag.attributes('disabled')).toBeDefined();
  });
});
