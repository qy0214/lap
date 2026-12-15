import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createI18n } from 'vue-i18n';

const { parseBackupFile, restoreDatabases, getAppConfig, open, toast } = vi.hoisted(() => ({
  parseBackupFile: vi.fn(),
  restoreDatabases: vi.fn(),
  getAppConfig: vi.fn(),
  open: vi.fn(),
  toast: { success: vi.fn(), error: vi.fn() },
}));

vi.mock('@/common/api', () => ({ parseBackupFile, restoreDatabases, getAppConfig }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open }));
vi.mock('@/common/toast', () => ({ useToast: () => ({ ...toast, info: vi.fn(), warning: vi.fn() }) }));

import RestoreDialog from '@/components/RestoreDialog.vue';

const messages = {
  msgbox: { cancel: 'Cancel' },
  settings: {
    database: {
      restore_dialog_title: 'Restore libraries',
      restore_select_file: 'Select backup file',
      restore_file_info: 'File: {path}',
      restore_libraries: '{count} libraries, {size}',
      restore_new_library: 'New',
      restore_conflict: 'Exists',
      restore_note: 'Existing libraries are restored under a new name.',
      restore_restoring: 'Restoring…',
      restore: 'Restore',
      restore_success: 'Restored {count}: {names}',
    },
  },
};

function mountDialog() {
  const i18n = createI18n({ legacy: false, locale: 'en', missingWarn: false, fallbackWarn: false, messages: { en: messages } });
  return mount(RestoreDialog, {
    global: {
      plugins: [i18n],
      stubs: { ModalDialog: { props: ['title'], emits: ['cancel'], template: '<div><slot /></div>' } },
    },
  });
}

// The footer order is cancel then restore, and the empty state has its own
// primary button above it, so the restore button is always the last one.
const restoreButton = (wrapper) => wrapper.findAll('button').at(-1);

async function openBackupFile(wrapper) {
  await wrapper.findAll('button')[0].trigger('click');
  await flushPromises();
}

describe('RestoreDialog', () => {
  beforeEach(() => {
    getAppConfig.mockReset().mockResolvedValue({ libraries: [{ name: 'Holidays' }] });
    parseBackupFile.mockReset().mockResolvedValue({
      createdAt: 1_700_000_000,
      libraries: [
        { name: 'Holidays', dbSize: 1024 },
        { name: 'Archive', dbSize: 2048 },
      ],
    });
    restoreDatabases.mockReset().mockResolvedValue({ restoredCount: 2, restoredNames: ['Holidays', 'Archive'] });
    open.mockReset().mockResolvedValue('/backups/2026-12-16.zip');
    toast.success.mockReset();
    toast.error.mockReset();
  });

  it('cannot restore before a backup file is parsed', async () => {
    const wrapper = mountDialog();
    await flushPromises();

    expect(restoreButton(wrapper).attributes('disabled')).toBeDefined();
    expect(restoreDatabases).not.toHaveBeenCalled();
  });

  it('restores only the ticked libraries and renames the ones that already exist', async () => {
    const wrapper = mountDialog();
    await flushPromises();
    await openBackupFile(wrapper);

    expect(wrapper.text()).toContain('Exists');
    expect(wrapper.text()).toContain('New');
    expect(wrapper.text()).toContain('Existing libraries are restored under a new name.');

    // Untick the new library so only the conflicting one is restored.
    const rows = wrapper.findAll('.cursor-pointer');
    expect(rows).toHaveLength(2);
    await rows.at(1).trigger('click');
    await restoreButton(wrapper).trigger('click');
    await flushPromises();

    // An existing library is never overwritten in place: it is restored as a copy.
    expect(restoreDatabases).toHaveBeenCalledWith('/backups/2026-12-16.zip', [
      { libraryName: 'Holidays', shouldRename: true },
    ]);
    expect(toast.success).toHaveBeenCalledTimes(1);
    expect(wrapper.emitted('done')).toHaveLength(1);
  });

  it('keeps the dialog open when the restore fails so the user can retry', async () => {
    restoreDatabases.mockRejectedValue(new Error('backup is corrupt'));
    const wrapper = mountDialog();
    await flushPromises();
    await openBackupFile(wrapper);

    await restoreButton(wrapper).trigger('click');
    await flushPromises();

    expect(toast.error).toHaveBeenCalledWith('backup is corrupt');
    expect(wrapper.emitted('done')).toBeUndefined();
    expect(restoreButton(wrapper).attributes('disabled')).toBeUndefined();
  });

  it('reports a backup that cannot be parsed without arming the restore button', async () => {
    parseBackupFile.mockRejectedValue(new Error('not a Lap backup'));
    const wrapper = mountDialog();
    await flushPromises();
    await openBackupFile(wrapper);

    expect(toast.error).toHaveBeenCalledWith('not a Lap backup');
    expect(restoreButton(wrapper).attributes('disabled')).toBeDefined();
    expect(restoreDatabases).not.toHaveBeenCalled();
  });
});
