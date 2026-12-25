import { computed, ref, watch } from 'vue';
import { config, libConfig } from '@/common/config';
import { SIDEBAR } from '@/common/constants';

export type PersonBrowseLevel = 'grid' | 'photos';

// Session state, not configuration: the browse level and the shared search
// term must not be written to disk, so they live here instead of libConfig.
const level = ref<PersonBrowseLevel>('grid');
const search = ref('');
// Bumped whenever the cluster list changed elsewhere (a merge, an undo), so
// the people sidebar can reload without the grid knowing about it.
const revision = ref(0);

// Leaving the people section always returns to the cluster grid, so the
// section always opens on "all clusters" rather than on whoever was selected
// last.
watch(
  () => config.main.sidebarIndex,
  () => {
    level.value = 'grid';
  },
);

watch(
  () => libConfig._libraryId,
  () => {
    level.value = 'grid';
    search.value = '';
  },
);

export function usePersonBrowse() {
  const showGrid = computed(
    () => config.main.sidebarIndex === SIDEBAR.PERSON && level.value === 'grid',
  );

  /**
   * Open a person's photo layer. Writing `libConfig.person.id` is what makes
   * the content area load that person's files, so the grid and the sidebar
   * use the same entry point.
   */
  function openPerson(personId: number, personName?: string | null) {
    if (!libConfig.person) {
      libConfig.person = { id: null, name: null };
    }
    libConfig.person.id = personId;
    libConfig.person.name = personName ?? null;
    level.value = 'photos';
  }

  function backToGrid() {
    level.value = 'grid';
  }

  function reset() {
    level.value = 'grid';
    search.value = '';
  }

  /** Tell the other panels that the cluster list changed. */
  function invalidateClusters() {
    revision.value += 1;
  }

  return {
    level,
    search,
    showGrid,
    openPerson,
    backToGrid,
    reset,
    revision,
    invalidateClusters,
  };
}
