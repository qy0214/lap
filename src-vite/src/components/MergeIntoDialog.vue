<template>
  <ModalDialog :title="$t('menu.person.merge_dialog_title')" @cancel="emit('cancel')">
    <!-- The one-flow merge: pick a survivor from the whole library. The list
         is searchable so a big library stays two clicks. -->
    <input
      data-testid="merge-into-search"
      type="text"
      class="input input-sm w-full"
      :placeholder="$t('menu.person.merge_target_search')"
      v-model="query"
    />

    <div class="mt-2 max-h-64 overflow-y-auto flex flex-col gap-0.5">
      <label
        v-for="cluster in filteredClusters"
        :key="cluster.id"
        class="flex items-center gap-2 px-2 py-1 rounded cursor-pointer hover:bg-base-200"
      >
        <input
          type="radio"
          name="merge-into-target"
          :value="cluster.id"
          v-model="targetId"
          :data-testid="'merge-target-' + cluster.id"
        />
        <!-- The picker has to identify people by their face, not by name alone. -->
        <img
          v-if="cluster.thumbnail"
          :src="'data:image/jpeg;base64,' + cluster.thumbnail"
          :alt="cluster.name || ''"
          class="w-8 h-8 rounded object-cover shrink-0"
        />
        <div
          v-else
          class="w-8 h-8 rounded bg-base-300/40 shrink-0 flex items-center justify-center"
        >
          <IconPerson class="w-4 h-4 text-base-content/30" />
        </div>
        <span class="text-xs truncate">
          {{ cluster.name || $t('menu.person.unnamed') }}
        </span>
        <span class="ml-auto text-[10px] text-base-content/40 shrink-0">
          {{ (cluster.count || 0).toLocaleString() }}
        </span>
      </label>
      <p
        v-if="!filteredClusters.length"
        class="py-4 text-center text-xs text-base-content/40"
      >
        {{ $t('menu.person.grid_empty_search') }}
      </p>
    </div>

    <div class="mt-4 flex justify-end gap-2">
      <button
        data-testid="merge-cancel"
        class="btn btn-xs btn-ghost"
        :disabled="busy"
        @click="emit('cancel')"
      >
        {{ $t('menu.person.merge_dialog_cancel') }}
      </button>
      <button
        data-testid="merge-confirm"
        class="btn btn-xs btn-primary"
        :disabled="busy || targetId === null"
        @click="confirm()"
      >
        {{ $t('menu.person.merge_dialog_confirm') }}
      </button>
    </div>
  </ModalDialog>
</template>

<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { IconPerson } from '@/common/icons';
import ModalDialog from '@/components/ModalDialog.vue';

type Cluster = {
  id: number;
  name: string | null;
  count: number | null;
  thumbnail: string | null;
};

const props = defineProps<{
  source: Cluster;
  clusters: Cluster[];
  busy?: boolean;
}>();

const emit = defineEmits<{
  (event: 'confirm', payload: { targetId: number }): void;
  (event: 'cancel'): void;
}>();

const query = ref('');
const targetId = ref<number | null>(null);

const filteredClusters = computed(() => {
  const needle = query.value.trim().toLowerCase();
  if (!needle) return props.clusters;
  return props.clusters.filter((cluster) =>
    (cluster.name || '').toLowerCase().includes(needle),
  );
});

// Reopening the dialog for another source must reset the search and the pick.
watch(
  () => props.source.id,
  () => {
    query.value = '';
    targetId.value = null;
  },
  { immediate: true },
);

function confirm() {
  if (targetId.value === null) return;
  emit('confirm', { targetId: targetId.value });
}
</script>
