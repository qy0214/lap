import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, shallowMount } from '@vue/test-utils';

const { invoke, getPersonsPage, getPersons, hasPersonMergeUndo, mergePersonsBatch, undoLastPersonMerge, confirmPerson,
  reclusterScenes, cancelSceneIndex, renameScenario, confirmScenario, listenSceneProgress, listenSceneFinished } =
  vi.hoisted(() => ({
    invoke: vi.fn(async () => null),
    getPersonsPage: vi.fn(async () => ({ persons: [], has_more: false, total: 0 })),
  reclusterScenes: vi.fn(async () => [0, 0]),
  cancelSceneIndex: vi.fn(async () => null),
  renameScenario: vi.fn(async () => null),
  confirmScenario: vi.fn(async () => null),
  listenSceneProgress: vi.fn(async () => () => {}),
  listenSceneFinished: vi.fn(async () => () => {}),
    getPersons: vi.fn(async () => []),
    hasPersonMergeUndo: vi.fn(async () => false),
    mergePersonsBatch: vi.fn(async () => null),
    undoLastPersonMerge: vi.fn(async () => 0),
    confirmPerson: vi.fn(async () => 1),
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
  getPersons,
  hasPersonMergeUndo,
  undoLastPersonMerge,
  mergePersonsBatch,
  confirmPerson,
  getScenarioClusters: vi.fn(async () => []),
  reclusterScenes,
  cancelSceneIndex,
  renameScenario,
  confirmScenario,
  listenSceneProgress,
  listenSceneFinished,
}));

import { config } from '@/common/config';
import { usePersonBrowse } from '@/composables/usePersonBrowse';
import { useToast } from '@/common/toast';
import PersonGrid from '@/components/PersonGrid.vue';
import PersonMergeDialog from '@/components/PersonMergeDialog.vue';
import MergeIntoDialog from '@/components/MergeIntoDialog.vue';

const CLUSTER = {
  id: 7,
  name: 'Person 7',
  count: 12,
  thumbnail: null,
};

let mounted = null;

// The grid debounces the search reload, so a test that waits for the new
// result has to wait for the timer as well.
function waitForSearchReload() {
  return new Promise((resolve) => setTimeout(resolve, 300));
}

function mountGrid() {
  mounted = shallowMount(PersonGrid, {
    global: {
      mocks: {
        $t: (key, params) => (params ? key + ':' + JSON.stringify(params) : key),
      },
    },
  });
  return mounted;
}

// The grid watches the shared search term and the sort order, so a grid that
// is still mounted would keep reloading behind the test that is running.
afterEach(() => {
  mounted?.unmount();
  mounted = null;
});

describe('PersonGrid', () => {
  beforeEach(() => {
    getPersonsPage.mockReset();
    getPersonsPage.mockResolvedValue({ persons: [CLUSTER], has_more: false, total: 1 });
    hasPersonMergeUndo.mockResolvedValue(false);
    mergePersonsBatch.mockReset();
    mergePersonsBatch.mockResolvedValue(null);
    undoLastPersonMerge.mockReset();
    undoLastPersonMerge.mockResolvedValue(0);
    getPersons.mockReset();
    getPersons.mockResolvedValue([]);
    confirmPerson.mockReset();
    confirmPerson.mockResolvedValue(1);
    // The toast store is shared between the cases.
    useToast().items.splice(0);
    config.settings.personSort = 0;
    usePersonBrowse().reset();
  });

  it('loads the first page of clusters on mount', async () => {
    mountGrid();
    await flushPromises();
    expect(getPersonsPage).toHaveBeenCalledTimes(1);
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
    await waitForSearchReload();
    await flushPromises();
    expect(getPersonsPage).toHaveBeenCalledTimes(1);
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

  it('keeps the new search results when an append races the reload', async () => {
    const newRow = { id: 21, name: 'Person 21', count: 4, thumbnail: null };
    const staleRow = { id: 99, name: 'Stale row', count: 1, thumbnail: null };

    let resolveReload = null;
    getPersonsPage.mockImplementation((request) => {
      if (request.search === 'ann') {
        // The reload of the new search term is held back, so the scroll
        // handler can ask for the next page while it is still in flight.
        return new Promise((resolve) => {
          resolveReload = resolve;
        });
      }
      if (request.offset > 0) {
        // The stale append: rows that belong to the previous query.
        return Promise.resolve({ persons: [staleRow], has_more: false, total: 3 });
      }
      return Promise.resolve({ persons: [CLUSTER], has_more: true, total: 2 });
    });

    const wrapper = mountGrid();
    await flushPromises();
    expect(wrapper.find('[data-testid="cluster-cell-7"]').exists()).toBe(true);

    usePersonBrowse().search.value = 'ann';
    await waitForSearchReload();
    await flushPromises();
    expect(resolveReload).not.toBeNull();

    // The scroll handler asks for the next page while the reload is running.
    await wrapper.find('[data-testid="cluster-grid"]').trigger('scroll');
    expect(getPersonsPage).toHaveBeenCalledTimes(2);
    expect(getPersonsPage.mock.calls.every(([request]) => request.offset === 0)).toBe(true);

    resolveReload({ persons: [newRow], has_more: false, total: 1 });
    await flushPromises();

    expect(wrapper.find('[data-testid="cluster-cell-21"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="cluster-cell-7"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="cluster-cell-99"]').exists()).toBe(false);
  });

  it('clears the selection when the search term replaces the list', async () => {
    const wrapper = mountGrid();
    await flushPromises();
    await wrapper.find('[data-testid="cluster-check-7"]').trigger('click');
    await flushPromises();
    expect(wrapper.find('[data-testid="selection-toolbar"]').exists()).toBe(true);

    usePersonBrowse().search.value = 'ann';
    await waitForSearchReload();
    await flushPromises();
    expect(wrapper.find('[data-testid="selection-toolbar"]').exists()).toBe(false);
  });

  it('reloads when the cluster list changed elsewhere', async () => {
    const wrapper = mountGrid();
    await flushPromises();
    getPersonsPage.mockClear();

    // The sidebar merged or undid something: the shared revision changes.
    usePersonBrowse().invalidateClusters();
    await flushPromises();

    expect(getPersonsPage).toHaveBeenCalledTimes(1);
    const request = getPersonsPage.mock.calls[0][0];
    expect(request.offset).toBe(0);
  });

  it('shows the undo entry point after another panel merged', async () => {
    // The sidebar merged something: the grid itself never saw the merge.
    hasPersonMergeUndo.mockResolvedValue(false);
    const wrapper = mountGrid();
    await flushPromises();
    expect(wrapper.find('[data-testid="undo-button"]').exists()).toBe(false);

    // The shared revision changes and the merge history is not empty now.
    hasPersonMergeUndo.mockResolvedValue(true);
    usePersonBrowse().invalidateClusters();
    await flushPromises();
    await flushPromises();

    // Without the undo state following the revision the toolbar would stay
    // hidden and the merge would have no undo entry point at all.
    expect(wrapper.find('[data-testid="undo-button"]').exists()).toBe(true);
  });

  it('ignores a second undo click while the request is in flight', async () => {
    hasPersonMergeUndo.mockResolvedValue(true);
    let releaseUndo = null;
    undoLastPersonMerge.mockImplementation(
      () => new Promise((resolve) => {
        releaseUndo = resolve;
      }),
    );

    const wrapper = mountGrid();
    await flushPromises();
    expect(wrapper.find('[data-testid="undo-button"]').exists()).toBe(true);

    await wrapper.find('[data-testid="undo-button"]').trigger('click');
    await flushPromises();
    expect(undoLastPersonMerge).toHaveBeenCalledTimes(1);
    // The button is disabled while the command runs.
    expect(wrapper.find('[data-testid="undo-button"]').element.disabled).toBe(true);

    // A double click must not send a second undo command: that one would pop
    // the batch before the first one.
    await wrapper.find('[data-testid="undo-button"]').trigger('click');
    await flushPromises();
    expect(undoLastPersonMerge).toHaveBeenCalledTimes(1);

    releaseUndo(2);
    await flushPromises();
    await flushPromises();
    // The button is usable again once the command came back.
    expect(wrapper.find('[data-testid="undo-button"]').element.disabled).toBe(false);
  });

  it('reloads when the sort order changes', async () => {
    mountGrid();
    await flushPromises();
    getPersonsPage.mockClear();
    config.settings.personSort = 1;
    await flushPromises();
    expect(getPersonsPage).toHaveBeenCalledTimes(1);
    expect(getPersonsPage.mock.calls[0][0].sort).toBe(1);
  });

  it('keeps the toolbar visible when only an undo is available', async () => {
    hasPersonMergeUndo.mockResolvedValue(true);
    const wrapper = mountGrid();
    await flushPromises();
    expect(wrapper.find('[data-testid="selection-toolbar"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="undo-button"]').exists()).toBe(true);
    // Without a selection there is nothing to merge.
    expect(wrapper.find('[data-testid="merge-button"]').exists()).toBe(false);
  });

  it('merges the selected clusters into the chosen survivor', async () => {
    const second = { id: 8, name: 'Person 8', count: 4, thumbnail: null };
    getPersonsPage.mockResolvedValue({ persons: [CLUSTER, second], has_more: false, total: 2 });
    // The undo state is only known after the merge: the first query (on mount)
    // finds nothing, the second one finds the fresh batch.
    hasPersonMergeUndo.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    mergePersonsBatch.mockResolvedValue({
      batch_id: 'b1',
      target_id: 7,
      merged_persons: 1,
      moved_faces: 3,
    });
    const revision = usePersonBrowse().revision.value;

    const wrapper = mountGrid();
    await flushPromises();
    await wrapper.find('[data-testid="cluster-check-7"]').trigger('click');
    await wrapper.find('[data-testid="cluster-check-8"]').trigger('click');
    await flushPromises();

    await wrapper.find('[data-testid="merge-button"]').trigger('click');
    const dialog = wrapper.findComponent(PersonMergeDialog);
    expect(dialog.exists()).toBe(true);
    expect(dialog.props('clusters').map((cluster) => cluster.id)).toEqual([7, 8]);

    dialog.vm.$emit('confirm', { targetId: 7, newName: 'Alice' });
    await flushPromises();
    await flushPromises();

    expect(mergePersonsBatch).toHaveBeenCalledWith([8], 7, 'Alice');
    expect(wrapper.emitted('merged')[0][0]).toEqual({
      batch_id: 'b1',
      target_id: 7,
      merged_persons: 1,
      moved_faces: 3,
    });
    // The sidebar lists the same persons, so it has to reload too.
    expect(usePersonBrowse().revision.value).toBe(revision + 1);
    // The merge cleared the selection, so there is nothing left to merge.
    expect(wrapper.find('[data-testid="merge-button"]').exists()).toBe(false);
    // The grid reloaded its rows and re-queried the undo state, so the undo
    // action is reachable right after the merge.
    expect(getPersonsPage).toHaveBeenCalledTimes(2);
    expect(hasPersonMergeUndo).toHaveBeenCalledTimes(2);
    expect(wrapper.find('[data-testid="undo-button"]').exists()).toBe(true);
  });

  it('undoes the last merge and tells the sidebar to reload', async () => {
    hasPersonMergeUndo.mockResolvedValue(true);
    undoLastPersonMerge.mockResolvedValue(2);
    const revision = usePersonBrowse().revision.value;

    const wrapper = mountGrid();
    await flushPromises();
    await wrapper.find('[data-testid="undo-button"]').trigger('click');
    await flushPromises();
    await flushPromises();

    expect(undoLastPersonMerge).toHaveBeenCalled();
    expect(wrapper.emitted('undone')[0][0]).toEqual({ restored: 2 });
    expect(usePersonBrowse().revision.value).toBe(revision + 1);
    // The grid reloaded its rows and re-queried the undo state.
    expect(getPersonsPage).toHaveBeenCalledTimes(2);
    expect(hasPersonMergeUndo).toHaveBeenCalledTimes(2);
  });

  it('shows an error toast when the merge fails', async () => {
    const second = { id: 8, name: 'Person 8', count: 4, thumbnail: null };
    getPersonsPage.mockResolvedValue({ persons: [CLUSTER, second], has_more: false, total: 2 });
    mergePersonsBatch.mockRejectedValue(new Error('merge failed'));

    const wrapper = mountGrid();
    await flushPromises();
    await wrapper.find('[data-testid="cluster-check-7"]').trigger('click');
    await wrapper.find('[data-testid="cluster-check-8"]').trigger('click');
    await flushPromises();
    await wrapper.find('[data-testid="merge-button"]').trigger('click');
    wrapper.findComponent(PersonMergeDialog).vm.$emit('confirm', { targetId: 7, newName: null });
    await flushPromises();
    await flushPromises();

    const errorToast = useToast().items.find((item) => item.type === 'error');
    expect(errorToast).toBeTruthy();
    expect(errorToast.message).toContain('merge failed');
    // Nothing was merged, so the dialog stays open for another try.
    expect(wrapper.emitted('merged')).toBeFalsy();
    expect(wrapper.findComponent(PersonMergeDialog).exists()).toBe(true);
  });

  it('shows an error toast when the undo fails', async () => {
    hasPersonMergeUndo.mockResolvedValue(true);
    undoLastPersonMerge.mockRejectedValue(new Error('undo failed'));

    const wrapper = mountGrid();
    await flushPromises();
    await wrapper.find('[data-testid="undo-button"]').trigger('click');
    await flushPromises();
    await flushPromises();

    const errorToast = useToast().items.find((item) => item.type === 'error');
    expect(errorToast).toBeTruthy();
    expect(errorToast.message).toContain('undo failed');
    expect(wrapper.emitted('undone')).toBeFalsy();
  });

  it('drops the selection when the sort order changes', async () => {
    const wrapper = mountGrid();
    await flushPromises();
    await wrapper.find('[data-testid="cluster-check-7"]').trigger('click');
    await flushPromises();
    expect(wrapper.find('[data-testid="selection-toolbar"]').exists()).toBe(true);

    config.settings.personSort = 1;
    await flushPromises();
    await flushPromises();
    // The picked persons may not even be in the new order, so the selection
    // goes with the old rows - otherwise the merge would swallow persons
    // that the dialog never showed.
    expect(wrapper.find('[data-testid="selection-toolbar"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="merge-button"]').exists()).toBe(false);
  });

  it('select mode turns the whole cell into its checkbox', async () => {
    const wrapper = mountGrid();
    await flushPromises();
    await wrapper.find('[data-testid="select-mode-toggle"]').trigger('click');
    expect(wrapper.find('[data-testid="select-mode-toggle"]').classes()).toContain('btn-primary');

    await wrapper.find('[data-testid="cluster-cell-7"]').trigger('click');
    await flushPromises();
    // No drill-down: the click selected the cluster instead.
    expect(wrapper.emitted('open-person')).toBeFalsy();
    expect(wrapper.find('[data-testid="selection-toolbar"]').exists()).toBe(true);

    // Exiting select mode clears the selection with it.
    await wrapper.find('[data-testid="select-mode-toggle"]').trigger('click');
    expect(wrapper.find('[data-testid="selection-toolbar"]').exists()).toBe(false);
  });

  it('right-click offers the two-click merge into any survivor', async () => {
    const second = { id: 8, name: 'Bob', count: 3, thumbnail: null };
    getPersonsPage.mockResolvedValue({ persons: [CLUSTER, second], has_more: false, total: 2 });
    hasPersonMergeUndo.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    mergePersonsBatch.mockResolvedValue({
      batch_id: 'b1', target_id: 8, merged_persons: 1, moved_faces: 2,
    });
    const revision = usePersonBrowse().revision.value;
    // The survivor picker covers the WHOLE library (getPersons), not just the
    // loaded grid page: the right target is usually not on screen yet.
    const third = { id: 9, name: 'Carol', count: 1, thumbnail: null };
    getPersons.mockResolvedValue([CLUSTER, second, third]);

    const wrapper = mountGrid();
    await flushPromises();
    await wrapper.find('[data-testid="cluster-cell-7"]').trigger('contextmenu');
    expect(wrapper.find('[data-testid="cell-menu"]').exists()).toBe(true);

    await wrapper.find('[data-testid="cell-menu-merge-into"]').trigger('click');
    const dialog = wrapper.findComponent(MergeIntoDialog);
    expect(dialog.exists()).toBe(true);
    expect(dialog.props('source').id).toBe(7);
    await flushPromises();
    expect(dialog.props('clusters').map((cluster) => cluster.id)).toEqual([8, 9]);

    dialog.vm.$emit('confirm', { targetId: 8 });
    await flushPromises();
    await flushPromises();
    expect(mergePersonsBatch).toHaveBeenCalledWith([7], 8, null);
    expect(wrapper.emitted('merged')[0][0]).toEqual({
      batch_id: 'b1', target_id: 8, merged_persons: 1, moved_faces: 2,
    });
    expect(usePersonBrowse().revision.value).toBe(revision + 1);
    expect(wrapper.findComponent(MergeIntoDialog).exists()).toBe(false);
  });

  it('right-click confirms an unreviewed cluster and skips a reviewed one', async () => {
    const reviewed = { ...CLUSTER, reviewed_at: 12345 };
    getPersonsPage.mockResolvedValue({ persons: [reviewed], has_more: false, total: 1 });

    const wrapper = mountGrid();
    await flushPromises();
    expect(wrapper.find('[data-testid="reviewed-badge"]').exists()).toBe(true);

    await wrapper.find('[data-testid="cluster-cell-7"]').trigger('contextmenu');
    const confirmButton = wrapper.find('[data-testid="cell-menu-confirm"]');
    expect(confirmButton.element.disabled).toBe(true);

    // An unreviewed cluster gets a working confirm action.
    mounted.unmount();
    mounted = null;
    getPersonsPage.mockResolvedValue({ persons: [{ ...CLUSTER, reviewed_at: null }], has_more: false, total: 1 });
    const second = mountGrid();
    await flushPromises();
    await second.find('[data-testid="cluster-cell-7"]').trigger('contextmenu');
    await second.find('[data-testid="cell-menu-confirm"]').trigger('click');
    await flushPromises();
    expect(confirmPerson).toHaveBeenCalledWith(7);
    expect(usePersonBrowse().revision.value).toBeGreaterThan(0);
  });
});

