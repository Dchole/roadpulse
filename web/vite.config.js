import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

// Fonts and icons for the background map, as nginx serves them at /basemap/ in production.
// Built by scripts/build-basemap.sh; kept out of the bundle because the fonts are ~100 MB.
function basemapAssets() {
  const root = fileURLToPath(new URL('../data/basemap/public', import.meta.url));
  const types = { '.pbf': 'application/x-protobuf', '.json': 'application/json', '.png': 'image/png' };
  return {
    name: 'basemap-assets',
    configureServer(server) {
      server.middlewares.use('/basemap', (req, res, next) => {
        const file = path.join(root, decodeURIComponent(req.url.split('?')[0]));
        if (!file.startsWith(root + path.sep) || !fs.existsSync(file) || !fs.statSync(file).isFile()) return next();
        res.setHeader('Content-Type', types[path.extname(file)] ?? 'application/octet-stream');
        fs.createReadStream(file).pipe(res);
      });
    },
  };
}

// In development the API and tile server are proxied, mirroring the nginx setup in production.
export default defineConfig({
  plugins: [svelte(), basemapAssets()],
  server: {
    host: true,
    port: 5173,
    proxy: {
      '/api': { target: 'http://localhost:8081', rewrite: (p) => p.replace(/^\/api/, ''), ws: true },
      '/tiles': { target: 'http://localhost:3000', rewrite: (p) => p.replace(/^\/tiles/, '') },
    },
  },
  build: { target: 'es2022', chunkSizeWarningLimit: 1200 },
});
