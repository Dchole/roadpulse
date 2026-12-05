<script>
  import { onMount } from 'svelte';
  import maplibregl from 'maplibre-gl';
  import { api, liveSocket } from './lib/api.js';
  import { BASEMAP, GHANA_BOUNDS, addLayers, refreshTiles, setMode } from './lib/style.js';
  import { num, zoomFor } from './lib/format.js';
  import Legend from './components/Legend.svelte';
  import SectionPanel from './components/SectionPanel.svelte';
  import DiscoveredPanel from './components/DiscoveredPanel.svelte';
  import StreetPanel from './components/StreetPanel.svelte';
  import PlacePanel from './components/PlacePanel.svelte';
  import SearchBox from './components/SearchBox.svelte';
  import Directions from './components/Directions.svelte';

  const LIVE_WINDOW_S = 15 * 60;
  let mapEl;
  let map;
  let socket;
  let mode = $state('traffic');
  let showDiscovered = $state(true);
  let stats = $state(null);
  let selected = $state(null); // { kind, data }
  let selectedLive = $state(null);
  let collapsed = $state(false);
  let ready = $state(false);
  let view = $state('browse'); // browse | directions
  let dirRequest = $state(null);
  let picking = $state(null);
  let query = $state('');
  let placeMarker = null;
  const mobile = () => window.innerWidth <= 720;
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
    if (!f || picking) return;
    // A tap on an alternative route picks that route instead.
    if (map.getLayer('dir-alt-hit') && map.queryRenderedFeatures(e.point, { layers: ['dir-alt-hit'] }).length) return;
    const kind = f.layer.id.startsWith('discovered') ? 'discovered' : 'section';
    try {
      const data = kind === 'section' ? await api.section(f.id) : await api.discovered(f.id);
      clearPlace();
      selected = { kind, data };
      selectedLive = kind === 'section' ? (live.get(data.id) ?? null) : null;
      map.getSource('selected').setData({ type: 'Feature', geometry: data.geometry, properties: {} });
    } catch (err) {
      console.error(err);
    }
  }

  function closePanel() {
    selected = null;
    clearPlace();
    map?.getSource('selected')?.setData({ type: 'FeatureCollection', features: [] });
  }

  function clearPlace() {
    placeMarker?.remove();
    placeMarker = null;
  }

  /** Room the panels take up, so fitted things are not hidden behind them. */
  function padding() {
    if (mobile()) return { top: 90, bottom: Math.round(window.innerHeight * 0.45), left: 30, right: 30 };
    return { top: 60, bottom: 60, left: 380, right: 380 };
  }

  async function onSearchPick(item) {
    if (mobile()) collapsed = true;
    if (item.kind === 'street') {
      try {
        const data = await api.street(item.id);
        clearPlace();
        selected = { kind: 'street', data, center: item.center };
        map.getSource('selected').setData({ type: 'Feature', geometry: data.geometry, properties: {} });
        const [w, s_, e, n] = data.bbox;
        map.fitBounds([[w, s_], [e, n]], { padding: padding(), maxZoom: 17, duration: 900 });
      } catch (err) {
        console.error(err);
      }
      return;
    }
    map.getSource('selected').setData({ type: 'FeatureCollection', features: [] });
    clearPlace();
    const el = document.createElement('div');
    el.className = 'place-pin';
    placeMarker = new maplibregl.Marker({ element: el, anchor: 'bottom' }).setLngLat(item.center).addTo(map);
    selected = { kind: 'place', data: item, center: item.center };
    map.flyTo({ center: item.center, zoom: zoomFor(item), speed: 1.6 });
  }

  function directionsFor(which) {
    const target = { point: selected.center, text: selected.data.name };
    openDirections({ [which]: target });
  }

  function openDirections(request = null) {
    closePanel();
    collapsed = false;
    view = 'directions';
    dirRequest = request;
  }

  function closeDirections() {
    view = 'browse';
    dirRequest = null;
    picking = null;
  }

  function wholeCountry() {
    map.fitBounds(GHANA_BOUNDS, { padding: 20 });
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
    if (ready) setMode(map, mode, view === 'directions');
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
      ready = true;
      // A shared directions link: ?from=lon,lat&to=lon,lat[&vehicle=motorbike][&at=8]
      const q = new URLSearchParams(location.search);
      const pt = (v) => v?.split(',').map(Number).filter(Number.isFinite);
      const [f, t] = [pt(q.get('from')), pt(q.get('to'))];
      if (f?.length === 2 || t?.length === 2) {
        openDirections({
          from: f?.length === 2 ? { point: f } : null,
          to: t?.length === 2 ? { point: t } : null,
          vehicle: q.get('vehicle'),
          at: q.get('at'),
        });
      }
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

  {#if view !== 'directions'}
  <div class="searchrow">
    <SearchBox
      bind:value={query}
      placeholder="Search a street, town or place"
      near={() => { const c = map.getCenter(); return [c.lng, c.lat]; }}
      onpick={onSearchPick}
    />
    <button class="dirbtn" onclick={() => openDirections()} aria-label="Directions" title="Directions">
      <svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="M12 2.5 21.5 12 12 21.5 2.5 12z" fill="currentColor"/><path d="M9 14v-3.2h5V8.5l3.2 3.2-3.2 3.2v-2.3h-3.4V14z" fill="#fff"/></svg>
      <span>Directions</span>
    </button>
  </div>
  {/if}

  <div class="body">
    {#if view === 'directions' && ready}
      <Directions {map} request={dirRequest} bind:picking onclose={closeDirections} />
    {:else}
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
        <button class="ghost" onclick={locate}>Near me</button>
        <button class="ghost" onclick={wholeCountry}>All of Ghana</button>
      </div>

      <Legend {mode} {showDiscovered} />
    {/if}
  </div>
</section>

{#if selected?.kind === 'street'}
  <StreetPanel data={selected.data} onclose={closePanel} ondirections={directionsFor} />
{:else if selected?.kind === 'place'}
  <PlacePanel item={selected.data} onclose={closePanel} ondirections={directionsFor} />
{:else if selected?.kind === 'section'}
  <SectionPanel data={selected.data} live={selectedLive} onclose={closePanel} />
{:else if selected?.kind === 'discovered'}
  <DiscoveredPanel data={selected.data} onclose={closePanel} />
{/if}
