export const kmh = (v) => (v == null ? '—' : `${Math.round(v)} km/h`);
export const num = (v) => (v == null ? '—' : Math.round(v).toLocaleString('en-GB'));

export function ago(iso) {
  if (!iso) return 'never';
  const t = typeof iso === 'number' ? iso * 1000 : Date.parse(iso);
  const s = Math.max(0, (Date.now() - t) / 1000);
  if (s < 90) return 'just now';
  if (s < 3600) return `${Math.round(s / 60)} min ago`;
  if (s < 86400 * 2) return `${Math.round(s / 3600)} h ago`;
  return `${Math.round(s / 86400)} days ago`;
}

const CLASS = {
  motorway: 'Motorway', trunk: 'Highway', primary: 'Main road', secondary: 'Secondary road', tertiary: 'Local road',
  unclassified: 'Minor road', residential: 'Residential street', living_street: 'Residential street',
  service: 'Service road', track: 'Track / untarred road', road: 'Road',
};
export const roadClass = (h) => CLASS[h] ?? CLASS[h?.replace('_link', '')] ?? 'Road';

export function trafficLevel(ratio) {
  if (ratio == null) return null;
  if (ratio >= 0.75) return { label: 'Flowing', color: '#16a34a' };
  if (ratio >= 0.5) return { label: 'Slow', color: '#f59e0b' };
  if (ratio >= 0.25) return { label: 'Heavy traffic', color: '#dc2626' };
  return { label: 'Standstill', color: '#7f1d1d' };
}

/** How rough a road feels, from phone accelerometer readings (m/s² RMS). */
export function roughLabel(r) {
  if (r == null) return null;
  if (r < 1) return 'Smooth';
  if (r < 2) return 'Some bumps';
  return 'Very rough';
}
