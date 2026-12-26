import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount, shallowMount } from '@vue/test-utils';

const { getScenarioClusters } = vi.hoisted(() => ({
  getScenarioClusters: vi.fn(async () => [
    { id: 1, label: '2026-01-01 10:00', photo_count: 4, cover_file_id: 3, folder_key: 'a' },
    { id: 2, label: '2026-01-02 12:00 – 12:20', photo_count: 9, cover_file_id: 8, folder_key: 'b' },
  ]),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null), Channel: class {} }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@/common/config', async () => {
  const { reactive } = await import('vue');
  return {
    config: reactive({ main: { sidebarIndex: 6 }, settings: { personSort: 0 } }),
    libConfig: reactive({ person: { id: null, name: null }, _libraryId: 'lib-scenario' }),
  };
});
vi.mock('@/common/api', () => ({
  getPersonsPage: vi.fn(async () => ({ persons: [], has_more: false, total: 0 })),
  hasPersonMergeUndo: vi.fn(async () => false),
  undoLastPersonMerge: vi.fn(async () => 0),
  mergePersonsBatch: vi.fn(async () => null),
  getScenarioClusters,
}));

import PersonGrid from '@/components/PersonGrid.vue';
import ScenarioGrid from '@/components/ScenarioGrid.vue';

let mounted = null;
afterEach(() => {
  mounted?.unmount();
  mounted = null;
});

describe('C: scenario clustering view', () => {
  it('renders scenario cards and emits the clicked scenario', async () => {
    const scenario = { id: 1, label: '2026-01-01 10:00', photo_count: 4, cover_file_id: 3, folder_key: 'a' };
    mounted = mount(ScenarioGrid, {
      props: { clusters: [scenario] },
      global: { mocks: { $t: (key) => key } },
    });
    expect(mounted.find('[data-testid="scenario-cell-1"]').text()).toContain('10:00');
    await mounted.find('[data-testid="scenario-cell-1"]').trigger('click');
    expect(mounted.emitted('open-scenario')).toEqual([[scenario]]);
  });

  it('switches from the A grid to the C scenario view and back', async () => {
    mounted = shallowMount(PersonGrid, {
      global: { mocks: { $t: (key) => key } },
    });
    await flushPromises();
    expect(mounted.find('[data-testid="cluster-grid"]').exists()).toBe(true);

    await mounted.find('[data-testid="scenario-toggle"]').trigger('click');
    await flushPromises();
    expect(getScenarioClusters).toHaveBeenCalled();
    expect(mounted.findComponent(ScenarioGrid).exists()).toBe(true);
    expect(mounted.find('[data-testid="cluster-grid"]').exists()).toBe(false);

    await mounted.find('[data-testid="scenario-toggle"]').trigger('click');
    expect(mounted.find('[data-testid="cluster-grid"]').exists()).toBe(true);
  });
});
