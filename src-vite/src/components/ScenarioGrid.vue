<template>
  <div data-testid="scenario-grid" class="grow overflow-y-auto px-3 pb-6 pt-3 bg-base-200">
    <div class="grid gap-3" style="grid-template-columns: repeat(auto-fill, minmax(200px, 1fr))">
      <button
        v-for="cluster in clusters"
        :key="cluster.id"
        :data-testid="'scenario-cell-' + cluster.id"
        type="button"
        class="relative text-left rounded overflow-hidden bg-base-100/70 ring-1 ring-base-content/10 hover:ring-primary"
        @click="emit('open-scenario', cluster)"
        @contextmenu.prevent="emit('scene-menu', cluster, $event)"
      >
        <div v-if="cluster.thumbnail" class="h-24 bg-base-300/40">
          <img
            :src="'data:image/jpeg;base64,' + cluster.thumbnail"
            class="w-full h-full object-cover"
            alt=""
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
    </div>
    <div v-if="!clusters.length && !loading" class="py-10 text-center text-sm text-base-content/40">
      {{ $t('menu.person.scenario_empty') }}
    </div>
  </div>
</template>

<script setup lang="ts">
defineProps({
  clusters: { type: Array as () => any[], default: () => [] },
  loading: { type: Boolean, default: false },
});
const emit = defineEmits(['open-scenario', 'scene-menu']);
</script>
