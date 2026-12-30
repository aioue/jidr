// The sitemap: the translated pages in each language, each listing the others
// as alternates (hreflang) so search engines pair /ar/ with /, plus the
// English-only pages.
import type { APIRoute } from "astro";
import { docs } from "../docs";
import { translations } from "../i18n";
import { posts } from "../posts";

export const GET: APIRoute = ({ site }) => {
  const url = (path: string) => new URL(path, site).href;
  const translated = translations.flatMap((versions) => {
    const alternates = [
      ...versions.map((v) => `<xhtml:link rel="alternate" hreflang="${v.lang}" href="${url(v.href)}"/>`),
      `<xhtml:link rel="alternate" hreflang="x-default" href="${url(versions[0].href)}"/>`,
    ].join("");
    return versions.map((v) => `<url><loc>${url(v.href)}</loc>${alternates}</url>`);
  });
  // English-only pages, without language alternates.
  const english = ["/vs/genymotion/", "/docs/", ...docs.map((d) => d.url), "/blog/", ...posts.map((p) => p.url)];
  const pages = english.map((path) => `<url><loc>${url(path)}</loc></url>`).join("");
  const entries = translated.join("") + pages;
  const body = `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:xhtml="http://www.w3.org/1999/xhtml">${entries}</urlset>\n`;
  return new Response(body, { headers: { "Content-Type": "application/xml; charset=utf-8" } });
};
