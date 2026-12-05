<script>
  import { ago, kmh, num, roughLabel } from '../lib/format.js';
  let { data, onclose } = $props();
  let confirmed = $derived(data.status === 'confirmed');
</script>

<aside class="panel detail" aria-label="Discovered road">
  <header>
    <div>
      <h2>Road not on the map</h2>
      <p class="muted">Found by contributors driving where no mapped road exists</p>
    </div>
    <button class="icon" onclick={onclose} aria-label="Close">✕</button>
  </header>

  <div class="now-row">
    <span class="pill" style="background:{confirmed ? '#a21caf' : '#d8b4fe'};color:{confirmed ? '#fff' : '#3b0764'}">
      {confirmed ? 'Confirmed drivable' : 'Unconfirmed'}
    </span>
    <span class="muted small">{confirmed ? '3 or more different drivers used it' : 'Needs 3 different drivers to confirm'}</span>
  </div>

  <div class="grid">
    <div><span class="muted small">Length</span><b>{num(data.length_m)} m</b></div>
    <div><span class="muted small">Average speed</span><b>{kmh(data.avg_kmh)}</b></div>
    <div><span class="muted small">Drivers</span><b>{num(data.contributors)}</b></div>
    <div><span class="muted small">Trips</span><b>{num(data.trips)}</b></div>
    <div><span class="muted small">Surface feel</span><b>{roughLabel(data.roughness) ?? '—'}</b></div>
    <div><span class="muted small">Last driven</span><b>{ago(data.last_seen)}</b></div>
  </div>
  <p class="muted small foot">First seen {ago(data.first_seen)}</p>
</aside>
