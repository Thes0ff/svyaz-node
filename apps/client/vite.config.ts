import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Thin UI only: all business logic lives in Rust (crates/client-core).
//
// `pnpm dev` serves the UI from Vite, so `/api` and `/ws` are proxied to the
// dev node and the page stays same-origin: no CORS exception and no absolute
// backend URL in the client. Override the target with SVYAZ_DEV_PROXY.
const devBackend = process.env.SVYAZ_DEV_PROXY || "http://127.0.0.1:8088";

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 5179,
    strictPort: true,
    host: "127.0.0.1",
    proxy: {
      "/api": { target: devBackend, changeOrigin: true },
      "/ws": { target: devBackend, ws: true, changeOrigin: true },
    },
    watch: {
      // `tauri dev` writes the binary and the WebView2 profile inside
      // `src-tauri/`. WebView2 keeps its Cookies/Local State files locked, and
      // chokidar then dies with `EBUSY: resource busy or locked` on Windows.
      // Neither directory is frontend source, so keep both out of the watcher.
      ignored: ["**/src-tauri/**", "**/.local-profiles/**"],
    },
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    target: "chrome105",
    rollupOptions: {
      output: {
        // Keep the framework in its own chunk: the screens are already lazy,
        // and a stable vendor hash means a UI edit no longer re-downloads
        // React on the PWA. The updater embeds the whole `dist/` either way.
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
