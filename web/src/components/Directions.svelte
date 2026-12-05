<script>
  // Directions: pick a start and an end (search, your location, or a tap on the map), get up to
  // three routes timed with what drivers measured, and see them on the map with traffic.
  import { onMount, untrack } from 'svelte';
  import maplibregl from 'maplibre-gl';
  import SearchBox from './SearchBox.svelte';
  import { api } from '../lib/api.js';
  import { distance, duration } from '../lib/format.js';
  import { addRouteLayers, clearRoutes, fitRoutes, showRoutes } from '../lib/routes.js';

  let { map, request = null, picking = $bindable(null), onclose } = $props();

  let from = $state({ text: '', point: null });
  let to = $state({ text: '', point: null });
  let vehicle = $state('car');
  let when = $state('now');
  let routes = $state([]);
  let sel = $state(0);
  let loading = $state(false);
  let error = $state(null);
  let showSteps = $state(false);
  let meta = $state(null);
  const markers = {};
  let fitKey = '';

  const HOURS = [5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 0, 1, 2, 3, 4];
  const hh = (h) => `${String(h).padStart(2, '0')}:00`;
  const near = () => {
    const c = map.getCenter();
    return [c.lng, c.lat];
  };

  function endpoint(which) {
    return which === 'from' ? from : to;
  }

  function setEnd(which, point, text) {
    const e = endpoint(which);
    e.point = point;
    e.text = text;
    placeMarker(which);
  }

  function placeMarker(which) {
    const e = endpoint(which);
    if (!e.point) {
      markers[which]?.remove();
      delete markers[which];
      return;
    }
    if (!markers[which]) {
      const el = document.createElement('div');
      el.className = `dir-pin ${which}`;
      el.setAttribute('aria-label', which === 'from' ? 'Start' : 'Destination');
      const m = new maplibregl.Marker({ element: el, draggable: true }).setLngLat(e.point).addTo(map);
      m.on('dragend', async () => {
        const ll = m.getLngLat();
        endpoint(which).point = [ll.lng, ll.lat];
        endpoint(which).text = await labelFor([ll.lng, ll.lat]);
      });
      markers[which] = m;
    } else {
      markers[which].setLngLat(e.point);
    }
  }

  async function labelFor(p) {
    try {
      const r = await api.reverse(p);
      if (r.street) return r.area ? `${r.street}, ${r.area}` : r.street;
      if (r.area) return `Near ${r.area}`;
    } catch {}
    return 'Pinned location';
  }

  function myLocation(which) {
    error = null;
    if (!navigator.geolocation) {
      error = 'This browser cannot share your location.';
      return;
    }
    endpoint(which).text = 'Finding your location…';
    navigator.geolocation.getCurrentPosition(
      (pos) => setEnd(which, [pos.coords.longitude, pos.coords.latitude], 'Your location'),
      () => {
        endpoint(which).text = '';
        error = 'Could not get your location. Search for a place or tap the map instead.';
      },
      { enableHighAccuracy: true, timeout: 10000 },
    );
  }

  let pickHandler = null;
  function chooseOnMap(which) {
    cancelPick();
    picking = which;
    map.getCanvas().style.cursor = 'crosshair';
    pickHandler = async (e) => {
      cancelPick(true);
      const p = [e.lngLat.lng, e.lngLat.lat];
      setEnd(which, p, 'Pinned location');
      endpoint(which).text = await labelFor(p);
    };
    map.once('click', pickHandler);
  }

  function cancelPick(fromClick = false) {
    if (pickHandler && !fromClick) map.off('click', pickHandler);
    pickHandler = null;
    map.getCanvas().style.cursor = '';
    // Let the current click finish before other map handlers stop ignoring clicks.
    setTimeout(() => (picking = null), 0);
  }

  const extras = (which) => [
    { label: 'Your location', action: () => myLocation(which) },
    { label: 'Choose on the map', action: () => chooseOnMap(which) },
  ];

  function swap() {
    const f = { ...from };
    from.text = to.text;
    from.point = to.point;
    to.text = f.text;
    to.point = f.point;
    placeMarker('from');
    placeMarker('to');
  }

  // Fetch routes whenever the trip changes.
  let seq = 0;
  $effect(() => {
    const [a, b, v, w] = [from.point, to.point, vehicle, when];
    syncUrl();
    if (!a || !b) {
      routes = [];
      clearRoutes(map);
      return;
    }
    const mine = ++seq;
    loading = true;
    error = null;
    api
      .directions(a, b, v, w === 'now' ? null : +w)
      .then((r) => {
        if (mine !== seq) return;
        routes = r.routes;
        meta = r;
        sel = 0;
        showSteps = false;
        const key = `${a}|${b}`;
        showRoutes(map, routes, 0);
        if (key !== fitKey) {
          fitKey = key;
          fitRoutes(map, routes);
        }
      })
      .catch((e) => {
        if (mine !== seq) return;
        routes = [];
        clearRoutes(map);
        error = /No route/i.test(e.message)
          ? 'No drivable route found between these points. Try moving a pin closer to a road.'
          : 'Directions are not available right now.';
      })
      .finally(() => mine === seq && (loading = false));
  });

  function pick(i) {
    sel = i;
    showSteps = false;
    showRoutes(map, routes, i);
  }

  function syncUrl() {
    const u = new URL(location.href);
    const fmt = (p) => `${p[0].toFixed(5)},${p[1].toFixed(5)}`;
    for (const [k, v] of [['from', from.point && fmt(from.point)], ['to', to.point && fmt(to.point)], ['vehicle', vehicle !== 'car' ? vehicle : null], ['at', when !== 'now' ? when : null]]) {
      if (v) u.searchParams.set(k, v);
      else u.searchParams.delete(k);
    }
    history.replaceState(null, '', u);
  }

  // A request from outside: "Directions to here" on a street or place, or a shared link.
  $effect(() => {
    const req = request;
    if (!req) return;
    // Only re-run when a new request arrives, not when the fields change.
    untrack(() => {
      for (const which of ['from', 'to']) {
        const r = req[which];
        if (r) setEnd(which, r.point, r.text ?? 'Pinned location');
        if (r && !r.text) labelFor(r.point).then((t) => (endpoint(which).text = t));
      }
      if (req.vehicle) vehicle = req.vehicle;
      if (req.at != null) when = String(req.at);
    });
  });

  onMount(() => {
    addRouteLayers(map, (i) => pick(i));
    return () => {
      if (pickHandler) map.off('click', pickHandler);
      map.getCanvas().style.cursor = '';
      Object.values(markers).forEach((m) => m.remove());
      clearRoutes(map);
      const u = new URL(location.href);
      ['from', 'to', 'vehicle', 'at'].forEach((k) => u.searchParams.delete(k));
      history.replaceState(null, '', u);
    };
  });

  let r = $derived(routes[sel]);
  const delay = (x) => (meta?.live ? Math.round(x.eta_min - x.usual_min) : 0);
</script>

<div class="dir">
  <div class="dir-head">
    <h2>Directions</h2>
    <button class="icon" onclick={onclose} aria-label="Close directions">✕</button>
  </div>

  <div class="ends">
    <div class="fields">
      <SearchBox bind:value={from.text} placeholder="Start: search or pick" label="Start" icon="from" {near} extras={extras('from')} onpick={(it) => setEnd('from', it.center, it.name)} />
      <SearchBox bind:value={to.text} placeholder="Destination" label="Destination" icon="to" {near} extras={extras('to')} onpick={(it) => setEnd('to', it.center, it.name)} />
    </div>
    <button class="icon swap" onclick={swap} aria-label="Swap start and destination" title="Swap">⇅</button>
  </div>

  {#if picking}
    <div class="pickhint">
      Tap the map to set the {picking === 'from' ? 'start' : 'destination'}.
      <button class="link" onclick={() => cancelPick()}>Cancel</button>
    </div>
  {/if}

  <div class="opts">
    <div class="segmented two" role="radiogroup" aria-label="Vehicle">
      <button role="radio" aria-checked={vehicle === 'car'} class:on={vehicle === 'car'} onclick={() => (vehicle = 'car')}>Car</button>
      <button role="radio" aria-checked={vehicle === 'motorbike'} class:on={vehicle === 'motorbike'} onclick={() => (vehicle = 'motorbike')}>Motorbike</button>
    </div>
    <select bind:value={when} aria-label="When">
      <option value="now">Leave now</option>
      {#each HOURS as h}<option value={String(h)}>Leave at {hh(h)}</option>{/each}
    </select>
  </div>

  {#if error}<p class="note">{error}</p>{/if}

  {#if loading && !routes.length}
    <p class="muted small">Finding routes…</p>
  {:else if !from.point || !to.point}
    <p class="muted small hint">
      Search for a street, town or place, use your location, or tap the map. Routes are timed with speeds drivers
      actually measured{when === 'now' ? ', including live traffic' : ''}.
    </p>
  {/if}

  {#if routes.length}
    <p class="muted small basis" class:loading>
      {#if meta?.live}Leaving now · live traffic where drivers are sharing{:else}Leaving at {hh(meta?.hour ?? 0)} · usual traffic for that hour{/if}
      · {meta?.vehicle === 'motorbike' ? 'motorbike' : 'car'}
    </p>
    <ol class="routes">
      {#each routes as x, i}
        <li>
          <button class="route" class:on={i === sel} onclick={() => pick(i)} aria-pressed={i === sel}>
            <div class="rt">
              <span class="eta">{duration(x.eta_min)}</span>
              <span class="len">{distance(x.length_m)}</span>
            </div>
            {#if x.via.length}<div class="via">via {x.via.join(' and ')}</div>{/if}
            <div class="chips">
              {#if i === 0 && routes.length > 1}<span class="chip best">Fastest</span>{/if}
              {#if delay(x) >= 1}<span class="chip slow">+{delay(x)} min traffic</span>{/if}
              {#if delay(x) <= -1}<span class="chip good">{-delay(x)} min quicker than usual</span>{/if}
              {#if x.learned_road_m > 0}<span class="chip found">Uses {distance(x.learned_road_m)} of road found by drivers</span>{/if}
            </div>
            <div class="cov">
              {#if x.data_coverage >= 10}
                Timed from drivers on {x.data_coverage}% of the way{x.live_coverage > 0 ? `, live on ${x.live_coverage}%` : ''}
              {:else}
                Few drivers here yet: time estimated from road types
              {/if}
            </div>
          </button>
        </li>
      {/each}
    </ol>

    {#if r}
      <button class="ghost steps-toggle" onclick={() => (showSteps = !showSteps)} aria-expanded={showSteps}>
        {showSteps ? 'Hide' : 'Show'} {r.steps.length} steps
      </button>
      {#if showSteps}
        <ol class="steps">
          {#each r.steps as s}
            <li>
              <button onclick={() => s.at && map.flyTo({ center: s.at, zoom: 17 })}>
                <span>{s.text}</span>
                {#if s.length_m > 0}<small>{distance(s.length_m)}</small>{/if}
              </button>
            </li>
          {/each}
        </ol>
      {/if}
      <div class="legend route-key">
        <span><i style="background:#2563eb"></i>Moving well / no data</span>
        <span><i style="background:#f59e0b"></i>Slow</span>
        <span><i style="background:#dc2626"></i>Heavy</span>
        <span><i style="background:#7f1d1d"></i>Standstill</span>
      </div>
    {/if}
  {/if}
</div>

<style>
  .dir { display: flex; flex-direction: column; gap: 10px; }
  .dir-head { display: flex; justify-content: space-between; align-items: center; }
  .ends { display: flex; gap: 6px; align-items: center; }
  .fields { flex: 1; display: flex; flex-direction: column; gap: 6px; min-width: 0; }
  .swap { font-size: 15px; }
  .opts { display: flex; gap: 8px; }
  .opts .segmented { flex: 1; }
  .opts select { flex: 1; }
  .segmented.two { grid-template-columns: 1fr 1fr; }
  .pickhint { font-size: 13px; background: #ecfdf5; border: 1px solid #a7f3d0; color: #065f46; padding: 8px 10px; border-radius: 9px; display: flex; justify-content: space-between; gap: 8px; }
  .link { border: 0; background: none; color: inherit; font: inherit; font-weight: 600; text-decoration: underline; cursor: pointer; padding: 0; }
  .hint { line-height: 1.5; }
  .basis.loading { opacity: 0.5; }
  .routes { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 8px; }
  .route { width: 100%; text-align: left; font: inherit; color: var(--ink); background: #fff; border: 1px solid var(--line); border-radius: 12px; padding: 10px 12px; cursor: pointer; display: flex; flex-direction: column; gap: 4px; }
  .route.on { border-color: #2563eb; box-shadow: 0 0 0 1px #2563eb inset; background: #f8fbff; }
  .rt { display: flex; align-items: baseline; gap: 8px; }
  .eta { font-size: 22px; font-weight: 700; letter-spacing: -0.02em; font-variant-numeric: tabular-nums; }
  .route.on .eta { color: #1d4ed8; }
  .len { color: var(--muted); font-size: 13px; font-weight: 600; }
  .via { font-size: 13px; color: #334155; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .chips { display: flex; flex-wrap: wrap; gap: 5px; }
  .chips:empty { display: none; }
  .chip { font-size: 11.5px; font-weight: 600; padding: 2px 8px; border-radius: 999px; }
  .chip.best { background: #dbeafe; color: #1e40af; }
  .chip.slow { background: #fef3c7; color: #92400e; }
  .chip.good { background: #dcfce7; color: #166534; }
  .chip.found { background: #fae8ff; color: #86198f; }
  .cov { font-size: 12px; color: var(--muted); }
  .steps-toggle { align-self: flex-start; }
  .steps { list-style: none; margin: 0; padding: 0; border-top: 1px solid var(--line); }
  .steps button { width: 100%; text-align: left; display: flex; justify-content: space-between; gap: 10px; border: 0; border-bottom: 1px solid var(--line); background: none; padding: 8px 2px; font: inherit; font-size: 13px; color: var(--ink); cursor: pointer; }
  .steps button:hover { background: #f8fafc; }
  .steps small { color: var(--muted); white-space: nowrap; }
  .route-key i { width: 16px; }
</style>
