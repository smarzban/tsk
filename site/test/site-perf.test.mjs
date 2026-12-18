import assert from "node:assert/strict";
import { existsSync, statSync } from "node:fs";
import { readFile, readdir } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import test from "node:test";
import sharp from "sharp";

import { FAVICON_DATA_URI, FAVICON_SVG } from "../src/lib/favicon.mjs";
import { resolveVercelAnalytics, SDK_NAME, SDK_VERSION } from "../src/lib/vercel-analytics.mjs";

const siteRoot = dirname(fileURLToPath(new URL("../package.json", import.meta.url)));
const distDir = join(siteRoot, "dist");
const read = (path) => readFile(path, "utf8");

function headHtml(html) {
  const match = html.match(/<head\b[^>]*>([\s\S]*?)<\/head>/i);
  assert.ok(match, "missing <head>...</head>");
  return match[1];
}

test("built pages use a single inline theme-aware SVG favicon with zero icon SVG requests", async () => {
  assert.match(FAVICON_DATA_URI, /^data:image\/svg\+xml,/);
  assert.ok(!FAVICON_DATA_URI.includes("#"), "raw # in data URI would truncate as a URL fragment");
  assert.ok(!FAVICON_DATA_URI.includes(">"), "raw > in data URI breaks attribute scanners");
  assert.equal(decodeURIComponent(FAVICON_DATA_URI.slice("data:image/svg+xml,".length)), FAVICON_SVG);
  assert.match(FAVICON_SVG, /fill:#E8E4D4/);
  assert.match(FAVICON_SVG, /@media\(prefers-color-scheme:light\)\{g\{fill:#111\}\}/);

  for (const rel of ["index.html", "docs/index.html", "docs/board/index.html"]) {
    const head = headHtml(await read(join(distDir, rel)));
    assert.doesNotMatch(head, /\/icon-(?:dark|light)\.svg/, `${rel} still references external icon SVG`);
    assert.doesNotMatch(head, /\brel="shortcut icon"/, `${rel} still emits Starlight shortcut icon`);
    const iconLinks = [...head.matchAll(/<link\b[^>]*\brel="icon"[^>]*>/g)].map((m) => m[0]);
    assert.equal(iconLinks.length, 1, `${rel} should emit exactly one rel="icon" link`);
    assert.ok(iconLinks[0].includes('type="image/svg+xml"'), `${rel} icon link missing SVG type`);
    assert.ok(iconLinks[0].includes(`href="${FAVICON_DATA_URI}"`), `${rel} icon link mismatch`);
  }
});

test("preloaded subsetted font matches the CSS @font-face URL", async () => {
  for (const [pageRel, cssPattern] of [
    ["index.html", /\/_astro\/index\.[^"]+\.css/],
    ["docs/index.html", /\/_astro\/common\.[^"]+\.css/],
  ]) {
    const html = await read(join(distDir, pageRel));
    const preloadHref = html.match(/<link\b[^>]*\brel="preload"[^>]*\bhref="(\/_astro\/[^"]+\.woff2)"/)?.[1];
    assert.ok(preloadHref, `${pageRel} missing font preload`);
    const cssHref = html.match(cssPattern)?.[0];
    assert.ok(cssHref, `${pageRel} missing main stylesheet`);
    const css = await read(join(distDir, cssHref.slice(1)));
    assert.ok(
      css.includes(preloadHref),
      `${pageRel} preloads ${preloadHref}, which is absent from ${cssHref}`,
    );
  }
});

test("vercel analytics SSR resolves local defaults, basePath, and production clientConfig", () => {
  assert.deepEqual(resolveVercelAnalytics(), {
    src: "/_vercel/insights/script.js",
    attrs: { "data-sdkn": SDK_NAME, "data-sdkv": SDK_VERSION },
  });

  assert.deepEqual(resolveVercelAnalytics({ basePath: "/custom-obs/" }), {
    src: "/custom-obs/insights/script.js",
    attrs: {
      "data-sdkn": SDK_NAME,
      "data-sdkv": SDK_VERSION,
      "data-endpoint": "/custom-obs/insights",
    },
  });

  const prodConfig = JSON.stringify({
    analytics: {
      dsn: "prj_12345",
      endpoint: "/_vercel/insights",
      scriptSrc: "https://cdn.example.com/insights/script.js",
      viewEndpoint: "custom/view",
      eventEndpoint: "/custom/event",
      sessionEndpoint: "https://cdn.example.com/session",
    },
  });
  assert.deepEqual(resolveVercelAnalytics({ clientConfig: prodConfig }), {
    src: "https://cdn.example.com/insights/script.js",
    attrs: {
      "data-sdkn": SDK_NAME,
      "data-sdkv": SDK_VERSION,
      "data-view-endpoint": "/custom/view",
      "data-event-endpoint": "/custom/event",
      "data-session-endpoint": "https://cdn.example.com/session",
      "data-dsn": "prj_12345",
      "data-endpoint": "/_vercel/insights",
    },
  });

  // Malformed JSON falls back cleanly without breaking builds.
  assert.deepEqual(resolveVercelAnalytics({ clientConfig: "{not-json" }), {
    src: "/_vercel/insights/script.js",
    attrs: { "data-sdkn": SDK_NAME, "data-sdkv": SDK_VERSION },
  });
});

test("built HTML emits SSR Vercel Analytics script before hidden custom element and drops loader chunk", async () => {
  const astroAssets = await readdir(join(distDir, "_astro"));
  const loaderChunks = astroAssets.filter((name) =>
    name.startsWith("index.astro_astro_type_script_index_0_lang."),
  );
  assert.deepEqual(loaderChunks, [], "stale @vercel/analytics loader chunk must not be emitted");

  for (const rel of ["index.html", "docs/board/index.html"]) {
    const head = headHtml(await read(join(distDir, rel)));
    const scriptMatches = [
      ...head.matchAll(
        /<script\b(?=[^>]*\bdefer\b)(?=[^>]*\bsrc="\/_vercel\/insights\/script\.js")(?=[^>]*\bdata-sdkn="@vercel\/analytics\/astro")(?=[^>]*\bdata-sdkv="2\.0\.1")[^>]*><\/script>/g,
      ),
    ];
    assert.equal(scriptMatches.length, 1, `${rel} must contain one SSR analytics <script> in <head>`);
    const elMatches = [...head.matchAll(/<vercel-analytics hidden><\/vercel-analytics>/g)];
    assert.equal(elMatches.length, 1, `${rel} must contain one <vercel-analytics hidden></vercel-analytics> in <head>`);
    assert.ok(
      scriptMatches[0].index < elMatches[0].index,
      `${rel} must emit <script> before <vercel-analytics> so <script> stays inside <head>`,
    );
    assert.doesNotMatch(head, /index\.astro_astro_type_script_index_0_lang/, `${rel} still loads analytics chunk`);
  }
});

async function runGithubStarsScript({ now, slots, storage = {}, fetchResult = { stargazers_count: 500 } }) {
  const code = await read(join(siteRoot, "public/github-stars.js"));
  const store = new Map(Object.entries(storage));
  const fetches = [];
  const domSlots = slots.map((s) => {
    const countEl = { textContent: s.text ?? "" };
    const attrs = { ...(s.attrs ?? {}) };
    return {
      hidden: Boolean(s.hidden),
      querySelector: (sel) => (sel === "[data-gh-stars-count]" ? countEl : null),
      getAttribute: (name) => (name in attrs ? attrs[name] : null),
      setAttribute: (name, value) => {
        attrs[name] = String(value);
      },
      _countEl: countEl,
      _attrs: attrs,
    };
  });

  const pendingPromises = [];
  const context = vm.createContext({
    Date: { now: () => now },
    Number,
    Math,
    JSON,
    String,
    document: {
      querySelectorAll: (sel) => (sel === "[data-gh-stars]" ? domSlots : []),
    },
    localStorage: {
      getItem: (k) => (store.has(k) ? store.get(k) : null),
      setItem: (k, v) => store.set(k, String(v)),
    },
    fetch: (url, opts) => {
      fetches.push({ url, opts });
      const p = Promise.resolve({
        ok: fetchResult != null,
        json: () => Promise.resolve(fetchResult),
      });
      pendingPromises.push(p);
      return p;
    },
  });

  vm.runInContext(code, context);
  await Promise.all(pendingPromises);
  await new Promise((r) => setTimeout(r, 0));
  return { fetches, domSlots, store };
}

test("github-stars skips network fetch for fresh build-time counts and caches in localStorage", async () => {
  const NOW = 1_800_000_000_000;
  const HOUR = 3600 * 1000;

  // 1. Visible build-time count < 24h old -> 0 fetches.
  const freshBuild = await runGithubStarsScript({
    now: NOW,
    slots: [{ hidden: false, text: "323", attrs: { "data-gh-stars-at": String(NOW - 2 * HOUR) } }],
  });
  assert.equal(freshBuild.fetches.length, 0);
  assert.equal(freshBuild.domSlots[0]._countEl.textContent, "323");

  // 2. Build-time count > 24h old, localStorage cache < 6h old -> uses cache, 0 fetches.
  const freshCache = await runGithubStarsScript({
    now: NOW,
    slots: [{ hidden: false, text: "323", attrs: { "data-gh-stars-at": String(NOW - 48 * HOUR) } }],
    storage: { "tsk-gh-stars": JSON.stringify({ count: 410, at: NOW - 3 * HOUR }) },
  });
  assert.equal(freshCache.fetches.length, 0);
  assert.equal(freshCache.domSlots[0]._countEl.textContent, "410");

  // 3. Build-time count > 24h old, localStorage cache expired (>= 6h) -> fetches and saves to localStorage.
  const staleBoth = await runGithubStarsScript({
    now: NOW,
    slots: [{ hidden: false, text: "323", attrs: { "data-gh-stars-at": String(NOW - 25 * HOUR) } }],
    storage: { "tsk-gh-stars": JSON.stringify({ count: 410, at: NOW - 7 * HOUR }) },
    fetchResult: { stargazers_count: 1250 },
  });
  assert.equal(staleBoth.fetches.length, 1);
  assert.equal(staleBoth.domSlots[0]._countEl.textContent, "1.2k");
  assert.equal(JSON.parse(staleBoth.store.get("tsk-gh-stars")).count, 1250);

  // 4. Hidden slot (build-time fetch failed) -> fetches even if timestamp exists, unhides slot.
  const hiddenSlot = await runGithubStarsScript({
    now: NOW,
    slots: [{ hidden: true, text: "", attrs: {} }],
    fetchResult: { stargazers_count: 350 },
  });
  assert.equal(hiddenSlot.fetches.length, 1);
  assert.equal(hiddenSlot.domSlots[0].hidden, false);
  assert.equal(hiddenSlot.domSlots[0]._countEl.textContent, "350");

  // 5. Visible slot missing data-gh-stars-at -> fetches.
  const missingAt = await runGithubStarsScript({
    now: NOW,
    slots: [{ hidden: false, text: "323", attrs: {} }],
    fetchResult: { stargazers_count: 360 },
  });
  assert.equal(missingAt.fetches.length, 1);
  assert.equal(missingAt.domSlots[0]._countEl.textContent, "360");
});

test("optimized PNG assets preserve dimensions and stay compact", async () => {
  const ogPath = join(siteRoot, "public/og.png");
  const ogMeta = await sharp(ogPath).metadata();
  assert.equal(ogMeta.width, 1200);
  assert.equal(ogMeta.height, 630);
  assert.ok(statSync(ogPath).size < 40 * 1024, `og.png is ${statSync(ogPath).size} B`);

  for (const name of ["apple-touch-icon.png", "apple-touch-icon-dark.png", "apple-touch-icon-light.png"]) {
    const p = join(siteRoot, "public", name);
    assert.equal(existsSync(p), true, `missing ${name}`);
    const meta = await sharp(p).metadata();
    assert.equal(meta.width, 180, `${name} width`);
    assert.equal(meta.height, 180, `${name} height`);
    assert.ok(statSync(p).size < 1500, `${name} is ${statSync(p).size} B`);
  }
});
