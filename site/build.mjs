// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Builds the DriveLens landing page into site/dist:
//   - copies site/index.html and fills in {{VERSION}} from app/package.json
//   - copies the screenshots from docs/screenshots into site/dist/shots
// No dependencies; run with `node site/build.mjs` from any directory.
import { copyFileSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const site = dirname(fileURLToPath(import.meta.url));
const repo = join(site, "..");
const dist = join(site, "dist");

const { version } = JSON.parse(readFileSync(join(repo, "app", "package.json"), "utf8"));
if (!/^\d+\.\d+\.\d+$/.test(version)) throw new Error(`unexpected app version: ${version}`);

// When building for a release tag, the tag must match the app version.
const tag = process.env.GITHUB_REF_TYPE === "tag" ? process.env.GITHUB_REF_NAME : "";
if (tag && tag !== `v${version}`) {
  throw new Error(`tag ${tag} does not match app/package.json version v${version}`);
}

rmSync(dist, { recursive: true, force: true });
mkdirSync(join(dist, "shots"), { recursive: true });

const html = readFileSync(join(site, "index.html"), "utf8");
if (!html.includes("{{VERSION}}")) throw new Error("site/index.html has no {{VERSION}} placeholder");
writeFileSync(join(dist, "index.html"), html.replaceAll("{{VERSION}}", `v${version}`));

const shotsDir = join(repo, "docs", "screenshots");
const shots = readdirSync(shotsDir).filter((n) => /\.(?:jpg|jpeg|png|webp)$/i.test(n));
for (const name of shots) copyFileSync(join(shotsDir, name), join(dist, "shots", name));

// Every screenshot the page names (in <img src="shots/…"> or the carousel list) must exist.
const named = new Set([
  ...[...html.matchAll(/shots\/([\w.-]+\.(?:jpg|jpeg|png|webp))/gi)].map((m) => m[1]),
  ...[...html.matchAll(/"([\w.-]+\.(?:jpg|jpeg|png|webp))"/gi)].map((m) => m[1]),
]);
const missing = [...named].filter((n) => !shots.includes(n));
if (missing.length) throw new Error(`missing in docs/screenshots: ${missing.join(", ")}`);

console.log(`site built: v${version}, ${shots.length} screenshots -> ${dist}`);
