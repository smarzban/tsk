import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";
import vm from "node:vm";

import { minifyHtml } from "../src/plugins/minify-html.mjs";
import { THEME_INIT_SCRIPT } from "../src/lib/theme-init.mjs";

const siteRoot = dirname(fileURLToPath(new URL("../package.json", import.meta.url)));
const distDir = join(siteRoot, "dist");

function sha256(text) {
  return createHash("sha256").update(text).digest("base64");
}

function ensureDist() {
  assert.ok(
    existsSync(join(distDir, "index.html")),
    "dist/ is missing: run `npm test`, or `npm run build` first",
  );
}

test("minifyHtml preserves .screen tree indents and 2-space tab separators", () => {
  const input = [
    `<div class="hero-side">`,
    `  <div class="screen" role="group">`,
    `    <div class="s-row s-tabs">`,
    `      <span class="l"><span class="on">desk</span><span class="dim">  ·  </span>tsk ▾<span class="dim">  ·  </span>projects</span>`,
    `    </div>`,
    `    <div class="s-row s-peek"><span class="l dim">    │ Steps live on the task page.</span></div>`,
    `    <div class="s-row s-peek"><span class="l dim">    └─ tsk</span></div>`,
    `  </div>`,
    `  <p>  After   screen  </p>`,
    `</div>`,
  ].join("\n");

  const out = minifyHtml(input);
  assert.ok(out.includes(`<span class="dim">  ·  </span>`), "2-space tab separators preserved");
  assert.ok(out.includes(`    │ Steps live on the task page.`), "4-space tree pipe preserved");
  assert.ok(out.includes(`    └─ tsk`), "4-space tree elbow preserved");
  assert.ok(out.endsWith(`<p>After screen</p></div>`), "normal minification resumes after .screen closes");
  assert.equal(minifyHtml(out), out, "idempotent");
});

test("minifyHtml preserves spaces across newlines around inline elements", () => {
  const input = [
    `<p class="hero-install-meta">`,
    `  macOS · Linux · <a href="#demo">Try the board ↓</a>`,
    `  · <a href="/docs/install/">install guide →</a>`,
    `</p>`,
    `<p class="stage-note">`,
    `  It takes bare <kbd>s</kbd> <kbd>n</kbd> <kbd>b</kbd>`,
    `  because browsers keep control chords.`,
    `</p>`,
    `<p class="eyebrow">`,
    `  <span class="prompt">$</span> tsk`,
    `  <span class="dim">· a task board</span>`,
    `</p>`,
  ].join("\n");

  const out = minifyHtml(input);
  assert.ok(out.includes(`Try the board ↓</a> · <a href="/docs/install/">`));
  assert.ok(out.includes(`<kbd>s</kbd> <kbd>n</kbd> <kbd>b</kbd> because`));
  assert.ok(out.includes(`</span> tsk <span class="dim">`));
  assert.equal(
    out,
    `<p class="hero-install-meta">macOS · Linux · <a href="#demo">Try the board ↓</a> · <a href="/docs/install/">install guide →</a></p>` +
      `<p class="stage-note">It takes bare <kbd>s</kbd> <kbd>n</kbd> <kbd>b</kbd> because browsers keep control chords.</p>` +
      `<p class="eyebrow"><span class="prompt">$</span> tsk <span class="dim">· a task board</span></p>`,
  );
});

test("minifyHtml preserves pre, code, textarea, script, style, and template verbatim", () => {
  const scriptBody = `\n  const a = "<!-- keep -->";\n  const b = '  two   spaces  ';\n  if (x < 1 && y > 2) console.log(a, b);\n`;
  const styleBody = `\n  /* keep */\n  .x { content: "  a   b  "; }\n`;
  const input = [
    `<!DOCTYPE html>`,
    `<html>`,
    `  <head>`,
    `    <script>${scriptBody}</script>`,
    `    <style>${styleBody}</style>`,
    `  </head>`,
    `  <body>`,
    `    <pre>  line 1\n    <!-- keep comment in pre -->\n  line 2  </pre>`,
    `    <p>Run <code>  tsk   add  </code> now.</p>`,
    `    <textarea>  keep   me\n  <!-- raw -->  </textarea>`,
    `    <template><!-- keep in template -->\n  <span>  hi  </span>\n</template>`,
    `  </body>`,
    `</html>`,
  ].join("\n");

  const out = minifyHtml(input);
  const matchedScript = out.match(/<script>([\s\S]*?)<\/script>/)?.[1];
  assert.equal(matchedScript, scriptBody, "script body is byte-identical");
  assert.equal(sha256(matchedScript), sha256(scriptBody), "inline script SHA-256 hash is unchanged");
  assert.equal(out.match(/<style>([\s\S]*?)<\/style>/)?.[1], styleBody);
  assert.ok(out.includes(`<pre>  line 1\n    <!-- keep comment in pre -->\n  line 2  </pre>`));
  assert.ok(out.includes(`<p>Run <code>  tsk   add  </code> now.</p>`));
  assert.ok(out.includes(`<textarea>  keep   me\n  <!-- raw -->  </textarea>`));
  assert.ok(out.includes(`<template><!-- keep in template -->\n  <span>  hi  </span>\n</template>`));
});

test("minifyHtml preserves double-quoted attributes and quoted angle brackets", () => {
  const input = [
    `<head>`,
    `  <meta property="og:image" content="https://www.gettsk.sh/og.png" />`,
    `  <link rel="alternate" type="text/markdown" href="https://www.gettsk.sh/docs/cli.md" />`,
    `  <script type="application/ld+json">{"@type":"SoftwareApplication","name":"tsk"}</script>`,
    `</head>`,
    `<body>`,
    `  <button data-code="tsk add <task> > out.txt">copy</button>`,
    `</body>`,
  ].join("\n");

  const out = minifyHtml(input);
  assert.ok(out.includes(`<meta property="og:image" content="https://www.gettsk.sh/og.png" />`));
  assert.ok(out.includes(`<link rel="alternate" type="text/markdown" href="https://www.gettsk.sh/docs/cli.md" />`));
  assert.ok(out.includes(`<script type="application/ld+json">{"@type":"SoftwareApplication","name":"tsk"}</script>`));
  assert.ok(out.includes(`<button data-code="tsk add <task> > out.txt">copy</button>`));
});

test("minifyHtml strips comments, block indentation, and SVG inter-tag whitespace", () => {
  const input = [
    `<!-- section divider -->`,
    `<section>`,
    `  <div>`,
    `    <p>foo <!-- inline comment --> bar</p>`,
    `    <svg viewBox="0 0 10 10">`,
    `      <g>`,
    `        <path d="M0 0h10v10H0z" />`,
    `      </g>`,
    `    </svg>`,
    `  </div>`,
    `</section>`,
  ].join("\n");

  assert.equal(
    minifyHtml(input),
    `<section><div><p>foo bar</p><svg viewBox="0 0 10 10"><g><path d="M0 0h10v10H0z" /></g></svg></div></section>`,
  );
});

test("minifyHtml handles Unicode İ before scripts and HTML5 script double-escaped state", () => {
  // 'İ' (\u0130) expands to two UTF-16 code units under String.prototype.toLowerCase();
  // ASCII-only matching keeps script/style slicing indices exact.
  const unicodeDoc = `<p>İstanbul İİİ</p>\n<script>const city = "İstanbul";</script>\n<style>.x { content: "İ"; }</style>\n<p>After</p>`;
  const unicodeOut = minifyHtml(unicodeDoc);
  assert.equal(
    unicodeOut,
    `<p>İstanbul İİİ</p><script>const city = "İstanbul";</script> <style>.x { content: "İ"; }</style><p>After</p>`,
  );
  assert.equal(
    unicodeOut.match(/<script>([\s\S]*?)<\/script>/)?.[1],
    `const city = "İstanbul";`,
  );

  // HTML5 script data double-escaped state: `<!--<script></script>` inside a script
  // must not terminate the outer <script> element prematurely.
  const doubleEscapedBody = `const a = "<!--<script></script>-->"; const b = "<!--<SCRIPT></SCRIPT>";`;
  const scriptDoc = `<div>\n  <script>${doubleEscapedBody}</script>\n  <!-- drop me -->\n  <p>ok</p>\n</div>`;
  const scriptOut = minifyHtml(scriptDoc);
  assert.equal(scriptOut, `<div><script>${doubleEscapedBody}</script><p>ok</p></div>`);
  assert.equal(minifyHtml(scriptOut), scriptOut, "idempotent");
});

test("minifyHtml preserves inline whitespace around script/style and inside SVG foreignObject", () => {
  assert.equal(
    minifyHtml(`<p>Open <script>console.log(1)</script><strong>the board</strong>.</p>`),
    `<p>Open <script>console.log(1)</script><strong>the board</strong>.</p>`,
  );
  assert.equal(
    minifyHtml(`<p>Open <style>.x{color:red}</style><strong>the board</strong>.</p>`),
    `<p>Open <style>.x{color:red}</style><strong>the board</strong>.</p>`,
  );
  // Head scripts/styles still have inter-element whitespace stripped cleanly.
  assert.equal(
    minifyHtml(`<head>\n  <meta charset="utf-8" />\n  <script>1</script>\n  <style>a{}</style>\n</head>`),
    `<head><meta charset="utf-8" /><script>1</script><style>a{}</style></head>`,
  );
  // Legally omitted </head> implicitly closes <head> when <body>, a body tag, or non-whitespace text starts.
  assert.equal(
    minifyHtml(`<head><title>x</title><body><p><em>Open</em> <strong>the board</strong>.</p>`),
    `<head><title>x</title><body><p><em>Open</em> <strong>the board</strong>.</p>`,
  );
  assert.equal(
    minifyHtml(`<head><title>x</title><p><em>Open</em> <strong>the board</strong>.</p>`),
    `<head><title>x</title><p><em>Open</em> <strong>the board</strong>.</p>`,
  );
  assert.equal(
    minifyHtml(`<head><title>x</title>Open <strong>the board</strong>.`),
    `<head><title>x</title>Open <strong>the board</strong>.`,
  );
  // A <template> inside <head> stays preserved without implicitly closing <head>.
  assert.equal(
    minifyHtml(`<head>\n  <template><div>  keep  </div></template>\n  <script>1</script>\n</head>`),
    `<head><template><div>  keep  </div></template><script>1</script></head>`,
  );
  // Inside <svg><foreignObject>, HTML inline spacing is preserved while outer/nested SVG strips inter-tag whitespace.
  assert.equal(
    minifyHtml(`<svg>\n  <foreignObject><span>a</span> <span>b</span></foreignObject>\n  <path d="M0 0"/>\n</svg>`),
    `<svg><foreignObject><span>a</span> <span>b</span></foreignObject><path d="M0 0"/></svg>`,
  );
  assert.equal(
    minifyHtml(`<svg><FOREIGNOBJECT><span>a</span>\n  <svg>\n    <path d="M0 0"/>\n  </svg>\n  <span>b</span></FOREIGNOBJECT></svg>`),
    `<svg><FOREIGNOBJECT><span>a</span> <svg><path d="M0 0"/></svg> <span>b</span></FOREIGNOBJECT></svg>`,
  );
  // Inside SVG <text>, <tspan>, and <textPath>, inter-span whitespace is preserved while outer SVG whitespace strips.
  assert.equal(
    minifyHtml(`<svg>\n  <text><tspan>a</tspan> <tspan>b</tspan></text>\n  <text><textPath href="#p"><tspan>hello</tspan> <tspan>world</tspan></textPath></text>\n  <path d="M0 0"/>\n</svg>`),
    `<svg><text><tspan>a</tspan> <tspan>b</tspan></text><text><textPath href="#p"><tspan>hello</tspan> <tspan>world</tspan></textPath></text><path d="M0 0"/></svg>`,
  );
});

test("minifyHtml handles --!> comments, abrupt comments, and prevents entity/markup fusion", () => {
  assert.equal(minifyHtml(`<p>Before<!-- x --!>After</p>`), `<p>BeforeAfter</p>`);
  assert.equal(minifyHtml(`<p>A<!-->B<!--->C</p>`), `<p>ABC</p>`);

  // Must not fuse `&` + `amp;` into `&amp;`, or `&#` + `65;`, or `<` + `b>`.
  const entityCases = [
    `<p>&<!-- x -->amp;</p>`,
    `<p>&am<!-- x -->p;</p>`,
    `<p>&#<!-- x -->65;</p>`,
    `<p>&amp<!-- x -->;</p>`,
    `<p>&<!-- x --!>amp;</p>`,
    `<p>&<!-->amp;</p>`,
    `<p><<!-- x -->b>literal</b></p>`,
  ];
  for (const sample of entityCases) {
    const out = minifyHtml(sample);
    assert.equal(out, sample, `must not fuse across comment in ${sample}`);
    assert.equal(minifyHtml(out), out, `idempotent for ${sample}`);
  }
  assert.equal(minifyHtml(`<p>&<!-- a --><!-- b -->amp;</p>`), `<p>&<!-- a -->amp;</p>`);
});

test("theme-init script syncs tsk-theme and starlight-theme with dark fallback", () => {
  const run = (initial, { throwRead = false, throwWrite = false, throwGetter = false } = {}) => {
    const store = new Map(Object.entries(initial));
    const documentElement = { dataset: {}, style: {} };
    const sandbox = { document: { documentElement } };
    if (throwGetter) {
      Object.defineProperty(sandbox, "localStorage", {
        get() {
          throw new Error("SecurityError");
        },
      });
    } else {
      sandbox.localStorage = {
        getItem(key) {
          if (throwRead) throw new Error("SecurityError");
          return store.has(key) ? store.get(key) : null;
        },
        setItem(key, value) {
          if (throwWrite) throw new Error("QuotaExceededError");
          store.set(key, String(value));
        },
      };
    }
    vm.runInNewContext(THEME_INIT_SCRIPT, sandbox);
    return { dataset: documentElement.dataset.theme, scheme: documentElement.style.colorScheme, store };
  };

  const def = run({});
  assert.equal(def.dataset, "dark");
  assert.equal(def.scheme, "dark");
  assert.equal(def.store.get("tsk-theme"), "dark");
  assert.equal(def.store.get("starlight-theme"), "dark");

  const light = run({ "tsk-theme": "light" });
  assert.equal(light.dataset, "light");
  assert.equal(light.scheme, "light");
  assert.equal(light.store.get("starlight-theme"), "light");

  const starlight = run({ "starlight-theme": "light" });
  assert.equal(starlight.dataset, "light");
  assert.equal(starlight.store.get("tsk-theme"), "light");

  const bogus = run({ "tsk-theme": "auto" });
  assert.equal(bogus.dataset, "dark");
  assert.equal(bogus.store.get("tsk-theme"), "dark");

  const locked = run({}, { throwRead: true, throwWrite: true });
  assert.equal(locked.dataset, "dark");
  assert.equal(locked.scheme, "dark");

  const blockedStorage = run({}, { throwGetter: true });
  assert.equal(blockedStorage.dataset, "dark");
  assert.equal(blockedStorage.scheme, "dark");
});

test("built dist HTML preserves .screen, inline spacing, unified theme-init, nested minification, and clean sitemap", async () => {
  ensureDist();
  const [indexHtml, docsHtml, cliHtml, sitemapXml] = await Promise.all([
    readFile(join(distDir, "index.html"), "utf8"),
    readFile(join(distDir, "docs/index.html"), "utf8"),
    readFile(join(distDir, "docs/cli/index.html"), "utf8"),
    readFile(join(distDir, "sitemap-0.xml"), "utf8"),
  ]);

  // .screen lines preserved verbatim
  assert.ok(indexHtml.includes(`<span class="dim">  ·  </span>`));
  assert.ok(indexHtml.includes(`<span class="l dim">    │ Steps live on the task page. Notes wrap, never truncate.</span>`));
  assert.ok(indexHtml.includes(`<span class="l dim">    └─ tsk</span>`));

  // Inline spacing preserved
  assert.ok(indexHtml.includes(`Try the board ↓</a> · <a href="/docs/install/">install guide →</a>`));
  assert.ok(indexHtml.includes(`</kbd> because browsers keep the control chords;`));
  assert.ok(indexHtml.includes(`</span> tsk <span class="dim">`));

  // Comments stripped and post-build minifier ran recursively across both root and nested docs HTML
  assert.doesNotMatch(indexHtml, /<!--[\s\S]*?-->/);
  assert.equal(minifyHtml(indexHtml), indexHtml, "dist/index.html should already be minified");
  assert.equal(minifyHtml(docsHtml), docsHtml, "dist/docs/index.html should already be minified");
  assert.equal(minifyHtml(cliHtml), cliHtml, "dist/docs/cli/index.html should already be minified");

  // Landing and docs share the exact same inline theme-init script
  assert.ok(indexHtml.includes(`<script>${THEME_INIT_SCRIPT}</script>`));
  assert.ok(docsHtml.includes(`<script>${THEME_INIT_SCRIPT}</script>`));

  // Sitemap omits unused news/xhtml/image/video namespaces
  assert.ok(sitemapXml.includes(`xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"`));
  for (const ns of ["xmlns:news=", "xmlns:xhtml=", "xmlns:image=", "xmlns:video="]) {
    assert.ok(!sitemapXml.includes(ns), `sitemap-0.xml should not declare ${ns}`);
  }
});

test("vercel.json Cache-Control rules cover static search/image assets and skip dynamic/text routes", async () => {
  const { getTransformedRoutes } = await import("@vercel/routing-utils");
  const config = JSON.parse(await readFile(join(siteRoot, "vercel.json"), "utf8"));
  const result = getTransformedRoutes(config);
  assert.equal(result.error, null, result.error?.message);

  const cacheRoutes = result.routes.filter((r) => r.headers && "Cache-Control" in r.headers);
  const cacheControlFor = (pathname) => {
    let value = null;
    for (const r of cacheRoutes) {
      if (new RegExp(r.src).test(pathname)) value = r.headers["Cache-Control"];
    }
    return value;
  };

  assert.equal(cacheControlFor("/pagefind/index/en_12345.pf_index"), "public, max-age=31536000, immutable");
  assert.equal(cacheControlFor("/pagefind/fragment/en_12345.pf_fragment"), "public, max-age=31536000, immutable");
  assert.equal(cacheControlFor("/pagefind/pagefind.en_abc123.pf_meta"), "public, max-age=31536000, immutable");
  assert.equal(cacheControlFor("/pagefind/pagefind.js"), "public, max-age=86400, stale-while-revalidate=604800");
  assert.equal(cacheControlFor("/pagefind/pagefind-ui.css"), "public, max-age=86400, stale-while-revalidate=604800");
  assert.equal(cacheControlFor("/pagefind/wasm.en.pagefind"), "public, max-age=86400, stale-while-revalidate=604800");
  assert.equal(cacheControlFor("/apple-touch-icon.png"), "public, max-age=86400, stale-while-revalidate=604800");
  assert.equal(cacheControlFor("/apple-touch-icon-dark.png"), "public, max-age=86400, stale-while-revalidate=604800");
  assert.equal(cacheControlFor("/og.png"), "public, max-age=86400, stale-while-revalidate=604800");

  for (const uncached of [
    "/",
    "/docs/",
    "/docs/cli/",
    "/install.sh",
    "/install.ps1",
    "/llms.txt",
    "/llms-full.txt",
    "/docs/cli.md",
    "/robots.txt",
    "/sitemap-index.xml",
    "/sitemap-0.xml",
    "/pagefind/pagefind-entry.json",
    "/pagefind/index/manifest.json",
    "/pagefind/fragment/extra.txt",
  ]) {
    assert.equal(cacheControlFor(uncached), null, `${uncached} must not receive a long-lived Cache-Control header`);
  }
});
