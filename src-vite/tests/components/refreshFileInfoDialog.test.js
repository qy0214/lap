import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createI18n } from 'vue-i18n';

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke }));

import RefreshFileInfoDialog from '@/components/RefreshFileInfoDialog.vue';
import { libConfig } from '@/common/config';

const messages = {
  menu: { file: { refresh_file_info: 'Refresh file info' } },
  msgbox: {
    cancel: 'Cancel',
    close: 'Close',
    file_refresh: {
      running: 'Refreshing…',
      cancelling: 'Cancelling…',
      cancelled: 'Cancelled',
      complete: 'Complete',
      succeeded: 'Updated: {count}',
      metadata_failed: 'Metadata import failed: {count}',
      skipped: 'Skipped: {count}',
      failed: 'Failed: {count}',
    },
  },
};

function mountDialog(props = {}) {
  const i18n = createI18n({
    legacy: false,
    locale: 'en',
    missingWarn: false,
    fallbackWarn: false,
    messages: { en: messages },
  });
  return mount(RefreshFileInfoDialog, {
    props: { fileIds: [1, 2, 3, 4], libraryId: 'lib-1', finishRefresh: async () => {}, ...props },
    global: {
      plugins: [i18n],
      stubs: { ModalDialog: { props: ['title', 'subtitle'], template: '<div><slot /></div>' } },
    },
  });
}

describe('RefreshFileInfoDialog batch refresh', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    libConfig._libraryId = 'lib-1';
    invoke.mockReset();
  });

  it('separates succeeded, warning, skipped and failed files and closes its batch', async () => {
    const finishRefresh = vi.fn(async () => {});
    invoke.mockImplementation(async (command, args) => {
      if (command === 'begin_file_refresh_batch') return 7;
      if (command === 'end_file_refresh_batch') return undefined;
      if (command === 'refresh_selected_file_info') {
        if (args.fileId === 1) return { file: { name: 'ok.jpg' }, size_delta: 0, skipped: false };
        if (args.fileId === 2) return { file: { name: 'warn.jpg' }, size_delta: 0, skipped: false, warning: 'unreadable exif' };
        if (args.fileId === 3) return { file: { name: 'fail.jpg' }, size_delta: 0, skipped: false, error: 'decode failed' };
        return { file: { name: 'skip.heic' }, size_delta: 0, skipped: true };
      }
      throw new Error(`unexpected command: ${command}`);
    });

    const wrapper = mountDialog({ finishRefresh });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain('Updated: 1');
    expect(text).toContain('Metadata import failed: 1');
    expect(text).toContain('Skipped: 1');
    expect(text).toContain('Failed: 1');
    // The per-file issue list is what tells the user which files need attention.
    expect(text).toContain('warn.jpg: unreadable exif');
    expect(text).toContain('fail.jpg: decode failed');

    expect(invoke).toHaveBeenCalledWith('end_file_refresh_batch', { batchId: 7 });
    expect(finishRefresh).toHaveBeenCalledTimes(1);
    expect(finishRefresh.mock.calls[0][0].map((result) => result.file.name))
      .toEqual(['ok.jpg', 'warn.jpg', 'fail.jpg', 'skip.heic']);
  });

  it('counts every selected file as failed when the batch cannot start', async () => {
    const finishRefresh = vi.fn(async () => {});
    invoke.mockImplementation(async (command) => {
      if (command === 'begin_file_refresh_batch') throw new Error('database is locked');
      throw new Error(`unexpected command: ${command}`);
    });

    const wrapper = mountDialog({ finishRefresh });
    await flushPromises();

    expect(wrapper.text()).toContain('Failed: 4');
    // Without a batch id there is nothing to release.
    expect(invoke.mock.calls.some(([command]) => command === 'end_file_refresh_batch')).toBe(false);
    expect(finishRefresh).toHaveBeenCalledWith([]);
  });

  it('does nothing when the dialog opened for a library that is no longer current', async () => {
    const finishRefresh = vi.fn(async () => {});
    libConfig._libraryId = 'lib-2';

    const wrapper = mountDialog({ finishRefresh });
    await flushPromises();

    expect(invoke).not.toHaveBeenCalled();
    expect(finishRefresh).not.toHaveBeenCalled();
  });
});
