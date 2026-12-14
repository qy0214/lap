import test from 'node:test';
import assert from 'node:assert/strict';

import { isNewerVersion, newestReleaseTag } from '../src/common/updateVersion.ts';

test('compares dotted versions and ignores a leading v', () => {
  assert.equal(isNewerVersion('v0.0.3', '0.0.4'), false);
  assert.equal(isNewerVersion('v0.4.1', '0.0.4'), true);
  assert.equal(isNewerVersion('0.0.4', '0.0.4'), false);
  assert.equal(isNewerVersion('0.0.10', '0.0.9'), true);
});

test('the experiment feed never reports a release of this fork as stale', () => {
  // The fork only has 0.0.1 .. 0.0.3; running 0.0.4 must not see an update.
  assert.equal(isNewerVersion('v0.0.3', '0.0.4'), false);
});

test('newestReleaseTag skips drafts and picks the highest version', () => {
  const releases = [
    { tag_name: 'v0.0.1' },
    { tag_name: 'v0.0.3' },
    { tag_name: 'v0.0.9', draft: true },
    { tag_name: 'pr-build' },
  ];
  assert.equal(newestReleaseTag(releases), 'v0.0.3');
  assert.equal(newestReleaseTag([]), null);
  assert.equal(newestReleaseTag([{ draft: true, tag_name: 'v1.0.0' }]), null);
});
