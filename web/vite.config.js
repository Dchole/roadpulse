import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

// In development the API and tile server are proxied, mirroring the nginx setup in production.
export default defineConfig({
  plugins: [svelte()],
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
