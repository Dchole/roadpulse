<script>
  // 24 bars: typical speed at each hour of the day, coloured like the map.
  import { trafficLevel } from '../lib/format.js';

  let { profile = [], ref = 40, hour = new Date().getUTCHours() } = $props();

  const W = 288, H = 84, PAD = 14;
  let byHour = $derived(Object.fromEntries(profile.map((p) => [p.hour, p])));
  let max = $derived(Math.max(ref * 1.2, ...profile.map((p) => p.avg_kmh), 10));
  let refY = $derived(H - PAD - (ref / max) * (H - PAD - 6));
</script>

<svg viewBox="0 0 {W} {H}" class="chart" role="img" aria-label="Typical speed through the day">
  <line x1="0" x2={W} y1={refY} y2={refY} class="ref" />
  <text x="2" y={refY - 3} class="reflabel">clear road {Math.round(ref)} km/h</text>
  {#each Array(24) as _, h}
    {@const p = byHour[h]}
    {@const bw = W / 24}
    {#if p}
      {@const bh = Math.max(2, (p.avg_kmh / max) * (H - PAD - 6))}
      <rect
        x={h * bw + 1.5}
        y={H - PAD - bh}
        width={bw - 3}
        height={bh}
        rx="2"
        fill={trafficLevel(p.avg_kmh / ref)?.color}
        opacity={h === hour ? 1 : 0.75}
      >
        <title>{String(h).padStart(2, '0')}:00 — {Math.round(p.avg_kmh)} km/h ({p.trips} trips)</title>
      </rect>
    {:else}
      <rect x={h * bw + 1.5} y={H - PAD - 2} width={bw - 3} height="2" rx="1" class="empty" />
    {/if}
    {#if h === hour}
      <rect x={h * bw + 0.5} y="2" width={bw - 1} height={H - PAD - 1} rx="3" class="now" />
    {/if}
    {#if h % 6 === 0}
      <text x={h * bw + 2} y={H - 2} class="axis">{String(h).padStart(2, '0')}:00</text>
    {/if}
  {/each}
</svg>

<style>
  .chart { width: 100%; height: auto; display: block; }
  .ref { stroke: #94a3b8; stroke-dasharray: 3 3; stroke-width: 1; }
  .reflabel, .axis { font-size: 8.5px; fill: #64748b; }
  .empty { fill: #e2e8f0; }
  .now { fill: none; stroke: #0f172a; stroke-width: 1.2; }
</style>
