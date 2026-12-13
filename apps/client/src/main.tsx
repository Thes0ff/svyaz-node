import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import PwaInstallHint from "./components/PwaInstallHint";
import ToastApp from "./ToastApp";
import { registerServiceWorker } from "./web/pwa";
import { installViewportSync } from "./web/viewport";
import { diag, installGlobalDiagnostics, platformLabel } from "./diagnostics";
import "./styles.css";

// The `toast` window reuses the same embedded bundle; the query string decides
// which root to mount, so it does not initialise the full chat engine.
const isToast = new URLSearchParams(window.location.search).get("window") === "toast";
if (isToast) document.documentElement.dataset.window = "toast";

if (!isToast) {
  installGlobalDiagnostics();
  diag.info("app", "start", { platform: platformLabel(), online: navigator.onLine });
}
if (!isToast) registerServiceWorker();
// iOS PWA: follow visualViewport so the composer stays above the keyboard.
if (!isToast) installViewportSync();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  isToast ? (
    <ToastApp />
  ) : (
    <React.StrictMode>
      <App />
      <PwaInstallHint />
    </React.StrictMode>
  ),
);
