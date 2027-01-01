/**
 * Timeline markers → per-day buckets. Markers carry the first position of a
 * day in the sorted file list; consecutive positions give each bucket its
 * count, so a scrollbar jump can land on the bucket start directly and never
 * needs the full asset list (Immich's two-phase timeline API, desktop form).
 */

export interface TimelineBucket {
  year: number;
  month: number;
  date: number;
  /** First file index of the day in the sorted list. */
  start: number;
  /** Files in this day; null for the last bucket (unknown tail). */
  count: number | null;
}

export function buildTimelineBuckets(markers: Array<{ year?: unknown; month?: unknown; date?: unknown; position?: unknown }>): TimelineBucket[] {
  const rows = (markers || [])
    .map(marker => ({
      year: Number(marker.year),
      month: Number(marker.month),
      date: Number(marker.date),
      position: Number(marker.position),
    }))
    .filter(row => Number.isFinite(row.position) && row.position >= 0)
    .sort((a, b) => a.position - b.position);
  return rows.map((row, index) => ({
    year: row.year,
    month: row.month,
    date: row.date,
    start: row.position,
    count: index + 1 < rows.length ? Math.max(0, rows[index + 1].position - row.position) : null,
  }));
}

/** Binary search: index of the bucket containing (or preceding) `position`. */
export function findBucketForPosition(buckets: TimelineBucket[], position: number): number {
  if (buckets.length === 0) return -1;
  let low = 0;
  let high = buckets.length - 1;
  let found = -1;
  while (low <= high) {
    const mid = (low + high) >> 1;
    if (buckets[mid].start <= position) {
      found = mid;
      low = mid + 1;
    } else {
      high = mid - 1;
    }
  }
  return found;
}
