import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, shallowMount } from '@vue/test-utils';
import { nextTick } from 'vue';
import { createPinia, setActivePinia } from 'pinia';
import { createI18n } from 'vue-i18n';

const { invoke, getPersonsPage, mergePersons, undoLastPersonMerge, assignFacesToPerson, hasPersonMergeUndo } =
  vi.hoisted(() => ({
    invoke: vi.fn(async () => null),
    getPersonsPage: vi.fn(async () => ({
      persons: [{ id: 1, name: 'Source', count: 3, thumbnail: null }],
      has_more: false,
      total: 1,
    })),
    mergePersons: vi.fn(async () => 3),
    undoLastPersonMerge: vi.fn(async () => 1),
    assignFacesToPerson: vi.fn(async () => null),
    hasPersonMergeUndo: vi.fn(async () => false),
  }));

vi.mock('@tauri-apps/api/core', () => ({ invoke, Channel: class {} }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@/common/api', () => ({
  getPersonsPage,
  mergePersons,
  undoLastPersonMerge,
  assignFacesToPerson,
  renamePerson: async () => null,
  deletePerson: async () => null,
  indexFaces: async () => null,
  cancelFaceIndex: async () => null,
  isFaceIndexing: async () => [false, null],
  listenFaceIndexProgress: async () => () => {},
  listenFaceIndexFinished: async () => () => {},
  listenClusterProgress: async () => () => {},
  resetFaces: async () => null,
  getFaceStats: async () => null,
  getUnassignedFacesPage: async () => [],
  getUnassignedFaceCount: async () => 0,
  hasPersonMergeUndo,
}));

import Person from '@/components/Person.vue';
import { usePersonBrowse } from '@/composables/usePersonBrowse';
import { useToast } from '@/common/toast';
import en from '@/locales/en.json';

const PERSON = { id: 1, name: 'Source', count: 3, thumbnail: null };
const TARGET = { id: 2, name: 'Target', count: 5, thumbnail: null };

function mountPanel() {
  const i18n = createI18n({
    legacy: false,
    locale: 'en',
    missingWarn: false,
    fallbackWarn: false,
    messages: { en },
  });
  return shallowMount(Person, {
    props: { titlebar: 'People' },
    global: { plugins: [i18n] },
  });
}

// The "undo last merge" entry of the panel menu.
function undoMenuItem(wrapper) {
  return wrapper.vm.personPanelMenuItems.find(
    (item) => item.label === en.menu.person.undo_merge,
  );
}

describe('Person sidebar cluster invalidation', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    usePersonBrowse().reset();
    hasPersonMergeUndo.mockReset();
    hasPersonMergeUndo.mockResolvedValue(false);
    mergePersons.mockReset();
    mergePersons.mockResolvedValue(3);
    undoLastPersonMerge.mockReset();
    undoLastPersonMerge.mockResolvedValue(1);
    // The toast store is shared between the cases.
    useToast().items.splice(0);
  });

  it('invalidates the shared revision after a merge, so the grid reloads', async () => {
    const wrapper = mountPanel();
    await flushPromises();

    const revision = usePersonBrowse().revision.value;
    wrapper.vm.mergeSource = PERSON;
    wrapper.vm.mergeTarget = TARGET;
    await wrapper.vm.confirmMergePersons();

    expect(mergePersons).toHaveBeenCalledWith(1, 2);
    expect(usePersonBrowse().revision.value).toBe(revision + 1);
  });

  it('invalidates the shared revision after an undo', async () => {
    const wrapper = mountPanel();
    await flushPromises();

    const revision = usePersonBrowse().revision.value;
    await wrapper.vm.clickUndoMerge();

    expect(undoLastPersonMerge).toHaveBeenCalled();
    expect(usePersonBrowse().revision.value).toBe(revision + 1);
  });

  it('enables the undo entry point after the cluster grid merged', async () => {
    const wrapper = mountPanel();
    await flushPromises();
    // Without a merge in the history there is nothing to undo.
    expect(undoMenuItem(wrapper).disabled).toBe(true);

    // The cluster grid merged something: the shared revision changes and the
    // merge history is not empty now.
    hasPersonMergeUndo.mockResolvedValue(true);
    usePersonBrowse().invalidateClusters();
    await flushPromises();
    await flushPromises();

    // Without the undo state following the revision the menu item would stay
    // disabled and the merge would have no undo entry point at all.
    expect(undoMenuItem(wrapper).disabled).toBe(false);
  });

  it('stays on the cluster grid after a merge', async () => {
    const wrapper = mountPanel();
    await flushPromises();
    expect(usePersonBrowse().level.value).toBe('grid');

    // The source was the selected person, so the sidebar would follow the
    // survivor - but on the cluster grid there is no photo layer to switch.
    wrapper.vm.selectedPerson = PERSON;
    wrapper.vm.mergeSource = PERSON;
    wrapper.vm.mergeTarget = TARGET;
    await wrapper.vm.confirmMergePersons();

    expect(mergePersons).toHaveBeenCalledWith(1, 2);
    expect(usePersonBrowse().level.value).toBe('grid');
  });

  it('renames a person without leaving the cluster grid', async () => {
    const wrapper = mountPanel();
    await flushPromises();
    expect(usePersonBrowse().level.value).toBe('grid');

    wrapper.vm.startRenamePerson(PERSON);
    await nextTick();

    expect(wrapper.vm.isRenamingPerson).toBe(true);
    expect(wrapper.vm.selectedPerson.id).toBe(PERSON.id);
    // The rename must not open the person's photo layer.
    expect(usePersonBrowse().level.value).toBe('grid');
  });

  it('shows an error toast when the sidebar merge fails', async () => {
    mergePersons.mockRejectedValueOnce(new Error('merge failed'));
    const wrapper = mountPanel();
    await flushPromises();

    const revision = usePersonBrowse().revision.value;
    wrapper.vm.mergeSource = PERSON;
    wrapper.vm.mergeTarget = TARGET;
    await wrapper.vm.confirmMergePersons();

    const errorToast = useToast().items.find((item) => item.type === 'error');
    expect(errorToast).toBeTruthy();
    expect(errorToast.message).toContain('merge failed');
    // Nothing was merged, so the cluster list did not change.
    expect(usePersonBrowse().revision.value).toBe(revision);
  });

  it('shows an error toast when the sidebar undo fails', async () => {
    undoLastPersonMerge.mockRejectedValueOnce(new Error('undo failed'));
    const wrapper = mountPanel();
    await flushPromises();

    await wrapper.vm.clickUndoMerge();

    const errorToast = useToast().items.find((item) => item.type === 'error');
    expect(errorToast).toBeTruthy();
    expect(errorToast.message).toContain('undo failed');
  });

  it('invalidates the shared revision after assigning pending faces', async () => {
    const wrapper = mountPanel();
    await flushPromises();

    const revision = usePersonBrowse().revision.value;
    wrapper.vm.selectedFaceIds = new Set([11]);
    await wrapper.vm.assignSelected(2, '');

    expect(assignFacesToPerson).toHaveBeenCalled();
    expect(usePersonBrowse().revision.value).toBe(revision + 1);
  });
});
