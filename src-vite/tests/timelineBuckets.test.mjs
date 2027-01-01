import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import ts from 'typescript';

const compile = (path, exports) => new Function(ts.transpile(
  readFileSync(new URL(path, import.meta.url), 'utf8').replace(/export /g, ''),
  { target: ts.ScriptTarget.ES2022 },
) + `; return { ${exports} };`)();
const { buildTimelineBuckets, findBucketForPosition } = compile('../src/common/timelineBuckets.ts', 'buildTimelineBuckets, findBucketForPosition');

test('markers build consecutive per-day buckets with prefix counts', () => {
  const markers = [
    { year: 2024, month: 3, date: 2, position: 5 },
    { year: 2024, month: 3, date: 1, position: 0 },
    { year: 2024, month: 3, date: 3, position: 9 },
  ];
  const buckets = buildTimelineBuckets(markers);
  assert.deepEqual(buckets.map(b => [b.year, b.month, b.date, b.start, b.count]), [
    [2024, 3, 1, 0, 5],
    [2024, 3, 2, 5, 4],
    [2024, 3, 3, 9, null],
  ]);
});

test('findBucketForPosition binary-searches the containing bucket', () => {
  const buckets = buildTimelineBuckets([
    { year: 2024, month: 3, date: 1, position: 0 },
    { year: 2024, month: 3, date: 2, position: 5 },
    { year: 2024, month: 3, date: 3, position: 9 },
  ]);
  assert.equal(findBucketForPosition(buckets, 0), 0);
  assert.equal(findBucketForPosition(buckets, 4), 0);
  assert.equal(findBucketForPosition(buckets, 5), 1);
  assert.equal(findBucketForPosition(buckets, 9), 2);
  assert.equal(findBucketForPosition(buckets, 100), 2);
  assert.equal(findBucketForPosition(buckets, -1), -1);
  assert.equal(findBucketForPosition([], 0), -1);
});

test('invalid markers are dropped and counts never go negative', () => {
  const buckets = buildTimelineBuckets([
    { position: 'NaN-ish', year: 1 },
    { year: 2024, month: 1, date: 1, position: 7 },
    { year: 2024, month: 1, date: 2, position: 3 },
  ]);
  assert.equal(buckets.length, 2);
  assert.equal(buckets[0].start, 3);
  assert.equal(buckets[0].count, 4);
});
