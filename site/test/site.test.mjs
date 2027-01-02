import assert from "node:assert/strict";
import { readFile, readdir } from "node:fs/promises";
import { extname, join } from "node:path";
import test from "node:test";

import { parseCapture } from "../src/scripts/capture.js";

const read = (path) => readFile(new URL(path, import.meta.url), "utf8");

test("no tracked file still points at the old preview domain", async () => {
  const repoRoot = new URL("../../", import.meta.url).pathname;
  // docs/specs is intentionally out of scope; the rest are untracked build or
  // local-only trees whose contents never ship.
  const skipDirs = new Set([
    ".git", ".review-panel", ".astro", "node_modules", "target", "dist",
    ".vercel", "specs", "technical",
  ]);
  const skipExt = new Set([".png", ".svg", ".ico", ".jpg", ".lock"]);
  // Assembled so this file itself does not contain the literal domain.
  const oldDomain = ["tsk-gules", "vercel", "app"].join(".");
  const offenders = [];
  const walk = async (dir) => {
    for (const entry of await readdir(dir, { withFileTypes: true })) {
      if (entry.isDirectory()) {
        if (!skipDirs.has(entry.name)) await walk(join(dir, entry.name));
      } else if (!skipExt.has(extname(entry.name))) {
        const text = await readFile(join(dir, entry.name), "utf8").catch(() => "");
        if (text.includes(oldDomain)) offenders.push(join(dir, entry.name));
      }
    }
  };
  await walk(repoRoot);
  assert.deepEqual(offenders, [], "stale preview-domain references remain");
});

test("crate, plugin, lockfile, and site share one release version", async () => {
  const [cargo, plugin, lockfile, siteVersion] = await Promise.all([
    read("../../Cargo.toml"),
    read("../../herdr-plugin.toml"),
    read("../../Cargo.lock"),
    read("../src/version.mjs"),
  ]);
  const cargoVersion = cargo.match(/^version = "([^"]+)"/m)?.[1];
  const pluginVersion = plugin.match(/^version = "([^"]+)"/m)?.[1];
  const lockVersion = lockfile.match(/\[\[package\]\]\nname = "tsk-tui"\nversion = "([^"]+)"/)?.[1];
  const renderedVersion = siteVersion.match(/VERSION = '([^']+)'/)?.[1];
  const changelog = await read("../../CHANGELOG.md");
  const releasedVersion = changelog.match(/^## v(\d+\.\d+\.\d+)/m)?.[1];
  assert.equal(cargoVersion, releasedVersion, "Cargo.toml must match the top CHANGELOG section");
  assert.deepEqual([pluginVersion, lockVersion, renderedVersion], [cargoVersion, cargoVersion, cargoVersion]);
});

test("the Astro site and sitemap build on the canonical URL", async () => {
  const config = await read("../astro.config.mjs");
  assert.match(config, /site: 'https:\/\/www\.gettsk\.sh'/);
});

test("Vercel ignores unchanged files relative to the site root", async () => {
  const config = JSON.parse(await read("../vercel.json"));
  assert.equal(config.ignoreCommand, "git diff --quiet HEAD^ HEAD -- . ../skills");
});

test("the site workflow builds once, then tests that build", async () => {
  const workflow = await read("../../.github/workflows/site.yml");
  // `npm test` builds too: running it beside the build step would build twice.
  assert.equal(workflow.match(/npm run build/g)?.length, 1);
  assert.doesNotMatch(workflow, /run: npm test\b/);
  const build = workflow.indexOf("run: npm run build\n");
  const tests = workflow.indexOf("run: node --test test/*.test.mjs\n");
  assert.ok(build > 0 && tests > build, "build runs before the tests");
});

test("parity reuses the release binary its reference run builds", async () => {
  const { scripts } = JSON.parse(await read("../package.json"));
  // `cargo test --test demo_parity` builds target/release/tsk too; a separate
  // `cargo build` compiles the workspace again without the test-support features.
  assert.doesNotMatch(scripts["test:parity"], /cargo build/);
  assert.match(scripts["parity:reference"], /cargo test --release .*--test demo_parity/);
  const reference = scripts["test:parity"].indexOf("npm run parity:reference");
  assert.ok(reference >= 0 && reference < scripts["test:parity"].indexOf("playwright test"));
});

test("demo capture keeps an absolute project path verbatim", () => {
  assert.deepEqual(parseCapture("Ship it !p /workspace/herdr-tsk !t Site-Docs", null), {
    title: "Ship it",
    project: "/workspace/herdr-tsk",
    thread: "site-docs",
    assignee: undefined,
    base: undefined,
    due: undefined,
    after: [],
    refuse: "",
  });
});

test("site scripts are bundled into _astro chunks and prefetch is disabled", async () => {
  const config = await read("../astro.config.mjs");
  const themeSelect = await read("../src/components/ThemeSelect.astro");
  const docsHead = await read("../src/components/DocsHead.astro");
  const landing = await read("../src/pages/index.astro");
  assert.match(config, /prefetch:\s*false/);
  assert.doesNotMatch(config, /\/(theme|docs-copy)\.js/);
  assert.doesNotMatch(themeSelect, /theme\.js/);
  assert.match(docsHead, /import ['"]\.\.\/scripts\/theme\.js(?:\?[^'"]+)?['"];/);
  assert.match(docsHead, /import ['"]\.\.\/scripts\/github-stars\.js(?:\?[^'"]+)?['"];/);
  assert.match(docsHead, /import ['"]\.\.\/scripts\/docs-copy\.js['"];/);
  // Landing must run theme, github-stars, and landing before board-demo emits tsk:ready.
  const landingImports = [
    /import ['"]\.\.\/scripts\/theme\.js['"];/,
    /import ['"]\.\.\/scripts\/github-stars\.js['"];/,
    /import ['"]\.\.\/scripts\/landing\.js['"];/,
    /import ['"]\.\.\/scripts\/board-demo\.js['"];/,
  ].map((re) => landing.search(re));
  assert.ok(landingImports.every((at) => at > 0), "landing bundles all four page scripts");
  for (let i = 1; i < landingImports.length; i++) {
    assert.ok(landingImports[i - 1] < landingImports[i], "landing script import order is preserved");
  }
  const distEntries = await readdir(new URL("../dist/", import.meta.url));
  for (const unminified of [
    "theme.js",
    "landing.js",
    "board-demo.js",
    "github-stars.js",
    "docs-copy.js",
    "capture.js",
    "task-steps.js",
    "board-wrap.js",
  ]) {
    assert.ok(!distEntries.includes(unminified), `unminified /${unminified} must not ship in dist/`);
  }
  const astroEntries = await readdir(new URL("../dist/_astro/", import.meta.url));
  assert.ok(!astroEntries.some((name) => /^page\..+\.js$/.test(name)), "Astro prefetch runtime must not ship");
});

test("demo rows lead with copyable T task identifiers", async () => {
  const demo = await read("../src/scripts/board-demo.js");
  assert.match(demo, /let n = 12;/);
  assert.match(demo, /number: n\+\+,/);
  assert.doesNotMatch(demo, /bits\.push\(String\(task\.number\)\)/);
  assert.match(demo, /data-copy-task=/);
  assert.match(demo, /T\$\{task\.number\}/);
  assert.doesNotMatch(demo, /#\$\{task\.number\}/);
});

test("docs and demo describe the wide stage slider and threshold", async () => {
  const board = await read("../src/content/docs/docs/board.md");
  const keys = await read("../src/content/docs/docs/keys.md");
  const taskPage = await read("../src/content/docs/docs/task-page.md");
  const demo = await read("../src/scripts/board-demo.js");
  const styles = await read("../src/styles/landing.css");

  assert.match(board, /110 usable columns/);
  assert.match(board, /four-stage slider/);
  assert.match(board, /\| Task \| Task details beside a narrow board rail \|/);
  assert.doesNotMatch(board, /bordered|cyan/);
  assert.match(keys, /## Wide slider/);
  assert.match(keys, /\| Full screen \| No change \| Task with rail \|/);
  assert.doesNotMatch(keys, /cyan/);
  assert.match(taskPage, /110 usable columns/);
  assert.match(taskPage, /Click the task's `T` number to copy it/);
  assert.doesNotMatch(taskPage, /bordered panel/);
  assert.match(demo, /const WIDE_SPLIT_MIN_COLUMNS = 110;/);
  assert.match(demo, /function stageRight\(\)/);
  assert.match(demo, /function stageLeft\(\)/);
  assert.match(demo, /state\.stageOrigin = state\.stage;/);
  assert.match(demo, /class="tsk-wide-split is-rail"/);
  assert.match(demo, /tsk-rule-column/);
  assert.match(demo, /crumb: "board ▸ task", keys: "→ task · ← close"/);
  assert.match(styles, /\.tsk-wide-split\.is-split \{\s*grid-template-columns: minmax\(0, 2fr\) 1px minmax\(0, 3fr\);/);
  assert.match(styles, /\.tsk-wide-split\.is-rail \{\s*grid-template-columns: 32ch 1px/);
});

test("demo keeps project navigation, attribution, and search contracts", async () => {
  const demo = await read("../src/scripts/board-demo.js");
  assert.match(demo, /need: open/);
  assert.doesNotMatch(demo, /!t\.project && \(t\.status === "blocked" \|\| t\.status === "review"\)/);
  assert.match(demo, /state\.selectedProject = name;/);
  assert.match(demo, /const text = tab === "project" \? state\.selectedProject : label/);
  assert.match(demo, /state\.tasks\.filter\(\(t\) => t\.project && !t\.archived\)/);
  assert.match(demo, /id: `project:\${name}`/);
  assert.match(demo, /id: "nav:archived"/);
  assert.match(demo, /const row = selectedRow\(\);/);
  assert.match(demo, /row\?\.kind === "project"/);
  assert.match(demo, /selectedRow\(\)\?\.kind !== "task"/);
  assert.match(demo, /id="tsk-project-search"/);
  assert.ok(demo.includes('e.key === "/"'));
  assert.match(demo, /state\.searchQuery/);
  assert.match(demo, /taskMatchesSearch/);
  assert.match(demo, /searchPinned/);
  assert.match(
    demo,
    /if \(e\.key === "Escape"\) \{\s*e\.preventDefault\(\);\s*if \(state\.searchPinned\) \{[\s\S]*?\} else if \(taskPageActive\) \{/,
    "pinned search must clear before normal task-page Escape behavior resumes",
  );
  assert.match(demo, /data-project-row=/);
});

test("demo matches the quick-add, peek, and group-toggle contracts", async () => {
  const demo = await read("../src/scripts/board-demo.js");
  const landing = await read("../src/styles/landing.css");
  assert.match(demo, /if \(e\.key === "Enter" && !e\.ctrlKey && !e\.altKey && !e\.metaKey\)/);
  assert.match(demo, /saveDraft\(e\.shiftKey\)/);
  assert.match(demo, /verb\("enter", "add", 0, "save"\)/);
  assert.match(demo, /verb\("tab", "notes", 1, "details"\)/);
  assert.match(demo, /verb\("esc", "close", 0, "close"\)/);
  // Closing the page by click must drop any open title/notes draft, or the next task
  // opens in edit mode carrying it; the verbs hide while an editor owns the footer.
  assert.match(
    demo,
    /if \(id === "close"\) \{\s*state\.overlay = null;\s*state\.editField = null;\s*state\.editDraft = "";\s*leaveTaskPage/,
  );
  assert.match(
    demo,
    /function pageVerbBar\(\)[\s\S]{0,240}?steps\.editor \|\| steps\.dirty \|\| state\.editField/,
  );
  assert.match(demo, /function runHint/);
  assert.match(demo, /closest\("\[data-hint\]"\)/);
  assert.match(demo, /"inbox"\}<\/span> · <span class="count">\$\{row\.count\}<\/span>/);
  assert.match(demo, /\["views & find", "z \/ D", "show \/ hide done drawer"/);
  assert.match(demo, /state\.helpQ/);
  assert.match(demo, /search keys or actions/);
  assert.match(demo, /tsk-help-divider/);
  assert.match(demo, /tsk-help-row/);
  assert.match(landing, /\.tsk-help-row span:last-child/);
  assert.match(landing, /overflow-wrap: anywhere/);
  assert.match(demo, /e\.key === "z" \|\| e\.key === "D"/);
  assert.doesNotMatch(demo, /saveDraft\(e\.ctrlKey \|\| e\.metaKey\)/);
  assert.doesNotMatch(demo, /thread #\$\{task\.thread\}|scope \$\{projectName\(task\)\}/);
  // Dates belong on the task page, never in the compact peek attribution.
  const peekMeta = demo.slice(demo.indexOf("function metaFor(task)"), demo.indexOf("function showCopyNotice"));
  assert.doesNotMatch(peekMeta, /created|updated|age\(/);
  assert.match(demo, /function toggleAllGroups\(\)/);
  assert.match(demo, /id: "groups", label: "toggle groups"/);
  assert.match(demo, /if \(e\.key === "g" && !e\.altKey && !e\.ctrlKey && !e\.metaKey\)/);
  assert.doesNotMatch(demo, /pushTask\(t, 1\)/);
  assert.match(landing, /\.demo-invitation p \{[^}]*max-width: none/);
});

test("touch devices show the touch demo invitation instead of hiding both hints", async () => {
  const indexHtml = await read("../dist/index.html");
  const cssHref = indexHtml.match(/href="(\/_astro\/index\.[^"]+\.css)"/)?.[1];
  assert.ok(cssHref, "landing HTML must link a built landing stylesheet");
  const builtCss = await read(`../dist${cssHref}`);
  const hideRe = /\.demo-invitation-touch\s*\{\s*display\s*:\s*none\s*;?\s*\}/g;
  const hideMatches = [...builtCss.matchAll(hideRe)];
  assert.ok(hideMatches.length >= 1, "built landing CSS must hide .demo-invitation-touch by default");
  const coarseBlock = builtCss.match(/@media\s*\(pointer\s*:\s*coarse\)\s*\{[\s\S]*?\.demo-invitation-touch\s*\{\s*display\s*:\s*block\s*;?\s*\}/);
  assert.ok(coarseBlock, "built landing CSS must show .demo-invitation-touch inside @media (pointer: coarse)");
  assert.match(
    coarseBlock[0],
    /\.demo-invitation-desktop\s*\{\s*display\s*:\s*none\s*;?\s*\}/,
    "@media (pointer: coarse) must hide .demo-invitation-desktop",
  );
  const lastHide = hideMatches[hideMatches.length - 1];
  assert.ok(
    lastHide.index < coarseBlock.index,
    "base .demo-invitation-touch { display: none } must precede @media (pointer: coarse) so touch devices keep the hint",
  );
});

test("the saved theme survives a visit to the docs", async () => {
  const docsHtml = await read("../dist/docs/index.html");
  const init = docsHtml.indexOf("var k='tsk-theme'");
  const bundleMatch = docsHtml.match(/<script type="module" src="(\/_astro\/docs\.[^"]+\.js)"><\/script>/);
  assert.ok(bundleMatch, "docs HTML loads the coalesced docs script");
  assert.ok(init > 0 && bundleMatch.index > init, "the inline theme init must run before the coalesced docs module");
  const bundle = await read(`../dist${bundleMatch[1]}`);
  assert.match(bundle, /tsk-theme/);
  assert.match(bundle, /starlight-theme/);
  const theme = await read("../src/scripts/theme.js");
  assert.match(theme, /saved = localStorage\.getItem\(KEY\)/);
});

test("docs paint keys as keycaps and leave flags as code", async () => {
  const { isKeyName } = await import("../src/plugins/rehype-kbd.mjs");
  for (const key of [
    "ctrl+s", "Shift+Enter", "Enter", "Esc", "→", "h", "j", "l", "P", "+", ":", "?",
    "alt+Backspace", "Cmd+Backspace", "ctrl+Space", "ctrl+Delete", "shift+Tab", "alt+Esc",
    "alt+↑", "ctrl+Home", "Home", "End", "Backspace", "Space",
  ]) {
    assert.ok(isKeyName(key), `${key} is a key`);
  }
  for (const code of ["--json", "-", "tsk add", "~/.tsk", "T30", "T", "i", "n", "global", "ctrl+", "ctrl+b unblock"]) {
    assert.ok(!isKeyName(code), `${code} is not a key`);
  }
});

test("demo paints a block on a done or gone task like one on you", async () => {
  const demo = await read("../src/scripts/board-demo.js");
  // Lift the glyph rule and the block helpers it reads out of the demo's closure.
  const lift = (start) => {
    const at = demo.indexOf(start);
    assert.ok(at >= 0, `${start} is in the demo`);
    let depth = 0;
    for (let i = demo.indexOf("{", at); i < demo.length; i++) {
      if (demo[i] === "{") depth++;
      else if (demo[i] === "}" && --depth === 0) return demo.slice(at, i + 1);
    }
    throw new Error(`${start} never closes`);
  };
  const line = (pattern) => {
    const match = demo.match(pattern);
    assert.ok(match, `${pattern} is in the demo`);
    return match[0];
  };
  const source = [
    lift("const GLYPH = {"),
    lift("const taskGlyph = (task) => {"),
    lift("function blockOn(block) {"),
    lift("function blockWait(task) {"),
    line(/const isReview = [^\n]*;/),
    line(/const liveTask = \(number\) =>\s*[^;]*;/),
    "return taskGlyph;",
  ].join(";\n");
  const tasks = [
    { number: 1, status: "done" },
    { number: 2, status: "blocked", block: { kind: "blocked", on: "task:1" } },
    { number: 3, status: "blocked", block: { kind: "blocked", on: "task:9" } },
    { number: 4, status: "started" },
    { number: 5, status: "blocked", block: { kind: "blocked", on: "task:4" } },
    { number: 6, status: "blocked", block: { kind: "blocked", on: "agent:pi" } },
    { number: 7, status: "blocked", block: { kind: "blocked", on: "you" } },
  ];
  const taskGlyph = new Function("state", source)({ tasks });
  const glyphs = Object.fromEntries(tasks.map((task) => [task.number, taskGlyph(task)]));
  assert.deepEqual(glyphs, { 1: "✓", 2: "■", 3: "■", 4: "●", 5: "□", 6: "□", 7: "■" });
});

test("every chord the docs name paints as a keycap", async () => {
  const { isKeyName } = await import("../src/plugins/rehype-kbd.mjs");
  const docsDir = new URL("../src/content/docs/docs/", import.meta.url);
  const missed = [];
  for (const name of await readdir(docsDir)) {
    if (![".md", ".mdx"].includes(extname(name))) continue;
    const text = await readFile(new URL(name, docsDir), "utf8");
    for (const [, code] of text.matchAll(/`([^`\s]+)`/g)) {
      if (/^(ctrl|shift|alt|cmd|meta)\+/i.test(code) && !isKeyName(code)) {
        missed.push(`${name}: ${code}`);
      }
    }
  }
  assert.deepEqual(missed, []);
});

test("docs open on the two-party board and let agents set status", async () => {
  const overview = await read("../src/content/docs/docs/index.mdx");
  assert.match(overview, /a terminal task board for you and your agents/);
  assert.match(overview, /tsk status/);
  assert.doesNotMatch(overview, /Done is a human verb/);
  const cli = await read("../src/content/docs/docs/cli.md");
  assert.match(cli, /\[tsk for agents\]\(\/docs\/agents\/\)/);
  assert.match(cli, /tsk status <task> done/);
});

test("docs keep the phone layout until the right TOC fits", async () => {
  const css = await read("../src/styles/starlight.css");
  assert.match(css, /@media \(min-width: 50rem\) and \(max-width: 71\.99rem\)/);
  const links = await read("../src/components/DocsLinks.astro");
  assert.doesNotMatch(links, /install/);
});

test("attribution is peek-only in demo and static anatomy", async () => {
  const demo = await read("../src/scripts/board-demo.js");
  const page = await read("../src/pages/index.astro");
  const styles = await read("../src/styles/landing.css");
  const guide = await read("../src/content/docs/docs/board.md");
  assert.doesNotMatch(demo, /<span class="meta">/);
  assert.match(
    demo,
    /import \{ parseCapture, formatRowDue \} from "\.\/capture\.js";/,
    "demo must import formatRowDue from capture.js",
  );
  assert.match(
    demo,
    /const rowDueLabel = \(task\) => formatRowDue\(task, clock\(\)\);/,
    "demo rowDueLabel must delegate to formatRowDue(task, clock())",
  );
  assert.match(
    demo,
    /const fullRowLabel = \(task, label\) =>\s*\[\s*rowWaitLabel\(task\),\s*stepProgress\(task\),\s*rowDueLabel\(task\),\s*label,/,
    "board row metadata must include rowDueLabel(task) between stepProgress and label",
  );
  assert.match(
    demo,
    /task\.assignee && showAssignee \? `@\$\{task\.assignee\}` : "",\s*task\.base \? `⎇ \$\{task\.base\}` : "",\s*rowDueLabel\(task\),\s*rowLabelText \|\| "",/,
    "peek metadata must be @assignee (unless the view already says it), the base, the due day, then the row's #thread · project label",
  );
  assert.match(styles, /\.tsk-attribution\s*\{[^}]*white-space: pre-wrap;[^}]*overflow-wrap: anywhere;/);
  assert.match(styles, /\.tsk-row-main\s*\{[^}]*padding-right: 2ch;/);
  assert.doesNotMatch(page, /class="r meta"/);
  assert.match(page, /└─ tsk/);
  assert.doesNotMatch(guide, /section headers, row meta/);
});

test("landing header uses a goto menu plus docs and github", async () => {
  const page = await read("../src/pages/index.astro");
  assert.match(page, /class="goto"/);
  assert.match(page, /href: '#demo', label: 'demo'/);
  assert.doesNotMatch(page, /href: '#keys'/);
  assert.doesNotMatch(page, /id="keys"/);
  assert.ok(page.indexOf('id="workflow"') < page.indexOf('id="demo"'));
  assert.ok(page.indexOf('id="demo"') < page.indexOf('id="dispatch"'));
  assert.ok(page.indexOf('id="dispatch"') < page.indexOf('id="status"'));
  assert.doesNotMatch(page, /id="board"/);
  assert.doesNotMatch(page, /class="nav-demo"/);
  assert.doesNotMatch(page, /class="nav-icon"/);
  assert.match(page, /class="nav-text" href="\/docs\/">docs</);
  assert.match(page, /class="nav-text" href=\{REPO\}[^>]*>github</);
  assert.doesNotMatch(page, /class="nav-text" href="\/docs\/install\//);
  assert.match(page, /class="nav-dot"/);
  assert.match(page, /class="theme-toggle"/);
  const css = await read("../src/styles/landing.css");
  assert.match(css, /\.goto-chip/);
  assert.doesNotMatch(css, /\.theme-toggle \{[^}]*border-radius:\s*50%/);
  assert.doesNotMatch(css, /nav-demo/);
  assert.doesNotMatch(css, /\.nav-icon\b/);
  assert.doesNotMatch(css, /\.keygrid\b/);
  assert.doesNotMatch(css, /\.cta\b/);
  assert.doesNotMatch(css, /\.btn-primary\b/);
  const js = await read("../src/scripts/landing.js");
  assert.match(js, /\[data-goto\]/);
});

test("hero has the install one-liner and a jump to the demo", async () => {
  const page = await read("../src/pages/index.astro");
  assert.match(page, /class="hero-install"/);
  assert.match(page, /curl -fsSL https:\/\/gettsk.sh\/install.sh \| sh/);
  assert.match(page, /href="#demo">Try the board/);
  assert.match(page, /href="\/docs\/install\/">install guide →/);
  assert.match(page, /macOS · Linux · Windows · MIT/);
  const meta = page.match(/class="hero-install-meta">([\s\S]*?)<\/p>/)[1];
  assert.ok(meta.indexOf("Try the board") < meta.indexOf("install guide"));
});

test("hero board pins reveal callout copy", async () => {
  const page = await read("../src/pages/index.astro");
  assert.match(page, /data-board-pins/);
  assert.match(page, /data-pin="5"/);
  assert.doesNotMatch(page, /data-pin="6"/);
  assert.equal((page.match(/data-pin="\d"/g) || []).length, 5);
  // One rule, then the scope line, then the verb bar: the footer the TUI paints.
  assert.match(page, /s-footrule[\s\S]*<span class="l meta">desk<\/span>/);
  assert.equal((page.match(/s-footrule/g) || []).length, 1);
  assert.doesNotMatch(page, /<span class="l meta">2 done<\/span>/);
  // The selected row is a review on you (▲), so the bar is the TUI's bar for that row: the
  // blocked row's seats in the golden fixtures, with `block` where a blocked row says
  // `unblock` (board_verb_items / status_verbs in src/ui/board/draw.rs), fitted to 78
  // columns, so it stays on one line beside the pin gutter.
  const desk78 = await read("../../tests/fixtures/queue_board/desk_group_project_sort_thread_78x24.txt");
  assert.ok(desk78.includes("enter open · ctrl+d done · ctrl+b unblock · : commands · ? help"));
  assert.match(page, /<span class="l meta">enter open · ctrl\+d done · ctrl\+b block · : commands · \? help<\/span>/);
  const css = await read("../src/styles/landing.css");
  assert.match(css, /\.hero-side \.screen \{[^}]*white-space: pre-wrap/);
  assert.match(css, /\.hero-side \.s-row \.l \{[^}]*text-overflow: clip/);
  assert.doesNotMatch(css, /\.goto-label \{\s*display: none/);
  assert.match(page, /Three tabs, always on screen/);
  assert.match(page, /title: 'A task\.'/);
  assert.doesNotMatch(page, /title: 'A row\.'/);
  assert.match(page, /aria-label=\{pinLabel\(1\)\}/);
  const js = await read("../src/scripts/landing.js");
  assert.match(js, /data-board-pins/);
  assert.match(js, /focusout/);
});

test("the live-demo caption spans the board width", async () => {
  const css = await read("../src/styles/landing.css");
  assert.match(css, /\.stage-note \{/);
  assert.doesNotMatch(css, /\.stage-note \{[^}]*max-width/);
});

test("demo fields stay 16px on touch so phones do not zoom", async () => {
  const page = await read("../src/pages/index.astro");
  const css = await read("../src/styles/landing.css");
  assert.match(page, /<meta name="viewport" content="width=device-width, initial-scale=1" \/>/);
  assert.doesNotMatch(page, /maximum-scale/);
  assert.match(
    css,
    /@media \(pointer: coarse\) \{[\s\S]*?\.board input\.tsk-field,[\s\S]*?\.board textarea\.tsk-field \{[\s\S]*?font-size:\s*max\(16px,\s*1em\)/,
  );
});

test("landing agents section points at markdown twins", async () => {
  const page = await read("../src/pages/index.astro");
  assert.match(page, /class="agent-handoff"/);
  assert.match(page, /Every docs page is\s+also Markdown/);
  assert.match(page, /https:\/\/gettsk\.sh\/docs\/cli\.md/);
  assert.match(page, /https:\/\/gettsk\.sh\/docs\/agents\.md/);
  assert.doesNotMatch(page, /gettsk\.sh\/llms\.txt/);
  assert.match(page, /class="cli-side"[\s\S]*data-setup-cycle/);
  assert.match(page, /SETUP_AGENTS = \[[^\]]*'grok'/);
  assert.match(page, /class="cli-main"[\s\S]*id="agents"/);
  assert.doesNotMatch(page, /Hand it to your agent/);
  assert.match(page, /id="agents" aria-labelledby="agents-heading"/);
  assert.match(page, /<h3 class="side-title" id="agents-heading">Paste this into your agent<\/h3>/);
  assert.ok(page.indexOf("class=\"agent-handoff\"") < page.indexOf("Everything an agent needs"));
  assert.ok(page.indexOf('id="cli"') < page.indexOf('id="agents"'));
  assert.ok(page.indexOf('id="agents"') < page.indexOf('id="install"'));
  assert.doesNotMatch(page, /class="band[^"]*" id="agents"/);
});

test("quickstarts use the installer, Herdr and Rex setup, and task capture", async () => {
  for (const file of ["../../README.md", "../src/content/docs/docs/install.md", "../src/pages/index.astro"]) {
    const text = await read(file);
    const commands = text.replaceAll("&amp;", "&").replaceAll("&#123;", "{").replaceAll("&#125;", "}");
    assert.ok(commands.includes("curl -fsSL https://gettsk.sh/install.sh | sh"), file);
    assert.ok(commands.includes('irm https://www.gettsk.sh/install.ps1 | iex'), file);
    // Defender flags `powershell -c "irm ... | iex"` as Trojan:Win32/Commando.A!ml; document the in-session form.
    assert.ok(!commands.includes('powershell -c "irm'), file);
    assert.ok(!text.includes("https://gettsk.sh/install.ps1"), file);
    for (const command of ["brew install smarzban/tap/tsk", "tsk setup herdr", "herdr server reload-config", 'tsk add -t "your task title"', "prefix+t", "prefix+a", "tsk setup rex", "alt+t", "alt+a"]) {
      assert.ok(text.includes(command), `${file}: ${command}`);
    }
    assert.ok(!text.includes("-o install-tsk.sh"), file);
  }
});

test("landing footer links to the maintainer on X", async () => {
  assert.match(await read("../src/pages/index.astro"), /<SiteFooter \/>/);
  const foot = (await read("../src/components/SiteFooter.astro")).match(/<footer class="site-foot">[\s\S]*?<\/footer>/)[0];
  assert.match(foot, /href="https:\/\/x\.com\/smarzban"/);
  assert.match(foot, /aria-label="smarzban on X"/);
  assert.match(foot, /title="@smarzban"/);
});

test("every GitHub link carries the star count, refreshed by one script", async () => {
  const page = await read("../src/pages/index.astro");
  assert.equal(page.match(/<GitHubStars \/>/g)?.length, 1);
  assert.equal((await read("../src/components/SiteFooter.astro")).match(/<GitHubStars \/>/g)?.length, 1);
  assert.match(page, /import ['"]\.\.\/scripts\/github-stars\.js['"];/);
  assert.doesNotMatch(page, /src="\/github-stars\.js"/);
  assert.match(await read("../src/components/DocsLinks.astro"), /<GitHubStars \/>/);
  const docsHead = await read("../src/components/DocsHead.astro");
  assert.match(docsHead, /import ['"]\.\.\/scripts\/github-stars\.js(?:\?[^'"]+)?['"];/);
  assert.doesNotMatch(docsHead, /src="\/github-stars\.js"/);
  for (const htmlPath of ["../dist/index.html", "../dist/docs/index.html"]) {
    const html = await read(htmlPath);
    assert.doesNotMatch(html, /src="\/github-stars\.js"/);
    const srcs = [...html.matchAll(/<script type="module" src="(\/_astro\/[^"]+\.js)"><\/script>/g)].map((m) => m[1]);
    const bundles = await Promise.all(srcs.map((src) => read(`../dist${src}`)));
    assert.ok(
      bundles.some((js) => js.includes("api.github.com/repos/smarzban/tsk")),
      `${htmlPath} bundles github-stars.js into /_astro/`,
    );
    assert.ok(
      bundles.some((js) => js.includes("tsk-theme") && js.includes("starlight-theme")),
      `${htmlPath} bundles theme.js into /_astro/`,
    );
  }
  const { formatStars } = await import("../src/lib/github-stars.mjs");
  assert.deepEqual([0, 223, 999, 1000, 1290, 9999, 12345].map(formatStars), [
    "0", "223", "999", "1k", "1.2k", "9.9k", "12k",
  ]);
});

test("landing CLI sample and dispatch band stay accurate", async () => {
  const page = await read("../src/pages/index.astro");
  assert.match(page, /32 Draft release notes #release · steps 0\/1/);
  assert.match(page, /title, project, thread, assignee, base, and due/);
  assert.match(page, /id="dispatch"/);
  assert.doesNotMatch(page, /id="coming-soon"/);
  assert.match(page, /href="\/docs\/dispatch\/"/);
});

test("landing keeps the approved open source copy", async () => {
  const page = await read("../src/pages/index.astro");
  assert.match(page, /<title>tsk · a task board for you and your agents, in Herdr or Rex<\/title>/);
  assert.match(page, /name="twitter:title" content="tsk · a task board for you and your agents, in Herdr or Rex"/);
  assert.match(page, /It lives in the pane you already have open\. No browser tab, no account, no sync service\./);
  assert.match(page, /MIT · free and open source · <a href="#demo">Try the board ↓<\/a>/);
  assert.match(page, /tsk is free and open source under the MIT license, built by Saeed Marzban\./);
  const foot = (await read("../src/components/SiteFooter.astro")).match(/<footer class="site-foot">[\s\S]*?<\/footer>/)[0];
  assert.match(foot, /· a TUI for you, a CLI for them · v\{VERSION\} · Free and open source \(MIT\) · Built by Saeed Marzban/);
  assert.doesNotMatch(page, /—/);
});

test("landing Herdr board section stays visible and links the Add to Herdr anchor", async () => {
  const page = await read("../src/pages/index.astro");
  const at = page.indexOf('<h3 class="side-title install-sub" id="herdr-board">Use tsk as a task board in Herdr</h3>');
  assert.ok(at > page.indexOf('id="install"'), "the Herdr heading sits in the install band");
  // Every install tab panel is closed before the Herdr and Rex block, so no hidden panel holds it.
  const block = page.lastIndexOf('<div class="host-boards">', at);
  assert.ok(block >= 0 && page.indexOf("</div>", block) > at, "the Herdr heading sits in the host-boards block");
  const sincePanel = page.slice(page.lastIndexOf('<div class="tabpanel"', block), block);
  assert.equal((sincePanel.match(/<div\b/g) || []).length, (sincePanel.match(/<\/div>/g) || []).length);
  const note = page.slice(at, page.indexOf("</p>", at));
  assert.match(note, /href="\/docs\/install\/#add-to-herdr"/);
  const rex = page.indexOf('<h3 class="side-title install-sub" id="rex-board">Use tsk as a task board in Rex</h3>');
  assert.ok(rex > at && rex < page.indexOf("</div>", block), "the Rex board heading shares the Herdr block");
  assert.match(page.slice(rex, page.indexOf("</p>", rex)), /href="\/docs\/install\/#add-to-rex"/);
  const install = await read("../src/content/docs/docs/install.md");
  assert.match(install, /^## Add to Herdr\n\ntsk ships as the `herdr-tsk` plugin for Herdr 0\.9 or newer\./m);
  assert.match(install, /^## Add to Rex$/m, "the #add-to-rex link needs its heading");
});
