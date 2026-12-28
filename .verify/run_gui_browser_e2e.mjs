// Real-browser click-through of the SHIPPED frontend bundle (src-vite/dist).
// The native Tauri exe cannot boot its WebView2 renderer in this sandbox, so
// IPC is mocked at window.__TAURI_INTERNALS__.invoke; DOM, Vue state, and all
// click handlers are the real production build.
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const { chromium } = createRequire(path.join(repo, 'src-vite', 'package.json'))('playwright-core');
const dist = path.join(repo, 'src-vite', 'dist');

const mime = (file) => {
  const ext = path.extname(file);
  return {
    '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css',
    '.svg': 'image/svg+xml', '.png': 'image/png', '.jpg': 'image/jpeg',
    '.json': 'application/json', '.woff2': 'font/woff2',
  }[ext] || 'application/octet-stream';
};

const server = http.createServer((req, res) => {
  const url = new URL(req.url || '/', 'http://127.0.0.1');
  let file = path.join(dist, decodeURIComponent(url.pathname));
  if (!file.startsWith(dist)) { res.writeHead(403); res.end(); return; }
  if (fs.existsSync(file) && fs.statSync(file).isDirectory()) file = path.join(file, 'index.html');
  if (!fs.existsSync(file)) file = path.join(dist, 'index.html');
  res.writeHead(200, { 'Content-Type': mime(file) });
  fs.createReadStream(file).pipe(res);
});
await new Promise((r) => server.listen(0, '127.0.0.1', r));
const port = server.address().port;

const browser = await chromium.launch({ headless: true, channel: 'msedge' });
const results = [];
const check = (name, ok, detail = '') => {
  results.push({ name, ok, detail });
  if (!ok) throw new Error(`GUI E2E failed at ${name}: ${detail}`);
};

try {
  const page = await browser.newPage({ viewport: { width: 1400, height: 900 } });
  const jsClick = async (selector) => {
    await page.evaluate((sel) => document.querySelector(sel)?.click(), selector);
  };

  await page.addInitScript(() => {
    // Seed the persisted config store so the People sidebar is open on load;
    // the ?scenes=1 URL selects the Scenes section (sidebar index 9).
    const sidebarIndex = location.search.includes('scenes') ? 9 : 6;
    localStorage.setItem('configStore', JSON.stringify({
      main: { sidebarIndex },
      leftPanel: { show: true, width: 320 },
      settings: { personSort: 0, face: { enabled: true } },
    }));
    let persons = [
      { id: 1, name: 'Alice', count: 4, thumbnail: null, reviewed_at: null },
      { id: 2, name: 'Bob', count: 3, thumbnail: null, reviewed_at: null },
      { id: 3, name: 'Carol', count: 2, thumbnail: null, reviewed_at: 1 },
    ];
    let undoAvailable = false;
    window.__guiState = () => ({ persons, undoAvailable });
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: 'main', windowLabel: 'main' }, currentWebview: { label: 'main' } },
      currentWindow: { label: () => 'main', show: async () => {}, hide: async () => {} },
      unregisterCallback: () => {},
      unregisterListener: async () => {},
      transformCallback: (cb) => cb,
      invoke: async (cmd, args = {}) => {
        switch (cmd) {
          case 'get_config':
          case 'load_config':
            return { main: { sidebarIndex, locale: 'en' }, settings: { personSort: 0 }, libraries: [{ id: 'default', name: 'Default Library' }], current_library_id: 'default' };
          case 'get_app_config':
            return { current_library_id: 'default', libraries: [{ id: 'default', name: 'Default Library' }], locale: 'en', auto_write_xmp: false, thumbnail_cache_dir: null, main: { sidebarIndex }, leftPanel: { show: true, width: 320 }, settings: { personSort: 0 } };
          case 'is_database_corrupted':
            return false;
          case 'get_all_albums':
            return [{ id: 1, name: 'Photos', path: 'C:/photos', afolder_ids: [1] }];
          case 'get_current_library_state':
            return { person: { id: null, name: null }, main: { sidebarIndex } };
          case 'get_persons_page':
            return { persons, has_more: false, total: persons.length, visible_total: persons.length, selected_person_visible: true };
          case 'get_persons':
            return persons;
          case 'has_person_merge_undo':
            return undoAvailable;
          case 'merge_persons_batch':
            undoAvailable = true;
            persons = persons.filter((p) => !args.sourceIds.includes(p.id));
            return { batch_id: 'b1', target_id: args.targetId, merged_persons: args.sourceIds.length, moved_faces: 2 };
          case 'undo_last_person_merge':
            undoAvailable = false;
            persons = [
              { id: 1, name: 'Alice', count: 4, thumbnail: null, reviewed_at: null },
              { id: 2, name: 'Bob', count: 3, thumbnail: null, reviewed_at: null },
              { id: 3, name: 'Carol', count: 2, thumbnail: null, reviewed_at: 1 },
            ];
            return 1;
          case 'confirm_person':
            persons = persons.map((p) => p.id === args.personId ? { ...p, reviewed_at: 1 } : p);
            return 1;
          case 'get_scenario_clusters':
            return [{ id: 1, name: 'Scene A', name_source: 1, reviewed: false, photo_count: 6, cover_file_id: 1, thumbnail: null }];
          case 'get_face_stats':
          case 'get_unassigned_face_count':
            return 0;
          case 'is_face_indexing':
            return [false, null];
          case 'get_current_library_id':
            return 'default';
          default:
            return [];
        }
      },
    };
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
  });

  page.on('pageerror', (err) => console.error('PAGEERROR:', err.message, err.stack?.slice(0, 400)));
  page.on('console', (msg) => { if (msg.type() === 'error') console.error('CONSOLE:', msg.text().slice(0, 300)); });
  await page.goto(`http://127.0.0.1:${port}/`, { waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(1500);
  const shellText = await page.locator('body').innerText();
  check('app shell renders', shellText.length > 0);
  console.log('SHELL TEXT:', JSON.stringify(shellText.slice(0, 600)));
  const controls = await page.evaluate(() => Array.from(document.querySelectorAll('button,[role="button"],[title],[aria-label]')).slice(0, 50).map(e => ({ tag: e.tagName, title: e.getAttribute('title'), aria: e.getAttribute('aria-label'), text: (e.innerText || '').trim().slice(0, 30) })));
  console.log('CONTROLS:', JSON.stringify(controls));

  // Expand the sidebar if collapsed, then open the People section.
  const showSidebar = page.locator('[aria-label="Show sidebar"]');
  if (await showSidebar.count()) {
    await showSidebar.first().click();
    await page.waitForTimeout(300);
  }
  // SidebarIndex 6 (People) is seeded via localStorage; clicking the nav rail
  // here re-renders the panel and can leave it collapsed in the mocked shell.
  await page.waitForTimeout(600);
  const cells = page.locator('[data-testid^="cluster-cell-"]');
  check('A cluster grid renders', (await cells.count()) >= 2, `cells=${await cells.count()}`);

  // Confirm marker (P0-1).
  const confirmBtn = page.locator('button[title="Mark as reviewed"]').first();
  check('P0-1 confirm button present', (await confirmBtn.count()) > 0);
  await confirmBtn.evaluate((el) => el.click());
  await page.waitForTimeout(400);
  check('P0-1 confirmed marker appears', (await page.locator('[title="Reviewed"]').count()) > 0);

  // Multi-select merge + whole-batch undo (A).
  const checkboxes = page.locator('[data-testid^="cluster-check-"]');
  await checkboxes.nth(0).evaluate((el) => el.click());
  await checkboxes.nth(1).evaluate((el) => el.click());
  await page.waitForTimeout(200);
  const mergeBtn = page.locator('[data-testid="merge-button"]');
  check('multi-select enables merge', (await mergeBtn.count()) > 0 && await mergeBtn.isEnabled());
  await jsClick('[data-testid="merge-button"]');
  await page.waitForTimeout(300);
  check('merge dialog opens', (await page.locator('[data-testid="merge-confirm"]').count()) > 0);
  // Pick a merge target first: confirm stays disabled until targetId is set.
  await page.evaluate(() => document.querySelector('[data-testid^="merge-target-"]')?.click());
  await jsClick('[data-testid="merge-confirm"]');
  await page.waitForTimeout(400);
  const undoBtn = page.locator('[data-testid="undo-button"]');
  check('undo reachable after merge', (await undoBtn.count()) > 0);
  await jsClick('[data-testid="undo-button"]');
  await page.waitForTimeout(400);
  check('undo restores clusters', (await cells.count()) >= 2);

  // B: 3D sphere renderer toggle.
  await jsClick('[data-testid="sphere-toggle"]');
  await page.waitForTimeout(250);
  check('B sphere renderer renders', (await page.locator('[data-testid="person-sphere"]').count()) === 1);
  await jsClick('[data-testid="sphere-toggle"]');
  await page.waitForTimeout(250);

  // C: the scene view lives only in its own sidebar section now. The people
  // grid must not carry a scenario toggle or an embedded scene grid.
  check('C people grid has no scenario toggle', (await page.locator('[data-testid="scenario-toggle"]').count()) === 0);
  check('C people grid has no embedded scene grid', (await page.locator('[data-testid="scenario-grid"]').count()) === 0);

  // The Scenes section renders its cluster grid clear of the content title
  // bar: the first row used to sit half-hidden behind it.
  await page.goto(`http://127.0.0.1:${port}/?scenes=1`, { waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(1500);
  const sceneCells = page.locator('[data-testid^="scenario-cell-"]');
  check('C scene section grid renders', (await sceneCells.count()) >= 1, `cells=${await sceneCells.count()}`);
  const sceneLayout = await page.evaluate(() => {
    const title = document.querySelector('.absolute.top-0.left-0.right-0.h-12');
    const scroller = document.querySelector('[data-testid="scene-section-grid"]');
    const cell = document.querySelector('[data-testid^="scenario-cell-"]');
    if (!title || !scroller || !cell) return null;
    return {
      titleBottom: Math.round(title.getBoundingClientRect().bottom),
      cellTop: Math.round(cell.getBoundingClientRect().top),
      scrollerTop: Math.round(scroller.getBoundingClientRect().top),
    };
  });
  check(
    'C scene grid first row clears the title bar',
    Boolean(sceneLayout) && sceneLayout.cellTop >= sceneLayout.titleBottom,
    JSON.stringify(sceneLayout),
  );
  // Back to the people section for the drill-down checks below.
  await page.goto(`http://127.0.0.1:${port}/`, { waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(1500);

  // Drill down into a cluster and back to the grid (last: the temp view may
  // collapse the left panel, which the sidebar-based checks above need).
  await cells.first().evaluate((el) => el.click());
  await page.waitForTimeout(400);
  const backBtn = page.locator('[aria-label="Back to grid"][role="button"]').first();
  check('drill-down shows back-to-grid', (await backBtn.count()) > 0);
  await backBtn.evaluate((el) => el.click());
  await page.waitForTimeout(300);
  check('back returns to cluster grid', (await page.locator('[data-testid^="cluster-cell-"]').count()) >= 2);

  console.log(JSON.stringify({ passed: results.length, results }, null, 2));
} finally {
  await browser.close();
  server.close();
}
