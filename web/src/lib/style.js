// Map layers and colour scales.
import basemapStyle from './basemap-style.json';

export const TILES = import.meta.env.VITE_TILES_BASE ?? '/tiles';

// The background map (streets, water, place names) is served by RoadPulse itself: Ghana's map
// tiles from Martin, fonts and icons from /basemap/ (built by scripts/build-basemap.sh), so
// viewers' map requests don't go to anyone else. VITE_BASEMAP_STYLE can point at another style.
function ownBasemap() {
  const abs = (path) => new URL(path, location.origin).href.replace(/%7B/g, '{').replace(/%7D/g, '}');
  const style = structuredClone(basemapStyle);
  style.sprite = abs(style.sprite);
  style.glyphs = abs(style.glyphs);
  const src = style.sources.openmaptiles;
  src.tiles = [abs(`${TILES}/basemap/{z}/{x}/{y}`)];
  return style;
}
export const BASEMAP = import.meta.env.VITE_BASEMAP_STYLE || ownBasemap();

export const GHANA_BOUNDS = [
  [-3.35, 4.6],
  [1.3, 11.2],
];

export const TRAFFIC = [
  { label: 'Flowing', color: '#16a34a', note: '75%+ of clear-road speed' },
  { label: 'Slow', color: '#f59e0b', note: '50–75%' },
  { label: 'Heavy', color: '#dc2626', note: '25–50%' },
  { label: 'Standstill', color: '#7f1d1d', note: 'under 25%' },
];

export const CONDITION = [
  { key: 'good', label: 'Good', color: '#16a34a' },
  { key: 'fair', label: 'Fair', color: '#eab308' },
  { key: 'poor', label: 'Poor', color: '#dc2626' },
  { key: 'unknown', label: 'Not enough data', color: '#94a3b8' },
];

export const USAGE = [
  { min: 0, label: '1–2 trips', color: '#c7d2fe' },
  { min: 3, label: '3–9', color: '#818cf8' },
  { min: 10, label: '10–29', color: '#4f46e5' },
  { min: 30, label: '30–99', color: '#3730a3' },
  { min: 100, label: '100+', color: '#1e1b4b' },
];

const isLive = ['!=', ['feature-state', 'live_kmh'], null];

// Reference = speed when the road is clear. Needs a few trips to be trusted; before that use the road class.
const refSpeed = ['max', 5, ['case', ['>=', ['get', 'trips_30d'], 5], ['coalesce', ['get', 'freeflow_kmh'], ['get', 'expected_kmh']], ['get', 'expected_kmh']]];
const usualSpeed = ['coalesce', ['get', 'hour_kmh'], ['get', 'typical_kmh'], ['get', 'expected_kmh']];
// Live speed when trusted: one trip can show a road clear but not slow (a lone slow reading may
// be a stop or someone on foot), so slow live traffic needs two trips.
const liveSpeed = ['case', ['>=', ['coalesce', ['feature-state', 'live_n'], 0], 2], ['feature-state', 'live_kmh'], ['max', ['feature-state', 'live_kmh'], usualSpeed]];
const nowSpeed = ['case', isLive, liveSpeed, usualSpeed];
const ratio = ['/', nowSpeed, refSpeed];

export const LOW_DATA = '#94a3b8';
export const MIN_TRIPS = 3;
// One or two trips are too few to judge (a single junction stop looks like a jam), unless live.
const trafficColor = [
  'case',
  ['all', ['!', isLive], ['<', ['coalesce', ['get', 'trips_30d'], 0], MIN_TRIPS]],
  LOW_DATA,
  ['step', ratio, TRAFFIC[3].color, 0.25, TRAFFIC[2].color, 0.5, TRAFFIC[1].color, 0.75, TRAFFIC[0].color],
];
const conditionColor = ['match', ['get', 'condition'], ...CONDITION.slice(0, 3).flatMap((c) => [c.key, c.color]), CONDITION[3].color];
const usageColor = ['step', ['coalesce', ['get', 'trips_7d'], 0], ...USAGE.flatMap((u, i) => (i === 0 ? [u.color] : [u.min, u.color]))];

const major = ['match', ['get', 'highway'], ['motorway', 'trunk', 'primary'], 1.6, ['secondary', 'tertiary'], 1.25, 1];
const width = (k = 1) => ['interpolate', ['exponential', 1.5], ['zoom'], 6, ['*', 0.8 * k, major], 10, ['*', 1.8 * k, major], 13, ['*', 3.5 * k, major], 16, ['*', 8 * k, major]];

export function colorFor(mode) {
  return mode === 'condition' ? conditionColor : mode === 'usage' ? usageColor : trafficColor;
}

export function opacityFor(mode) {
  if (mode === 'traffic') return ['case', isLive, 1, ['<', ['coalesce', ['get', 'trips_30d'], 0], MIN_TRIPS], 0.35, 0.55];
  if (mode === 'usage') return 0.9;
  return ['case', ['==', ['get', 'condition'], 'unknown'], 0.45, 0.9];
}

export function widthFor(mode) {
  if (mode === 'usage') {
    const k = ['interpolate', ['linear'], ['coalesce', ['get', 'trips_7d'], 0], 0, 0.7, 10, 1.2, 100, 2];
    return ['interpolate', ['exponential', 1.5], ['zoom'], 6, ['*', 0.8, k], 10, ['*', 1.8, k], 13, ['*', 3.5, k], 16, ['*', 8, k]];
  }
  return width();
}

export function addLayers(map, mode) {
  const ts = Date.now();
  map.addSource('sections', {
    type: 'vector',
    tiles: [`${new URL(TILES, location.href)}/sections/{z}/{x}/{y}?v=${ts}`],
    minzoom: 5,
    maxzoom: 16,
    promoteId: undefined,
  });
  map.addSource('discovered', {
    type: 'vector',
    tiles: [`${new URL(TILES, location.href)}/discovered/{z}/{x}/{y}?v=${ts}`],
    minzoom: 8,
    maxzoom: 16,
  });
  map.addSource('selected', { type: 'geojson', data: { type: 'FeatureCollection', features: [] } });

  // Put our roads under the basemap's labels.
  const firstLabel = map.getStyle().layers.find((l) => l.type === 'symbol')?.id;

  // Highlight for a picked road or street: dark outline and white halo drawn under the road's own
  // colour, so its traffic or condition still shows.
  map.addLayer(
    {
      id: 'selected-casing',
      type: 'line',
      source: 'selected',
      layout: { 'line-cap': 'round', 'line-join': 'round' },
      paint: { 'line-color': '#0f172a', 'line-width': ['interpolate', ['linear'], ['zoom'], 8, 7, 16, 19], 'line-opacity': 0.9 },
    },
    firstLabel,
  );
  map.addLayer(
    {
      id: 'selected',
      type: 'line',
      source: 'selected',
      layout: { 'line-cap': 'round', 'line-join': 'round' },
      paint: { 'line-color': '#ffffff', 'line-width': ['interpolate', ['linear'], ['zoom'], 8, 4, 16, 13] },
    },
    firstLabel,
  );
  map.addLayer(
    {
      id: 'sections-glow',
      type: 'line',
      source: 'sections',
      'source-layer': 'sections',
      layout: { 'line-cap': 'round', 'line-join': 'round' },
      paint: {
        'line-color': trafficColor,
        'line-width': width(3),
        'line-blur': ['interpolate', ['linear'], ['zoom'], 8, 2, 15, 8],
        'line-opacity': ['case', isLive, 0.35, 0],
      },
    },
    firstLabel,
  );
  map.addLayer(
    {
      id: 'sections',
      type: 'line',
      source: 'sections',
      'source-layer': 'sections',
      layout: { 'line-cap': 'round', 'line-join': 'round' },
      paint: { 'line-color': colorFor(mode), 'line-width': widthFor(mode), 'line-opacity': opacityFor(mode) },
    },
    firstLabel,
  );
  map.addLayer(
    {
      id: 'discovered',
      type: 'line',
      source: 'discovered',
      'source-layer': 'discovered',
      layout: { 'line-cap': 'round', 'line-join': 'round' },
      paint: {
        'line-color': '#c026d3',
        'line-width': ['interpolate', ['exponential', 1.5], ['zoom'], 9, 1.5, 13, 3.5, 16, 7],
        'line-dasharray': [1.2, 0.8],
        'line-opacity': ['case', ['==', ['get', 'status'], 'confirmed'], 1, 0.6],
      },
    },
    firstLabel,
  );
  // Wide invisible lines make thin roads easy to tap on a phone.
  for (const src of ['sections', 'discovered']) {
    map.addLayer({
      id: `${src}-hit`,
      type: 'line',
      source: src,
      'source-layer': src,
      paint: { 'line-color': '#000', 'line-width': ['interpolate', ['linear'], ['zoom'], 8, 8, 16, 22], 'line-opacity': 0 },
    });
  }
}

/** Colour roads by traffic, condition or usage. `dimmed` fades them behind directions. */
export function setMode(map, mode, dimmed = false) {
  map.setPaintProperty('sections', 'line-color', colorFor(mode));
  map.setPaintProperty('sections', 'line-opacity', dimmed ? ['*', 0.3, opacityFor(mode)] : opacityFor(mode));
  map.setPaintProperty('sections', 'line-width', widthFor(mode));
  map.setLayoutProperty('sections-glow', 'visibility', mode === 'traffic' && !dimmed ? 'visible' : 'none');
}

/** Re-fetch tiles so newly mapped roads and updated stats appear. */
export function refreshTiles(map) {
  const ts = Date.now();
  for (const id of ['sections', 'discovered']) {
    const src = map.getSource(id);
    src?.setTiles([`${new URL(TILES, location.href)}/${id}/{z}/{x}/{y}?v=${ts}`]);
  }
}
