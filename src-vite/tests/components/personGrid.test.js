import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, shallowMount } from '@vue/test-utils';

const { invoke, getPersonsPage, hasPersonMergeUndo } = vi.hoisted(() => ({
  invoke: vi.fn(async () => null),
  getPersonsPage: vi.fn(async () => ({ persons: [], has_more: false, total: 0 })),
  hasPersonMergeUndo: vi.fn(async () => false),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke, Channel: class {} }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
// The browse composable watches config.main.sidebarIndex and libConfig._libraryId,
// so the mocked stores have to be reactive - a plain object would never trigger
// the watchers.
vi.mock('@/common/config', async () => {
  const { reactive } = await import('vue');
  return {
    config: reactive({ main: { sidebarIndex: 6 }, settings: { personSort: 0 } }),
    libConfig: reactive({ person: { id: null, name: null }, _libraryId: 'lib-a' }),
  };
});
vi.mock('@/common/api', () => ({
  getPersonsPage,
  hasPersonMergeUndo,
  undoLastPersonMerge: async () => 0,
  mergePersonsBatch: async () => null,
}));

import { usePersonBrowse } from '@/composables/usePersonBrowse';
import PersonGrid from '@/components/PersonGrid.vue';

const CLUSTER = {
  id: 7,
  name: 'Person 7',
  count: 12,
  thumbnail: null,
};

function mountGrid() {
  return shallowMount(PersonGrid, {
    global: {
      mocks: {
        $t: (key, params) => (params ? key + ':' + JSON.stringify(params) : key),
      },
    },
  });
}

describe('PersonGrid', () => {
  beforeEach(() => {
    getPersonsPage.mockReset();
    getPersonsPage.mockResolvedValue({ persons: [CLUSTER], has_more: false, total: 1 });
    hasPersonMergeUndo.mockResolvedValue(false);
    usePersonBrowse().reset();
  });

  it('loads the first page of clusters on mount', async () => {
    mountGrid();
    await flushPromises();
    expect(getPersonsPage).toHaveBeenCalled();
    const request = getPersonsPage.mock.calls[0][0];
    expect(request.offset).toBe(0);
    expect(request.limit).toBe(100);
    expect(request.search).toBe('');
  });

  it('reloads from the first page when the shared search term changes', async () => {
    mountGrid();
    await flushPromises();
    getPersonsPage.mockClear();
    usePersonBrowse().search.value = 'ann';
    await flushPromises();
    await flushPromises();
    expect(getPersonsPage).toHaveBeenCalled();
    const request = getPersonsPage.mock.calls[0][0];
    expect(request.search).toBe('ann');
    expect(request.offset).toBe(0);
  });

  it('emits open-person when a cluster cell is clicked', async () => {
    const wrapper = mountGrid();
    await flushPromises();
    await wrapper.find('[data-testid="cluster-cell-7"]').trigger('click');
    expect(wrapper.emitted('open-person')).toBeTruthy();
    expect(wrapper.emitted('open-person')[0][0]).toEqual({
      personId: 7,
      personName: 'Person 7',
    });
  });

  it('does not drill down when the checkbox is clicked', async () => {
    const wrapper = mountGrid();
    await flushPromises();
    await wrapper.find('[data-testid="cluster-check-7"]').trigger('click');
    await flushPromises();
    expect(wrapper.emitted('open-person')).toBeFalsy();
    expect(wrapper.find('[data-testid="selection-toolbar"]').exists()).toBe(true);
  });
});
