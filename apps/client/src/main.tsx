import React from "react";
import { locale, preference, subscribeLanguage } from './i18n.ts';
import { invoke, isTauri } from './bridge';
import ReactDOM from "react-dom/client";
import { guestRoute } from "./guestLinks";
import { PermissionHints } from "./components/PermissionPanel";
import "./styles.css";

// The `toast` window reuses the same embedded bundle; the query string decides
// which root to mount, so it does not initialise the full chat engine.
const isToast = new URLSearchParams(window.location.search).get("window") === "toast";
if (isToast) document.documentElement.dataset.window = "toast";

const root = ReactDOM.createRoot(document.getElementById("root") as HTMLElement);
function render(view: () => React.ReactNode) {
  const update = () => root.render(view());
  subscribeLanguage(update);
  update();
}
async function start() {
  if (!isToast && isTauri()) {
    const sync = () => invoke('set_ui_language', {locale: locale(), automatic: preference() === 'auto'}).catch(() => undefined);
    subscribeLanguage(sync);
    await sync();
  }
  const guest = guestRoute(location);
  if (guest) {
    const { default: GuestCall } = await import("./components/GuestCall");
    render(() => <><GuestCall {...guest} /><PermissionHints /></>);
    return;
  }
  if (isToast) {
    const { default: ToastApp } = await import("./ToastApp");
    render(() => <ToastApp />);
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
  render(() => <React.StrictMode><App /><PermissionHints /><PwaInstallHint /><WebUpdateBanner /></React.StrictMode>);
}
void start();
