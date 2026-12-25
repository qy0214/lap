import { computed, effectScope, ref, watch } from 'vue';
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
// Bumped on every "open person" action, even when the id did not change.
// Writing libConfig.person.id alone does not reload anything, so the content
// area needs a signal that a person was opened.
const openRequest = ref(0);

// The store proxies in @/common/config only work once Pinia is installed, so
// the watchers must not read them while this module is evaluated. They are
// registered on the first usePersonBrowse() call instead, which happens in a
// component setup - after app.use(pinia).
//
// The detached scope keeps them alive for the app's lifetime: a watch created
// inside a component setup is stopped when that component unmounts, and the
// first caller may well be a panel that is only mounted while its section is
// open.
const watcherScope = effectScope(true);
let watchersRegistered = false;

function registerWatchers() {
  if (watchersRegistered) return;
  watchersRegistered = true;
  watcherScope.run(() => {
    // Leaving the people section always returns to the cluster grid, so the
    // section always opens on "all clusters" rather than on whoever was
    // selected last.
    watch(
      () => config.main.sidebarIndex,
      () => {
        level.value = 'grid';
      },
    );

    // Another library means another set of clusters and people, so the browse
    // session starts over.
    watch(
      () => libConfig._libraryId,
      () => {
        level.value = 'grid';
        search.value = '';
      },
    );

    // The selected person can be gone (deleted, filtered out of the list or
    // dropped by a face reset). The photo layer needs a person, so the browse
    // falls back to the cluster grid instead of showing an empty view.
    watch(
      () => libConfig.person?.id ?? null,
      (personId) => {
        if (personId !== null) return;
        if (level.value !== 'photos') return;
        level.value = 'grid';
      },
    );
  });
}

export function usePersonBrowse() {
  registerWatchers();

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
    // The scope changed, so the content area has to load this person's
    // photos - the id alone would not trigger a reload.
    openRequest.value += 1;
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
    openRequest,
    invalidateClusters,
  };
}
