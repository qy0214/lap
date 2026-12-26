<template>
  <div data-testid="scenario-grid" class="grow overflow-y-auto px-3 pb-6 pt-3 bg-base-200">
    <div class="grid gap-3" style="grid-template-columns: repeat(auto-fill, minmax(200px, 1fr))">
      <button
        v-for="cluster in clusters"
        :key="cluster.id"
        :data-testid="'scenario-cell-' + cluster.id"
        type="button"
        class="text-left rounded overflow-hidden bg-base-100/70 ring-1 ring-base-content/10 hover:ring-primary"
        @click="emit('open-scenario', cluster)"
      >
        <div v-if="cluster.cover_file_id" class="flex items-center justify-center h-24 bg-base-300/40 text-xs text-base-content/40">
          <span>#{{ cluster.cover_file_id }}</span>
        </div>
        <div class="px-2 py-1.5 min-w-0">
          <div class="text-xs truncate">{{ cluster.label }}</div>
          <div class="text-[10px] text-base-content/50">
            {{ (cluster.photo_count || 0).toLocaleString() }} · {{ cluster.folder_key || '' }}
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
const emit = defineEmits(['open-scenario']);
</script>
