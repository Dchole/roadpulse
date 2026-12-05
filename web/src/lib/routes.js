// Map layers for directions: alternative routes in grey, the chosen route in blue with
// slow / heavy / standstill stretches drawn over it in traffic colours.
import maplibregl from 'maplibre-gl';

const EMPTY = { type: 'FeatureCollection', features: [] };
const TRAFFIC_COLOR = ['match', ['get', 'level'], 'slow', '#f59e0b', 'heavy', '#dc2626', 'standstill', '#7f1d1d', 'rgba(0,0,0,0)'];
const w = (a, b) => ['interpolate', ['linear'], ['zoom'], 8, a, 16, b];

export function addRouteLayers(map, onPickAlternative) {
  if (map.getSource('dir-alt')) return;
  map.addSource('dir-alt', { type: 'geojson', data: EMPTY });
  map.addSource('dir-sel', { type: 'geojson', data: EMPTY });
  map.addSource('dir-traffic', { type: 'geojson', data: EMPTY });
  const before = map.getStyle().layers.find((l) => l.type === 'symbol')?.id;
  const line = { 'line-cap': 'round', 'line-join': 'round' };
  map.addLayer({ id: 'dir-alt-casing', type: 'line', source: 'dir-alt', layout: line, paint: { 'line-color': '#ffffff', 'line-width': w(6, 14) } }, before);
  map.addLayer({ id: 'dir-alt', type: 'line', source: 'dir-alt', layout: line, paint: { 'line-color': '#94a3b8', 'line-width': w(3.5, 9) } }, before);
  map.addLayer({ id: 'dir-sel-casing', type: 'line', source: 'dir-sel', layout: line, paint: { 'line-color': '#1e3a8a', 'line-width': w(7.5, 17) } }, before);
  map.addLayer({ id: 'dir-sel', type: 'line', source: 'dir-sel', layout: line, paint: { 'line-color': '#2563eb', 'line-width': w(5, 12) } }, before);
  map.addLayer({ id: 'dir-traffic', type: 'line', source: 'dir-traffic', layout: line, paint: { 'line-color': TRAFFIC_COLOR, 'line-width': w(5, 12) } }, before);
  // Wide invisible line so alternatives are easy to tap.
  map.addLayer({ id: 'dir-alt-hit', type: 'line', source: 'dir-alt', paint: { 'line-color': '#000', 'line-opacity': 0, 'line-width': w(14, 26) } });
  map.on('click', 'dir-alt-hit', (e) => {
    const i = e.features?.[0]?.properties?.i;
    if (i != null) onPickAlternative(+i);
  });
  map.on('mouseenter', 'dir-alt-hit', () => (map.getCanvas().style.cursor = 'pointer'));
  map.on('mouseleave', 'dir-alt-hit', () => (map.getCanvas().style.cursor = ''));
}

export function showRoutes(map, routes, sel) {
  if (!map.getSource('dir-alt')) return;
  map.getSource('dir-alt').setData({
    type: 'FeatureCollection',
    features: routes.map((r, i) => ({ type: 'Feature', properties: { i }, geometry: r.geometry })).filter((_, i) => i !== sel),
  });
  const r = routes[sel];
  map.getSource('dir-sel').setData(r ? { type: 'Feature', properties: {}, geometry: r.geometry } : EMPTY);
  map.getSource('dir-traffic').setData({
    type: 'FeatureCollection',
    features: (r?.traffic ?? [])
      .filter((t) => t.level !== 'flowing' && t.level !== 'unknown')
      .map((t) => ({ type: 'Feature', properties: { level: t.level }, geometry: { type: 'MultiLineString', coordinates: t.lines } })),
  });
}

export function clearRoutes(map) {
  for (const id of ['dir-alt', 'dir-sel', 'dir-traffic']) map.getSource(id)?.setData(EMPTY);
}

/** Fit all routes in view, leaving room for the panel. */
export function fitRoutes(map, routes) {
  const b = new maplibregl.LngLatBounds();
  for (const r of routes) for (const c of r.geometry.coordinates) b.extend(c);
  if (b.isEmpty()) return;
  const panel = document.querySelector('.panel.main')?.getBoundingClientRect();
  const mobile = window.innerWidth <= 720;
  const padding = mobile
    ? { top: (panel?.bottom ?? 0) + 24, bottom: 40, left: 30, right: 30 }
    : { top: 60, bottom: 60, left: (panel?.right ?? 0) + 40, right: 60 };
  map.fitBounds(b, { padding, maxZoom: 16.5, duration: 700 });
}
