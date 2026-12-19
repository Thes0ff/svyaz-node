// Tauri regenerates the Android project. Stage the same resource in CI and locally.
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const main = join(process.argv[2], "app", "src", "main");
const manifest = join(main, "AndroidManifest.xml");
const xml = readFileSync(manifest, "utf8");
const attribute = 'android:networkSecurityConfig="@xml/network_security_config"';
const application = xml.match(/<application\b[^>]*>/)?.[0];
if (!application) throw new Error("Missing Android application element");
if (!application.includes(attribute)) {
  if (application.includes("android:networkSecurityConfig")) {
    throw new Error("Conflicting Android network security config");
  }
  writeFileSync(manifest, xml.replace(application, () => application.replace("<application", `<application ${attribute}`)));
}
const resources = join(main, "res", "xml");
mkdirSync(resources, { recursive: true });
copyFileSync(new URL("../apps/client/src-tauri/android/network_security_config.xml", import.meta.url),
  join(resources, "network_security_config.xml"));
