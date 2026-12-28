<template>
  <div data-testid="scenario-grid" class="grow overflow-y-auto px-3 pb-6 pt-3 bg-base-200">
    <div class="grid gap-3" style="grid-template-columns: repeat(auto-fill, minmax(200px, 1fr))">
      <button
        v-for="cluster in displayed"
        :key="cluster.id"
        :data-testid="'scenario-cell-' + cluster.id"
        type="button"
        class="relative text-left rounded overflow-hidden bg-base-100/70 ring-1 ring-base-content/10 hover:ring-primary"
        @click="emit('open-scenario', cluster)"
        @contextmenu.prevent="emit('scene-menu', cluster, $event)"
      >
        <div v-if="cluster.cover_file_id && !failed.has(cluster.id)" class="h-24 bg-base-300/40">
          <img
            :src="getSceneCoverUrl(cluster.cover_file_id)"
            class="w-full h-full object-cover"
            loading="lazy"
            decoding="async"
            alt=""
            @error="failed.add(cluster.id)"
          />
        </div>
        <div v-else class="flex items-center justify-center h-24 bg-base-300/40 text-xs text-base-content/40">
          {{ $t('menu.person.scenario_no_cover') }}
        </div>
        <div class="px-2 py-1.5 min-w-0">
          <div class="text-xs truncate">
            {{ cluster.name || $t('menu.person.scenario_unnamed') }}
          </div>
          <div class="text-[10px] text-base-content/50 flex items-center gap-1">
            <span>{{ (cluster.photo_count || 0).toLocaleString() }}</span>
            <span
              v-if="cluster.reviewed"
              data-testid="scene-reviewed-badge"
              class="text-success"
              :title="$t('menu.person.cluster_confirmed')"
            >✓</span>
          </div>
        </div>
      </button>
      <div
        v-if="displayed.length < clusters.length"
        ref="sentinel"
        data-testid="scenario-sentinel"
        class="h-10"
      ></div>
    </div>
    <div v-if="!clusters.length && !loading" class="py-10 text-center text-sm text-base-content/40">
      {{ $t('menu.person.scenario_empty') }}
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { getSceneCoverUrl } from '@/common/utils';

const props = defineProps({
  clusters: { type: Array as () => any[], default: () => [] },
  loading: { type: Boolean, default: false },
});
const emit = defineEmits(['open-scenario', 'scene-menu']);

// Incremental rendering: a big library holds thousands of scenes, and one
// synchronous render of every card (plus its cover image) froze the window.
// Cards appear in chunks; the observer appends the next chunk as the user
// scrolls near the bottom.
const CHUNK_SIZE = 100;
const visibleCount = ref(CHUNK_SIZE);
const sentinel = ref<HTMLElement | null>(null);
const failed = ref(new Set<number>());
const displayed = computed(() => props.clusters.slice(0, visibleCount.value));

watch(
  () => props.clusters,
  () => {
    visibleCount.value = CHUNK_SIZE;
    failed.value = new Set<number>();
  },
);

let observer: IntersectionObserver | null = null;
onMounted(() => {
  observer = new IntersectionObserver(
    (entries) => {
      if (entries.some((entry) => entry.isIntersecting)) {
        visibleCount.value = Math.min(visibleCount.value + CHUNK_SIZE, props.clusters.length);
      }
    },
    { rootMargin: '600px' },
  );
  if (sentinel.value) observer.observe(sentinel.value);
});
watch(sentinel, (el, prev) => {
  if (prev && observer) observer.unobserve(prev);
  if (el && observer) observer.observe(el);
});
onBeforeUnmount(() => observer?.disconnect());
</script>
