import { beforeEach, describe, expect, it, vi } from 'vitest';

// The store proxies in @/common/config only work once Pinia is installed, so
// the composable must not read them while its module is evaluated. This mock
// counts every property access, so the test can see exactly when the stores
// are touched.
const storeReads = vi.hoisted(() => ({ config: 0, libConfig: 0 }));

vi.mock('@/common/config', async () => {
  const { reactive } = await import('vue');
  const makeStore = (name) =>
    new Proxy(
      reactive({
        main: { sidebarIndex: 0 },
        settings: { personSort: 0 },
        person: { id: null, name: null },
        _libraryId: 'lib-a',
      }),
      {
        get(target, prop, receiver) {
          storeReads[name] += 1;
          return Reflect.get(target, prop, receiver);
        },
      },
    );
  return {
    config: makeStore('config'),
    libConfig: makeStore('libConfig'),
  };
});

describe('usePersonBrowse lazy watcher registration', () => {
  beforeEach(() => {
    // A fresh module instance per test, so the "registered exactly once"
    // bookkeeping is not carried over from an earlier case.
    vi.resetModules();
    storeReads.config = 0;
    storeReads.libConfig = 0;
  });

  it('does not read the stores when the module is imported', async () => {
    await import('@/composables/usePersonBrowse');
    expect(storeReads.config).toBe(0);
    expect(storeReads.libConfig).toBe(0);
  });

  it('registers the watchers on the first call and only on the first call', async () => {
    const { usePersonBrowse } = await import('@/composables/usePersonBrowse');
    expect(storeReads.config).toBe(0);
    expect(storeReads.libConfig).toBe(0);

    usePersonBrowse();

    const afterFirstCall = storeReads.config;
    expect(afterFirstCall).toBeGreaterThan(0);
    expect(storeReads.libConfig).toBeGreaterThan(0);

    usePersonBrowse();
    usePersonBrowse();

    expect(storeReads.config).toBe(afterFirstCall);
    expect(storeReads.libConfig).toBeGreaterThan(0);
  });
});
