import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Browser/PWA build of the very same React UI.
//
// `pnpm build:web` writes `dist-web/`, which `messeger-server` serves when
// `SVYAZ_WEB_DIR` is set. The Tauri build keeps using `vite.config.ts` and
// `dist/`, so the desktop and Android bundles are unaffected.
//
// `pnpm dev:web` can run the PWA against a live dev node: `/api` and `/ws` are
// proxied to it, so the page stays same-origin (no CORS). Override the target
// with SVYAZ_DEV_PROXY.
const devBackend = process.env.SVYAZ_DEV_PROXY || "http://127.0.0.1:8088";

export default defineConfig({
  plugins: [react()],
  base: "/",
  clearScreen: false,
  server: {
    port: 5180,
    strictPort: true,
    host: "127.0.0.1",
    proxy: {
      "/api": { target: devBackend, changeOrigin: true },
      "/ws": { target: devBackend, ws: true, changeOrigin: true },
    },
    // Same reason as `vite.config.ts`: the WebView2 profile and the Rust target
    // live inside the project tree and cannot be watched on Windows.
    watch: {
      ignored: ["**/src-tauri/**", "**/.local-profiles/**"],
    },
  },
  build: {
    outDir: "dist-web",
    emptyOutDir: true,
    target: "es2022",
    sourcemap: false,
    rollupOptions: {
      output: {
        // Same split as the desktop build: lazy screens plus a stable React
        // vendor chunk, so a UI-only deploy keeps the framework cached.
        manualChunks(id: string) {
          if (!id.includes("node_modules")) return undefined;
          if (id.includes("react-dom") || id.includes("scheduler") || id.includes("/react/")) {
            return "react";
          }
          if (id.includes("qrcode")) return "qrcode";
          return "vendor";
        },
      },
    },
  },
});
