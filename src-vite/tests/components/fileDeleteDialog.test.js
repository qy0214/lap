import { describe, expect, it } from 'vitest';
import { mount } from '@vue/test-utils';
import { createI18n } from 'vue-i18n';

import FileDeleteDialog from '@/components/FileDeleteDialog.vue';

const messages = {
  msgbox: {
    cancel: 'Cancel',
    permanent_delete: { title: 'Delete permanently' },
    move_to_trash: { title: 'Move to trash', ok: 'Move to trash' },
    file_delete: { confirm: 'Delete {count} files', irreversible: 'This cannot be undone.', mixed_hint: 'Mixed selection' },
    raw_pair_delete: { scope: 'RAW/JPEG scope' },
  },
};

// The dialog is a thin wrapper around MessageBox: the assertions below are about
// the props it hands over (default focus on Cancel, warning styling) and about
// the events it forwards, so the shell is stubbed.
const MessageBoxStub = {
  name: 'MessageBox',
  props: ['positionKey', 'title', 'OkText', 'cancelText', 'warningOk', 'focusCancel', 'isLoading'],
  emits: ['ok', 'cancel'],
  template: '<div class="message-box"><slot /></div>',
};

const plan = { deleteIds: [1, 2], rawPairIds: [], singleIds: [1, 2] };

function mountDialog(props = {}) {
  const i18n = createI18n({ legacy: false, locale: 'en', missingWarn: false, fallbackWarn: false, messages: { en: messages } });
  return mount(FileDeleteDialog, {
    props: {
      plan,
      permanently: true,
      confirmationCount: 2,
      subtitle: 'Two photos',
      trashMessage: '',
      previewFiles: [
        { id: 1, name: 'a.jpg', rawPair: false },
        { id: 2, name: 'b.jpg', rawPair: true },
      ],
      previewItemCount: 2,
      previewLimit: 6,
      thumbnails: {},
      rawPairDeleteCount: 1,
      singleDeleteCount: 1,
      rawPairDeleteChoices: [
        { value: 'both', label: 'Both' },
        { value: 'raw', label: 'RAW only' },
        { value: 'companion', label: 'JPEG only' },
      ],
      rawPairScope: 'both',
      isDeleting: false,
      ...props,
    },
    global: { plugins: [i18n], stubs: { MessageBox: MessageBoxStub } },
  });
}

describe('FileDeleteDialog', () => {
  it('a permanent delete hands the shell a warning styled dialog that focuses Cancel', () => {
    const wrapper = mountDialog();
    const box = wrapper.findComponent(MessageBoxStub);

    expect(box.props('title')).toBe('Delete permanently');
    expect(box.props('OkText')).toBe('Delete 2 files');
    expect(box.props('warningOk')).toBe(true);
    // Destructive confirmations must default to the safe choice.
    expect(box.props('focusCancel')).toBe(true);
    expect(wrapper.text()).toContain('This cannot be undone.');
  });

  it('forwards ok and cancel instead of acting on its own', async () => {
    const wrapper = mountDialog();
    const box = wrapper.findComponent(MessageBoxStub);

    await box.vm.$emit('ok');
    await box.vm.$emit('cancel');

    expect(wrapper.emitted('ok')).toHaveLength(1);
    expect(wrapper.emitted('cancel')).toHaveLength(1);
  });

  it('only emits a valid RAW/JPEG scope and never an arbitrary select value', async () => {
    const wrapper = mountDialog();
    const select = wrapper.find('select');

    await select.setValue('raw');
    expect(wrapper.emitted('update:rawPairScope')).toEqual([['raw']]);

    // A value outside the union must not reach the parent's delete plan.
    select.element.value = 'everything';
    await select.trigger('change');
    expect(wrapper.emitted('update:rawPairScope')).toHaveLength(1);
  });

  it('uses the plain trash wording and no irreversible notice when files are recoverable', () => {
    const wrapper = mountDialog({ permanently: false, confirmationCount: 2 });
    const box = wrapper.findComponent(MessageBoxStub);

    expect(box.props('title')).toBe('Move to trash');
    expect(box.props('OkText')).toBe('Move to trash');
    expect(wrapper.text()).not.toContain('This cannot be undone.');
  });
});
