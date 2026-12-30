// The release jidr.ly's Download buttons point at, read from GitHub when the
// site builds: the newest published release whose DMG and SHA256SUMS.txt are
// already uploaded. release.yml uploads them after tagging, so a build in the
// middle of a release still shows the last complete one, and the release's
// deploy hook rebuilds the site once the new files are there.
//
// Set GITHUB_TOKEN (read-only) where the site builds to stay clear of the
// API's limit of 60 unauthenticated requests an hour per IP.

import { dropInternalRefs } from "./refs.mjs";

/** The newest non-draft, non-prerelease release with its DMG and checksums. */
export function pickRelease(releases) {
  for (const r of releases) {
    if (r.draft || r.prerelease) continue;
    const version = r.tag_name.replace(/^v/, "");
    const dmg = r.assets.find((a) => a.name === `Jidr-${version}-arm64.dmg`);
    const sums = r.assets.find((a) => a.name === "SHA256SUMS.txt");
    if (dmg && sums) return { version, sums, assets: r.assets };
  }
  return null;
}

/** The SHA-256 of `name` in a `shasum -a 256` listing. */
export function shaFor(sums, name) {
  for (const line of sums.split("\n")) {
    const [hash, file] = line.trim().split(/\s+\*?/);
    if (file === name && /^[0-9a-f]{64}$/.test(hash)) return hash;
  }
  return null;
}

/** Bytes as decimal megabytes, as Finder and Homebrew show them. */
export function sizeMb(bytes) {
  return (bytes / 1e6).toFixed(1);
}

/** Downloads of the files people install, over all `releases`: checksum files don't count. */
export function countDownloads(releases) {
  return releases
    .flatMap((r) => r.assets)
    .filter((a) => !/sha256/i.test(a.name))
    .reduce((n, a) => n + a.download_count, 0);
}

function headers(token) {
  const h = { Accept: "application/vnd.github+json", "User-Agent": "jidr.ly-build" };
  return token ? { ...h, Authorization: `Bearer ${token}` } : h;
}

// Commits that change the project rather than the app a visitor installs.
const INTERNAL = new Set(["site", "scripts", "ci", "docs", "release", "spike", "xtask", "testkit"]);

/** A release-please body as `{ features, fixes }`, each a list of
 * `{ scope, text }`, without commit links, internal references and duplicates. */
export function parseNotes(body) {
  const notes = { features: [], fixes: [] };
  let list = null;
  for (const line of body.split(/\r?\n/)) {
    const heading = /^### (.+)$/.exec(line)?.[1];
    if (heading) list = { Features: notes.features, "Bug Fixes": notes.fixes }[heading] ?? null;
    const entry = /^\* (?:\*\*([^*]+):\*\* )?(.+)$/.exec(line);
    if (!list || !entry) continue;
    const scope = entry[1] ?? "";
    if (scope && scope.split(",").every((s) => INTERNAL.has(s.trim()))) continue;
    const plain = entry[2]
      .replace(/,? closes .*$/, "")
      .replace(/\s*\(\[[0-9a-f]{7,}\]\([^)]+\)\)/g, "")
      .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
      .replace(/&lt;/g, "<")
      .replace(/&gt;/g, ">");
    const text = dropInternalRefs(plain).trim();
    if (!list.some((n) => n.text === text)) list.push({ scope, text });
  }
  return notes;
}

/** The published releases that have their files, newest first. */
export function releaseHistory(releases) {
  return releases
    .filter((r) => pickRelease([r]))
    .map((r) => ({
      version: r.tag_name.replace(/^v/, ""),
      date: r.published_at,
      url: r.html_url,
      ...parseNotes(r.body ?? ""),
    }));
}

/** `{ downloads, stars, history }` of `https://github.com/<owner>/<repo>`. */
export async function popularity(repo, { fetch = globalThis.fetch, token = process.env.GITHUB_TOKEN } = {}) {
  const api = `https://api.github.com/repos${new URL(repo).pathname}`;
  const [about, releases] = await Promise.all(
    [api, `${api}/releases?per_page=100`].map(async (url) => {
      const res = await fetch(url, { headers: headers(token) });
      if (!res.ok) throw new Error(`${url}: HTTP ${res.status}`);
      return res.json();
    }),
  );
  return { downloads: countDownloads(releases), stars: about.stargazers_count, history: releaseHistory(releases) };
}

/** The installers in a release, by the names release.yml gives them. */
const installers = (version) => ({
  dmg: `Jidr-${version}-arm64.dmg`,
  appimage: `Jidr-${version}-x86_64.AppImage`,
  deb: `jidr_${version}_amd64.deb`,
  msi: `jidr-${version}-x86_64.msi`,
});

/** `{ version, files }` for `https://github.com/<owner>/<repo>`. `files` has a
 * `{ url, sizeMb, sha256 }` for each installer, without the Linux and Windows
 * ones a release doesn't carry (they upload in their own jobs). */
export async function latestRelease(repo, { fetch = globalThis.fetch, token = process.env.GITHUB_TOKEN } = {}) {
  const api = `https://api.github.com/repos${new URL(repo).pathname}/releases?per_page=10`;
  const res = await fetch(api, { headers: headers(token) });
  if (!res.ok) throw new Error(`GitHub releases: HTTP ${res.status}`);
  const picked = pickRelease(await res.json());
  if (!picked) throw new Error("no published release has its DMG and SHA256SUMS.txt yet");
  const sums = await fetch(picked.sums.browser_download_url);
  if (!sums.ok) throw new Error(`SHA256SUMS.txt: HTTP ${sums.status}`);
  const listing = await sums.text();
  const files = {};
  for (const [kind, name] of Object.entries(installers(picked.version))) {
    const asset = picked.assets.find((a) => a.name === name);
    const sha256 = shaFor(listing, name);
    if (asset && sha256) files[kind] = { url: asset.browser_download_url, sizeMb: sizeMb(asset.size), sha256 };
  }
  if (!files.dmg) throw new Error(`SHA256SUMS.txt has no line for ${installers(picked.version).dmg}`);
  return { version: picked.version, files };
}
