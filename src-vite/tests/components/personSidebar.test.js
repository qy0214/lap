import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, shallowMount } from '@vue/test-utils';
import { nextTick } from 'vue';
import { createPinia, setActivePinia } from 'pinia';
import { createI18n } from 'vue-i18n';

const { invoke, getPersonsPage, confirmPerson, mergePersons, undoLastPersonMerge, assignFacesToPerson, hasPersonMergeUndo, setPersonsPageDelay } =
  vi.hoisted(() => {
    // The delay the mocked page request waits before it answers.
    let pageDelay = 0;
    return {
    invoke: vi.fn(async () => null),
    getPersonsPage: vi.fn(async (request) => {
      // The backend answers after a round trip. A test that needs the answer
      // to land after the merge handler finished can slow it down.
      if (pageDelay > 0) {
        await new Promise((resolve) => setTimeout(resolve, pageDelay));
      }
      return {
        persons: [{ id: 1, name: 'Source', count: 3, thumbnail: null }],
        has_more: false,
        total: 1,
        // The backend reports whether the person the panel is showing is still
        // visible. A merged source is gone, so the panel must not clear the
        // selection that now points at the survivor.
        selected_person_visible: request && request.refreshSummary
          ? request.refreshSummary.selectedPersonId !== 1
          : undefined,
      };
    }),
    confirmPerson: vi.fn(async () => 1),
    mergePersons: vi.fn(async () => 3),
    undoLastPersonMerge: vi.fn(async () => 1),
    assignFacesToPerson: vi.fn(async () => null),
    hasPersonMergeUndo: vi.fn(async () => false),
    setPersonsPageDelay: (value) => { pageDelay = value; },
    };
  });

vi.mock('@tauri-apps/api/core', () => ({ invoke, Channel: class {} }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@/common/api', () => ({
  getPersonsPage,
  confirmPerson,
  mergePersons,
  undoLastPersonMerge,
  assignFacesToPerson,
  renamePerson: async () => null,
  deletePerson: async () => null,
  indexFaces: async () => null,
  cancelFaceIndex: async () => null,
  isFaceIndexing: async () => [false, null],
  listenFaceIndexProgress: async () => () => {},
  faceModelPackStatus: async () => ({ fast_installed: true, accurate_installed: true, install_dir: 'C:/tmp', license_url: 'https://example.invalid' }),
  faceModelPackInstall: async () => ({}),
  listenFaceModelPackProgress: async () => () => {},
  openExternalUrl: async () => {},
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
import { libConfig } from '@/common/config';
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
    confirmPerson.mockReset();
    confirmPerson.mockResolvedValue(1);
    mergePersons.mockReset();
    mergePersons.mockResolvedValue(3);
    undoLastPersonMerge.mockReset();
    undoLastPersonMerge.mockResolvedValue(1);
    // The toast store is shared between the cases.
    useToast().items.splice(0);
    setPersonsPageDelay(0);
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

  it('follows the survivor after a merge on the photo level', async () => {
    // The list reload answers after the merge handler is done, so the
    // reload sees the scope that is current when it is sent.
    setPersonsPageDelay(20);
    const wrapper = mountPanel();
    await flushPromises();

    // The user is looking at the photos of the person that gets merged.
    usePersonBrowse().openPerson(PERSON.id, PERSON.name);
    await nextTick();
    await flushPromises();
    expect(usePersonBrowse().level.value).toBe('photos');

    wrapper.vm.selectedPerson = PERSON;
    wrapper.vm.mergeSource = PERSON;
    wrapper.vm.mergeTarget = TARGET;
    await wrapper.vm.confirmMergePersons();
    await new Promise((resolve) => setTimeout(resolve, 40));
    await flushPromises();

    // The source is gone, so the scope has to follow the survivor instead of
    // dropping back to the cluster grid: a reload that asks about the merged
    // source would report it as no longer visible and clear the selection.
    expect(libConfig.person.id).toBe(TARGET.id);
    expect(usePersonBrowse().level.value).toBe('photos');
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

  it('confirms a cluster from the sidebar and reloads the person list', async () => {
    const wrapper = mountPanel();
    await flushPromises();
    getPersonsPage.mockClear();

    const button = wrapper.find('button[title="Mark as reviewed"]');
    expect(button.exists()).toBe(true);
    await button.trigger('click');
    await flushPromises();

    expect(confirmPerson).toHaveBeenCalledWith(1);
    expect(getPersonsPage).toHaveBeenCalled();
    expect(useToast().items.some((item) => item.message === en.menu.person.cluster_confirmed)).toBe(true);
  });

  it('shows the confirmed marker instead of a button for a reviewed person', async () => {
    getPersonsPage.mockResolvedValueOnce({
      persons: [{ id: 1, name: 'Source', count: 3, thumbnail: null, reviewed_at: 1 }],
      has_more: false,
      total: 1,
    });
    const wrapper = mountPanel();
    await flushPromises();

    expect(wrapper.find('button[title="Mark as reviewed"]').exists()).toBe(false);
    expect(wrapper.find('[title="Reviewed"]').exists()).toBe(true);
  });
});
