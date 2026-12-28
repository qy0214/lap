<template>
  <div v-if="menu" class="fixed inset-0 z-50" @click.self="$emit('close')">
    <div
      class="absolute bg-base-100 rounded-box shadow-xl border border-base-content/10 p-1.5 flex flex-col gap-0.5 min-w-40"
      :style="{ left: menu.x + 'px', top: menu.y + 'px' }"
    >
      <template v-if="!renaming">
        <button class="btn btn-xs btn-ghost justify-start" @click="$emit('rename')">
          {{ $t('menu.person.scene_rename') }}
        </button>
        <button class="btn btn-xs btn-ghost justify-start" @click="$emit('confirm')">
          {{ $t('menu.person.cluster_confirmed') }}
        </button>
      </template>
      <template v-else>
        <input
          v-model="draft"
          data-testid="scene-rename-input"
          class="input input-xs input-bordered w-44"
          :placeholder="$t('menu.person.scene_name_label')"
          @keyup.enter="$emit('save-name')"
        />
        <div class="flex gap-1 justify-end mt-1">
          <button class="btn btn-xs btn-ghost" @click="$emit('cancel-rename')">{{ $t('msgbox.cancel') }}</button>
          <button class="btn btn-xs btn-primary" data-testid="scene-rename-save" @click="$emit('save-name')">{{ $t('msgbox.confirm') }}</button>
        </div>
      </template>
    </div>
  </div>
</template>

<script setup lang="ts">
import { ref, watch } from 'vue';

const props = defineProps({
  menu: { type: Object as () => { x: number; y: number; scene: any } | null, default: null },
  renaming: { type: Boolean, default: false },
});
defineEmits(['close', 'rename', 'confirm', 'save-name', 'cancel-rename']);

// Local draft: the parent owns the authoritative value, but v-model across a
// component boundary is unnecessary here — one-way plus events is enough.
const draft = ref('');
watch(
  () => props.renaming,
  () => {
    if (props.renaming) draft.value = String(props.menu?.scene?.name || '');
  },
);
</script>
