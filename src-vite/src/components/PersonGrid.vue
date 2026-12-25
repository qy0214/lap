<template>
  <div class="relative flex-1 flex flex-col overflow-hidden bg-base-200">
    <!-- selection toolbar -->
    <div
      v-if="selectedIds.size"
      data-testid="selection-toolbar"
      class="flex-none flex items-center gap-2 px-3 py-2 border-b border-base-content/10 bg-base-200/90 backdrop-blur"
    >
      <span class="text-xs text-base-content/70">
        {{ $t('menu.person.grid_selected_count', { count: selectedIds.size }) }}
      </span>
      <button class="btn btn-xs btn-ghost" @click="clearSelection()">
        {{ $t('menu.person.grid_clear_selection') }}
      </button>
      <button class="btn btn-xs btn-ghost" :disabled="!canUndo" @click="undoMerge()">
        {{ $t('menu.person.undo_merge') }}
      </button>
    </div>

    <!-- cluster grid -->
    <div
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
              {{ cluster.name || $t('menu.person.grid_unnamed') }}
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
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { IconPerson } from '@/common/icons';
import { PERSON_PAGE_SIZE } from '@/common/constants';
import { config } from '@/common/config';
import { usePersonBrowse } from '@/composables/usePersonBrowse';
import {
  getPersonsPage,
  hasPersonMergeUndo,
  undoLastPersonMerge,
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
}>();

const toast = useToast();
const { search } = usePersonBrowse();

const clusters = ref<Cluster[]>([]);
const total = ref(0);
const hasMore = ref(false);
const loading = ref(false);
const loadingMore = ref(false);
const selectedIds = ref<Set<number>>(new Set());
const canUndo = ref(false);

// The merge dialog shows the picked clusters and waits while the merge runs.
const selectedClusters = computed(() =>
  clusters.value.filter((cluster) => selectedIds.value.has(cluster.id)),
);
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
    total.value = page.total || 0;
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

async function refreshUndoState() {
  canUndo.value = await hasPersonMergeUndo();
}

async function undoMerge() {
  try {
    const restored = await undoLastPersonMerge();
    if (restored > 0) {
      toast.success(String(restored));
      await loadClusters(true);
      await refreshUndoState();
    }
  } catch (error) {
    // The undo command rejects on a backend failure, so the user has to be
    // told - otherwise the click looks like it did nothing.
    toast.error(String(error));
  }
}

watch(
  () => search.value,
  () => {
    // The picked persons may not even be in the new result, so the selection
    // is dropped together with the old rows.
    clearSelection();
    void loadClusters(true);
  },
);

watch(
  () => config.settings.personSort,
  () => {
    void loadClusters(true);
  },
);

onMounted(() => {
  void loadClusters(true);
  void refreshUndoState();
});
</script>
