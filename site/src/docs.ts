import { pages } from "../scripts/docs-pages.mjs";

/** The docs pages scripts/build-docs.mjs writes, in menu order. */
export const docs = pages.map(({ slug, title, menu = title, description }, order) => ({
  url: `/docs/${slug}/`,
  title,
  menu,
  description,
  order,
}));
