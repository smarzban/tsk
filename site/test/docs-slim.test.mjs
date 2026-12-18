import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { readdir, readFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

import { decodeEntities, safeUrl } from '../src/lib/search-helpers.js';
import { rehypeCodeCopy } from '../src/plugins/rehype-code-copy.mjs';
import { rehypeHeadingAnchors } from '../src/plugins/rehype-heading-anchors.mjs';
import { tskMonoTransformer } from '../src/plugins/shiki-mono.mjs';

const siteRoot = dirname(fileURLToPath(new URL('../package.json', import.meta.url)));
const distDir = join(siteRoot, 'dist');
const astroDir = join(distDir, '_astro');

const read = (path) => readFile(path, 'utf8');

function ensureDist() {
  assert.ok(
    existsSync(join(distDir, 'docs/index.html')),
    'dist/ is missing: run `npm test` or `npm run build` first',
  );
}

const TARGET_PAGES = [
  'docs/index.html',
  'docs/cli/index.html',
  'docs/board/index.html',
  '404.html',
];

const FORBIDDEN_PATTERNS = [
  [/ui-core/i, 'Pagefind UI bundle (ui-core)'],
  [/ec\.[a-z0-9_-]+\.css/i, 'Expressive Code stylesheet'],
  [/ec\.[a-z0-9_-]+\.js/i, 'Expressive Code script'],
  [/print\.[a-z0-9_-]+\.css/i, 'separate print.css stylesheet'],
  [/LanguageSelect/i, 'Starlight LanguageSelect'],
  [/StarlightThemeProvider/, 'StarlightThemeProvider inline script'],
  [/theme-icons/, 'Starlight theme-icons template'],
  [/sl-sidebar-state-persist/, 'Starlight SidebarPersister'],
];

test('docs pages omit Pagefind UI, Expressive Code, print.css, and dead Starlight chrome', async () => {
  ensureDist();
  for (const rel of TARGET_PAGES) {
    const html = await read(join(distDir, rel));
    for (const [pattern, label] of FORBIDDEN_PATTERNS) {
      assert.doesNotMatch(html, pattern, `${rel} should not reference ${label}`);
    }
  }
});

test('docs pages load a single coalesced /_astro/docs.<hash>.js bundle and drop superseded chunks', async () => {
  ensureDist();
  const astroFiles = await readdir(astroDir);
  const docsBundles = astroFiles.filter((name) => /^docs\.[a-f0-9]{8}\.js$/.test(name));
  assert.equal(docsBundles.length, 1, `expected 1 docs.<hash>.js bundle, found ${docsBundles.join(', ')}`);
  const [bundleName] = docsBundles;

  for (const dead of [
    /^ui-core\./,
    /^ec\..*\.(js|css)$/,
    /^print\..*\.css$/,
    /^LanguageSelect\./,
    /^MobileMenuToggle\./,
    /^MobileTableOfContents\./,
    /^TableOfContents\./,
    /^starlight-toc\./,
    /^Page\.astro_/,
    /^DocsSearch\./,
  ]) {
    assert.deepEqual(
      astroFiles.filter((name) => dead.test(name)),
      [],
      `superseded asset matching ${dead} should be deleted from dist/_astro/`,
    );
  }

  for (const rel of TARGET_PAGES) {
    const html = await read(join(distDir, rel));
    const matches = [...html.matchAll(/<script type="module" src="\/_astro\/docs\.[a-f0-9]{8}\.js"><\/script>/g)];
    assert.equal(matches.length, 1, `${rel} should include exactly one coalesced docs bundle script`);
    assert.ok(html.includes(`/_astro/${bundleName}`), `${rel} should reference /_astro/${bundleName}`);
  }
});

test('cli docs code blocks use monochrome Shiki + .tsk-code-copy with zero Expressive Code inline bloat', async () => {
  ensureDist();
  const html = await read(join(distDir, 'docs/cli/index.html'));
  const wrappers = [...html.matchAll(/<div class="tsk-code">/g)];
  const copyButtons = [...html.matchAll(/<button type="button" class="tsk-code-copy"/g)];
  assert.ok(wrappers.length >= 20, `expected >= 20 code blocks on /docs/cli/, found ${wrappers.length}`);
  assert.equal(copyButtons.length, wrappers.length, 'every .tsk-code block should have a .tsk-code-copy button');
  assert.doesNotMatch(html, /style="--0:/, 'code blocks must not emit Expressive Code inline token variables');
  assert.doesNotMatch(html, /data-code="/, 'copy buttons must read pre.textContent without duplicating code in data-code');
  assert.match(html, /<span class="sk">tsk<\/span>/, 'shell commands should retain compact mono token classes');
});

test('docs heading anchors are lightweight # links without inline SVGs and keep TOC labels clean', async () => {
  ensureDist();
  const html = await read(join(distDir, 'docs/cli/index.html'));
  const anchors = [...html.matchAll(/<a class="tsk-anchor" href="#[^"]+" aria-label="Section titled [^"]+"[^>]*>#<\/a>/g)];
  assert.ok(anchors.length >= 20, `expected >= 20 heading anchors on /docs/cli/, found ${anchors.length}`);
  assert.doesNotMatch(html, /sl-anchor-icon/, 'Starlight SVG anchor links should be gone');
  for (const [, wrapper] of html.matchAll(/<div class="sl-heading-wrapper[^"]*">([\s\S]*?)<\/div>/g)) {
    assert.doesNotMatch(wrapper, /<svg\b/, 'heading wrapper should not contain inline SVGs');
  }
  const toc = html.match(/<starlight-toc[\s\S]*?<\/starlight-toc>/)?.[0] ?? '';
  assert.ok(toc.includes('Commands'), 'TOC should list headings');
  assert.doesNotMatch(toc, />Commands#</, 'TOC heading text must not include # anchor glyph');
});

test('DocsSearch dialog markup is present, XSS-safe, and does not eagerly fetch /pagefind/pagefind.js', async () => {
  ensureDist();
  for (const rel of TARGET_PAGES) {
    const html = await read(join(distDir, rel));
    assert.match(html, /<tsk-search>/, `${rel} should render <tsk-search>`);
    assert.match(html, /<dialog class="tsk-search-dialog"/, `${rel} should render native search <dialog>`);
    assert.doesNotMatch(html, /pagefind\.js/, `${rel} HTML must not eagerly reference pagefind.js`);
    assert.doesNotMatch(html, /rel="modulepreload"[^>]*pagefind/, `${rel} must not preload pagefind`);
  }

  const astroFiles = await readdir(astroDir);
  const bundleName = astroFiles.find((name) => /^docs\.[a-f0-9]{8}\.js$/.test(name));
  assert.ok(bundleName, 'missing coalesced docs bundle');
  const bundle = await read(join(astroDir, bundleName));
  assert.doesNotMatch(bundle, /\binnerHTML\b/, 'docs bundle must never use innerHTML');
  assert.match(bundle, /pagefind\.js/, 'docs bundle should lazily import pagefind.js on demand');
  assert.doesNotMatch(bundle, /^\s*import\s+[^;]*pagefind/m, 'pagefind must not be a static top-level import');
});

test('rehype plugins and mono Shiki transformer preserve contracts in isolation', () => {
  const tree = {
    type: 'root',
    children: [
      {
        type: 'element',
        tagName: 'h1',
        properties: { id: 'title' },
        children: [{ type: 'text', value: 'Title' }],
      },
      {
        type: 'element',
        tagName: 'h2',
        properties: { id: 'usage' },
        children: [{ type: 'text', value: 'Usage' }],
      },
      {
        type: 'element',
        tagName: 'pre',
        properties: {},
        children: [{ type: 'element', tagName: 'code', properties: {}, children: [{ type: 'text', value: 'tsk list' }] }],
      },
    ],
  };

  rehypeHeadingAnchors()(tree);
  rehypeCodeCopy()(tree);

  assert.equal(tree.children[0].tagName, 'h1', 'h1 stays unwrapped');
  assert.equal(tree.children[1].tagName, 'div');
  assert.deepEqual(tree.children[1].properties.className, ['sl-heading-wrapper', 'level-h2']);
  assert.equal(tree.children[1].children[1].tagName, 'a');
  assert.equal(tree.children[1].children[1].properties.href, '#usage');
  assert.equal(tree.children[2].tagName, 'div');
  assert.deepEqual(tree.children[2].properties.className, ['tsk-code']);
  assert.equal(tree.children[2].children[1].tagName, 'button');

  const codeNode = {
    type: 'element',
    tagName: 'code',
    properties: {},
    children: [
      {
        type: 'element',
        tagName: 'span',
        properties: { className: ['line'] },
        children: [
          { type: 'element', tagName: 'span', properties: { style: 'color:var(--tsk-k);font-weight:bold' }, children: [{ type: 'text', value: 'tsk' }] },
          { type: 'element', tagName: 'span', properties: { style: 'color:var(--tsk-fg)' }, children: [{ type: 'text', value: ' ' }] },
          { type: 'element', tagName: 'span', properties: { style: 'color:var(--tsk-fg)' }, children: [{ type: 'text', value: 'add' }] },
          { type: 'element', tagName: 'span', properties: { style: 'color:var(--tsk-c)' }, children: [{ type: 'text', value: ' # note' }] },
        ],
      },
    ],
  };
  tskMonoTransformer.code(codeNode);
  assert.deepEqual(codeNode.children, [
    { type: 'element', tagName: 'span', properties: { className: ['sk'] }, children: [{ type: 'text', value: 'tsk' }] },
    { type: 'text', value: ' add' },
    { type: 'element', tagName: 'span', properties: { className: ['sc'] }, children: [{ type: 'text', value: ' # note' }] },
  ]);
});

test('review regressions: copy padding, declared rolldown, combobox ARIA, safeUrl, and error/key guards', async () => {
  ensureDist();

  // M1: .tsk-code pre reserves inline-end space so .tsk-code-copy never overlaps text
  const css = await read(join(siteRoot, 'src/styles/starlight.css'));
  assert.match(
    css,
    /\.sl-markdown-content \.tsk-code pre\s*\{[^}]*padding-inline:\s*1\.25rem\s+4\.5rem;/,
    'code blocks must reserve inline-end padding for the copy button',
  );

  // M2: rolldown is explicitly declared in site/package.json devDependencies
  const pkg = JSON.parse(await read(join(siteRoot, 'package.json')));
  assert.ok(pkg.devDependencies?.rolldown, 'rolldown must be declared in site/package.json devDependencies');

  // L1: combobox ARIA contract on rendered search input and listbox
  const docsHtml = await read(join(distDir, 'docs/index.html'));
  assert.match(
    docsHtml,
    /<input[^>]*class="tsk-search-input"[^>]*role="combobox"[^>]*aria-autocomplete="list"[^>]*aria-controls="tsk-search-results"[^>]*aria-expanded="false"/,
    'search input must expose combobox ARIA attributes',
  );
  assert.match(
    docsHtml,
    /<div id="tsk-search-results"[^>]*role="listbox"/,
    'search results container must expose id="tsk-search-results" and role="listbox"',
  );

  // L1, L2, L3: active-descendant updates, optional-chained e.key, try/catch around r.data(), and #_top dedupe
  const searchSrc = await read(join(siteRoot, 'src/components/DocsSearch.astro'));
  assert.match(searchSrc, /aria-activedescendant/);
  assert.match(searchSrc, /e\.key\?\.toLowerCase\(\)/);
  assert.match(searchSrc, /try\s*\{\s*loaded\s*=\s*await Promise\.all\(/);
  assert.match(searchSrc, /#_top/);

  // L4: safeUrl accepts same-origin root-relative paths and rejects protocol-relative, backslash, control-char, or external URLs
  assert.equal(safeUrl('/docs/cli/'), '/docs/cli/');
  assert.equal(safeUrl('/docs/cli/index.html#dispatch'), '/docs/cli/#dispatch');
  for (const bad of [
    '//evil.com/phish',
    '///evil.com',
    '/\\evil.com/x',
    '/\t/evil.com/x',
    '/\n/evil.com/x',
    '/\r/evil.com/x',
    'https://evil.com/docs/',
    'http://evil.com/docs/',
    'javascript:alert(1)',
    'data:text/html,<h1>x</h1>',
    'docs/cli/',
    '',
    null,
    undefined,
  ]) {
    assert.equal(safeUrl(bad), '/', `safeUrl should reject ${JSON.stringify(bad)}`);
  }
  assert.equal(decodeEntities('tsk status &lt;task&gt; &amp;lt;'), 'tsk status <task> &lt;');
});
