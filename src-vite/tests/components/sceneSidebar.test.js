import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, shallowMount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createI18n } from 'vue-i18n';

const { getScenarioClusters, reclusterScenes, listenSceneProgress } = vi.hoisted(() => ({
  getScenarioClusters: vi.fn(async () => [{ id: 1, name: 'Old scene', photo_count: 5 }]),
  reclusterScenes: vi.fn(async () => [2, 8]),
  listenSceneProgress: vi.fn(async () => () => {}),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null), Channel: class {} }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@/common/api', () => ({
  getScenarioClusters,
  listenSceneProgress,
  cancelSceneIndex: vi.fn(async () => null),
  reclusterScenes,
}));

import Scene from '@/components/Scene.vue';
import { useSceneBrowse } from '@/composables/useSceneBrowse';
import { useToast } from '@/common/toast';
import en from '@/locales/en.json';

function mountPanel() {
  const i18n = createI18n({
    legacy: false,
    locale: 'en',
    missingWarn: false,
    fallbackWarn: false,
    messages: { en },
  });
  return shallowMount(Scene, {
    global: { plugins: [i18n] },
  });
}

describe('Scene sidebar rebuild invalidation', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    getScenarioClusters.mockClear();
    reclusterScenes.mockClear();
    useToast().items.splice(0);
  });

  it('invalidates the shared revision after re-clustering, so renamed scenes reload', async () => {
    const wrapper = mountPanel();
    await flushPromises();
    const revision = useSceneBrowse().revision.value;

    await wrapper.vm.clickRebuild();
    await flushPromises();

    expect(reclusterScenes).toHaveBeenCalled();
    expect(useSceneBrowse().revision.value).toBe(revision + 1);
    expect(getScenarioClusters).toHaveBeenCalled();
  });
});
