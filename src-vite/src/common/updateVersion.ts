// Pure version helpers for the update channel logic.
//
// Kept free of Tauri/Vue imports so they can be unit tested with `node --test`
// (Node 24 runs TypeScript directly). updater.ts re-exports them for the UI.

export interface ReleaseLike {
  tag_name?: string;
  draft?: boolean;
}

export function isNewerVersion(candidate: string, current: string): boolean {
  const parse = (value: string) =>
    value
      .trim()
      .replace(/^v/i, "")
      .split(/[.+-]/)
      .map(part => Number.parseInt(part, 10) || 0);
  const left = parse(candidate);
  const right = parse(current);
  const length = Math.max(left.length, right.length);
  for (let index = 0; index < length; index += 1) {
    const a = left[index] ?? 0;
    const b = right[index] ?? 0;
    if (a > b) return true;
    if (a < b) return false;
  }
  return false;
}

/** Highest non-draft release tag of this fork, or null when there is none. */
export function newestReleaseTag(releases: ReleaseLike[]): string | null {
  const versions = releases
    .filter(release => !release.draft && release.tag_name)
    .map(release => release.tag_name as string);
  if (!versions.length) return null;
  return versions.reduce((best, version) => (isNewerVersion(version, best) ? version : best));
}
