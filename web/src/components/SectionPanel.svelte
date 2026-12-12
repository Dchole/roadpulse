<script>
  import SpeedChart from './SpeedChart.svelte';
  import { dayAgo, few, kmh, num, roadClass, roughLabel, trafficLevel } from '../lib/format.js';

  let { data, live = null, onclose } = $props();

  let s = $derived(data.stats);
  let ref = $derived(s.trips_30d >= 5 && s.freeflow_kmh ? s.freeflow_kmh : data.expected_kmh);
  let hour = new Date().getUTCHours();
  let usualNow = $derived(data.profile_today.find((p) => p.hour === hour)?.avg_kmh ?? s.typical_kmh);
  let liveRaw = $derived(live?.kmh ?? data.live?.kmh ?? null);
  let liveN = $derived(live?.n ?? data.live?.n ?? 0);
  // One trip can show the road clear, but slow traffic needs a second trip to agree.
  let unconfirmed = $derived(liveRaw != null && liveN < 2 && usualNow != null && liveRaw < usualNow);
  let current = $derived(unconfirmed ? null : liveRaw);
  let level = $derived(trafficLevel((current ?? usualNow) / ref));
  let causeText = $derived(
    s.slow_cause === 'road'
      ? 'Slow even when clear. The road itself is the problem (rough surface, potholes or narrow).'
      : s.slow_cause === 'traffic'
        ? 'Moves well when quiet, slows down in busy hours. Traffic is the problem.'
        : null,
  );
</script>

<aside class="panel detail" aria-label="Road details">
  <header>
    <div>
      <h2>{data.name ?? 'Unnamed road'}</h2>
      <p class="muted">{roadClass(data.highway)} · {num(data.length_m)} m section{data.surface ? ` · ${data.surface}` : ''}</p>
    </div>
    <button class="icon" onclick={onclose} aria-label="Close">✕</button>
  </header>

  <div class="now-row">
    <div class="big" style="--c:{level?.color ?? '#94a3b8'}">
      <span class="dot"></span>
      <div>
        <div class="value">{current != null ? kmh(current) : kmh(usualNow)}</div>
        <div class="muted small">
          {#if current != null}
            Live · {liveN} {liveN === 1 ? 'driver' : 'drivers'} in the last 15 min
          {:else if unconfirmed}
            Usual for this hour. One driver was slower just now ({kmh(liveRaw)}); waiting for a second to confirm
          {:else}
            Usual for this hour (no live data)
          {/if}
        </div>
      </div>
    </div>
    {#if level}<span class="pill" style="background:{level.color}">{level.label}</span>{/if}
  </div>

  <div class="grid">
    <div><span class="muted small">Usually now</span><b>{kmh(usualNow)}</b></div>
    <div><span class="muted small">Clear road</span><b>{kmh(ref)}</b></div>
    <div><span class="muted small">Trips today</span><b>{few(s.trips_24h)}</b></div>
    <div><span class="muted small">Trips 7 days</span><b>{num(s.trips_7d)}</b></div>
    <div><span class="muted small">Condition</span><b class="cap">{s.condition === 'unknown' ? 'Not enough data' : s.condition}</b></div>
    <div><span class="muted small">Surface feel</span><b>{roughLabel(s.roughness) ?? '—'}</b></div>
  </div>

  {#if causeText}<p class="note">{causeText}</p>{/if}

  <h3>Typical speed today ({new Date().toLocaleDateString('en-GB', { weekday: 'long' })})</h3>
  {#if data.profile_today.length}
    <SpeedChart profile={data.profile_today} {ref} {hour} />
  {:else}
    <p class="muted small">Not enough trips on this weekday yet.</p>
  {/if}

  <p class="muted small foot">{#if s.last_driven_day}Last driven {dayAgo(s.last_driven_day)} · {/if}{num(s.trips_30d)} trips in 30 days{#if s.updated_daily} · quiet road, figures updated daily{/if}</p>
</aside>
