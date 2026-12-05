<script>
  // Search field with suggestions: streets, towns and places. Used for the main search and for
  // the "From" / "To" fields of directions. `extras` are shortcuts shown when the field is empty
  // (e.g. "Your location", "Choose on the map").
  import { api } from '../lib/api.js';
  import { kindLabel } from '../lib/format.js';

  let {
    value = $bindable(''),
    placeholder = 'Search',
    near = () => null,
    onpick,
    extras = [],
    icon = 'search',
    autofocus = false,
    label = placeholder,
  } = $props();

  let results = $state([]);
  let open = $state(false);
  let active = $state(-1);
  let loading = $state(false);
  let error = $state(null);
  let input;
  let timer;
  let seq = 0;
  const id = `sb-${Math.random().toString(36).slice(2, 8)}`;

  let options = $derived(value.trim().length >= 2 ? results : extras);

  function onInput() {
    open = true;
    active = -1;
    error = null;
    clearTimeout(timer);
    const q = value.trim();
    if (q.length < 2) {
      results = [];
      loading = false;
      return;
    }
    loading = true;
    timer = setTimeout(async () => {
      const mine = ++seq;
      try {
        const r = await api.search(q, near());
        if (mine === seq) results = r.results;
      } catch (e) {
        if (mine === seq) error = 'Search is not available right now.';
      } finally {
        if (mine === seq) loading = false;
      }
    }, 180);
  }

  function choose(opt) {
    open = false;
    active = -1;
    if (opt.action) {
      opt.action();
      return;
    }
    value = opt.name;
    onpick?.(opt);
    input?.blur();
  }

  function onKey(e) {
    if (!open && (e.key === 'ArrowDown' || e.key === 'Enter')) open = true;
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      active = Math.min(active + 1, options.length - 1);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      active = Math.max(active - 1, -1);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const opt = options[active >= 0 ? active : 0];
      if (opt) choose(opt);
    } else if (e.key === 'Escape') {
      open = false;
    }
  }

  export function focus() {
    input?.focus();
  }
</script>

<div class="sb" class:open={open && (options.length || loading || error || value.trim().length >= 2)}>
  <span class="ico {icon}" aria-hidden="true"></span>
  <input
    bind:this={input}
    bind:value
    oninput={onInput}
    onkeydown={onKey}
    onfocus={() => (open = true)}
    onblur={() => setTimeout(() => (open = false), 150)}
    {placeholder}
    aria-label={label}
    role="combobox"
    aria-expanded={open}
    aria-controls={id}
    aria-autocomplete="list"
    autocomplete="off"
    spellcheck="false"
    {autofocus}
  />
  {#if value}
    <button class="clear" aria-label="Clear" onmousedown={(e) => e.preventDefault()} onclick={() => { value = ''; results = []; input.focus(); onInput(); }}>✕</button>
  {/if}

  {#if open}
    <ul class="menu" {id} role="listbox">
      {#each options as opt, i}
        <li role="option" aria-selected={i === active}>
          <button class:active={i === active} onmousedown={(e) => e.preventDefault()} onclick={() => choose(opt)}>
            <span class="k {opt.kind ?? 'extra'}" aria-hidden="true"></span>
            <span class="t">
              <b>{opt.name ?? opt.label}</b>
              {#if opt.kind}<small>{kindLabel(opt)}{opt.context ? ` · ${opt.context}` : ''}</small>{/if}
            </span>
          </button>
        </li>
      {/each}
      {#if value.trim().length >= 2 && !loading && !error && !results.length}
        <li class="empty">No streets or places match “{value.trim()}”.</li>
      {/if}
      {#if loading && !results.length}<li class="empty">Searching…</li>{/if}
      {#if error}<li class="empty">{error}</li>{/if}
    </ul>
  {/if}
</div>

<style>
  .sb { position: relative; display: flex; align-items: center; background: #fff; border: 1px solid var(--line); border-radius: 11px; min-width: 0; flex: 1; }
  .sb:focus-within { border-color: #94a3b8; box-shadow: 0 0 0 3px rgba(148, 163, 184, 0.25); }
  input { flex: 1; min-width: 0; border: 0; outline: 0; background: none; font: inherit; font-size: 14px; padding: 9px 4px 9px 0; color: var(--ink); }
  input::placeholder { color: #94a3b8; }
  .ico { width: 34px; flex: none; display: grid; place-items: center; align-self: stretch; }
  .ico::before { content: ''; display: block; }
  .ico.search::before { width: 11px; height: 11px; border: 2px solid #94a3b8; border-radius: 50%; box-shadow: 4px 4px 0 -2.5px #94a3b8; transform: translate(-1px, -1px); }
  .ico.from::before { width: 10px; height: 10px; border-radius: 50%; background: var(--accent); box-shadow: 0 0 0 3px #a7f3d0; }
  .ico.to::before { width: 10px; height: 10px; border-radius: 3px; background: var(--ink); }
  .clear { border: 0; background: none; color: #94a3b8; cursor: pointer; padding: 0 10px; font-size: 13px; align-self: stretch; }
  .menu {
    position: absolute; top: calc(100% + 6px); left: 0; min-width: min(308px, calc(100vw - 48px)); width: 100%; z-index: 10; list-style: none; margin: 0; padding: 5px;
    background: #fff; border: 1px solid var(--line); border-radius: 12px; box-shadow: 0 12px 32px rgba(15, 23, 42, 0.18);
    max-height: 330px; overflow: auto;
  }
  .menu button { display: flex; gap: 10px; align-items: center; width: 100%; text-align: left; border: 0; background: none; padding: 7px 8px; border-radius: 8px; cursor: pointer; font: inherit; color: var(--ink); }
  .menu button:hover, .menu button.active { background: #f1f5f9; }
  .t { display: flex; flex-direction: column; min-width: 0; }
  .t b { font-size: 13.5px; font-weight: 600; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .t small { font-size: 12px; color: var(--muted); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .k { width: 26px; height: 26px; border-radius: 8px; flex: none; background: #f1f5f9 center / 14px no-repeat; position: relative; }
  .k.street::after { content: ''; position: absolute; inset: 11px 5px; background: #64748b; border-radius: 2px; }
  .k.place::after { content: ''; position: absolute; inset: 8px; border-radius: 50%; border: 2.5px solid #64748b; }
  .k.poi::after { content: ''; position: absolute; left: 9px; top: 6px; width: 8px; height: 8px; border-radius: 50% 50% 50% 0; transform: rotate(-45deg); border: 2.5px solid #64748b; }
  .k.extra { background: #ecfdf5; }
  .k.extra::after { content: ''; position: absolute; inset: 9px; border-radius: 50%; background: var(--accent); }
  .empty { padding: 8px 10px; font-size: 13px; color: var(--muted); }
</style>
