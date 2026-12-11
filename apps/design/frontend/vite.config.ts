import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// Build the SPA into the crate's `dist/`, which `rust-embed` embeds into the
// `flusso-design` binary. During `npm run dev`, proxy the JSON API to a
// locally-running `flusso-design` (default port 7700).
export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: {
    // CodeMirror breaks on duplicate instances (its extensions fail instanceof
    // checks), and Vite's dev-dep optimizer can split these across pre-bundles.
    dedupe: [
      "@codemirror/state",
      "@codemirror/view",
      "@codemirror/language",
      "@codemirror/commands",
      "@codemirror/autocomplete",
      "@codemirror/search",
      "@codemirror/lint",
      "@lezer/common",
      "@lezer/highlight",
    ],
  },
  build: {
    outDir: "../dist",
    emptyOutDir: true,
  },
  server: {
    proxy: {
      // The browser's own Host goes through: the designer refuses a request whose
      // Origin names another host.
      "/api": { target: "http://127.0.0.1:7700", changeOrigin: false },
    },
  },
});
