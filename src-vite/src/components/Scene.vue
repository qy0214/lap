<template>
  <div class="sidebar-panel relative overflow-hidden">
    <!-- Scene clustering progress overlay -->
    <div v-if="busy" class="absolute inset-0 z-50 bg-base-200/80 backdrop-blur-md">
      <div class="mt-8 px-2 flex flex-col items-center text-base-content/50">
        <IconUpdate class="w-8 h-8 mb-2 animate-spin" />
        <span class="text-sm text-center">
          {{ phaseLabel }}
        </span>
        <span v-if="progressTotal > 0" class="text-xs mt-1">
          {{ progressCurrent.toLocaleString() }} / {{ progressTotal.toLocaleString() }}
        </span>
        <button class="btn btn-primary btn-sm mt-4" @click="clickCancel">
          <IconClose class="w-4 h-4" />
          {{ $t('face_index.cancel') }}
        </button>
      </div>
    </div>

    <PanelHeader :title="$t('sidebar.scenes')" :count="clusterCount">
      <template #actions>
        <ContextMenu :menuItems="sceneMenuItems" :iconMenu="IconMore" :smallIcon="true" />
      </template>
    </PanelHeader>

    <div class="px-2 pb-2 text-xs text-base-content/50">
      {{ $t('menu.person.scenario_empty') }}
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue';
import PanelHeader from '@/components/PanelHeader.vue';
import ContextMenu from '@/components/ContextMenu.vue';
import { IconUpdate, IconClose, IconMore } from '@/common/icons';
import { i18n } from '@/common/i18n';
import { useToast } from '@/common/toast';
import { getScenarioClusters, listenSceneProgress, cancelSceneIndex, reclusterScenes } from '@/common/api';
import { useSceneBrowse } from '@/composables/useSceneBrowse';

const toast = useToast();
const sceneBrowse = useSceneBrowse();
const clusterCount = ref(0);
const busy = ref(false);
const phase = ref('');
const progressCurrent = ref(0);
const progressTotal = ref(0);

const t = (key: string, named?: Record<string, unknown>) =>
  i18n.global.t(key, named ?? {});

const phaseLabel = computed(() => {
  if (phase.value === 'embedding') return t('menu.person.scene_phase_embedding');
  if (phase.value === 'clustering') return t('menu.person.scene_phase_clustering');
  if (phase.value === 'naming') return t('menu.person.scene_phase_naming');
  return t('menu.person.scene_phase_clustering');
});

const sceneMenuItems = computed(() => [
  {
    label: t('menu.person.scene_rebuild'),
    icon: IconUpdate,
    action: () => clickRebuild(),
    disabled: busy.value,
  },
]);

async function refreshCount() {
  try {
    const clusters = (await getScenarioClusters()) || [];
    clusterCount.value = clusters.length;
  } catch {
    /* section still renders without a count */
  }
}

async function clickRebuild() {
  if (busy.value) return;
  busy.value = true;
  phase.value = '';
  progressCurrent.value = 0;
  progressTotal.value = 0;
  try {
    // recluster_scenes resolves when the whole run finishes (or rejects with
    // the failure reason); there is no separate finished event.
    const result = await reclusterScenes();
    const scenes = Number(Array.isArray(result) ? result[0] : 0);
    const assigned = Number(Array.isArray(result) ? result[1] : 0);
    toast.success(
      t('menu.person.scene_done', {
        scenes: scenes.toLocaleString(),
        photos: assigned.toLocaleString(),
      }),
    );
  } catch (error: any) {
    toast.error(`${t('menu.person.scene_failed')}: ${String(error?.message || error)}`);
  } finally {
    busy.value = false;
    // Re-clustering regenerates the machine scene names; tell the shared grid
    // to reload so the new names replace the old ones without leaving the page.
    sceneBrowse.invalidateClusters();
    void refreshCount();
  }
}

async function clickCancel() {
  try {
    await cancelSceneIndex();
  } catch {
    /* the command rejects once cancelled anyway */
  }
}

let unlistenProgress: (() => void) | null = null;

onMounted(async () => {
  void refreshCount();
  unlistenProgress = await listenSceneProgress((event: any) => {
    const payload = event?.payload || {};
    busy.value = true;
    phase.value = payload.phase || '';
    progressCurrent.value = Number(payload.current || 0);
    progressTotal.value = Number(payload.total || 0);
  });
});

onUnmounted(() => {
  unlistenProgress?.();
});
</script>
