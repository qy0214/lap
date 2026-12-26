import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount, shallowMount } from '@vue/test-utils';

const { getPersonsPage, hasPersonMergeUndo, mergePersonsBatch, undoLastPersonMerge,
  reclusterScenes, cancelSceneIndex, renameScenario, confirmScenario, listenSceneProgress, listenSceneFinished } =
  vi.hoisted(() => ({
    getPersonsPage: vi.fn(async () => ({ persons: [], has_more: false, total: 0 })),
  reclusterScenes: vi.fn(async () => [0, 0]),
  cancelSceneIndex: vi.fn(async () => null),
  renameScenario: vi.fn(async () => null),
  confirmScenario: vi.fn(async () => null),
  listenSceneProgress: vi.fn(async () => () => {}),
  listenSceneFinished: vi.fn(async () => () => {}),
    hasPersonMergeUndo: vi.fn(async () => false),
    mergePersonsBatch: vi.fn(async () => null),
    undoLastPersonMerge: vi.fn(async () => 0),
  }));

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null), Channel: class {} }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@/common/config', async () => {
  const { reactive } = await import('vue');
  return {
    config: reactive({ main: { sidebarIndex: 6 }, settings: { personSort: 0 } }),
    libConfig: reactive({ person: { id: null, name: null }, _libraryId: 'lib-sphere' }),
  };
});
vi.mock('@/common/api', () => ({
  getPersonsPage,
  hasPersonMergeUndo,
  undoLastPersonMerge,
  mergePersonsBatch,
  getScenarioClusters: vi.fn(async () => [{ id: 1, name: '海滩', name_source: 1, reviewed: false, photo_count: 4, cover_file_id: 3, thumbnail: null }]),
  reclusterScenes,
  cancelSceneIndex,
  renameScenario,
  confirmScenario,
  listenSceneProgress,
  listenSceneFinished,
}));

import PersonGrid from '@/components/PersonGrid.vue';
import PersonSphere from '@/components/PersonSphere.vue';

const CLUSTERS = [
  { id: 7, name: 'Person 7', count: 12, thumbnail: null },
  { id: 8, name: 'Person 8', count: 3, thumbnail: null },
  { id: 9, name: 'Person 9', count: 1, thumbnail: null },
];

let mounted = null;

afterEach(() => {
  mounted?.unmount();
  mounted = null;
});

describe('B: 3D sphere renderer', () => {
  beforeEach(async () => {
    getPersonsPage.mockReset();
    getPersonsPage.mockResolvedValue({ persons: CLUSTERS, has_more: false, total: 3 });
    hasPersonMergeUndo.mockResolvedValue(false);
  });

  it('switches between the A grid and the B sphere without changing the data', async () => {
    mounted = shallowMount(PersonGrid, {
      global: { mocks: { $t: (key) => key } },
    });
    await flushPromises();
    expect(mounted.find('[data-testid="cluster-grid"]').exists()).toBe(true);
    expect(mounted.find('[data-testid="person-sphere"]').exists()).toBe(false);

    await mounted.find('[data-testid="sphere-toggle"]').trigger('click');
    expect(mounted.find('[data-testid="cluster-grid"]').exists()).toBe(false);
    // shallowMount stubs the child renderer, so assert on the component boundary.
    expect(mounted.findComponent(PersonSphere).exists()).toBe(true);
    expect(mounted.findComponent(PersonSphere).props('clusters')).toHaveLength(3);

    await mounted.find('[data-testid="sphere-toggle"]').trigger('click');
    expect(mounted.find('[data-testid="cluster-grid"]').exists()).toBe(true);
  });

  it('renders one positioned node per cluster and emits the same events as the grid', async () => {
    const selected = new Set([7]);
    mounted = mount(PersonSphere, {
      props: { clusters: CLUSTERS, selectedIds: selected },
      global: { mocks: { $t: (key) => key } },
    });
    expect(mounted.findAll('[data-testid^="sphere-node-"]')).toHaveLength(3);
    // Fibonacci layout is deterministic and nodes are spread on the sphere.
    const first = mounted.find('[data-testid="sphere-node-7"]').attributes('style');
    const second = mounted.find('[data-testid="sphere-node-8"]').attributes('style');
    expect(first).not.toBe(second);
    expect(mounted.find('[data-testid="sphere-check-7"]').text()).toBe('✓');

    await mounted.find('[data-testid="sphere-node-8"]').trigger('click');
    expect(mounted.emitted('open-person')).toEqual([[8]]);

    await mounted.find('[data-testid="sphere-node-9"]').trigger('click', { shiftKey: true });
    expect(mounted.emitted('toggle-select')).toEqual([[9]]);
  });
});
