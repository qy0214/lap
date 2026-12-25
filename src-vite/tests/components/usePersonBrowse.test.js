import { beforeEach, describe, expect, it, vi } from 'vitest';
import { nextTick } from 'vue';

// The composable watches config.main.sidebarIndex and libConfig._libraryId,
// so the mocked stores have to be reactive - a plain object would never
// trigger the watchers.
vi.mock('@/common/config', async () => {
  const { reactive } = await import('vue');
  return {
    config: reactive({ main: { sidebarIndex: 0 }, settings: { personSort: 0 } }),
    libConfig: reactive({ person: { id: null, name: null }, _libraryId: 'lib-a' }),
  };
});

import { config, libConfig } from '@/common/config';
import { SIDEBAR } from '@/common/constants';
import { usePersonBrowse } from '@/composables/usePersonBrowse';

describe('usePersonBrowse', () => {
  beforeEach(() => {
    config.main.sidebarIndex = SIDEBAR.LIBRARY;
    libConfig.person = { id: null, name: null };
    libConfig._libraryId = 'lib-a';
    usePersonBrowse().reset();
  });

  it('starts on the cluster grid', () => {
    const { level } = usePersonBrowse();
    expect(level.value).toBe('grid');
  });

  it('opens a person and switches to the photo level', () => {
    const { level, openPerson, showGrid } = usePersonBrowse();
    config.main.sidebarIndex = SIDEBAR.PERSON;
    openPerson(42, 'Alice');
    expect(level.value).toBe('photos');
    expect(libConfig.person.id).toBe(42);
    expect(libConfig.person.name).toBe('Alice');
    expect(showGrid.value).toBe(false);
  });

  it('returns to the grid without clearing the selected person', () => {
    const { level, openPerson, backToGrid } = usePersonBrowse();
    config.main.sidebarIndex = SIDEBAR.PERSON;
    openPerson(42, 'Alice');
    backToGrid();
    expect(level.value).toBe('grid');
    expect(libConfig.person.id).toBe(42);
  });

  it('falls back to the grid when the people section is entered again', async () => {
    const { level, openPerson } = usePersonBrowse();
    config.main.sidebarIndex = SIDEBAR.PERSON;
    openPerson(42, 'Alice');
    config.main.sidebarIndex = SIDEBAR.ALBUM;
    await nextTick();
    config.main.sidebarIndex = SIDEBAR.PERSON;
    await nextTick();
    expect(level.value).toBe('grid');
  });

  it('resets on a library switch', async () => {
    const { level, search } = usePersonBrowse();
    search.value = 'ann';
    level.value = 'photos';
    libConfig._libraryId = 'lib-b';
    await nextTick();
    expect(level.value).toBe('grid');
    expect(search.value).toBe('');
  });

  it('falls back to the grid when the selected person is gone', async () => {
    const { level, openPerson } = usePersonBrowse();
    config.main.sidebarIndex = SIDEBAR.PERSON;
    // Let the section watcher settle, so only the missing person can change
    // the level from here on.
    await nextTick();
    openPerson(42, 'Alice');
    await nextTick();
    expect(level.value).toBe('photos');

    // The person was deleted, filtered out of the list or dropped by a face
    // reset, so there is no photo layer to show.
    libConfig.person.id = null;
    await nextTick();

    expect(level.value).toBe('grid');
  });

  it('bumps the cluster revision so the sidebar can reload', () => {
    const { revision, invalidateClusters } = usePersonBrowse();
    const before = revision.value;
    invalidateClusters();
    expect(revision.value).toBe(before + 1);
  });
});
