import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Browser/PWA build of the very same React UI.
//
// `pnpm build:web` writes `dist-web/`, which `messeger-server` serves when
// `MESSEGER_WEB_DIR` is set. The Tauri build keeps using `vite.config.ts` and
// `dist/`, so the desktop and Android bundles are unaffected.
export default defineConfig({
  plugins: [react()],
  base: "/",
  clearScreen: false,
  server: {
    port: 5180,
    strictPort: true,
    host: "127.0.0.1",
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
