// CDP smoke probe for the native desktop e2e: connects to the WebView2
// remote-debugging port and asserts the real app DOM is alive.
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const require = createRequire(path.join(repo, 'src-vite', 'package.json'));
const { chromium } = require('playwright-core');

const browser = await chromium.connectOverCDP('http://127.0.0.1:9222');
try {
  const context = browser.contexts()[0];
  const page = context.pages().find((p) => p.url().startsWith('http')) || context.pages()[0];
  if (!page) throw new Error('no page in the WebView2 context');

  await page.waitForFunction(
    () => document.body && document.body.innerText.length > 0,
    { timeout: 20000 },
  );
  const text = await page.locator('body').innerText();
  console.log('NATIVE-E2E body text head:', JSON.stringify(text.slice(0, 200)));

  // The people grid only renders with data, but the app shell must always
  // expose the library switcher once the frontend painted.
  const hasChrome = await page.evaluate(
    () => Boolean(document.querySelector('[data-tauri-drag-region], .sidebar, button')),
  );
  if (!hasChrome) throw new Error('the app shell did not render interactive chrome');
  console.log('NATIVE-E2E PROBE OK');
} finally {
  await browser.close();
}
