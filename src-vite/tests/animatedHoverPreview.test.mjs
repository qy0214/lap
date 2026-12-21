import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import ts from 'typescript';

const source = fs.readFileSync(new URL('../src/components/Thumbnail.vue', import.meta.url), 'utf8');
const body = ts.transpile(source.slice(source.indexOf('let animatedImagePreviewRequest ='),
  source.indexOf('// --- Hover info tooltip')), { target: ts.ScriptTarget.ES2022 });

function fixture({ available = true } = {}) {
  let timer = null;
  const props = { file: { file_path: '/first.gif' } };
  // canPreviewAnimatedImage already excludes cloud-only and unavailable originals.
  const availability = { value: available };
  const show = { value: false };
  const ready = { value: false };
  const api = new Function('props', 'canPreviewAnimatedImage', 'isCloudOnlyFile', 'setTimeout', 'clearTimeout',
    'showAnimatedImagePreview', 'isAnimatedImagePreviewReady',
    'let animatedImagePreviewTimer = null; ' + body + '; return {startAnimatedImagePreview, stopAnimatedImagePreview};')(
    props, availability, async () => !availability.value,
    callback => { timer = callback; return 1; },
    () => { timer = null; }, show, ready);
  return {
    ...api, props, availability, show, ready,
    hasTimer: () => Boolean(timer),
    takeTimer: () => { const callback = timer; timer = null; return callback; },
  };
}

test('animated hover preview starts only while the file is previewable', async () => {
  const local = fixture();
  local.startAnimatedImagePreview();
  await local.takeTimer()();
  assert.equal(local.ready.value, false);
  assert.equal(local.show.value, true);

  const cloudOnly = fixture({ available: false });
  cloudOnly.startAnimatedImagePreview();
  assert.equal(cloudOnly.hasTimer(), false);

  const stale = fixture();
  stale.startAnimatedImagePreview();
  const fire = stale.takeTimer();
  stale.availability.value = false; // The catalog now reports the image as cloud-only.
  await fire();
  assert.equal(stale.show.value, false);
});

test('leaving the thumbnail invalidates a pending attribute check', async () => {
  const f = fixture();
  f.startAnimatedImagePreview();
  const fire = f.takeTimer();
  f.stopAnimatedImagePreview();
  await fire();
  assert.equal(f.show.value, false);
});

test('switching files cannot reuse the previous file attribute check', async () => {
  const f = fixture();
  f.startAnimatedImagePreview();
  const fire = f.takeTimer();
  f.props.file = { file_path: '/second.gif' };
  await fire();
  assert.equal(f.show.value, false);
});

test('a new hover request supersedes the previous request even for the same file', async () => {
  const f = fixture();
  f.startAnimatedImagePreview();
  const stale = f.takeTimer();
  f.stopAnimatedImagePreview();
  f.startAnimatedImagePreview();
  const current = f.takeTimer();
  await stale();
  assert.equal(f.show.value, false);
  await current();
  assert.equal(f.show.value, true);
});

test('unmount and file-change cleanup invalidate pending animated previews', async () => {
  for (const start of ['onBeforeUnmount(() => {', 'watch(() => [props.file.file_path, props.file.live_photo_video_path], () => {']) {
    const begin = source.indexOf(start);
    assert.notEqual(begin, -1);
    const cleanup = source.slice(begin + start.length, source.indexOf('});', begin));
    const f = fixture();
    f.startAnimatedImagePreview();
    const fire = f.takeTimer();
    const stopMediaPreview = () => f.stopAnimatedImagePreview();
    new Function('stopMediaPreview', 'resizeObserver', cleanup)(stopMediaPreview, null);
    await fire();
    assert.equal(f.show.value, false);
  }
});
