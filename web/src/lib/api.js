// Thin client for the RoadPulse API. Paths are relative: dev server and nginx proxy /api.
const BASE = import.meta.env.VITE_API_BASE ?? '/api';

async function get(path) {
  const r = await fetch(`${BASE}${path}`);
  if (!r.ok) {
    let msg = `${r.status} ${path}`;
    try {
      msg = (await r.json()).error ?? msg;
    } catch {}
    throw new Error(msg);
  }
  return r.json();
}

export const api = {
  stats: () => get('/v1/stats'),
  section: (id) => get(`/v1/sections/${id}`),
  discovered: (id) => get(`/v1/discovered/${id}`),
  live: (b) => get(`/v1/live?bbox=${b.map((v) => v.toFixed(5)).join(',')}`),
  search: (q, near) => get(`/v1/search?q=${encodeURIComponent(q)}${near ? `&near=${pt(near)}` : ''}`),
  street: (id) => get(`/v1/streets/${id}`),
  reverse: (p) => get(`/v1/reverse?at=${pt(p)}`),
  directions: (from, to, vehicle, hour) =>
    get(`/v1/directions?from=${pt(from)}&to=${pt(to)}&vehicle=${vehicle}${hour == null ? '' : `&hour=${hour}`}`),
};

const pt = (p) => `${p[0].toFixed(6)},${p[1].toFixed(6)}`;

/** Websocket that streams live speed updates for the current viewport, reconnecting as needed. */
export function liveSocket(onUpdates) {
  let ws;
  let bbox = null;
  let closed = false;
  let retry = 1000;

  const url = () => {
    const base = import.meta.env.VITE_API_BASE ?? '/api';
    const u = new URL(`${base}/v1/live/ws`, location.href);
    u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:';
    return u.toString();
  };

  const connect = () => {
    ws = new WebSocket(url());
    ws.onopen = () => {
      retry = 1000;
      if (bbox) ws.send(JSON.stringify({ bbox }));
    };
    ws.onmessage = (e) => {
      try {
        onUpdates(JSON.parse(e.data));
      } catch {}
    };
    ws.onclose = () => {
      if (!closed) setTimeout(connect, (retry = Math.min(retry * 2, 30000)));
    };
  };
  connect();

  return {
    setBbox(b) {
      bbox = b;
      if (ws?.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ bbox }));
    },
    close() {
      closed = true;
      ws?.close();
    },
  };
}
