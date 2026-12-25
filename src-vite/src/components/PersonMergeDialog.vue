<template>
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/40 p-4">
    <div class="w-full max-w-md rounded-box bg-base-100 p-4 shadow-xl">
      <h3 class="text-sm font-medium mb-3">{{ $t('menu.person.merge_dialog_title') }}</h3>

      <div class="max-h-64 overflow-y-auto flex flex-col gap-1">
        <label
          v-for="cluster in clusters"
          :key="cluster.id"
          class="flex items-center gap-2 px-2 py-1 rounded cursor-pointer hover:bg-base-200"
        >
          <input
            type="radio"
            name="merge-target"
            :value="cluster.id"
            v-model="targetId"
            :data-testid="'merge-target-' + cluster.id"
          />
          <span class="text-xs truncate">
            {{ cluster.name || $t('menu.person.grid_unnamed') }}
          </span>
          <span class="ml-auto text-[10px] text-base-content/40 shrink-0">
            {{ (cluster.count || 0).toLocaleString() }}
          </span>
        </label>
      </div>

      <div class="mt-3">
        <label class="text-xs text-base-content/60">
          {{ $t('menu.person.merge_dialog_name') }}
        </label>
        <input
          data-testid="merge-name-input"
          type="text"
          class="input input-sm w-full mt-1"
          :placeholder="currentName"
          v-model="name"
          maxlength="255"
        />
        <p class="mt-1 text-[10px] text-base-content/40">
          {{ $t('menu.person.merge_dialog_name_hint') }}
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
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, ref, watch } from 'vue';

type Cluster = {
  id: number;
  name: string | null;
  count: number | null;
  thumbnail: string | null;
};

const props = defineProps<{
  clusters: Cluster[];
  busy?: boolean;
}>();

const emit = defineEmits<{
  (event: 'confirm', payload: { targetId: number; newName: string | null }): void;
  (event: 'cancel'): void;
}>();

const targetId = ref<number | null>(null);
const name = ref('');

// The cluster with the most faces is the natural survivor, so it is the
// default choice.
const suggestedTargetId = computed(() => {
  let best: number | null = props.clusters[0]?.id ?? null;
  let bestCount = -1;
  for (const cluster of props.clusters) {
    const count = cluster.count || 0;
    if (count > bestCount) {
      bestCount = count;
      best = cluster.id;
    }
  }
  return best;
});

const currentName = computed(() => {
  const target = props.clusters.find((cluster) => cluster.id === targetId.value);
  return target?.name || '';
});

watch(
  () => props.clusters,
  () => {
    targetId.value = suggestedTargetId.value;
    name.value = '';
  },
  { immediate: true },
);

function confirm() {
  if (targetId.value === null) return;
  const trimmed = name.value.trim();
  // An empty field keeps the inherited name; only a real rename marks the
  // survivor as user authored.
  const newName = trimmed || null;
  emit('confirm', { targetId: targetId.value, newName });
}
</script>
