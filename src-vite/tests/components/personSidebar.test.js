import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, shallowMount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createI18n } from 'vue-i18n';

const { invoke, getPersonsPage, mergePersons, undoLastPersonMerge, assignFacesToPerson } =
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
  hasPersonMergeUndo: async () => false,
}));

import Person from '@/components/Person.vue';
import { usePersonBrowse } from '@/composables/usePersonBrowse';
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

describe('Person sidebar cluster invalidation', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    usePersonBrowse().reset();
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
