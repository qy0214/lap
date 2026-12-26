<template>
  <div class="relative flex-1 flex flex-col overflow-hidden bg-base-200">
    <!-- selection toolbar -->
    <div
      v-if="selectedIds.size || canUndo"
      data-testid="selection-toolbar"
      class="flex-none flex items-center gap-2 px-3 py-2 border-b border-base-content/10 bg-base-200/90 backdrop-blur"
    >
      <span v-if="selectedIds.size" class="text-xs text-base-content/70">
        {{ $t('menu.person.grid_selected_count', { count: selectedIds.size }) }}
      </span>
      <button
        v-if="selectedIds.size"
        data-testid="merge-button"
        class="btn btn-xs btn-primary"
        :disabled="selectedIds.size < 2"
        @click="mergeDialogOpen = true"
      >
        {{ $t('menu.person.grid_merge') }}
      </button>
      <button v-if="selectedIds.size" class="btn btn-xs btn-ghost" @click="clearSelection()">
        {{ $t('menu.person.grid_clear_selection') }}
      </button>
      <button
        v-if="canUndo"
        data-testid="undo-button"
        class="btn btn-xs btn-ghost"
        :disabled="undoing"
        @click="undoMerge()"
      >
        {{ $t('menu.person.undo_merge') }}
      </button>
    </div>

    <!-- renderer switch (A grid by default, B 3D sphere as an alternate renderer) -->
    <div class="flex-none flex justify-end px-3 py-1">
      <button
        data-testid="sphere-toggle"
        type="button"
        class="btn btn-xs btn-ghost"
        :title="viewMode === 'sphere' ? $t('menu.person.view_grid') : $t('menu.person.view_sphere')"
        @click="viewMode = viewMode === 'sphere' ? 'grid' : 'sphere'"
      >
        {{ viewMode === 'sphere' ? $t('menu.person.view_grid') : $t('menu.person.view_sphere') }}
      </button>
      <button
        data-testid="scenario-toggle"
        type="button"
        class="btn btn-xs btn-ghost"
        @click="toggleScenarios()"
      >
        {{ scenarioMode ? $t('menu.person.view_grid') : $t('menu.person.scenario_view') }}
      </button>
    </div>

    <!-- C: scenario clusters (decoupled from face identity) -->
    <ScenarioGrid
      v-if="scenarioMode"
      :clusters="scenarioClusters"
      :loading="scenarioLoading"
      @open-scenario="(cluster: any) => emit('open-scenario', cluster)"
    />

    <!-- B renderer: 3D sphere; consumes the same clusters + selection + events -->
    <PersonSphere
      v-else-if="viewMode === 'sphere'"
      :clusters="clusters"
      :selected-ids="selectedIds"
      @open-person="openClusterById"
      @toggle-select="toggleSelected"
    />

    <!-- cluster grid (A renderer) -->
    <div
      v-else-if="!scenarioMode"
      data-testid="cluster-grid"
      class="grow overflow-y-auto px-3 pb-6 pt-3"
      @scroll="handleScroll"
    >
      <div
        class="grid gap-3"
        style="grid-template-columns: repeat(auto-fill, minmax(160px, 1fr))"
      >
        <div v-for="cluster in clusters" :key="cluster.id" class="min-w-0">
          <div
            :data-testid="'cluster-cell-' + cluster.id"
            class="relative aspect-square rounded overflow-hidden bg-base-300/40 cursor-pointer"
            :class="selectedIds.has(cluster.id) ? 'ring-2 ring-primary' : ''"
            @click="openCluster(cluster)"
          >
            <img
              v-if="cluster.thumbnail"
              :src="'data:image/jpeg;base64,' + cluster.thumbnail"
              class="w-full h-full object-cover"
              loading="lazy"
              alt=""
            />
            <div v-else class="w-full h-full flex items-center justify-center">
              <IconPerson class="w-8 h-8 text-base-content/30" />
            </div>
            <button
              :data-testid="'cluster-check-' + cluster.id"
              class="absolute top-1 right-1 w-5 h-5 rounded flex items-center justify-center bg-base-100/80 text-[10px] opacity-0 hover:opacity-100 focus:opacity-100"
              :class="selectedIds.has(cluster.id) ? 'opacity-100 bg-primary text-primary-content' : ''"
              :aria-pressed="selectedIds.has(cluster.id)"
              @click.stop="toggleSelected(cluster.id)"
            >
              <span v-if="selectedIds.has(cluster.id)">✓</span>
            </button>
          </div>
          <div class="mt-1 flex items-baseline gap-2 min-w-0">
            <span class="text-xs truncate">
              {{ cluster.name || $t('menu.person.unnamed') }}
            </span>
            <span class="text-[10px] text-base-content/40 shrink-0">
              {{ (cluster.count || 0).toLocaleString() }}
            </span>
          </div>
        </div>
      </div>

      <div
        v-if="!clusters.length && !loading"
        class="py-10 text-center text-sm text-base-content/40"
      >
        {{ search.trim() ? $t('menu.person.grid_empty_search') : $t('menu.person.grid_empty') }}
      </div>
      <div v-if="hasMore" class="py-2 text-center">
        <button
          class="btn btn-xs btn-ghost"
          :disabled="loadingMore"
          @click="loadClusters(false)"
        >
          {{ $t('menu.person.grid_load_more') }}
        </button>
      </div>
    </div>

    <!-- merge dialog -->
    <PersonMergeDialog
      v-if="mergeDialogOpen"
      :clusters="selectedClusters"
      :busy="merging"
      @confirm="confirmMerge"
      @cancel="mergeDialogOpen = false"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { IconPerson } from '@/common/icons';
import { PERSON_PAGE_SIZE } from '@/common/constants';
import { config } from '@/common/config';
import { usePersonBrowse } from '@/composables/usePersonBrowse';
import PersonMergeDialog from '@/components/PersonMergeDialog.vue';
import PersonSphere from '@/components/PersonSphere.vue';
import ScenarioGrid from '@/components/ScenarioGrid.vue';
import {
  getPersonsPage,
  hasPersonMergeUndo,
  mergePersonsBatch,
  undoLastPersonMerge,
  getScenarioClusters,
} from '@/common/api';
import { useToast } from '@/common/toast';

type Cluster = {
  id: number;
  name: string | null;
  count: number | null;
  thumbnail: string | null;
};

const emit = defineEmits<{
  (event: 'open-person', payload: { personId: number; personName: string | null }): void;
  (event: 'merged', payload: {
    batch_id: string;
    target_id: number;
    merged_persons: number;
    moved_faces: number;
  }): void;
  (event: 'undone', payload: { restored: number }): void;
  (event: 'open-scenario', payload: any): void;
}>();

const toast = useToast();
const { search, revision, invalidateClusters } = usePersonBrowse();

const clusters = ref<Cluster[]>([]);
const hasMore = ref(false);
const loading = ref(false);
const loadingMore = ref(false);
const selectedIds = ref<Set<number>>(new Set());
const viewMode = ref<'grid' | 'sphere'>('grid');
const scenarioMode = ref(false);
const scenarioClusters = ref<any[]>([]);
const scenarioLoading = ref(false);

async function toggleScenarios() {
  scenarioMode.value = !scenarioMode.value;
  if (!scenarioMode.value) return;
  scenarioLoading.value = true;
  try {
    scenarioClusters.value = await getScenarioClusters();
  } finally {
    scenarioLoading.value = false;
  }
}
const canUndo = ref(false);
// The undo command pops the newest merge batch, so a second request while
// the first one is still running would undo a second batch.
const undoing = ref(false);

// The merge dialog shows the picked clusters and waits while the merge runs.
const selectedClusters = computed(() =>
  clusters.value.filter((cluster) => selectedIds.value.has(cluster.id)),
);
const mergeDialogOpen = ref(false);
const merging = ref(false);

let loadToken = 0;

async function loadClusters(reset = true) {
  // An append must not start while another load is in flight: it would take
  // its offset from a list that the running load is about to replace.
  if (!reset && (loading.value || loadingMore.value || !hasMore.value)) return;
  const token = ++loadToken;
  if (reset) {
    loading.value = true;
    // A reset supersedes an append that is still running, so its busy flag
    // goes with it.
    loadingMore.value = false;
    // The old rows and the old "has more" flag belong to the previous
    // query, so they must not survive into the new result.
    clusters.value = [];
    hasMore.value = false;
  } else {
    loadingMore.value = true;
  }
  try {
    // The offset always comes from the list that is on screen right now.
    const offset = reset ? 0 : clusters.value.length;
    const page = await getPersonsPage({
      sort: config.settings.personSort,
      offset,
      limit: PERSON_PAGE_SIZE,
      search: search.value.trim(),
      refreshSummary: null,
    });
    if (token !== loadToken || !page) return;
    const rows = (page.persons || []) as Cluster[];
    clusters.value = reset ? rows : [...clusters.value, ...rows];
    hasMore.value = Boolean(page.has_more);
  } finally {
    if (token === loadToken) {
      loading.value = false;
      loadingMore.value = false;
    }
  }
}

function handleScroll(event: Event) {
  const element = event.currentTarget as HTMLElement;
  if (element.scrollHeight - element.scrollTop - element.clientHeight < 400) {
    void loadClusters(false);
  }
}

function toggleSelected(clusterId: number) {
  const next = new Set(selectedIds.value);
  if (next.has(clusterId)) {
    next.delete(clusterId);
  } else {
    next.add(clusterId);
  }
  selectedIds.value = next;
}

function clearSelection() {
  selectedIds.value = new Set();
}

function openCluster(cluster: Cluster) {
  emit('open-person', { personId: cluster.id, personName: cluster.name });
}

function openClusterById(personId: number) {
  const cluster = clusters.value.find((item) => item.id === personId);
  if (cluster) openCluster(cluster);
}

async function refreshUndoState() {
  canUndo.value = await hasPersonMergeUndo();
}

async function confirmMerge(payload: { targetId: number; newName: string | null }) {
  const targetId = payload.targetId;
  const sourceIds = [...selectedIds.value].filter((id) => id !== targetId);
  if (!sourceIds.length) return;
  merging.value = true;
  try {
    const outcome = await mergePersonsBatch(sourceIds, targetId, payload.newName);
    if (!outcome) return;
    mergeDialogOpen.value = false;
    clearSelection();
    // The revision reloads the grid and the sidebar, so the cluster list is
    // fetched exactly once per change. The revision watcher also refreshes
    // the undo state, so the merge is undoable right away.
    invalidateClusters();
    emit('merged', outcome);
  } catch (error) {
    toast.error(String(error));
  } finally {
    merging.value = false;
  }
}

async function undoMerge() {
  // A double click would send two undo commands: the second one would pop
  // the batch before the first one, so the button is disabled instead.
  if (undoing.value) return;
  undoing.value = true;
  try {
    const restored = await undoLastPersonMerge();
    if (restored > 0) {
      // The revision reloads the grid and the sidebar, and it refreshes the
      // undo state as well.
      invalidateClusters();
      emit('undone', { restored });
    }
  } catch (error) {
    // The undo command rejects on a backend failure, so the user has to be
    // told - otherwise the click looks like it did nothing.
    toast.error(String(error));
  } finally {
    undoing.value = false;
  }
}

// The shared search term changes on every keystroke, so the reload is
// debounced like the one in the people sidebar. Without the timer the grid
// is emptied and refetched for every single character.
let searchReloadTimer: ReturnType<typeof setTimeout> | null = null;

watch(
  () => search.value,
  () => {
    // The picked persons may not even be in the new result, so the selection
    // is dropped together with the old rows.
    clearSelection();
    if (searchReloadTimer) clearTimeout(searchReloadTimer);
    searchReloadTimer = setTimeout(() => {
      searchReloadTimer = null;
      void loadClusters(true);
    }, 200);
  },
);

watch(
  () => config.settings.personSort,
  () => {
    // The picked persons may not even be in the new order, so the selection
    // is dropped together with the old rows.
    clearSelection();
    void loadClusters(true);
  },
);

// The sidebar can change the cluster list too (a merge, an undo, a new
// indexing run), so the grid reloads with it.
watch(
  () => revision.value,
  () => {
    void loadClusters(true);
    // The other panel can merge or undo too, so the undo entry point has to
    // follow the same revision - otherwise the grid hides the undo button
    // right after a merge that happened in the sidebar.
    void refreshUndoState();
  },
);

onMounted(() => {
  void loadClusters(true);
  void refreshUndoState();
});

onUnmounted(() => {
  // A pending reload must not fire after the grid is gone.
  if (searchReloadTimer) {
    clearTimeout(searchReloadTimer);
    searchReloadTimer = null;
  }
});
</script>
