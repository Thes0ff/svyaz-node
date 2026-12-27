import { t as tr, subscribeLanguage } from "./i18n.ts";
// One place to change the project-support link and its wording. The UI never
// navigates its own WebView to this URL: every entry point goes through
// `openExternal` so Windows/Android hand the link to the system browser.
import { openExternal } from "./links";
import { BOOSTY_URL } from "./projectLinks";

// Re-exported for callers that already import the support helpers from here;
// the URL itself lives in `projectLinks.ts` next to the repository links.
export { BOOSTY_URL };

export let SUPPORT_TITLE = tr("support1826");
subscribeLanguage(() => { SUPPORT_TITLE = tr("support1826"); });

function makeSUPPORT_TEXT() { return tr("support1827"); }
export let SUPPORT_TEXT =
  makeSUPPORT_TEXT();
subscribeLanguage(() => { SUPPORT_TEXT = makeSUPPORT_TEXT(); });

function makeSUPPORT_CTA() { return tr("support1828"); }
export let SUPPORT_CTA = makeSUPPORT_CTA();
subscribeLanguage(() => { SUPPORT_CTA = makeSUPPORT_CTA(); });

/** Settings block: what the project page actually contains (no upsell, no ads). */
function makeBOOSTY_PERKS(): string[] { return [
  tr("support1829"),
  tr("support1830"),
  tr("support1831"),
  tr("support1832"),
]; }
export let BOOSTY_PERKS: string[] = makeBOOSTY_PERKS();
subscribeLanguage(() => { BOOSTY_PERKS = makeBOOSTY_PERKS(); });

/** Open the support link in the external browser. */
export function openSupportProject(): void {
  openExternal(BOOSTY_URL);
}
