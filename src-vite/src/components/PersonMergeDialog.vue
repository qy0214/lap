<template>
  <ModalDialog :title="$t('menu.person.merge_dialog_title')" @cancel="emit('cancel')">
    <div class="flex flex-col gap-1">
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
        <!-- The picker has to identify people by their face, not by name alone. -->
        <img
          v-if="cluster.thumbnail"
          :src="'data:image/jpeg;base64,' + cluster.thumbnail"
          :alt="cluster.name || ''"
          :data-testid="'merge-thumb-' + cluster.id"
          class="w-8 h-8 rounded object-cover shrink-0"
        />
        <div
          v-else
          :data-testid="'merge-thumb-' + cluster.id"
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
    </div>

    <div class="mt-3">
      <label class="text-xs text-base-content/60" for="merge-name">
        {{ $t('menu.person.merge_dialog_name') }}
      </label>
      <input
        id="merge-name"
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

// The cluster array is replaced on every reload of the grid, so the reset
// is keyed on the cluster ids. A new array with the same clusters must not
// throw away what the user typed or the survivor they picked.
watch(
  () => props.clusters.map((cluster) => cluster.id).join(','),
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
