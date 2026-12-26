// Single source of truth for project repository links (installer and releases).
// Forks override the repository URL here once; the VPS wizard, release feed and
// manual download links are derived from it.
export const PROJECT_REPO_URL = "https://github.com/Thes0ff/svyaz-node";
export const PROJECT_BRANCH = "main";

/** Single source of truth for the project support / donation page. */
export const BOOSTY_URL = "https://boosty.to/svyaznode";

export function showBoostySidebar(flag: string | undefined): boolean {
  return flag !== "false";
}

/** Raw URL of the one-shot installer on the project branch. */
export const INSTALL_SCRIPT_URL =
  `${PROJECT_REPO_URL.replace("https://github.com/", "https://raw.githubusercontent.com/")}` +
  `/${PROJECT_BRANCH}/install.sh`;

/** Latest GitHub Release assets. */
export const RELEASE_DOWNLOAD_URL = `${PROJECT_REPO_URL}/releases/latest/download`;
export const UPDATE_FEED_URL = `${RELEASE_DOWNLOAD_URL}/latest.json`;
export const RELEASES_PAGE_URL = `${PROJECT_REPO_URL}/releases/latest`;
