import { defineConfig } from "astro/config";

// Static output for Cloudflare Pages (D16): English at /, Arabic at /ar/ (D33).
// The only scripts are the Copy button's and the language menu's, a few lines
// Astro bundles; Vue islands come in when a page needs state.
export default defineConfig({
  site: "https://jidr.ly",
  build: { inlineStylesheets: "always" },
  i18n: {
    locales: ["en", "ar"],
    defaultLocale: "en",
    routing: { prefixDefaultLocale: false },
  },
  // Blog code blocks: the high-contrast theme keeps every token readable on
  // the dark page (WCAG AA), which the default github-dark misses.
  markdown: { shikiConfig: { theme: "github-dark-high-contrast" } },
});
