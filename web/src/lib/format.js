export const kmh = (v) => (v == null ? '—' : `${Math.round(v)} km/h`);
export const num = (v) => (v == null ? '—' : Math.round(v).toLocaleString('en-GB'));

/** A trip count the API hid: under 3, or a quiet road (quiet-road protection). */
export const few = (v) => (v == null ? 'Few' : num(v));

/** "today", "yesterday", "5 days ago" from a "YYYY-MM-DD" day (Ghana time is UTC). */
export function dayAgo(day) {
  if (!day) return null;
  const days = Math.round((Date.parse(new Date().toISOString().slice(0, 10)) - Date.parse(day)) / 86400000);
  if (days <= 0) return 'today';
  if (days === 1) return 'yesterday';
  return `${days} days ago`;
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

/** "7 min", "1 h 05 min" */
export function duration(min) {
  if (min == null) return '—';
  const m = Math.max(1, Math.round(min));
  if (m < 60) return `${m} min`;
  return `${Math.floor(m / 60)} h ${String(m % 60).padStart(2, '0')} min`;
}

/** "850 m", "2.4 km", "248 km" */
export function distance(m) {
  if (m == null) return '—';
  if (m < 950) return `${Math.round(m / 10) * 10} m`;
  if (m < 20000) return `${(m / 1000).toFixed(1)} km`;
  return `${Math.round(m / 1000)} km`;
}

const KIND = {
  city: 'City', town: 'Town', village: 'Village', suburb: 'Suburb', quarter: 'Area', neighbourhood: 'Neighbourhood',
  hamlet: 'Hamlet', locality: 'Area', isolated_dwelling: 'Settlement', fuel: 'Fuel station', marketplace: 'Market',
  place_of_worship: 'Place of worship', bus_station: 'Station', taxi: 'Taxi rank', aerodrome: 'Airport',
  fast_food: 'Fast food', university: 'University', college: 'College', school: 'School', hospital: 'Hospital',
  clinic: 'Clinic', pharmacy: 'Pharmacy', bank: 'Bank', atm: 'ATM', police: 'Police', mall: 'Shopping mall',
  supermarket: 'Supermarket', hotel: 'Hotel', guest_house: 'Guest house', restaurant: 'Restaurant', pub: 'Pub', bar: 'Bar',
  station: 'Station', building: 'Building', community_centre: 'Community centre', townhall: 'Town hall',
};

/** Human label for a search result: road class for streets, place type otherwise. */
export function kindLabel(item) {
  if (item.kind === 'street') return roadClass(item.label);
  return KIND[item.label] ?? item.label.replace(/_/g, ' ').replace(/^./, (c) => c.toUpperCase());
}

/** How close to zoom for a place of this importance. */
export function zoomFor(item) {
  return { city: 12, town: 13.5, suburb: 14.5, village: 14.5 }[item.label] ?? (item.kind === 'place' ? 15 : 16.5);
}
