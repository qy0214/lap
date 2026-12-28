import { ref } from 'vue';
import { confirmScenario, renameScenario } from '@/common/api';
import { useToast } from '@/common/toast';
import { i18n } from '@/common/i18n';

/**
 * Shared scene context-menu actions (open / rename / confirm). Used by the
 * legacy People-section scenario toggle (PersonGrid) and the dedicated
 * Scenes section (Content), so both entries behave identically. The caller
 * supplies the reload callback that refreshes the cluster list.
 */
export function useSceneMenuActions(reload: () => Promise<void> | void) {
  const toast = useToast();
  const sceneMenu = ref<{ x: number; y: number; scene: any } | null>(null);
  const renamingScene = ref(false);
  const sceneNameDraft = ref('');

  function openSceneMenu(scene: any, event?: MouseEvent) {
    const pos = event
      ? { x: event.clientX, y: event.clientY }
      : { x: window.innerWidth / 2 - 100, y: window.innerHeight / 2 - 60 };
    sceneMenu.value = { ...pos, scene };
    renamingScene.value = false;
  }

  function startSceneRename() {
    if (!sceneMenu.value) return;
    sceneNameDraft.value = String(sceneMenu.value.scene?.name || '');
    renamingScene.value = true;
  }

  async function saveSceneName() {
    if (!sceneMenu.value) return;
    const sceneId = Number(sceneMenu.value.scene?.id || 0);
    const name = sceneNameDraft.value.trim();
    if (!sceneId || !name) return;
    try {
      await renameScenario(sceneId, name);
      sceneMenu.value = null;
      await reload();
    } catch (error) {
      toast.error(String(error));
    }
  }

  async function confirmCurrentScene() {
    if (!sceneMenu.value) return;
    const sceneId = Number(sceneMenu.value.scene?.id || 0);
    if (!sceneId) return;
    try {
      await confirmScenario(sceneId);
      toast.success(i18n.global.t('menu.person.cluster_confirmed'));
      sceneMenu.value = null;
      await reload();
    } catch (error) {
      toast.error(String(error));
    }
  }

  function closeSceneMenu() {
    sceneMenu.value = null;
  }

  return {
    sceneMenu,
    renamingScene,
    sceneNameDraft,
    openSceneMenu,
    startSceneRename,
    saveSceneName,
    confirmCurrentScene,
    closeSceneMenu,
  };
}
