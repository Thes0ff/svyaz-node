import React from "react";
import ReactDOM from "react-dom/client";
import { guestRoute } from "./guestLinks";
import { PermissionHints } from "./components/PermissionPanel";
import "./styles.css";

// The `toast` window reuses the same embedded bundle; the query string decides
// which root to mount, so it does not initialise the full chat engine.
const isToast = new URLSearchParams(window.location.search).get("window") === "toast";
if (isToast) document.documentElement.dataset.window = "toast";

const root = ReactDOM.createRoot(document.getElementById("root") as HTMLElement);
async function start() {
  const guest = guestRoute(location);
  if (guest) {
    const { default: GuestCall } = await import("./components/GuestCall");
    root.render(<><GuestCall {...guest} /><PermissionHints /></>);
    return;
  }
  if (isToast) {
    const { default: ToastApp } = await import("./ToastApp");
    root.render(<ToastApp />);
    return;
  }
  const [{ default: App }, { default: PwaInstallHint }, { default: WebUpdateBanner }, { registerServiceWorker },
    { installViewportSync }, { diag, installGlobalDiagnostics, platformLabel }] = await Promise.all([
    import("./App"), import("./components/PwaInstallHint"), import("./components/WebUpdateBanner"), import("./web/pwa"),
    import("./web/viewport"), import("./diagnostics"),
  ]);
  installGlobalDiagnostics();
  diag.info("app", "start", { platform: platformLabel(), online: navigator.onLine });
  registerServiceWorker();
  installViewportSync();
  root.render(<React.StrictMode><App /><PermissionHints /><PwaInstallHint /><WebUpdateBanner /></React.StrictMode>);
}
void start();
