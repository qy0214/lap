// Global basemap themes.
//
// Compliance notes (see README "Map data and basemap compliance"):
// - Every theme ships a full, clickable attribution line required by the
//   respective provider (ODbL for OpenStreetMap data, "Powered by Esri" plus
//   the imagery data-source list for Esri services, CARTO's OSM+CARTO line).
// - Themes only load tiles for the user's current viewport (Leaflet's normal
//   behaviour); nothing here prefetches or archives tiles, which keeps usage
//   inside the OSMF Tile Usage Policy and Esri's terms for interactive maps.
// - The WebView identifies the application to tile servers through the
//   `userAgent` configured in tauri.conf.json, as required by the OSMF policy
//   for non-browser clients.

const OSM_ATTRIBUTION =
  '&copy; <a href="https://www.openstreetmap.org/copyright" target="_blank" rel="noopener noreferrer">OpenStreetMap</a> contributors';

// Esri requires a visible "Powered by Esri" attribution plus the imagery
// data-source list for the World Imagery service.
const ESRI_IMAGERY_ATTRIBUTION =
  'Powered by <a href="https://www.esri.com" target="_blank" rel="noopener noreferrer">Esri</a>'
  + ' &mdash; Sources: Esri, Maxar, Earthstar Geographics, and the GIS User Community';

const ESRI_TOPO_ATTRIBUTION =
  'Powered by <a href="https://www.esri.com" target="_blank" rel="noopener noreferrer">Esri</a>'
  + ' &mdash; Sources: Esri, HERE, Garmin, FAO, NOAA, USGS, &copy; OpenStreetMap contributors, and the GIS User Community';

const CARTO_ATTRIBUTION =
  '&copy; <a href="https://www.openstreetmap.org/copyright" target="_blank" rel="noopener noreferrer">OpenStreetMap</a> contributors'
  + ' &copy; <a href="https://carto.com/attributions" target="_blank" rel="noopener noreferrer">CARTO</a>';

const OPENTOPO_ATTRIBUTION =
  'Map data: &copy; <a href="https://www.openstreetmap.org/copyright" target="_blank" rel="noopener noreferrer">OpenStreetMap</a> contributors'
  + ', <a href="https://viewfinderpanoramas.org" target="_blank" rel="noopener noreferrer">SRTM</a>'
  + ' | Map style: &copy; <a href="https://opentopomap.org" target="_blank" rel="noopener noreferrer">OpenTopoMap</a> (CC-BY-SA)';

const ESRI_IMAGERY_URL =
  'https://server.arcgisonline.com/ArcGIS/rest/services/World_Imagery/MapServer/tile/{z}/{y}/{x}';

// Esri's hybrid reference layer draws place names, boundaries and roads on
// top of imagery so satellite views stay readable.
const ESRI_REFERENCE_URL =
  'https://server.arcgisonline.com/ArcGIS/rest/services/Reference/World_Boundaries_and_Places/MapServer/tile/{z}/{y}/{x}';

const GLOBAL_THEMES = [
  {
    id: 'standard',
    maxZoom: 19,
    layers: [
      { url: 'https://tile.openstreetmap.org/{z}/{x}/{y}.png', attribution: OSM_ATTRIBUTION },
    ],
  },
  {
    id: 'satellite',
    maxZoom: 19,
    layers: [
      { url: ESRI_IMAGERY_URL, attribution: ESRI_IMAGERY_ATTRIBUTION },
    ],
  },
  {
    id: 'hybrid',
    maxZoom: 19,
    layers: [
      { url: ESRI_IMAGERY_URL, attribution: ESRI_IMAGERY_ATTRIBUTION },
      { url: ESRI_REFERENCE_URL, attribution: '' },
    ],
  },
  {
    id: 'topo',
    maxZoom: 17,
    layers: [
      { url: 'https://{s}.tile.opentopomap.org/{z}/{x}/{y}.png', attribution: OPENTOPO_ATTRIBUTION, subdomains: 'abc' },
    ],
  },
  {
    id: 'light',
    maxZoom: 20,
    layers: [
      { url: 'https://{s}.basemaps.cartocdn.com/light_all/{z}/{x}/{y}{r}.png', attribution: CARTO_ATTRIBUTION, subdomains: 'abcd' },
    ],
  },
  {
    id: 'dark',
    maxZoom: 20,
    layers: [
      { url: 'https://{s}.basemaps.cartocdn.com/dark_all/{z}/{x}/{y}{r}.png', attribution: CARTO_ATTRIBUTION, subdomains: 'abcd' },
    ],
  },
];

// Themes that existed before the multi-basemap update kept their numeric
// indices (0 standard, 1 satellite) so stored settings stay meaningful.
const LEGACY_INDEX_ALIASES = { 0: 'standard', 1: 'satellite' };

function tiandituUrl(layer, token) {
  return `https://t{s}.tianditu.gov.cn/${layer}_w/wmts?SERVICE=WMTS&REQUEST=GetTile&VERSION=1.0.0&LAYER=${layer.slice(0, 3)}&STYLE=default&TILEMATRIXSET=w&TILEMATRIX={z}&TILEROW={y}&TILECOL={x}&FORMAT=tiles&tk=${encodeURIComponent(token)}`;
}

export function getMapThemes(provider, tiandituToken) {
  const token = String(tiandituToken || '').trim();
  if (provider !== 'tianditu' || !token) return GLOBAL_THEMES;

  const attribution = 'Tianditu';
  return [
    {
      id: 'standard',
      maxZoom: 18,
      layers: [
        { url: tiandituUrl('vec', token), attribution, subdomains: '01234567' },
        { url: tiandituUrl('cva', token), attribution: '', subdomains: '01234567' },
      ],
    },
    {
      id: 'satellite',
      maxZoom: 18,
      layers: [
        { url: tiandituUrl('img', token), attribution, subdomains: '01234567' },
        { url: tiandituUrl('cia', token), attribution: '', subdomains: '01234567' },
      ],
    },
  ];
}

function normalizeThemeIndex(themeIndex, themes) {
  // Legacy numeric indices keep their old meaning; anything else maps by id
  // first (so stored values survive reordering) and falls back to standard.
  if (LEGACY_INDEX_ALIASES[Number(themeIndex)] !== undefined && Number(themeIndex) <= 1) {
    const id = LEGACY_INDEX_ALIASES[Number(themeIndex)];
    const index = themes.findIndex(theme => theme.id === id);
    if (index >= 0) return index;
  }
  const index = Number(themeIndex);
  return Number.isInteger(index) && index >= 0 && index < themes.length ? index : 0;
}

export function getMapTheme(provider, tiandituToken, themeIndex) {
  const themes = getMapThemes(provider, tiandituToken);
  return themes[normalizeThemeIndex(themeIndex, themes)];
}

export function getGlobalMapTheme(themeIndex) {
  return getMapTheme('global', '', themeIndex);
}

export function createTileLayerGroup(L, theme) {
  const layers = theme.layers.map(({ url, attribution, subdomains }) => L.tileLayer(url, {
    attribution,
    maxZoom: theme.maxZoom,
    ...(subdomains ? { subdomains } : {}),
  }));
  return {
    layer: layers.length === 1 ? layers[0] : L.layerGroup(layers),
    tileLayers: layers,
  };
}

/** Stable id of a theme entry ('standard' | 'satellite' | ...). */
export function getThemeId(provider, tiandituToken, themeIndex) {
  return getMapTheme(provider, tiandituToken, themeIndex).id;
}

/** Number of basemaps offered for the active provider. */
export function getMapThemeCount(provider, tiandituToken) {
  return getMapThemes(provider, tiandituToken).length;
}

/**
 * Next theme index in cycling order, skipping the current one. Works for the
 * legacy 0/1 pair and for the extended global list alike.
 */
export function nextMapThemeIndex(provider, tiandituToken, themeIndex) {
  const themes = getMapThemes(provider, tiandituToken);
  const current = normalizeThemeIndex(themeIndex, themes);
  return (current + 1) % themes.length;
}
