import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, statSync, writeFileSync } from "node:fs";
import { readFile, readdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import vm from "node:vm";
import test from "node:test";
import sharp from "sharp";

import { FAVICON_DATA_URI, FAVICON_SVG } from "../src/lib/favicon.mjs";
import {
  renderAnalyticsMarker,
  resolveVercelAnalytics,
  SDK_NAME,
  SDK_VERSION,
} from "../src/lib/vercel-analytics.mjs";

const siteRoot = dirname(fileURLToPath(new URL("../package.json", import.meta.url)));
const distDir = join(siteRoot, "dist");
const read = (path) => readFile(path, "utf8");

function headHtml(html) {
  const match = html.match(/<head\b[^>]*>([\s\S]*?)<\/head>/i);
  assert.ok(match, "missing <head>...</head>");
  return match[1];
}

test("subsetted font ships OFL.txt beside source asset and pins subsetter dependencies", async () => {
  const oflPath = join(siteRoot, "src/assets/fonts/OFL.txt");
  assert.equal(existsSync(oflPath), true, "missing SIL OFL 1.1 license file beside subsetted font");
  const ofl = await read(oflPath);
  assert.match(ofl, /SIL OPEN FONT LICENSE Version 1\.1/);
  assert.match(ofl, /JetBrains Mono/);
  assert.equal(existsSync(join(distDir, "OFL.txt")), false, "OFL.txt must not be published into dist root");

  const script = await read(join(siteRoot, "scripts/subset-font.py"));
  const pep723 = script.match(/^# \/\/\/ script\r?\n([\s\S]*?)^# \/\/\//m);
  assert.ok(pep723, "subset-font.py missing PEP 723 metadata block");
  const depsLine = pep723[1].match(/^#\s*dependencies\s*=\s*(\[[^\n]+\])/m);
  assert.ok(depsLine, "subset-font.py PEP 723 block missing dependencies list");
  const deps = JSON.parse(depsLine[1]);
  assert.ok(
    deps.some((d) => /^fonttools==\d+(?:\.\d+)+$/.test(d)),
    `PEP 723 dependencies must pin fonttools with ==version, got ${JSON.stringify(deps)}`,
  );
  assert.ok(
    deps.some((d) => /^brotli==\d+(?:\.\d+)+$/.test(d)),
    `PEP 723 dependencies must pin brotli with ==version, got ${JSON.stringify(deps)}`,
  );
  assert.match(script, /OFL\.txt/);
});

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

test("vercel analytics SSR resolves local defaults, basePath, production clientConfig, and route marker", () => {
  assert.deepEqual(resolveVercelAnalytics(), {
    src: "/_vercel/insights/script.js",
    attrs: {
      "data-sdkn": SDK_NAME,
      "data-sdkv": SDK_VERSION,
      "data-disable-auto-track": "1",
    },
  });

  assert.deepEqual(resolveVercelAnalytics({ basePath: "/custom-obs/" }), {
    src: "/custom-obs/insights/script.js",
    attrs: {
      "data-sdkn": SDK_NAME,
      "data-sdkv": SDK_VERSION,
      "data-disable-auto-track": "1",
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
      "data-disable-auto-track": "1",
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
    attrs: {
      "data-sdkn": SDK_NAME,
      "data-sdkv": SDK_VERSION,
      "data-disable-auto-track": "1",
    },
  });

  assert.equal(
    renderAnalyticsMarker({ pathname: "/", params: {} }),
    '<vercel-analytics hidden data-route="/" data-path="/"></vercel-analytics>',
  );
  assert.equal(
    renderAnalyticsMarker({ pathname: "/docs/board/", params: { slug: "docs/board" } }),
    '<vercel-analytics hidden data-route="/[slug]/" data-path="/docs/board/"></vercel-analytics>',
  );
  assert.equal(
    renderAnalyticsMarker({ pathname: '/docs/a&b"c<d>e/', params: { slug: 'a&b"c<d>e' } }),
    '<vercel-analytics hidden data-route="/docs/[slug]/" data-path="/docs/a&amp;b&quot;c&lt;d&gt;e/"></vercel-analytics>',
  );
  assert.equal(
    renderAnalyticsMarker({ pathname: '/docs/a&b"c<d>e/', params: {} }),
    '<vercel-analytics hidden data-route="/docs/a&amp;b&quot;c&lt;d&gt;e/" data-path="/docs/a&amp;b&quot;c&lt;d&gt;e/"></vercel-analytics>',
  );
});

test("built HTML emits SSR Vercel Analytics script with route marker and drops loader chunk", async () => {
  const astroAssets = await readdir(join(distDir, "_astro"));
  const analyticsLoaders = [];
  for (const name of astroAssets) {
    if (!name.endsWith(".js")) continue;
    const body = await read(join(distDir, "_astro", name));
    if (body.includes("webAnalyticsBeforeSend") || body.includes("Failed to parse WebAnalytics properties")) {
      analyticsLoaders.push(name);
    }
  }
  assert.deepEqual(analyticsLoaders, [], "stale @vercel/analytics loader chunk must not be emitted");

  for (const [rel, expectedRoute, expectedPath] of [
    ["index.html", "/", "/"],
    ["docs/index.html", "/[slug]/", "/docs/"],
    ["docs/board/index.html", "/[slug]/", "/docs/board/"],
  ]) {
    const head = headHtml(await read(join(distDir, rel)));
    const scriptMatches = [
      ...head.matchAll(
        /<script\b(?=[^>]*\bdefer\b)(?=[^>]*\bsrc="\/_vercel\/insights\/script\.js")(?=[^>]*\bdata-sdkn="@vercel\/analytics\/astro")(?=[^>]*\bdata-sdkv="2\.0\.1")(?=[^>]*\bdata-disable-auto-track="1")[^>]*><\/script>/g,
      ),
    ];
    assert.equal(scriptMatches.length, 1, `${rel} must contain one SSR analytics <script> in <head>`);
    const expectedMarker = `<vercel-analytics hidden data-route="${expectedRoute}" data-path="${expectedPath}"></vercel-analytics>`;
    const elMatches = [...head.matchAll(/<vercel-analytics\b[^>]*><\/vercel-analytics>/g)];
    assert.equal(elMatches.length, 1, `${rel} must contain one <vercel-analytics> marker in <head>`);
    assert.equal(elMatches[0][0], expectedMarker, `${rel} route marker mismatch`);
    assert.ok(
      scriptMatches[0].index < elMatches[0].index,
      `${rel} must emit <script> before <vercel-analytics> so <script> stays inside <head>`,
    );
    if (rel !== "index.html") {
      assert.doesNotMatch(head, /index\.astro_astro_type_script_index_0_lang/, `${rel} still loads landing/analytics chunk`);
    }
  }
});

test("theme.js dispatches Vercel Analytics pageview with route template in both load orders", async () => {
  const code = await read(join(siteRoot, "src/scripts/theme.js"));

  function runTheme({ marker = null, va = undefined }) {
    const win = {
      matchMedia: () => ({ matches: true }),
      ...(va ? { va } : {}),
    };
    const root = { dataset: { theme: "dark" }, style: { colorScheme: "dark", setProperty() {} } };
    const ctx = vm.createContext({
      window: win,
      localStorage: { getItem: () => "dark", setItem() {} },
      document: {
        documentElement: root,
        querySelector: (sel) => (sel === "vercel-analytics[data-route]" ? marker : null),
        addEventListener() {},
      },
    });
    vm.runInContext(code, ctx);
    return win;
  }

  // Docs order: theme.js runs before script.js -> queues into window.vaq.
  const queued = runTheme({ marker: { dataset: { route: "/[slug]/", path: "/docs/board/" } } });
  assert.deepEqual(JSON.parse(JSON.stringify(queued.vaq)), [
    ["pageview", { route: "/[slug]/", path: "/docs/board/" }],
  ]);

  // Landing order: script.js runs before theme.js -> invokes window.va directly.
  const calls = [];
  const direct = runTheme({
    marker: { dataset: { route: "/", path: "/" } },
    va: (...args) => calls.push(args),
  });
  assert.deepEqual(JSON.parse(JSON.stringify(calls)), [
    ["pageview", { route: "/", path: "/" }],
  ]);
  assert.equal(direct.vaq, undefined);

  // Standalone fixture without marker -> no analytics side effects.
  const noMarker = runTheme({ marker: null });
  assert.equal(noMarker.vaq, undefined);
});

async function runGithubStarsScript({ now, slots, storage = {}, fetchResult = { stargazers_count: 500 } }) {
  const code = await read(join(siteRoot, "src/scripts/github-stars.js"));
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
  const DAY = 24 * HOUR;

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

  // 6. Future timestamps (+100 days) on cache and baked-in attribute must not bypass TTL.
  const futureTimestamps = await runGithubStarsScript({
    now: NOW,
    slots: [{ hidden: false, text: "323", attrs: { "data-gh-stars-at": String(NOW + 100 * DAY) } }],
    storage: { "tsk-gh-stars": JSON.stringify({ count: 999, at: NOW + 100 * DAY }) },
    fetchResult: { stargazers_count: 370 },
  });
  assert.equal(futureTimestamps.fetches.length, 1);
  assert.equal(futureTimestamps.domSlots[0]._countEl.textContent, "370");

  // 7. Non-number array coercion `[now]` in cached.at and malformed data-gh-stars-at must refresh.
  const arrayCoercion = await runGithubStarsScript({
    now: NOW,
    slots: [{ hidden: false, text: "323", attrs: { "data-gh-stars-at": "1e12" } }],
    storage: { "tsk-gh-stars": JSON.stringify({ count: 999, at: [NOW] }) },
    fetchResult: { stargazers_count: 380 },
  });
  assert.equal(arrayCoercion.fetches.length, 1);
  assert.equal(arrayCoercion.domSlots[0]._countEl.textContent, "380");

  // 8. Zero stars works cleanly from fresh cache, fresh build, and live fetch.
  const zeroCache = await runGithubStarsScript({
    now: NOW,
    slots: [{ hidden: true, text: "", attrs: {} }],
    storage: { "tsk-gh-stars": JSON.stringify({ count: 0, at: NOW - HOUR }) },
  });
  assert.equal(zeroCache.fetches.length, 0);
  assert.equal(zeroCache.domSlots[0].hidden, false);
  assert.equal(zeroCache.domSlots[0]._countEl.textContent, "0");
  assert.equal(zeroCache.domSlots[0]._attrs["aria-label"], "0 GitHub stars");

  const zeroFetch = await runGithubStarsScript({
    now: NOW,
    slots: [{ hidden: true, text: "", attrs: {} }],
    fetchResult: { stargazers_count: 0 },
  });
  assert.equal(zeroFetch.fetches.length, 1);
  assert.equal(zeroFetch.domSlots[0].hidden, false);
  assert.equal(zeroFetch.domSlots[0]._countEl.textContent, "0");
  assert.equal(JSON.parse(zeroFetch.store.get("tsk-gh-stars")).count, 0);
});

test("built HTML star slots and SSR builds wire data-gh-stars-at and Vercel observability env vars", async () => {
  const starSpanRe = /<span\b[^>]*\bdata-gh-stars(?=[ \t\r\n/>=])[^>]*>/g;

  for (const rel of ["index.html", "docs/index.html"]) {
    const html = await read(join(distDir, rel));
    const spans = [...html.matchAll(starSpanRe)].map((m) => m[0]);
    assert.ok(spans.length > 0, `${rel} missing [data-gh-stars] slots`);
    for (const span of spans) {
      const isHidden = /\bhidden(?:\b|=)/.test(span);
      const atMatch = span.match(/\bdata-gh-stars-at="([^"]*)"/);
      if (isHidden) {
        assert.equal(atMatch, null, `${rel} hidden star slot must not emit data-gh-stars-at: ${span}`);
      } else {
        assert.ok(atMatch && /^\d{13}$/.test(atMatch[1]), `${rel} visible star slot missing 13-digit ms data-gh-stars-at: ${span}`);
      }
    }
  }

  const tmp = mkdtempSync(join(tmpdir(), "tsk-site-perf-"));
  const astroBin = join(siteRoot, "node_modules/astro/bin/astro.mjs");
  try {
    const shimPath = join(tmp, "mock-stars-fetch.mjs");
    writeFileSync(
      shimPath,
      [
        'const origFetch = globalThis.fetch;',
        'globalThis.fetch = async (input, init) => {',
        '  const url = typeof input === "string" ? input : input?.url;',
        '  if (url === "https://api.github.com/repos/smarzban/tsk") {',
        '    if (process.env.TSK_TEST_MOCK_STARS === "fail") {',
        '      return new Response("{}", { status: 503 });',
        '    }',
        '    return new Response(JSON.stringify({ stargazers_count: 420 }), {',
        '      status: 200,',
        '      headers: { "content-type": "application/json" },',
        '    });',
        '  }',
        '  return origFetch(input, init);',
        '};',
      ].join("\n"),
    );

    const baseNodeOpts = process.env.NODE_OPTIONS ? `${process.env.NODE_OPTIONS} ` : "";
    const shimNodeOpts = `${baseNodeOpts}--import=${pathToFileURL(shimPath).href}`;
    const envCommon = { ...process.env, NODE_OPTIONS: shimNodeOpts };
    delete envCommon.PUBLIC_VERCEL_OBSERVABILITY_CLIENT_CONFIG;
    delete envCommon.PUBLIC_VERCEL_OBSERVABILITY_BASEPATH;

    const outConfig = join(tmp, "out-config");
    const beforeMs = Date.now();
    execFileSync(process.execPath, [astroBin, "build", "--outDir", outConfig], {
      cwd: siteRoot,
      stdio: "pipe",
      env: {
        ...envCommon,
        PUBLIC_VERCEL_OBSERVABILITY_CLIENT_CONFIG: JSON.stringify({
          analytics: {
            dsn: "prj_test_123",
            endpoint: "/_vercel/insights",
            scriptSrc: "/obs/script.js",
          },
        }),
      },
    });
    const afterMs = Date.now();

    for (const rel of ["index.html", "docs/index.html"]) {
      const html = await read(join(outConfig, rel));
      const head = headHtml(html);
      assert.match(
        head,
        /<script\b(?=[^>]*\bdefer\b)(?=[^>]*\bsrc="\/obs\/script\.js")(?=[^>]*\bdata-dsn="prj_test_123")(?=[^>]*\bdata-endpoint="\/_vercel\/insights")(?=[^>]*\bdata-disable-auto-track="1")[^>]*><\/script>/,
        `${rel} did not wire PUBLIC_VERCEL_OBSERVABILITY_CLIENT_CONFIG into SharedHead`,
      );
      const spans = [...html.matchAll(starSpanRe)].map((m) => m[0]);
      assert.ok(spans.length > 0, `${rel} missing [data-gh-stars] slots in mocked build`);
      for (const span of spans) {
        assert.doesNotMatch(span, /\bhidden(?:\b|=)/, `${rel} mocked star slot should be visible: ${span}`);
        const atMatch = span.match(/\bdata-gh-stars-at="(\d{13})"/);
        assert.ok(atMatch, `${rel} mocked star slot missing 13-digit ms data-gh-stars-at: ${span}`);
        const ts = Number(atMatch[1]);
        assert.ok(
          ts >= beforeMs - 1000 && ts <= afterMs + 1000,
          `${rel} data-gh-stars-at=${ts} outside build window [${beforeMs}, ${afterMs}]`,
        );
      }
      assert.ok(html.includes(">420<"), `${rel} mocked star count not rendered`);
    }

    const outBasePath = join(tmp, "out-basepath");
    execFileSync(process.execPath, [astroBin, "build", "--outDir", outBasePath], {
      cwd: siteRoot,
      stdio: "pipe",
      env: {
        ...envCommon,
        TSK_TEST_MOCK_STARS: "fail",
        PUBLIC_VERCEL_OBSERVABILITY_BASEPATH: "/custom-obs/",
      },
    });
    const bpHtml = await read(join(outBasePath, "index.html"));
    const bpHead = headHtml(bpHtml);
    assert.match(
      bpHead,
      /<script\b(?=[^>]*\bdefer\b)(?=[^>]*\bsrc="\/custom-obs\/insights\/script\.js")(?=[^>]*\bdata-endpoint="\/custom-obs\/insights")(?=[^>]*\bdata-disable-auto-track="1")[^>]*><\/script>/,
      "index.html did not wire PUBLIC_VERCEL_OBSERVABILITY_BASEPATH into SharedHead",
    );
    const bpSpans = [...bpHtml.matchAll(starSpanRe)].map((m) => m[0]);
    assert.ok(bpSpans.length > 0, "basepath build missing [data-gh-stars] slots");
    for (const span of bpSpans) {
      assert.match(span, /\bhidden(?:\b|=)/, `failed star fetch should hide slot: ${span}`);
      assert.doesNotMatch(span, /\bdata-gh-stars-at=/, `hidden slot must not emit data-gh-stars-at: ${span}`);
    }
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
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
