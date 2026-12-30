// The README's downloads badge reads this (https://shields.io/badges/endpoint-badge),
// so it shows the same number as the site.
import type { APIRoute } from "astro";
import { downloadsFloor } from "../config";

export const GET: APIRoute = () =>
  Response.json({ schemaVersion: 1, label: "downloads", message: `${downloadsFloor}+`, color: "brightgreen" });
