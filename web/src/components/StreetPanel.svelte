<script>
  // A whole street found by search: what drivers measured along all of it.
  import SpeedChart from './SpeedChart.svelte';
  import { dayAgo, distance, few, kmh, num, roadClass, roughLabel, trafficLevel } from '../lib/format.js';

  let { data, onclose, ondirections } = $props();

  let s = $derived(data.stats);
  let hour = new Date().getUTCHours();
  let usualNow = $derived(data.profile_today.find((p) => p.hour === hour)?.avg_kmh ?? s.typical_kmh);
  let current = $derived(data.live?.kmh ?? null);
  let level = $derived(trafficLevel((current ?? usualNow) / s.ref_kmh));
  let measured = $derived(s.condition_m.good + s.condition_m.fair + s.condition_m.poor);
  let hasData = $derived(s.sections_with_data > 0);
</script>

<aside class="panel detail" aria-label="Street details">
  <header>
    <div>
      <h2>{data.name}</h2>
      <p class="muted">{roadClass(data.highway)}{data.context ? ` · ${data.context}` : ''} · {distance(data.length_m)}</p>
    </div>
    <button class="icon" onclick={onclose} aria-label="Close">✕</button>
  </header>

  {#if hasData || current != null}
    <div class="now-row">
      <div class="big" style="--c:{level?.color ?? '#94a3b8'}">
        <span class="dot"></span>
        <div>
          <div class="value">{kmh(current ?? usualNow)}</div>
          <div class="muted small">
            {#if current != null}
              Live average · {data.live.drivers} {data.live.drivers === 1 ? 'driver' : 'drivers'} in the last 15 min
            {:else}
              Usual for this hour (no live data)
            {/if}
          </div>
        </div>
      </div>
      {#if level}<span class="pill" style="background:{level.color}">{level.label}</span>{/if}
    </div>
    {#if data.live && data.live.slowest_kmh < data.live.kmh * 0.6}
      <p class="note">Slowest part right now: {kmh(data.live.slowest_kmh)}.</p>
    {/if}

    <div class="grid">
      <div><span class="muted small">Usually now</span><b>{kmh(usualNow)}</b></div>
      <div><span class="muted small">Clear road</span><b>{kmh(s.ref_kmh)}</b></div>
      <div><span class="muted small">Trips today</span><b>{few(s.trips_24h)}</b></div>
      <div><span class="muted small">Trips 7 days</span><b>{num(s.trips_7d)}</b></div>
      <div><span class="muted small">Surface feel</span><b>{roughLabel(s.roughness) ?? '—'}</b></div>
      <div><span class="muted small">Measured</span><b>{s.sections_with_data} of {s.sections} parts</b></div>
    </div>

    {#if measured > 0}
      <h3>Condition along the street</h3>
      <div class="cond" role="img" aria-label="Condition by length">
        {#each [['good', '#16a34a'], ['fair', '#eab308'], ['poor', '#dc2626']] as [k, c]}
          {#if s.condition_m[k] > 0}<i style="flex:{s.condition_m[k]};background:{c}" title="{k}: {distance(s.condition_m[k])}"></i>{/if}
        {/each}
      </div>
      <p class="muted small cond-key">
        {#each [['good', 'Good'], ['fair', 'Fair'], ['poor', 'Poor']] as [k, l]}
          {#if s.condition_m[k] > 0}<span>{l} {distance(s.condition_m[k])}</span>{/if}
        {/each}
      </p>
    {/if}

    <h3>Typical speed today ({new Date().toLocaleDateString('en-GB', { weekday: 'long' })})</h3>
    {#if data.profile_today.length}
      <SpeedChart profile={data.profile_today} ref={s.ref_kmh} {hour} />
    {:else}
      <p class="muted small">Not enough trips on this weekday yet.</p>
    {/if}
    <p class="muted small foot">{#if s.last_driven_day}Last driven {dayAgo(s.last_driven_day)} · {/if}Busiest part: {num(s.trips_30d)} trips in 30 days{#if s.updated_daily} · quiet parts updated daily{/if}</p>
  {:else}
    <p class="note">No one has shared a trip on this street yet. It will fill in as drivers use it.</p>
  {/if}

  <div class="actions">
    <button class="primary" onclick={() => ondirections('to')}>Directions to here</button>
    <button class="ghost" onclick={() => ondirections('from')}>From here</button>
  </div>
</aside>

<style>
  .cond { display: flex; height: 8px; border-radius: 4px; overflow: hidden; gap: 2px; }
  .cond-key { display: flex; gap: 12px; margin-top: 6px; }
</style>
