import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount, shallowMount } from '@vue/test-utils';

const { getScenarioClusters } = vi.hoisted(() => ({
  getScenarioClusters: vi.fn(async () => [
    { id: 1, name: '海滩', name_source: 1, reviewed: false, photo_count: 4, cover_file_id: 3, thumbnail: null },
    { id: 2, name: '美食', name_source: 0, reviewed: true, photo_count: 9, cover_file_id: 8, thumbnail: null },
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
  reclusterScenes: vi.fn(async () => [2, 9]),
  cancelSceneIndex: vi.fn(async () => null),
  renameScenario: vi.fn(async () => null),
  confirmScenario: vi.fn(async () => null),
  listenSceneProgress: vi.fn(async () => () => {}),
  listenSceneFinished: vi.fn(async () => () => {}),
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
    const scenario = { id: 1, name: '海滩', name_source: 1, reviewed: false, photo_count: 4, cover_file_id: 3, thumbnail: null };
    mounted = mount(ScenarioGrid, {
      props: { clusters: [scenario] },
      global: { mocks: { $t: (key) => key } },
    });
    expect(mounted.find('[data-testid="scenario-cell-1"]').text()).toContain('海滩');
    await mounted.find('[data-testid="scenario-cell-1"]').trigger('click');
    expect(mounted.emitted('open-scenario')).toEqual([[scenario]]);
    await mounted.find('[data-testid="scenario-cell-1"]').trigger('contextmenu');
    expect(mounted.emitted('scene-menu')[0][0]).toEqual(scenario);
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
