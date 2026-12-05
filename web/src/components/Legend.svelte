<script>
  import { CONDITION, LOW_DATA, TRAFFIC, USAGE } from '../lib/style.js';
  let { mode, showDiscovered } = $props();
</script>

<div class="legend">
  {#if mode === 'traffic'}
    {#each TRAFFIC as t}<span title={t.note}><i style="background:{t.color}"></i>{t.label}</span>{/each}
    <span><i style="background:{LOW_DATA}"></i>Not enough trips yet</span>
    <span class="muted small">Bright = live · faded = usual for this hour</span>
  {:else if mode === 'condition'}
    {#each CONDITION as c}<span><i style="background:{c.color}"></i>{c.label}</span>{/each}
  {:else}
    {#each USAGE as u}<span><i style="background:{u.color}"></i>{u.label}</span>{/each}
    <span class="muted small">trips in the last 7 days</span>
  {/if}
  {#if showDiscovered}<span><i class="dash"></i>Road not on the map</span>{/if}
</div>
