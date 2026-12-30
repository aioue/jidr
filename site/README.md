# jidr.ly

The Jidr landing page: Astro (static) for Cloudflare Pages (D16), built with the Workbench tokens (D41). English at `/`, Arabic (RTL) at `/ar/` (D33). Deployed to Cloudflare Pages (project `jidr`) at https://jidr.ly. Cloudflare builds it from `main` on every push, and `release.yml` triggers a rebuild through the project's deploy hook once a release's DMG is uploaded. The Mac, Linux and Windows downloads, with their sizes and SHA-256, come from the newest complete GitHub release at build time (`scripts/release.mjs`), and so do the star and download counts (checksum files left out), which `/downloads.json` passes on to the badge in the repo's README; set `GITHUB_TOKEN` in the Pages build settings to avoid GitHub's rate limit.

```bash
npm ci
npm run dev          # http://localhost:4321 (generates the styles first)
npm run build        # → dist/ (generates the styles first)
npm test             # tests for the style generator
npm run lighthouse   # Lighthouse CI on dist/ (performance and accessibility ≥ 95)
```

- **Design:** the Roots landing page (`docs/design/README.md`): full-width bands of sky, soil, light and dark. `RootShowcase.astro` draws the roots, and a short script grows them with the scroll; without JavaScript or with reduced motion they are drawn whole. The blog and `/vs/genymotion/` keep the Workbench page style.
- **Phase:** `phase` in `src/config.ts`. `"soon"` (live now) is the coming-soon page; `"launch"` adds the download, agent/MCP, CI snippet and docs sections.
- **Copy:** `src/i18n.ts` holds the strings in English and Arabic (the Features and Releases pages keep theirs in `src/features.ts` and `src/releases.ts`); components read `Astro.currentLocale`. A new language is an entry there (`locales` and its strings), its locale in `astro.config.mjs` and a page like `src/pages/ar/index.astro` with its fonts; the language menu, hreflang links and sitemap follow `locales`. What depicts the app (the devices, the Library capture, the Rooted sheet, the agent transcript, commands) stays English on both pages.
- **Before launch:** in `src/config.ts`, set `release.version`, `sizeMb` and `sha256` from the published release's `SHA256SUMS.txt`, and `homebrew: true` once the cask exists (Phase 12b). The Download buttons link to `Jidr-<version>-arm64.dmg` on the `v<version>` release.
- **Styles are generated, never hand-edited** (`scripts/build-styles.mjs`, run before `dev` and `build`; outputs are git-ignored):
  - `src/styles/tokens.css`: every token in `docs/design/tokens.json` as a `--jidr-*` custom property, dark and light. That includes the Arabic landing sizes (`--jidr-type-web-*-ar`); a test checks they match the token block of `docs/design/jidr.css`.
  - `src/styles/workbench.css`: the component rules of `docs/design/jidr.css`, pruned to the classes the `.astro` files use. Use a class in a `class="…"` attribute and its rules come along.
  - `src/styles/site.css` (hand-written, tokens only): the page-level rules, the blog, and the landing page (`w-*` classes, with the `web` group of `tokens.json`, which only the site reads).
- **Fonts:** Geist, Geist Mono and Noto Kufi Arabic (OFL-1.1), self-hosted from `@fontsource`, only the weights and subsets in use. `src/layouts/Base.astro` has the faces both pages need and preloads each locale's hero faces; `src/pages/ar/index.astro` adds the Kufi faces only the Arabic page uses. Arabic headings use 600, the Arabic type group's weight, so no bold Kufi face loads.
- **App captures:** `src/assets/*.webp` come from `crates/jidr-ui/tests/golden/`: `library` (`launcher-populated.light`), `logcat` (`player-logcat.light`), `pool` (`launcher-pool.light`), `rooted` (the sheet of `root-success.dark`) and `panel-*` (the side panel of `widgets-*.light`). Convert one again when its screen changes.
- **Docs:** `/docs/` is generated from the repo's `README.md` and `docs/*.md` by `scripts/build-docs.mjs`; edit those files, not `src/pages/docs/*.md`. `scripts/docs-pages.mjs` lists the pages and the sections each one takes, and renaming a listed section without changing it there fails the build.
- **Releases:** `/releases/` lists the GitHub releases as of the last build. A line in `src/releases.ts` gives a version its summary in both languages; without one the page shows the release's own feature list.
- **Features:** `/features/`, with its copy in `src/features.ts`.
- **Brand assets:** `public/{favicon.svg,favicon.ico,favicon-32.png,apple-touch-icon.png,og-image.png,symbol.svg}` are copies of `assets/brand/web/*` (D39). Re-copy them when `assets/brand/build.sh` changes.
- **Public links:** `src/config.ts`. The repo link moves to the `jidr-dev` org with the repo (D26); the Sponsor buttons appear once `sponsors` is set.
- **Search and AI assistants:** `src/pages/404.astro` (Pages serves it with status 404 for unknown paths), `src/pages/sitemap.xml.ts` (both languages with hreflang), schema.org `SoftwareApplication` data in `src/layouts/Base.astro` (only what's true in the current phase), `public/llms.txt` (a plain-text summary for AI tools) and `public/robots.txt` (allows everyone and names the AI crawlers). Keep `llms.txt` in step with the README.
- **Blog:** a post is a Markdown file in `src/pages/blog/` with `layout: ../../layouts/Post.astro` and a `title`, `description` and `date`. `src/posts.ts` lists them for `/blog/` and the sitemap; add each new post to `llms.txt` under Guides.
- **Analytics (D48):** cookieless PostHog in production builds only (`analytics` in `src/config.ts`, `src/components/Analytics.astro`): pageviews, page leaves and clicks on elements with `data-track` (`download`, `github`, `copy`, `home`; `data-track-label` says which one, e.g. `blog-top`, `blog-bottom`). No cookies or browser storage, Do Not Track respected, no autocapture, replay, surveys or flags. Requests go through the Pages Function `functions/ingest/[[path]].ts` to PostHog US. The footer says so on both languages.
- **Rules:** no email capture (D34); the app has no telemetry (D17); no Google, Android or Genymotion logos; the Genymotion comparison is text only.
