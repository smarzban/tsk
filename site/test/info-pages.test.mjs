import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { readFile, readdir } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";

import { AUTHOR } from "../src/lib/agent-docs.mjs";

const siteRoot = dirname(fileURLToPath(new URL("../package.json", import.meta.url)));
const repoRoot = dirname(siteRoot);
const distDir = join(siteRoot, "dist");
const read = (path) => readFile(path, "utf8");

function ensureDist() {
  assert.ok(
    existsSync(join(distDir, "index.html")),
    "dist/ is missing: run `npm test`, or `npm run build` first",
  );
}

function jsonLdBlocks(html) {
  return [...html.matchAll(/<script type="application\/ld\+json">([\s\S]*?)<\/script>/g)].map(
    (match) => JSON.parse(match[1]),
  );
}

// The visible text of the page's article, tags stripped and entities decoded.
function articleText(html) {
  const article = html.match(/<article class="info-body">([\s\S]*?)<\/article>/)?.[1];
  assert.ok(article, "missing <article class=\"info-body\">");
  return article
    .replace(/<[^>]+>/g, " ")
    .replace(/&#39;/g, "'")
    .replace(/&quot;/g, '"')
    .replace(/&amp;/g, "&")
    .replace(/\s+/g, " ")
    .trim();
}

const PAGES = [
  { path: "/about/", h1: "About tsk" },
  { path: "/privacy/", h1: "Privacy: what gettsk.sh and tsk collect" },
];
const UPDATED = "2026-12-18";

test("about and privacy are canonical, in the sitemap, and dated", async () => {
  ensureDist();
  const sitemap = await read(join(distDir, "sitemap-0.xml"));
  for (const { path, h1 } of PAGES) {
    assert.match(sitemap, new RegExp(`<loc>https://www\\.gettsk\\.sh${path}</loc>`), `${path} in sitemap`);
    const html = await read(join(distDir, path, "index.html"));
    assert.match(html, new RegExp(`<link rel="canonical" href="https://www\\.gettsk\\.sh${path}">`));
    assert.match(html, new RegExp(`<h1>${h1}</h1>`));
    assert.match(html, new RegExp(`Updated <time datetime="${UPDATED}">${UPDATED}</time>`));
    const ld = jsonLdBlocks(html);
    assert.equal(ld.length, 1, `${path} has one JSON-LD block`);
    assert.equal(ld[0].url, `https://www.gettsk.sh${path}`);
    assert.equal(ld[0].dateModified, UPDATED);
  }
});

test("about page JSON-LD is an AboutPage by the same Person as the rest of the site", async () => {
  ensureDist();
  const html = await read(join(distDir, "about/index.html"));
  const [page] = jsonLdBlocks(html);
  assert.equal(page["@type"], "AboutPage");
  assert.deepEqual(page.author, AUTHOR);
  assert.deepEqual(page.about.author, AUTHOR);
  assert.equal(page.about.codeRepository, "https://github.com/smarzban/tsk");
  for (const href of [
    "https://github.com/smarzban",
    "https://x.com/smarzban",
    "https://github.com/smarzban/tsk",
    "https://github.com/smarzban/tsk/blob/main/LICENSE",
    "https://github.com/smarzban/tsk/issues",
    "/docs/install/",
  ]) {
    assert.ok(html.includes(`href="${href}"`), `about links ${href}`);
  }
});

test("about and privacy copy keeps the agreed voice", async () => {
  ensureDist();
  for (const { path } of PAGES) {
    const html = await read(join(distDir, path, "index.html"));
    const text = articleText(html);
    assert.doesNotMatch(html, /—/, `${path} has an em dash`);
    assert.doesNotMatch(text, /\b(solo|alone|one-person)\b/i, `${path} copy`);
  }
  assert.doesNotMatch(await read(join(siteRoot, "src/components/SiteFooter.astro")), /—/);
  const about = articleText(await read(join(distDir, "about/index.html")));
  assert.match(about, /built by Saeed Marzban/);
  assert.doesNotMatch(about, /\bstars?\b|★/i, "about prose has no star count");
});

async function htmlPages(dir = distDir) {
  const out = [];
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) out.push(...(await htmlPages(path)));
    else if (entry.name.endsWith(".html")) out.push(path);
  }
  return out;
}

test("every page's footer links about and privacy", async () => {
  ensureDist();
  const pages = await htmlPages();
  assert.ok(pages.length >= 16, `only ${pages.length} pages built`);
  for (const file of pages) {
    const html = await read(file);
    const foot =
      html.match(/<footer class="site-foot">[\s\S]*?<\/footer>/)?.[0] ??
      html.match(/<nav class="docs-site-foot\b[\s\S]*?<\/nav>/)?.[0];
    const rel = file.slice(distDir.length + 1);
    assert.ok(foot, `${rel} has no site footer`);
    assert.match(foot, /href="\/about\/"/, `${rel} footer links /about/`);
    assert.match(foot, /href="\/privacy\/"/, `${rel} footer links /privacy/`);
  }
});

test("privacy page names every browser storage key the site uses", async () => {
  ensureDist();
  const text = articleText(await read(join(distDir, "privacy/index.html")));
  const sources = [
    ...(await readdir(join(siteRoot, "src/scripts"))).map((name) => join(siteRoot, "src/scripts", name)),
    join(siteRoot, "src/lib/theme-init.mjs"),
  ];
  const keys = new Set();
  for (const file of sources) {
    const js = await read(file);
    if (!/localStorage|sessionStorage/.test(js)) continue;
    for (const [, key] of js.matchAll(/(?:KEY\s*=\s*|\b[ks]\s*=\s*|(?:local|session)Storage\.\w+Item\()["']([\w-]+)["']/g)) {
      keys.add(key);
    }
  }
  assert.deepEqual([...keys].sort(), ["starlight-theme", "tsk-gh-stars", "tsk-theme"]);
  for (const key of keys) assert.ok(text.includes(key), `privacy page names ${key}`);
  assert.doesNotMatch(
    (await Promise.all(sources.map(read))).join("\n"),
    /document\.cookie|sessionStorage/,
    "privacy page says the site sets no cookies and uses only local storage",
  );
});

test("privacy page matches the app's update check", async () => {
  ensureDist();
  const text = articleText(await read(join(distDir, "privacy/index.html")));
  const update = await read(join(repoRoot, "src/update.rs"));
  const url = update.match(/const RELEASES_URL: &str = "([^"]+)"/)?.[1];
  assert.ok(url && text.includes(url), `privacy page names ${url}`);
  assert.match(update, /env::var_os\("TSK_NO_UPDATE_CHECK"\)/);
  assert.match(text, /TSK_NO_UPDATE_CHECK/);
  assert.match(update, /STALE_AFTER_SECS: u64 = 24 \* 60 \* 60/);
  assert.match(text, /more than 24 hours old/);
  const stars = await read(join(siteRoot, "src/scripts/github-stars.js"));
  assert.match(stars, /CACHE_TTL = 6 \* 3600 \* 1000/);
  assert.match(stars, /BUILD_TTL = 24 \* 3600 \* 1000/);
  assert.match(text, /more than a day old/);
  assert.match(text, /waits six hours/);
});
