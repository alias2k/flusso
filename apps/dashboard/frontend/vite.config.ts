import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// Build the page into the crate's `dist/` (not committed), which `flusso-dashboard` serves from
// disk. During `npm run dev`, pass the API to a locally running dashboard server (default 8080).
export default defineConfig({
  plugins: [react(), tailwindcss()],
  build: {
    outDir: "../dist",
    emptyOutDir: true,
    // One view, loaded once: one chunk past the 500 kB default, compressed by the server. Warn when it grows.
    chunkSizeWarningLimit: 600,
  },
  server: {
    proxy: {
      "/api": "http://127.0.0.1:8080",
    },
  },
});
