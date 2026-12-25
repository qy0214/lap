import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createApp } from 'vue';
import { createPinia, defineStore } from 'pinia';
import { createPersistedState } from 'pinia-plugin-persistedstate';

const storeSource = readFileSync(new URL('../src/stores/configStore.js', import.meta.url), 'utf8').replace(/\r\n/g, '\n');
const useConfig = new Function('defineStore', 'SIDEBAR', 'MAP_MARKER_SIZES', 'defaultFileInfoFields',
  storeSource.replace(/^import .*;\n/gm, '').replace('export const useConfigStore', 'const useConfigStore')
  + ';return useConfigStore;')(defineStore, { ALBUM: 1 }, [], []);

const settingsSource = readFileSync(new URL('../src/views/Settings.vue', import.meta.url), 'utf8').replace(/\r\n/g, '\n');

function storeWith(saved) {
  const data = new Map([['configStore', JSON.stringify(saved)]]);
  const storage = { getItem: key => data.get(key) ?? null, setItem: (key, value) => data.set(key, value) };
  const pinia = createPinia();
  pinia.use(createPersistedState({ storage }));
  createApp({}).use(pinia);
  return useConfig(pinia);
}

test('the legacy "gpu" acceleration is migrated to "cuda" when the store is loaded', () => {
  const config = storeWith({
    settings: { face: { enabled: true, clusterThresholdIndex: 2, acceleration: 'gpu' } },
  });
  assert.equal(config.settings.face.acceleration, 'cuda');
});

test('a stored backend choice is not changed by the migration', () => {
  for (const value of ['auto', 'cpu', 'cuda', 'directml']) {
    const config = storeWith({
      settings: { face: { enabled: true, clusterThresholdIndex: 2, acceleration: value } },
    });
    assert.equal(config.settings.face.acceleration, value);
  }
});

test('the settings page never invents a backend when the status could not be read', () => {
  const start = settingsSource.indexOf('// The app config is the single source of truth for the backend;');
  const end = settingsSource.indexOf('unlistenCudaPack = await listenGpuPackProgress', start);
  assert.ok(start > 0 && end > start, 'the mount block is found');
  const mount = settingsSource.slice(start, end);
  // Only a status that was actually read may mirror its preference.
  assert.ok(mount.includes('status?.preference'), 'the mount mirrors the read preference');
  // A failed read must not push a backend choice into the app config.
  assert.ok(!mount.includes("=== 'gpu'"), 'the mount has no legacy fallback');
  // The startup probe runs in the background: the page keeps polling.
  assert.ok(mount.includes('waitForDecision'), 'the mount waits for the background probe');
});
