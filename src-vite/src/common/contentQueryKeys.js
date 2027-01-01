/**
 * Cheap deterministic fingerprints for content query state and browser filters.
 * Kept in a plain module (not reactive) so Content.vue watchers can compare
 * explicit primitive fields instead of JSON.stringify-ing whole reactive
 * objects on every change.
 */

export function browserFiltersFingerprint(filters) {
  return filters
    ? `${filters.favorite ?? -1}|${filters.rating ?? -1}|${filters.culling ?? -1}|${filters.tags ?? -1}|${filters.ratingOp ?? ''}`
    : '';
}

export function queryParamsFingerprint(params) {
  if (!params) return '';
  const tagFilter = params.tagFilter;
  return [
    params.searchFileType ?? 0, params.sortType ?? 0, params.sortOrder ?? 0,
    params.randomSeed ?? '', params.searchFileName ?? '', params.searchAllSubfolders ?? '',
    params.searchFolder ?? '', params.addedSince ?? 0, params.startDate ?? 0, params.endDate ?? 0,
    params.calendarSort ?? 0, params.folderSort ?? 0, params.categorySort ?? 0,
    params.make ?? '', params.model ?? '', params.lensMake ?? '', params.lensModel ?? '',
    params.locationCc ?? '', params.locationDepth ?? 0, params.locationAdmin1 ?? '', params.locationName ?? '',
    params.isFavorite ? 1 : 0, params.rating ?? -1, params.cullingFlag ?? -1, params.tagId ?? 0,
    tagFilter ? `${tagFilter.any ? 1 : 0}:${(tagFilter.ids || []).join(',')}` : '',
    params.personId ?? 0, params.sceneId ?? 0,
    params.gpsMinLat ?? '', params.gpsMaxLat ?? '', params.gpsMinLon ?? '', params.gpsMaxLon ?? '',
    params.favoritesOnly ? 1 : 0, params.fileType ?? 0, params.groupBy ?? 0,
    browserFiltersFingerprint(params.browserFilters),
  ].join('\u0001');
}

export function smartQueryParamsFingerprint(params) {
  if (!params) return '';
  const rules = Array.isArray(params.rules)
    ? params.rules.map((rule) => {
        const value = rule?.value;
        const encoded = value === undefined ? '' : (typeof value === 'object' && value !== null ? JSON.stringify(value) : String(value));
        return `${rule?.field ?? ''}:${rule?.op ?? ''}:${encoded}`;
      }).join('|')
    : '';
  return [
    params.version ?? 1, params.match ?? '', rules, params.favoritesOnly ? 1 : 0,
    params.fileType ?? 0, params.sortType ?? 0, params.sortOrder ?? 0, params.randomSeed ?? '',
    params.folderSort ?? 0, params.calendarSort ?? 0, params.categorySort ?? 0, params.groupBy ?? 0,
    browserFiltersFingerprint(params.browserFilters),
  ].join('\u0001');
}
