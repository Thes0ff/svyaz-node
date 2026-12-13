// One place to change the project-support link and its wording. The UI never
// navigates its own WebView to this URL: every entry point goes through
// `openExternal` so Windows/Android hand the link to the system browser.
import { openExternal } from "./links";

/**
 * The single source of truth for the donation link. A self-hosted node shows
 * its operator's own page here; the placeholder points at the upstream Boosty
 * and is never hard-coded anywhere else in the app.
 */
export const BOOSTY_URL = "https://boosty.to/svyaz";

export const SUPPORT_TITLE = "Наш Boosty";

export const SUPPORT_TEXT =
  "«Связь» — независимый проект: серверы, звонки и разработка живут на добровольную поддержку. Рекламы и платных подписок внутри мессенджера нет. Если «Связь» вам полезна, поддержите её на Boosty — это помогает выпускать обновления и держать связь стабильной.";

export const SUPPORT_CTA = "Перейти на Boosty";

/** Open the support link in the external browser. */
export function openSupportProject(): void {
  openExternal(BOOSTY_URL);
}
