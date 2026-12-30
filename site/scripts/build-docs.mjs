// Writes the docs pages (src/pages/docs/*.md, git-ignored) from README.md and
// docs/*.md, which stay the only source. Runs before `astro dev` and `astro
// build`. A section that `pages` names and the source no longer has fails the
// build, so a renamed heading can't drop a page unnoticed.

import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, posix } from "node:path";
import { fileURLToPath } from "node:url";

import { pages } from "./docs-pages.mjs";
import { dropInternalRefs } from "./refs.mjs";

const site = join(dirname(fileURLToPath(import.meta.url)), "..");
const root = join(site, "..");
const out = join(site, "src/pages/docs");
const GITHUB = "https://github.com/jidr-dev/jidr/blob/main/";

/** A heading's anchor, as GitHub and Astro make it. */
export const slugify = (heading) =>
  heading.toLowerCase().replace(/[^\p{L}\p{N}\s_-]/gu, "").trim().replace(/\s/g, "-");

/** Calls `line(text)` for each line outside code fences and keeps the others. */
function outsideCode(markdown, line) {
  let fence = null;
  return markdown.split("\n").map((text) => {
    const mark = /^\s*(```+|~~~+)/.exec(text)?.[1];
    if (mark && !fence) fence = mark;
    else if (mark && text.trim().startsWith(fence)) fence = null;
    else if (!fence) return line(text);
    return text;
  }).join("\n");
}

/** `{ intro, sections: [{ heading, body }] }`, split at the `##` headings. */
export function split(markdown) {
  const parts = [{ heading: null, lines: [] }];
  outsideCode(markdown, (text) => {
    const heading = /^## (.+)$/.exec(text)?.[1];
    return heading ? `\0${heading}` : text;
  }).split("\n").forEach((text) => {
    if (text.startsWith("\0")) parts.push({ heading: text.slice(1).trim(), lines: [] });
    else parts.at(-1).lines.push(text);
  });
  const [intro, ...sections] = parts.map((p) => ({ heading: p.heading, body: p.lines.join("\n").trim() }));
  return { intro: intro.body.replace(/^# .+\n*/, ""), sections };
}

function pick(page, markdown) {
  const { intro, sections } = split(markdown);
  for (const name of [...(page.only ?? []), ...(page.except ?? [])]) {
    if (!sections.some((s) => s.heading === name)) throw new Error(`${page.source} has no "## ${name}" section (${page.slug})`);
  }
  if (page.only) return { intro: "", sections: page.only.map((name) => sections.find((s) => s.heading === name)) };
  return { intro, sections: sections.filter((s) => !page.except?.includes(s.heading)) };
}

const subheadings = (markdown) => {
  const found = [];
  outsideCode(markdown, (text) => {
    const heading = /^#{3,6} (.+)$/.exec(text)?.[1];
    if (heading) found.push(heading);
    return text;
  });
  return found;
};

/** The site's Markdown for every page. `read(path)` returns a file of the repo. */
export function buildDocs(read) {
  const picked = pages.map((page) => ({ page, ...pick(page, read(page.source)) }));

  // Where each source heading ended up: "docs/cli.md#linux" → "/docs/linux/".
  const anchors = new Map();
  for (const { page, intro, sections } of picked) {
    const url = `/docs/${page.slug}/`;
    if (!page.only) anchors.set(page.source, url);
    const add = (heading, target) => anchors.set(`${page.source}#${slugify(heading)}`, target);
    const sub = (heading) => add(heading, `${url}#${slugify(dropInternalRefs(heading))}`);
    subheadings(intro).forEach(sub);
    for (const { heading, body } of sections) {
      // A page of one section has that section's heading as its title.
      if (page.only?.length === 1) add(heading, url);
      else sub(heading);
      subheadings(body).forEach(sub);
    }
  }

  // A file name as a link's label, or in the text, becomes the page's title.
  const titled = (url, label) => pages.find((p) => url.startsWith(`/docs/${p.slug}/`))?.title ?? label;
  const rewriteLinks = (source, text) =>
    text
      .replace(/(?<!\]\(|[\w/[`])docs\/[\w-]+\.md\b(?![\]`])/g, (file) => `[${file}](${posix.relative(posix.dirname(source), file)})`)
      .replace(/\[([^\]]*)\]\(([^)\s]+)\)/g, (whole, label, href) => {
        if (/^[a-z][a-z+.-]*:/i.test(href)) return whole;
        const [path, hash] = href.split("#");
        const file = path ? posix.normalize(posix.join(posix.dirname(source), path)) : source;
        const key = hash ? `${file}#${hash}` : file;
        const url = anchors.get(key) ?? GITHUB + key;
        return `[${/^[\w/-]+\.md$/.test(label) ? titled(url, label) : label}](${url})`;
      });

  return picked.map(({ page, intro, sections }, order) => {
    const single = page.only?.length === 1;
    const body = single
      ? outsideCode(sections[0].body, (text) => text.replace(/^##(#+ )/, "#$1"))
      : [intro, ...sections.map((s) => `## ${s.heading}\n\n${s.body}`)].filter(Boolean).join("\n\n");
    const markdown = outsideCode(body, (text) => rewriteLinks(page.source, dropInternalRefs(text)));
    const front = {
      layout: "../../layouts/Docs.astro",
      title: page.title,
      description: page.description,
      source: GITHUB + page.source,
      order,
    };
    const yaml = Object.entries(front).map(([k, v]) => `${k}: ${JSON.stringify(v)}`).join("\n");
    return { file: `${page.slug}.md`, text: `---\n${yaml}\n---\n\n${markdown}\n` };
  });
}

function main() {
  mkdirSync(out, { recursive: true });
  const files = buildDocs((path) => readFileSync(join(root, path), "utf8"));
  for (const { file, text } of files) writeFileSync(join(out, file), text);
  console.log(`build-docs: ${files.length} pages in src/pages/docs`);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) main();
