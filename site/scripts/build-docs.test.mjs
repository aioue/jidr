import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { buildDocs, slugify, split } from "./build-docs.mjs";
import { dropInternalRefs } from "./refs.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const read = (path) => readFileSync(join(root, path), "utf8");

test("splits at ## headings, not at comments in code", () => {
  const { intro, sections } = split("# Title\n\nIntro\n\n## One\n\n```bash\n## not a heading\n```\n\n## Two\n\nText");
  assert.equal(intro, "Intro");
  assert.deepEqual(sections.map((s) => s.heading), ["One", "Two"]);
});

test("drops references to decisions, phases and issues, and keeps the rest", () => {
  assert.equal(dropInternalRefs("Saved on stop (D29, D42). Kept (Windows, D54); see (#78)."), "Saved on stop. Kept (Windows); see.");
  assert.equal(dropInternalRefs("Off (D22, off by default)"), "Off (off by default)");
  assert.equal(dropInternalRefs("Android (API 35)"), "Android (API 35)");
});

test("every link between the docs lands on a heading that exists", () => {
  const files = buildDocs(read);
  const anchors = new Set();
  for (const { file, text } of files) {
    const url = `/docs/${file.replace(".md", "")}/`;
    anchors.add(url);
    for (const [, heading] of text.matchAll(/^#{2,6} (.+)$/gm)) anchors.add(`${url}#${slugify(heading)}`);
  }
  const links = files.flatMap(({ text }) => [...text.matchAll(/\]\((\/docs\/[^)]*)\)/g)].map((m) => m[1]));
  assert.ok(links.length > 20);
  assert.deepEqual(links.filter((l) => !anchors.has(l)), []);
});
