<script>
  import { onMount } from 'svelte';
  import maplibregl from 'maplibre-gl';
  import { api, liveSocket } from './lib/api.js';
  import { BASEMAP, GHANA_BOUNDS, addLayers, refreshTiles, setMode } from './lib/style.js';
  import { num } from './lib/format.js';
  import Legend from './components/Legend.svelte';
  import SectionPanel from './components/SectionPanel.svelte';
  import DiscoveredPanel from './components/DiscoveredPanel.svelte';

  const LIVE_WINDOW_S = 15 * 60;
  const PLACES = [
    ['All of Ghana', null],
    ['Accra', [-0.187, 5.6037, 12]],
    ['Kumasi', [-1.6244, 6.6885, 12]],
    ['Takoradi', [-1.76, 4.9016, 13]],
    ['Tamale', [-0.8393, 9.4008, 12.5]],
    ['Tema', [-0.0166, 5.6698, 12.5]],
    ['Kasoa', [-0.424, 5.534, 13]],
    ['Cape Coast', [-1.2466, 5.1053, 13]],
    ['Ho', [0.4713, 6.6008, 13]],
    ['Koforidua', [-0.2591, 6.094, 13]],
    ['Sunyani', [-2.3123, 7.3349, 13]],
    ['Techiman', [-1.9395, 7.5909, 13]],
    ['Obuasi', [-1.6633, 6.2027, 13]],
    ['Bolgatanga', [-0.8514, 10.7856, 13]],
    ['Wa', [-2.5099, 10.0601, 13]],
  ];

  let mapEl;
  let map;
  let socket;
  let mode = $state('traffic');
  let showDiscovered = $state(true);
  let stats = $state(null);
  let selected = $state(null); // { kind, data }
  let selectedLive = $state(null);
  let collapsed = $state(false);
  const live = new Map(); // section id -> { kmh, n, ts }

  function applyLive(updates) {
    for (const u of updates) {
      live.set(u.id, u);
      map.setFeatureState({ source: 'sections', sourceLayer: 'sections', id: u.id }, { live_kmh: u.kmh, live_n: u.n });
      if (selected?.kind === 'section' && selected.data.id === u.id) selectedLive = u;
    }
  }

  function expireLive() {
    const cutoff = Date.now() / 1000 - LIVE_WINDOW_S;
    for (const [id, u] of live) {
      if (u.ts < cutoff) {
        live.delete(id);
        map.removeFeatureState({ source: 'sections', sourceLayer: 'sections', id });
      }
    }
  }

  function viewBbox() {
    const b = map.getBounds();
    // Clamp to Ghana: nothing to fetch outside it.
    return [
      Math.max(b.getWest(), -3.6), Math.max(b.getSouth(), 4.4),
      Math.min(b.getEast(), 1.6), Math.min(b.getNorth(), 11.4),
    ];
  }

  let moveTimer;
  function onMove() {
    clearTimeout(moveTimer);
    moveTimer = setTimeout(async () => {
      const b = viewBbox();
      if (b[0] >= b[2] || b[1] >= b[3]) return;
      socket.setBbox(b);
      try {
        const { sections } = await api.live(b);
        applyLive(sections);
      } catch {}
    }, 250);
  }

  async function select(e) {
    const f = e.features?.[0];
    if (!f) return;
    const kind = f.layer.id.startsWith('discovered') ? 'discovered' : 'section';
    try {
      const data = kind === 'section' ? await api.section(f.id) : await api.discovered(f.id);
      selected = { kind, data };
      selectedLive = kind === 'section' ? (live.get(data.id) ?? null) : null;
      map.getSource('selected').setData({ type: 'Feature', geometry: data.geometry, properties: {} });
    } catch (err) {
      console.error(err);
    }
  }

  function closePanel() {
    selected = null;
    map?.getSource('selected')?.setData({ type: 'FeatureCollection', features: [] });
  }

  function goTo(i) {
    const p = PLACES[i][1];
    if (!p) map.fitBounds(GHANA_BOUNDS, { padding: 20 });
    else map.flyTo({ center: [p[0], p[1]], zoom: p[2], speed: 1.6 });
  }

  function locate() {
    navigator.geolocation?.getCurrentPosition(
      (pos) => map.flyTo({ center: [pos.coords.longitude, pos.coords.latitude], zoom: 14 }),
      () => {},
      { enableHighAccuracy: false, timeout: 8000 },
    );
  }

  async function loadStats() {
    try {
      stats = await api.stats();
    } catch {}
  }

  $effect(() => {
    if (map?.getLayer('sections')) setMode(map, mode);
  });
  $effect(() => {
    if (map?.getLayer('discovered')) {
      const v = showDiscovered ? 'visible' : 'none';
      map.setLayoutProperty('discovered', 'visibility', v);
      map.setLayoutProperty('discovered-hit', 'visibility', v);
    }
  });

  onMount(() => {
    map = new maplibregl.Map({
      container: mapEl,
      style: BASEMAP,
      bounds: GHANA_BOUNDS,
      fitBoundsOptions: { padding: 20 },
      maxBounds: [[-6, 3], [4, 13]],
      minZoom: 5.5,
      attributionControl: { compact: true, customAttribution: 'Road data © RoadPulse contributors' },
      hash: true,
    });
    map.addControl(new maplibregl.NavigationControl({ showCompass: false }), 'bottom-right');
    map.addControl(new maplibregl.ScaleControl({ unit: 'metric' }), 'bottom-left');

    map.on('load', () => {
      addLayers(map, mode);
      setMode(map, mode);
      socket = liveSocket(applyLive);
      onMove();
      for (const layer of ['sections-hit', 'discovered-hit']) {
        map.on('click', layer, select);
        map.on('mouseenter', layer, () => (map.getCanvas().style.cursor = 'pointer'));
        map.on('mouseleave', layer, () => (map.getCanvas().style.cursor = ''));
      }
    });
    map.on('moveend', onMove);

    loadStats();
    const timers = [
      setInterval(loadStats, 30_000),
      setInterval(expireLive, 30_000),
      setInterval(() => map.loaded() && refreshTiles(map), 180_000),
    ];
    return () => {
      timers.forEach(clearInterval);
      socket?.close();
      map.remove();
    };
  });
</script>

<div class="map" bind:this={mapEl}></div>

<section class="panel main" class:collapsed>
  <header>
    <div class="brand">
      <svg viewBox="0 0 32 32" width="28" height="28" aria-hidden="true"><rect width="32" height="32" rx="8" fill="#0f172a"/><path d="M4 20h6l3-8 4 13 3-9 2 4h6" fill="none" stroke="#34d399" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"/></svg>
      <div>
        <h1>RoadPulse Ghana</h1>
        <p class="muted small">Live road conditions from drivers who share their trips</p>
      </div>
    </div>
    <button class="icon mobile-only" onclick={() => (collapsed = !collapsed)} aria-label="Toggle panel">{collapsed ? '▾' : '▴'}</button>
  </header>

  <div class="body">
    <div class="stats">
      <div class="stat live"><b>{num(stats?.live_sections)}</b><span>road sections live now</span></div>
      <div class="stat"><b>{num(stats?.today.trips)}</b><span>trips shared today</span></div>
      <div class="stat"><b>{num(stats?.today.km_driven)}</b><span>km driven today</span></div>
      <div class="stat"><b>{num(stats?.today.contributors)}</b><span>contributors today</span></div>
      <div class="stat"><b>{num(stats?.km_covered_30d)}</b><span>km of road tracked (30 days)</span></div>
      <div class="stat"><b>{num(stats?.discovered_roads.confirmed)}</b><span>unmapped roads confirmed</span></div>
    </div>

    <div class="segmented" role="radiogroup" aria-label="Map colouring">
      <button role="radio" aria-checked={mode === 'traffic'} class:on={mode === 'traffic'} onclick={() => (mode = 'traffic')}>Traffic</button>
      <button role="radio" aria-checked={mode === 'condition'} class:on={mode === 'condition'} onclick={() => (mode = 'condition')}>Road condition</button>
      <button role="radio" aria-checked={mode === 'usage'} class:on={mode === 'usage'} onclick={() => (mode = 'usage')}>How busy</button>
    </div>

    <label class="check"><input type="checkbox" bind:checked={showDiscovered} /> Show roads missing from the map</label>

    <div class="row">
      <select onchange={(e) => goTo(+e.currentTarget.value)} aria-label="Go to town">
        {#each PLACES as [name], i}<option value={i}>{name}</option>{/each}
      </select>
      <button class="ghost" onclick={locate}>Near me</button>
    </div>

    <Legend {mode} {showDiscovered} />
  </div>
</section>

{#if selected?.kind === 'section'}
  <SectionPanel data={selected.data} live={selectedLive} onclose={closePanel} />
{:else if selected?.kind === 'discovered'}
  <DiscoveredPanel data={selected.data} onclose={closePanel} />
{/if}
