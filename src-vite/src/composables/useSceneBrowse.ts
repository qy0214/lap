import { computed, effectScope, ref, watch } from 'vue';
import { config } from '@/common/config';
import { SIDEBAR } from '@/common/constants';

export type SceneBrowseLevel = 'grid' | 'photos';

// Scene clustering has its own sidebar section, so it gets its own browse
// level: the cluster grid and the "photos of one scene" layer are peers of
// the person grid / person photos, not a toggle inside the people section.
// Session state only — never written to disk (same reasoning as
// usePersonBrowse).
const level = ref<SceneBrowseLevel>('grid');
const revision = ref(0);

const watcherScope = effectScope(true);
let watchersRegistered = false;

function registerWatchers() {
  if (watchersRegistered) return;
  watchersRegistered = true;
  watcherScope.run(() => {
    // Leaving the section always returns to the cluster grid.
    watch(
      () => config.main.sidebarIndex,
      () => {
        level.value = 'grid';
      },
    );

    // Another library means another set of scenes.
    watch(
      () => config.libraryChangedVersion,
      () => {
        level.value = 'grid';
        revision.value += 1;
      },
    );
  });
}

export function useSceneBrowse() {
  registerWatchers();

  const showGrid = computed(
    () => config.main.sidebarIndex === SIDEBAR.SCENE && level.value === 'grid',
  );

  function openPhotos() {
    level.value = 'photos';
  }

  function backToGrid() {
    level.value = 'grid';
  }

  /** Tell the grid that the cluster list changed (rebuild, rename, confirm). */
  function invalidateClusters() {
    revision.value += 1;
  }

  return {
    level,
    showGrid,
    openPhotos,
    backToGrid,
    revision,
    invalidateClusters,
  };
}
