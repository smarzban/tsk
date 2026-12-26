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
  { path: "/about/", h1: "About tsk", updated: "2026-12-18" },
  { path: "/privacy/", h1: "Privacy: what gettsk.sh and tsk collect", updated: "2026-12-26" },
  {
    path: "/compare/",
    updated: "2026-12-26",
    h1: "Best terminal task boards and CLI task managers for coding agents \\(2026\\)",
  },
];
// When the rows of the compare page were last checked.
const CHECKED = "2026-12-18";

test("about, privacy, and compare are canonical, in the sitemap, and dated", async () => {
  ensureDist();
  const sitemap = await read(join(distDir, "sitemap-0.xml"));
  for (const { path, h1, updated } of PAGES) {
    assert.match(sitemap, new RegExp(`<loc>https://www\\.gettsk\\.sh${path}</loc>`), `${path} in sitemap`);
    const html = await read(join(distDir, path, "index.html"));
    assert.match(html, new RegExp(`<link rel="canonical" href="https://www\\.gettsk\\.sh${path}">`));
    assert.match(html, new RegExp(`<h1>${h1}</h1>`));
    assert.match(html, new RegExp(`Updated <time datetime="${updated}">${updated}</time>`), `${path} updated date`);
    const ld = jsonLdBlocks(html);
    assert.equal(ld.length, 1, `${path} has one JSON-LD block`);
    assert.equal(ld[0].url, `https://www.gettsk.sh${path}`);
    assert.equal(ld[0].dateModified, updated);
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

test("about, privacy, and compare copy keeps the agreed voice", async () => {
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

test("every page's footer links about, privacy, and compare", async () => {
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
    assert.match(foot, /href="\/compare\/"/, `${rel} footer links /compare/`);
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
  const update = await read(join(repoRoot, "crates/tsk-store/src/update.rs"));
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

test("about, privacy, and compare load analytics, the theme toggle, and the star refresh", async () => {
  ensureDist();
  for (const { path } of PAGES) {
    const html = await read(join(distDir, path, "index.html"));
    const head = html.match(/<head>([\s\S]*?)<\/head>/)?.[1] ?? "";
    assert.match(head, /<script\b[^>]*\bsrc="\/_vercel\/insights\/script\.js"[^>]*><\/script>/, `${path} analytics script`);
    assert.ok(
      head.includes(`<vercel-analytics hidden data-route="${path}" data-path="${path}"></vercel-analytics>`),
      `${path} analytics route marker`,
    );
    assert.match(html, /data-theme-toggle/);
    assert.match(html, /data-gh-stars\b/);
    const srcs = [...html.matchAll(/<script type="module" src="(\/_astro\/[^"]+\.js)"><\/script>/g)].map((m) => m[1]);
    const bundles = (await Promise.all(srcs.map((src) => read(join(distDir, src.slice(1)))))).join("\n");
    assert.ok(bundles.includes("tsk-theme") && bundles.includes("vaq"), `${path} bundles theme.js and the pageview`);
    assert.ok(bundles.includes("api.github.com/repos/smarzban/tsk"), `${path} bundles github-stars.js`);
  }
});

test("docs footer keeps Starlight's edit link, last updated, and pagination", async () => {
  ensureDist();
  const html = await read(join(distDir, "docs/storage/index.html"));
  assert.match(html, /class="pagination-links\b/);
  assert.match(html, /href="https:\/\/github\.com\/smarzban\/tsk\/edit\/main\/site\/[^"]+"/);
  assert.match(html, /Last updated/);
});

test("llms.txt lists about, privacy, and compare", async () => {
  const text = await read(join(siteRoot, "public/llms.txt"));
  assert.match(text, /https:\/\/www\.gettsk\.sh\/compare\/(\s|$)/);
  assert.match(text, /https:\/\/www\.gettsk\.sh\/about\/(\s|$)/);
  assert.match(text, /https:\/\/www\.gettsk\.sh\/privacy\/(\s|$)/);
});

test("privacy page keeps the host unnamed and makes no retention claim", async () => {
  ensureDist();
  const text = articleText(await read(join(distDir, "privacy/index.html")));
  assert.doesNotMatch(text, /vercel/i);
  assert.doesNotMatch(text, /\bretain|\bretention|\bkept for\b|\b\d+ (days|months)\b/i);
  assert.match(text, /not encrypted, so keep the repository private/);
});

const COMPARED = ["tsk", "Backlog.md", "Beads", "Kanbn", "Taskwarrior", "dstask", "Dooit", "taskbook"];

test("compare table lists exactly the approved tools, unlinked and licensed", async () => {
  ensureDist();
  const html = await read(join(distDir, "compare/index.html"));
  const table = html.match(/<h2 id="comparison">[\s\S]*?<table class="table-wide">([\s\S]*?)<\/table>/)?.[1];
  assert.ok(table, "compare page has a comparison table");
  const head = [...table.matchAll(/<th scope="col">([^<]+)<\/th>/g)].map((m) => m[1]);
  assert.deepEqual(head, ["Tool", "Interface", "Where tasks live", "Agent support", "License"]);
  const rows = [...table.matchAll(/<th scope="row">([^<]+)<\/th>/g)];
  assert.deepEqual(rows.map((m) => m[1].trim()), COMPARED);
  assert.equal([...table.matchAll(/<tr>/g)].length, COMPARED.length + 1, "only the header and one row per tool");
  assert.equal([...table.matchAll(/<td>MIT<\/td>/g)].length, COMPARED.length);
  assert.match(html, /<div class="table-scroll" role="region"/);
  const ld = jsonLdBlocks(html)[0];
  assert.deepEqual(ld.mainEntity.itemListElement.map((item) => item.name), COMPARED);
});

test("compare page keeps to the agreed scope, structure, and links", async () => {
  ensureDist();
  const html = await read(join(distDir, "compare/index.html"));
  const text = articleText(html);
  for (const dropped of [/Vibe Kanban/i, /OpenKanban/i, /Ouijit/i, /Claude Code Tasks/i]) {
    assert.doesNotMatch(text, dropped);
  }
  assert.match(text, /Linear\/Notion alternative that stays in the terminal/);
  assert.match(html, new RegExp(`Facts checked <time datetime="${CHECKED}">${CHECKED}</time>`));
  for (const id of [
    "what-is-the-best-task-manager-for-coding-agents",
    "best-cli-or-tui-task-managers",
    "terminal-kanban-without-browser-or-sync",
    "when-is-tsk-not-the-right-choice",
  ]) {
    assert.match(html, new RegExp(`<h2 id="${id}">`), `compare has #${id}`);
  }
  const article = html.match(/<article class="info-body">([\s\S]*?)<\/article>/)[1];
  for (const href of ["/", "/docs/", "/docs/agents/", "/docs/install/", "/docs/storage/"]) {
    assert.ok(article.includes(`href="${href}"`), `compare article links ${href}`);
  }
  const external = [...article.matchAll(/href="(https?:[^"]+)"/g)].map((m) => m[1]);
  assert.deepEqual(external, ["https://github.com/smarzban/tsk/issues"], "compare links no other tool");
  const ld = jsonLdBlocks(html)[0];
  assert.deepEqual(
    ld.mainEntity.itemListElement.filter((item) => item.url).map((item) => item.url),
    ["https://www.gettsk.sh/"],
  );
  const lede = article.match(/<p class="info-lede">([\s\S]*?)<\/p>/)?.[1];
  assert.ok(lede, "compare has an opening paragraph");
  const words = lede.replace(/<[^>]+>/g, " ").trim().split(/\s+/).length;
  assert.ok(words < 60, `opening paragraph is ${words} words`);
  for (const name of COMPARED) assert.ok(lede.includes(name), `opening names ${name}`);
  const short = article.match(/<h2 id="short-answer">[\s\S]*?<ul>([\s\S]*?)<\/ul>/)?.[1] ?? "";
  const items = [...short.matchAll(/<li>\s*<strong>([^<]+)<\/strong>/g)].map((m) => m[1]);
  assert.deepEqual(items, COMPARED, "short answer has one line per tool");
  const pick = article.match(/<h2 id="which-tool-should-i-use">[\s\S]*?<table class="table-pick">([\s\S]*?)<\/table>/)?.[1];
  assert.ok(pick, "compare has the qualifier table");
  assert.match(pick, /<th scope="col">If you<\/th>\s*<th scope="col">Use<\/th>/);
  const picks = new Set([...pick.matchAll(/<td>([^<]+)<\/td>\s*<\/tr>/g)].map((m) => m[1]));
  assert.deepEqual([...picks].sort(), [...COMPARED, "Linear or Notion"].sort());
});

test("compare tables scroll inside their own box, never the page", async () => {
  const css = await read(join(siteRoot, "src/styles/landing.css"));
  const rule = (selector) =>
    css.match(new RegExp(`${selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")} \\{([^}]*)\\}`))?.[1] ?? "";
  assert.match(rule(".info-body .table-scroll"), /overflow-x: auto;/);
  assert.match(rule(".info-body .table-scroll .table-wide"), /min-width: \d/);
  assert.match(rule(".info-body .table-scroll table"), /overflow-wrap: normal;/);
  assert.match(rule(".info-body .table-pick td:last-child"), /white-space: nowrap;/);
});
