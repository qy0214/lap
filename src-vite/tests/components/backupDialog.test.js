import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createI18n } from 'vue-i18n';

const { getDbStorageInfo, backupDatabases, save, toast } = vi.hoisted(() => ({
  getDbStorageInfo: vi.fn(),
  backupDatabases: vi.fn(),
  save: vi.fn(),
  toast: { success: vi.fn(), error: vi.fn() },
}));

vi.mock('@/common/api', () => ({ getDbStorageInfo, backupDatabases }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ save }));
vi.mock('@/common/toast', () => ({ useToast: () => ({ ...toast, info: vi.fn(), warning: vi.fn() }) }));

import BackupDialog from '@/components/BackupDialog.vue';

const messages = {
  msgbox: { cancel: 'Cancel' },
  settings: {
    database: {
      backup_dialog_title: 'Back up libraries',
      backup_select_hint: 'Choose the libraries to back up',
      backup_select_all: 'Select all',
      backup_estimated_size: 'Estimated size: {size}',
      backup_creating: 'Creating…',
      backup: 'Back up',
      backup_success: 'Saved {path} ({size})',
    },
  },
};

const libraries = [
  { libraryId: 'lib-a', libraryName: 'Holidays', dbFileSize: 1024 },
  { libraryId: 'lib-b', libraryName: 'Work', dbFileSize: 2048 },
];

function mountDialog() {
  const i18n = createI18n({ legacy: false, locale: 'en', missingWarn: false, fallbackWarn: false, messages: { en: messages } });
  return mount(BackupDialog, {
    global: {
      plugins: [i18n],
      stubs: { ModalDialog: { props: ['title', 'subtitle'], emits: ['cancel'], template: '<div><slot /></div>' } },
    },
  });
}

function backupButton(wrapper) {
  return wrapper.findAll('button').find((button) => button.classes().includes('t-button-primary'));
}

describe('BackupDialog', () => {
  beforeEach(() => {
    getDbStorageInfo.mockReset().mockResolvedValue(libraries);
    backupDatabases.mockReset().mockResolvedValue({ filePath: '/tmp/backup.zip', fileSize: 3072 });
    save.mockReset().mockResolvedValue('/tmp/backup.zip');
    toast.success.mockReset();
    toast.error.mockReset();
  });

  it('nothing is written until the user picks a destination file', async () => {
    save.mockResolvedValue(null);
    const wrapper = mountDialog();
    await flushPromises();
    expect(wrapper.text()).toContain('Holidays');
    expect(wrapper.text()).toContain('Work');

    await backupButton(wrapper).trigger('click');
    await flushPromises();

    // Cancelling the save dialog must leave the disk untouched and the dialog open.
    expect(save).toHaveBeenCalledTimes(1);
    expect(backupDatabases).not.toHaveBeenCalled();
    expect(wrapper.emitted('done')).toBeUndefined();
    expect(toast.success).not.toHaveBeenCalled();
  });

  it('backs up the selected libraries and closes only after the backend confirms', async () => {
    const wrapper = mountDialog();
    await flushPromises();

    // Deselect the second library through its row, then back up the first only.
    const rows = wrapper.findAll('.cursor-pointer');
    expect(rows).toHaveLength(3); // select-all, then one row per library
    await rows.at(2).trigger('click');
    await backupButton(wrapper).trigger('click');
    await flushPromises();

    expect(backupDatabases).toHaveBeenCalledWith(['lib-a'], '/tmp/backup.zip');
    expect(toast.success).toHaveBeenCalledTimes(1);
    expect(wrapper.emitted('done')).toHaveLength(1);
  });

  it('keeps the dialog open and reports the reason when the backend fails', async () => {
    backupDatabases.mockRejectedValue(new Error('disk full'));
    const wrapper = mountDialog();
    await flushPromises();

    await backupButton(wrapper).trigger('click');
    await flushPromises();

    expect(toast.error).toHaveBeenCalledWith('disk full');
    expect(wrapper.emitted('done')).toBeUndefined();
    expect(backupButton(wrapper).attributes('disabled')).toBeUndefined();
  });
});
