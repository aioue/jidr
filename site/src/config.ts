import { latestRelease, popularity } from "../scripts/release.mjs";

// What the site shows and where it links. Everything that changes between the
// coming-soon page, launch day and later releases lives here.

// "soon" is the 11a coming-soon page (Star and Sponsor, no download); "launch"
// is the 11b page with the download, agent, CLI and docs sections.
export const phase: "soon" | "launch" = "launch";

// Public links (D1, D25, D26) and the X account. `sponsors` stays null
// until a GitHub Sponsors profile exists: the Sponsor buttons and section are
// hidden while it's null.
const repo = "https://github.com/jidr-dev/jidr";
const sponsors: string | null = null;
const x = "https://x.com/Jidr_ly";

// The release the Download buttons point at: the newest complete GitHub
// release, looked up when the site builds (scripts/release.mjs). A failed
// lookup fails the production build, so the last good deploy stays up; `astro
// dev` falls back to placeholders.
async function currentRelease() {
  try {
    return await latestRelease(repo);
  } catch (e) {
    if (import.meta.env.PROD) throw e;
    console.warn(`release lookup failed, using placeholders: ${e}`);
    const file = { url: `${repo}/releases/latest`, sizeMb: "?", sha256: "(offline)" };
    return { version: "0.0.0", files: { dmg: file, appimage: file, deb: file, msi: file } };
  }
}

export const release = {
  ...(await currentRelease()),
  // The cask in AbdurahmanAlmehdi/homebrew-tap, which release.yml keeps up to
  // date; shows the brew install and upgrade lines.
  homebrew: true,
};

// Shown next to the version and on the Star button, as of the last build.
async function currentPopularity() {
  try {
    return await popularity(repo);
  } catch (e) {
    if (import.meta.env.PROD) throw e;
    console.warn(`popularity lookup failed, using placeholders: ${e}`);
    return { downloads: 0, stars: 0, history: [] };
  }
}

const { downloads, stars, history } = await currentPopularity();
export { stars, history };
/** Rounded down to the hundred, e.g. "1,400". */
export const downloadsFloor = (Math.floor(downloads / 100) * 100).toLocaleString("en");

export const links = {
  repo,
  sponsors,
  x,
  xHandle: "@Jidr_ly",
  releases: `${repo}/releases`,
  dmg: release.files.dmg.url,
  doc: (path: string) => `${repo}/blob/main/${path}`,
};

// Site analytics (D48): cookieless PostHog, pageviews plus a few named clicks.
// `key` is the PostHog project's public token (phc_…). The script loads only
// in production builds with a key, so `astro dev` sends nothing; forks set it
// to null or to their own project. Requests go through
// the /ingest proxy in functions/ingest/[[path]].ts, first-party on jidr.ly.
export const analytics = {
  key: "phc_t9bWweRSDDHoLxpLkWnxJ6a6YntCi5oWbeDAHfkkNSDE" as string | null,
  apiHost: "/ingest",
  uiHost: "https://us.posthog.com",
};
