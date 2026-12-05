<script>
  // A town or place picked from search.
  import { kindLabel } from '../lib/format.js';
  let { item, onclose, ondirections } = $props();
</script>

<aside class="panel detail compact" aria-label="Place">
  <header>
    <div>
      <h2>{item.name}</h2>
      <p class="muted">{kindLabel(item)}{item.context ? ` · ${item.context}` : ''}</p>
    </div>
    <button class="icon" onclick={onclose} aria-label="Close">✕</button>
  </header>
  <div class="actions">
    <button class="primary" onclick={() => ondirections('to')}>Directions to here</button>
    <button class="ghost" onclick={() => ondirections('from')}>From here</button>
  </div>
</aside>
