import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { readFile, readdir } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import test from "node:test";
import yaml from "js-yaml";

import {
  formatTwin,
  htmlUrlForSlug,
  newestCommitIso,
  newestCommitIsoAcross,
  serializeJsonLd,
  SKILL_PAGES,
  slugFromDocsId,
  sourceFileName,
  stripFrontmatter,
  techArticleJsonLd,
  twinUrlForSlug,
  withTopics,
} from "../src/lib/agent-docs.mjs";

const siteRoot = dirname(fileURLToPath(new URL("../package.json", import.meta.url)));
const repoRoot = dirname(siteRoot);
const docsDir = join(siteRoot, "src/content/docs/docs");
const distDir = join(siteRoot, "dist");

const read = (path) => readFile(path, "utf8");

const GENERATORS = ["site/src/lib/agent-docs.mjs", "site/scripts/sync-agents-page.mjs"];
const TOPICS = ["skills/tsk-cli/topics/dispatch.md", "skills/tsk-cli/topics/refine.md"];
const SKILL_OF = { agents: "skills/tsk-cli/SKILL.md", coordinator: "skills/tsk-coordinator/SKILL.md" };

// A generated page's date, straight from git: the newest commit touching its skill, a topic the
// page prints whole, or a generator.
function generatedPageIso(slug) {
  const sources = [SKILL_OF[slug], ...(slug === "agents" ? TOPICS : []), ...GENERATORS];
  const result = spawnSync("git", ["log", "-1", "--format=%ct", "--", ...sources], {
    cwd: repoRoot,
    encoding: "utf8",
  });
  assert.equal(result.status, 0, result.stderr);
  return new Date(Number(result.stdout.trim()) * 1000).toISOString();
}

// `npm test` builds dist before any test file starts. A build from inside one file would
// rewrite generated docs sources while parallel files read them, and a dist left from an
// earlier build would be stale.
function ensureDist() {
  assert.ok(
    existsSync(join(distDir, "index.html")),
    "dist/ is missing: run `npm test`, or `npm run build` first",
  );
}

async function docsFiles() {
  const names = await readdir(docsDir);
  return names.filter((name) => name.endsWith(".md") || name.endsWith(".mdx"));
}

test("markdown_twin_formatter_prefixes_title_html_source_and_updated", () => {
  const rendered = formatTwin({
    title: "CLI",
    slug: "cli",
    sourcePath: "site/src/content/docs/docs/cli.md",
    updatedIso: "2026-09-09T00:00:00.000Z",
    body: "The same store backs the board.\n",
  });
  assert.equal(
    rendered,
    [
      "# CLI",
      "",
      "- html: https://www.gettsk.sh/docs/cli/",
      "- source: https://github.com/smarzban/tsk/blob/main/site/src/content/docs/docs/cli.md",
      "- updated: 2026-09-09T00:00:00.000Z",
      "",
      "The same store backs the board.",
      "",
    ].join("\n"),
  );
  assert.equal(htmlUrlForSlug("index"), "https://www.gettsk.sh/docs/");
  assert.equal(twinUrlForSlug("index"), "https://www.gettsk.sh/docs/index.md");
  assert.equal(slugFromDocsId("docs/cli"), "cli");
  assert.equal(slugFromDocsId("docs/index"), "index");
  assert.equal(sourceFileName("src/content/docs/docs/index.mdx"), "index.mdx");
});

test("serializeJsonLd_escapes_script_breakout_and_round_trips", () => {
  const raw = serializeJsonLd({ headline: "</script><script>alert(1)</script>" });
  assert.doesNotMatch(raw, /<\/script>/i);
  assert.match(raw, /\\u003c/);
  assert.equal(JSON.parse(raw).headline, "</script><script>alert(1)</script>");
});

test("newestCommitIso_is_null_not_mtime_for_a_file_with_no_commit_or_recorded_date", () => {
  const dir = mkdtempSync(join(tmpdir(), "tsk-twin-"));
  const filePath = join(dir, "orphan.md");
  writeFileSync(filePath, "hi\n");
  try {
    assert.equal(newestCommitIso(filePath), null);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("without_git_history_docs_dates_come_from_the_recorded_file_not_the_build_time", () => {
  // The Vercel build has no .git: GIT_DIR at a missing path reproduces that.
  ensureDist();
  const dates = JSON.parse(readFileSync(join(siteRoot, "src/docs-dates.json"), "utf8"));
  const script = `
    const m = await import("./src/lib/agent-docs.mjs");
    console.log(JSON.stringify({
      full: m.hasFullGitHistory(),
      cli: m.newestCommitIso("src/content/docs/docs/cli.md"),
      skill: m.twinSource("agents", "src/content/docs/docs/agents.md").updatedIso,
    }));`;
  const result = spawnSync(process.execPath, ["--input-type=module", "-e", script], {
    cwd: siteRoot,
    encoding: "utf8",
    env: { ...process.env, GIT_DIR: join(tmpdir(), "tsk-no-such-git-dir") },
  });
  assert.equal(result.status, 0, result.stderr);
  const seen = JSON.parse(result.stdout);
  assert.equal(seen.full, false);
  assert.equal(seen.cli, dates["site/src/content/docs/docs/cli.md"]);
  assert.equal(seen.skill, generatedPageIso("agents"));
  assert.equal(seen.cli, newestCommitIso(join(docsDir, "cli.md")));
});

test("dist_has_a_markdown_twin_for_every_docs_entry_with_matching_body", async () => {
  ensureDist();
  const files = await docsFiles();
  assert.ok(files.length >= 8, "docs collection should have the current pages");
  for (const fileName of files) {
    const slug = fileName.replace(/\.(md|mdx)$/, "");
    const twinPath = join(distDir, "docs", `${slug}.md`);
    assert.equal(existsSync(twinPath), true, `missing twin ${twinPath}`);
    const twin = await read(twinPath);
    const source = await read(join(docsDir, fileName));
    const body = stripFrontmatter(source).replace(/\s+$/, "");
    const afterHeader = twin.replace(/^# .*\n\n(?:- .*\n){3}\n/, "").replace(/\s+$/, "");
    assert.equal(afterHeader, body, `${fileName} twin body mismatch`);
    const title = source.match(/^title:\s*(.+)$/m)?.[1]?.replace(/^"|"$/g, "");
    assert.match(twin, new RegExp(`^# ${title}\\n`));
    assert.match(twin, /- html: https:\/\/www\.gettsk\.sh\/docs\//);
    const skillSources = {
      agents: "skills/tsk-cli/SKILL.md",
      coordinator: "skills/tsk-coordinator/SKILL.md",
    };
    const sourceLine = skillSources[slug]
      ? `- source: https://github.com/smarzban/tsk/blob/main/${skillSources[slug]}`
      : `- source: https://github.com/smarzban/tsk/blob/main/site/src/content/docs/docs/${fileName}`;
    assert.match(twin, new RegExp(sourceLine.replaceAll(".", "\\.")));
    assert.match(twin, /- updated: \d{4}-\d{2}-\d{2}T/);
  }
});

test("sitemap_xml_contains_no_md_urls", async () => {
  ensureDist();
  const names = await readdir(distDir);
  const sitemaps = names.filter((name) => name.startsWith("sitemap") && name.endsWith(".xml"));
  assert.ok(sitemaps.length > 0, "expected a built sitemap");
  for (const name of sitemaps) {
    const xml = await read(join(distDir, name));
    assert.doesNotMatch(xml, /\.md</);
    assert.doesNotMatch(xml, /\.md</);
    assert.doesNotMatch(xml, /docs\/[^<]+\.md/);
  }
});

test("docs_html_has_rel_alternate_to_the_twin_once_and_landing_has_none", async () => {
  ensureDist();
  const files = await docsFiles();
  for (const fileName of files) {
    const slug = fileName.replace(/\.(md|mdx)$/, "");
    const htmlPath =
      slug === "index"
        ? join(distDir, "docs", "index.html")
        : join(distDir, "docs", slug, "index.html");
    const html = await read(htmlPath);
    const href = twinUrlForSlug(slug);
    const tag = `<link rel="alternate" type="text/markdown" href="${href}">`;
    const matches = html.split(tag).length - 1;
    assert.equal(matches, 1, `${slug} should contain the alternate link once`);
  }
  const landing = await read(join(distDir, "index.html"));
  assert.doesNotMatch(landing, /rel="alternate" type="text\/markdown"/);
});

test("vercel serves the PowerShell installer as plain text", async () => {
  const config = JSON.parse(await read(join(siteRoot, "vercel.json")));
  const route = config.headers.find((entry) => entry.source === "/install.ps1");
  assert.ok(route, "missing /install.ps1 headers");
  assert.deepEqual(route.headers, [
    { key: "Content-Type", value: "text/plain; charset=utf-8" },
    { key: "X-Content-Type-Options", value: "nosniff" },
  ]);
});

test("vercel_json_has_no_accept_rewrites_and_no_regex_lookaheads", async () => {
  // Vercel's route parser rejects lookaheads inside :param patterns, and static
  // files win over rewrites anyway. Markdown is reached by .md URLs and rel=alternate.
  const config = JSON.parse(await read(join(siteRoot, "vercel.json")));
  assert.equal(config.rewrites, undefined, "no rewrites expected");
  for (const entry of [...(config.headers || []), ...(config.redirects || [])]) {
    assert.doesNotMatch(String(entry.source), /\(\?/, `${entry.source} uses a lookahead`);
  }
  const markdown = (config.headers || []).find((entry) => String(entry.source) === "/docs/(.*).md");
  assert.ok(markdown, "expected the Content-Type header for .md twins");
});

test("vercel_json_passes_vercels_own_route_validator", async () => {
  // Same check `vercel deploy` runs client-side before uploading.
  const { getTransformedRoutes } = await import("@vercel/routing-utils");
  const config = JSON.parse(await read(join(siteRoot, "vercel.json")));
  const result = getTransformedRoutes(config);
  assert.equal(result.error, null, result.error?.message);
});

test("robots_txt_allows_star_and_listed_crawlers_and_names_the_sitemap", async () => {
  const robots = await read(join(siteRoot, "public/robots.txt"));
  assert.match(robots, /^User-agent: \*\nAllow: \//m);
  for (const agent of [
    "GPTBot",
    "ClaudeBot",
    "Claude-SearchBot",
    "PerplexityBot",
    "Google-Extended",
    "Applebot-Extended",
    "Bingbot",
  ]) {
    assert.match(
      robots,
      new RegExp(`User-agent: ${agent}\nAllow: /`),
      `missing allow for ${agent}`,
    );
  }
  assert.match(robots, /^Sitemap: https:\/\/www\.gettsk\.sh\/sitemap-index\.xml$/m);
});

test("every_docs_entry_has_description_and_an_answer_first_paragraph", async () => {
  const files = await docsFiles();
  assert.ok(files.length >= 8, "docs collection should have the current pages");
  for (const fileName of files) {
    const source = await read(join(docsDir, fileName));
    const description = source.match(/^description:\s*(.+)$/m)?.[1]?.replace(/^"|"$/g, "").trim();
    assert.ok(description, `${fileName} needs a description`);
    const body = stripFrontmatter(source);
    const first = body.split(/\r?\n/).map((line) => line.trim()).find((line) => line.length > 0) || "";
    assert.ok(first, `${fileName} needs a first paragraph`);
    assert.equal(
      /^#|^-|^`|^:::|^</.test(first),
      false,
      `${fileName} should open on a paragraph, not ${first}`,
    );
  }
});

const DEFINITION_SENTENCE =
  "tsk is a terminal task board for you and your agents: one shared queue, a TUI for you, a CLI for them.";

const SIDEBAR_TITLES = [
  "Overview",
  "Install",
  "Board",
  "Dispatch",
  "Keys",
  "Capture",
  "Task page",
  "Steps",
  "Environments",
  "tsk for agents",
  "Coordinator skill",
  "CLI",
  "Storage",
];

test("llms_txt_is_under_60_lines_starts_with_definition_sentence_and_has_no_key_chords", async () => {
  const text = await read(join(siteRoot, "public/llms.txt"));
  const lines = text.replace(/\s+$/, "").split("\n");
  assert.ok(lines.length < 60, `llms.txt is ${lines.length} lines`);
  assert.equal(lines[0], "# tsk");
  assert.match(text, new RegExp(`^> ${DEFINITION_SENTENCE}$`, "m"));
  assert.doesNotMatch(text, /ctrl\+/i);
  assert.doesNotMatch(text, /prefix\+/);
  assert.doesNotMatch(text, /\bj\/k\b/);
});

test("every_llms_txt_gettsk_sh_link_except_agents_md_resolves_in_dist", async () => {
  ensureDist();
  const text = await read(join(siteRoot, "public/llms.txt"));
  const links = [...text.matchAll(/https:\/\/www\.gettsk\.sh(\/[^\s)]+)/g)].map((match) => match[1]);
  assert.ok(links.length > 0, "expected gettsk.sh links");
  for (const path of links) {
    const filePath = join(distDir, path.replace(/^\//, ""));
    assert.equal(existsSync(filePath), true, `missing ${filePath} for ${path}`);
  }
});

test("llms_full_txt_contains_every_docs_title_in_sidebar_order", async () => {
  ensureDist();
  const text = await read(join(distDir, "llms-full.txt"));
  let cursor = 0;
  for (const title of SIDEBAR_TITLES) {
    const heading = `# ${title}`;
    const index = text.indexOf(heading, cursor);
    assert.ok(index >= 0, `missing title ${title}`);
    cursor = index + heading.length;
  }
});

test("built_sidebar_links_every_docs_title_in_order", async () => {
  ensureDist();
  const html = await read(join(distDir, "docs/index.html"));
  const nav = html.match(/<nav\b[^>]*aria-label="?Main"?[^>]*>([\s\S]*?)<\/nav>/)?.[1] ?? "";
  const links = [...nav.matchAll(/<a\b[^>]*href="?(\/docs\/[^"\s>]*)"?[^>]*>([\s\S]*?)<\/a>/g)].map(
    ([, href, label]) => [label.replace(/<[^>]+>/g, "").trim(), href],
  );
  assert.deepEqual(links.map(([title]) => title), SIDEBAR_TITLES);
  assert.equal(new Map(links).get("Environments"), "/docs/environments/");
});

function jsonLdBlocks(html) {
  return [...html.matchAll(/<script type="application\/ld\+json">([\s\S]*?)<\/script>/g)].map(
    (match) => JSON.parse(match[1]),
  );
}

test("landing_jsonld_is_software_application_with_required_fields", async () => {
  ensureDist();
  const html = await read(join(distDir, "index.html"));
  const blobs = jsonLdBlocks(html);
  const app = blobs.find((blob) => blob["@type"] === "SoftwareApplication");
  assert.ok(app, "missing SoftwareApplication json-ld");
  assert.equal(app.name, "tsk");
  assert.equal(app.applicationCategory, "DeveloperApplication");
  assert.match(String(app.operatingSystem), /macOS/);
  assert.match(String(app.operatingSystem), /Linux/);
  assert.match(String(app.license), /MIT/i);
  assert.equal(app.codeRepository, "https://github.com/smarzban/tsk");
  const version = (await read(join(siteRoot, "src/version.mjs"))).match(/VERSION = '([^']+)'/)?.[1];
  assert.equal(app.softwareVersion, version);
  assert.equal(String(app.offers?.price), "0");
  assert.equal(app.url, "https://www.gettsk.sh/");
  assert.equal(app.description, DEFINITION_SENTENCE);
  assert.equal(app.image, "https://www.gettsk.sh/og.png");
  assert.deepEqual(app.author, {
    "@type": "Person",
    name: "Saeed Marzban",
    url: "https://github.com/smarzban",
    sameAs: ["https://github.com/smarzban", "https://x.com/smarzban"],
  });
});

test("docs_jsonld_is_tech_article_with_headline_description_date_and_is_part_of", async () => {
  ensureDist();
  const files = await docsFiles();
  for (const fileName of files) {
    const slug = fileName.replace(/\.(md|mdx)$/, "");
    const htmlPath =
      slug === "index"
        ? join(distDir, "docs", "index.html")
        : join(distDir, "docs", slug, "index.html");
    const source = await read(join(docsDir, fileName));
    const title = source.match(/^title:\s*(.+)$/m)?.[1]?.replace(/^"|"$/g, "");
    const description = source.match(/^description:\s*(.+)$/m)?.[1]?.replace(/^"|"$/g, "");
    const html = await read(htmlPath);
    const article = jsonLdBlocks(html).find((blob) => blob["@type"] === "TechArticle");
    assert.ok(article, `${slug} missing TechArticle json-ld`);
    assert.equal(article.headline, title);
    assert.equal(article.description, description);
    // The source's last commit, never the build time. A generated page's source is its skill
    // and the generators that wrap it.
    const expected = SKILL_OF[slug] ? generatedPageIso(slug) : newestCommitIso(join(docsDir, fileName));
    assert.equal(article.dateModified, expected, `${slug} dateModified`);
    assert.equal(article.isPartOf?.url, "https://www.gettsk.sh/");
    assert.deepEqual(article.author, {
      "@type": "Person",
      name: "Saeed Marzban",
      url: "https://github.com/smarzban",
      sameAs: ["https://github.com/smarzban", "https://x.com/smarzban"],
    });
    assert.equal(article.image, "https://www.gettsk.sh/og.png");
    // Starlight declares summary_large_image, so the card needs an image.
    assert.match(html, /<meta property="og:image" content="https:\/\/www\.gettsk\.sh\/og\.png">/);
    assert.match(html, /<meta name="twitter:image" content="https:\/\/www\.gettsk\.sh\/og\.png">/);
  }
});

test("definition_sentence_appears_in_discovery_surfaces_and_readme_keeps_the_tagline", async () => {
  const files = [
    join(siteRoot, "src/pages/index.astro"),
    join(siteRoot, "public/llms.txt"),
    join(docsDir, "index.mdx"),
  ];
  for (const filePath of files) {
    const text = await read(filePath);
    assert.ok(
      text.includes(DEFINITION_SENTENCE),
      `${filePath} is missing the definition sentence`,
    );
  }
  const readme = await read(join(repoRoot, "README.md"));
  assert.ok(readme.includes("A terminal task board for you and your agents: one shared queue, a TUI for you, a CLI for them."));
});

const NOTICE =
  "tsk is a terminal task board for you and your agents: one shared queue, a TUI for you, a CLI for them.";

function syncAgentsPage() {
  const result = spawnSync("node", ["scripts/sync-agents-page.mjs"], {
    cwd: siteRoot,
    encoding: "utf8",
    stdio: "pipe",
  });
  assert.equal(result.status, 0, result.stderr || result.stdout || "sync-agents-page failed");
}

test("agents_page_notice_plus_skill_body_matches_source", async () => {
  syncAgentsPage();
  const generated = await read(join(docsDir, "agents.md"));
  const skill = await read(join(repoRoot, "skills/tsk-cli/SKILL.md"));
  // The page has the whole topic where the skill has a short section that points at it.
  const topics = await Promise.all(TOPICS.map((path) => read(join(repoRoot, path))));
  const sections = stripFrontmatter(skill)
    .replace(/^# [^\n]+\n+/, "")
    .split(/^(?=## )/m)
    .map((section) => {
      const heading = section.slice(0, section.indexOf("\n") + 1);
      return topics.find((topic) => topic.startsWith(heading)) ?? section;
    });
  for (const topic of topics) assert.ok(sections.includes(topic), topic.slice(0, 40));
  const skillBody = sections
    .map((section) => section.trimEnd())
    .join("\n\n")
    .replaceAll("https://gettsk.sh/docs/", "https://www.gettsk.sh/docs/");
  const body = stripFrontmatter(generated).replace(/\s+$/, "");
  assert.doesNotMatch(body, /run `tsk guide (dispatch|refine)` first/i);
  assert.match(generated, /^title:\s*tsk for agents/m);
  assert.doesNotMatch(body, /^# /m);
  // The questions follow the workflow, so an agent reading the page meets the workflow first.
  const tail = SKILL_PAGES.agents.tail;
  assert.match(tail, /^## How do I share a to-do list with Claude Code or Codex between sessions\?$/m);
  assert.match(tail, /^## How do I track coding agents' work across projects\?$/m);
  assert.equal(body, `${NOTICE}\n\n${skillBody}\n\n${tail}`);
});

test("a_topic_the_skill_has_no_section_for_stops_the_build", () => {
  const body = "# tsk\n\n## One\n\nShort.\n\n## Two\n\nTail.\n";
  assert.equal(
    withTopics(body, ["## One\n\nLong.\n"]),
    "# tsk\n\n## One\n\nLong.\n\n## Two\n\nTail.\n",
  );
  assert.equal(withTopics(body, ["## Two\n\nLong.\n"]), "# tsk\n\n## One\n\nShort.\n\n## Two\n\nLong.");
  for (const topic of ["## Three\n\nLong.\n", "Long.\n", "## On\n"]) {
    assert.throws(() => withTopics(body, [topic]), /the skill has no section/);
  }
});

// Agents load skills with a real YAML parser: one invalid frontmatter line drops the skill.
test("every_shipped_skill_has_valid_yaml_frontmatter", async () => {
  const skillsDir = join(repoRoot, "skills");
  const names = (await readdir(skillsDir, { withFileTypes: true }))
    .filter((entry) => entry.isDirectory())
    .map((entry) => entry.name);
  assert.ok(names.includes("tsk-cli") && names.includes("tsk-coordinator"), names.join(", "));
  for (const name of names) {
    const source = await read(join(skillsDir, name, "SKILL.md"));
    const frontmatter = source.match(/^---\n([\s\S]*?)\n---\n/)?.[1];
    assert.ok(frontmatter, `${name} needs frontmatter`);
    const data = yaml.load(frontmatter, { schema: yaml.FAILSAFE_SCHEMA });
    assert.equal(data.name, name);
    assert.equal(typeof data.description, "string", `${name} description`);
    assert.match(data.version, /^\d+\.\d+\.\d+$/, `${name} version`);
  }
});

test("coordinator_page_lead_plus_skill_body_matches_source", async () => {
  syncAgentsPage();
  const generated = await read(join(docsDir, "coordinator.md"));
  const skill = await read(join(repoRoot, "skills/tsk-coordinator/SKILL.md"));
  const skillBody = stripFrontmatter(skill)
    .replace(/^# [^\n]+\n+/, "")
    .replace(/\s+$/, "")
    .replaceAll("https://gettsk.sh/docs/", "https://www.gettsk.sh/docs/");
  const body = stripFrontmatter(generated).replace(/\s+$/, "");
  assert.match(generated, /^title:\s*Coordinator skill/m);
  assert.doesNotMatch(body, /^# /m);
  assert.ok(body.endsWith(`\n\n${skillBody}`));
});

test("coordinator_markdown_twin_points_source_and_updated_at_the_skill", async () => {
  ensureDist();
  assert.equal(existsSync(join(distDir, "docs/coordinator/index.html")), true);
  const twin = await read(join(distDir, "docs/coordinator.md"));
  assert.match(
    twin,
    /- source: https:\/\/github.com\/smarzban\/tsk\/blob\/main\/skills\/tsk-coordinator\/SKILL.md/,
  );
  const expected = generatedPageIso("coordinator");
  assert.match(twin, new RegExp(`- updated: ${expected.replaceAll(".", "\\.")}`));
});

test("dist_docs_agents_md_exists", async () => {
  ensureDist();
  assert.equal(existsSync(join(distDir, "docs/agents.md")), true);
  assert.equal(existsSync(join(distDir, "docs/agents/index.html")), true);
});

test("llms_txt_agents_md_link_resolves", async () => {
  ensureDist();
  assert.equal(existsSync(join(distDir, "docs/agents.md")), true);
});

test("definition_sentence_appears_in_agents_page", async () => {
  syncAgentsPage();
  const generated = await read(join(docsDir, "agents.md"));
  assert.ok(generated.includes(DEFINITION_SENTENCE));
});

test("agents_markdown_twin_points_source_and_updated_at_the_skill", async () => {
  ensureDist();
  const twin = await read(join(distDir, "docs/agents.md"));
  assert.match(
    twin,
    /- source: https:\/\/github.com\/smarzban\/tsk\/blob\/main\/skills\/tsk-cli\/SKILL.md/,
  );
  const expected = generatedPageIso("agents");
  assert.match(twin, new RegExp(`- updated: ${expected.replaceAll(".", "\\.")}`));
});

test("npm_start_and_deploy_paths_watch_the_skill", async () => {
  const pkg = JSON.parse(await read(join(siteRoot, "package.json")));
  assert.match(String(pkg.scripts.dev), /sync-agents-page/);
  assert.equal(pkg.scripts.start, "npm run dev");
  const siteYml = await read(join(repoRoot, ".github/workflows/site.yml"));
  const vercelYml = await read(join(repoRoot, ".github/workflows/vercel.yml"));
  assert.match(siteYml, /skills\/\*\*/);
  assert.match(vercelYml, /skills\/\*\*/);
  const vercelJson = JSON.parse(await read(join(siteRoot, "vercel.json")));
  assert.match(String(vercelJson.ignoreCommand), /\.\.\/skills/);
});

function decodeEntities(text) {
  return text
    .replaceAll("&#39;", "'")
    .replaceAll("&quot;", '"')
    .replaceAll("&lt;", "<")
    .replaceAll("&gt;", ">")
    .replaceAll("&amp;", "&");
}

function metaContents(html, key, value) {
  const tags = [...html.matchAll(/<meta\b[^>]*>/g)].map((match) => match[0]);
  return tags
    .filter((tag) => tag.includes(`${key}="${value}"`))
    .map((tag) => decodeEntities(tag.match(/content="([^"]*)"/)?.[1] ?? ""));
}

// Search results show the <title> and description: each page has one of each, in range, and
// docs pages take their <title> from the frontmatter head override, never `<H1> | tsk`.
test("every_sitemap_page_has_one_search_title_and_a_unique_description", async () => {
  ensureDist();
  const sitemap = await read(join(distDir, "sitemap-0.xml"));
  const paths = [...sitemap.matchAll(/<loc>https?:\/\/[^/]+(\/[^<]*)<\/loc>/g)].map((m) => m[1]);
  assert.ok(paths.length >= 13, `sitemap lists ${paths.length} pages`);
  const descriptions = new Set();
  for (const path of paths) {
    const html = await read(join(distDir, path, "index.html"));
    const titles = [...html.matchAll(/<title>([^<]*)<\/title>/g)].map((m) => decodeEntities(m[1]));
    assert.equal(titles.length, 1, `${path} has ${titles.length} <title> tags`);
    const [title] = titles;
    assert.ok(title.includes("tsk"), `${path} title lacks tsk: ${title}`);
    assert.ok(title.length >= 45 && title.length <= 60, `${path} title is ${title.length}: ${title}`);
    assert.deepEqual(metaContents(html, "property", "og:title"), [title], `${path} og:title`);
    const description = metaContents(html, "name", "description");
    assert.equal(description.length, 1, `${path} description tags`);
    assert.ok(
      description[0].length >= 120 && description[0].length <= 160,
      `${path} description is ${description[0].length}`,
    );
    assert.ok(!descriptions.has(description[0]), `${path} repeats a description`);
    descriptions.add(description[0]);
  }
  for (const fileName of await docsFiles()) {
    const slug = fileName.replace(/\.(md|mdx)$/, "");
    const source = await read(join(docsDir, fileName));
    const heading = source.match(/^title:\s*(.+)$/m)?.[1]?.replace(/^"|"$/g, "");
    const headTitle = source.match(/^ {4}content:\s*(.+)$/m)?.[1];
    assert.ok(headTitle, `${fileName} needs a frontmatter head title`);
    const html = await read(
      join(distDir, "docs", slug === "index" ? "" : slug, "index.html"),
    );
    assert.equal(html.match(/<title>([^<]*)<\/title>/)?.[1], decodeEntities(JSON.parse(headTitle)));
    const h1 = html.match(/<h1[^>]*>([\s\S]*?)<\/h1>/)?.[1]?.replace(/<[^>]+>/g, "").trim();
    assert.equal(decodeEntities(h1), heading, `${slug} H1 stays the frontmatter title`);
  }
});

async function distFiles(dir = distDir) {
  const out = [];
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) out.push(...(await distFiles(path)));
    else out.push(path);
  }
  return out;
}

test("seo_urls_in_built_pages_sitemaps_robots_and_llms_use_the_www_host", async () => {
  ensureDist();
  const offenders = [];
  const check = (file, label, url) => {
    if (/^https:\/\/gettsk\.sh(\/|$)/.test(url)) offenders.push(`${file}: ${label} ${url}`);
  };
  for (const file of await distFiles()) {
    const rel = file.slice(distDir.length + 1);
    if (rel.endsWith(".html")) {
      const html = await read(file);
      for (const [, rel2, href] of html.matchAll(/<link rel="(canonical|alternate)"[^>]*href="([^"]+)"/g)) check(rel, rel2, href);
      for (const [, prop, content] of html.matchAll(/<meta (?:property|name)="((?:og|twitter):[a-z:]+)" content="([^"]+)"/g)) check(rel, prop, content);
      for (const blob of jsonLdBlocks(html)) {
        for (const [, url] of JSON.stringify(blob).matchAll(/"(https:\/\/[^"]+)"/g)) check(rel, "json-ld", url);
      }
    } else if (/^sitemap.*\.xml$/.test(rel)) {
      const xml = await read(file);
      const locs = [...xml.matchAll(/<loc>([^<]+)<\/loc>/g)].map((m) => m[1]);
      assert.ok(locs.length > 0, `${rel} has no <loc>`);
      for (const loc of locs) {
        assert.match(loc, /^https:\/\/www\.gettsk\.sh\//, `${rel} <loc>`);
      }
    } else if (rel === "robots.txt") {
      for (const [, url] of (await read(file)).matchAll(/^Sitemap: (\S+)$/gm)) check(rel, "Sitemap", url);
    } else if (rel === "llms.txt" || rel === "llms-full.txt" || /^docs\/[^/]+\.md$/.test(rel)) {
      // Install commands are product copy and keep their own host; every link is canonical.
      for (const [, url] of (await read(file)).matchAll(/(https:\/\/gettsk\.sh\/[^\s)`]*)/g)) {
        if (!/\/install\.(sh|ps1)$/.test(url)) offenders.push(`${rel}: ${url}`);
      }
    }
  }
  assert.deepEqual(offenders, []);
});

test("docs_paths_without_a_trailing_slash_redirect_once_and_files_never_do", async () => {
  const { getTransformedRoutes } = await import("@vercel/routing-utils");
  const config = JSON.parse(await read(join(siteRoot, "vercel.json")));
  const redirects = getTransformedRoutes(config).routes.filter((route) => route.status);
  const resolve = (path) => {
    const hit = redirects.find((route) => new RegExp(route.src).test(path));
    if (!hit) return null;
    const match = path.match(new RegExp(hit.src));
    return {
      status: hit.status,
      location: hit.headers.Location.replace(/\$(\d)/g, (_, n) => match[Number(n)]),
    };
  };
  const slugs = (await docsFiles()).map((name) => name.replace(/\.(md|mdx)$/, "")).filter((s) => s !== "index");
  for (const path of ["/docs", ...slugs.map((slug) => `/docs/${slug}`), "/about", "/privacy", "/compare"]) {
    const target = resolve(path);
    assert.deepEqual(target, { status: 308, location: `${path}/` }, path);
    assert.equal(resolve(target.location), null, `${target.location} must not redirect again`);
    ensureDist();
    assert.equal(existsSync(join(distDir, target.location, "index.html")), true, `${target.location} is not built`);
  }
  for (const path of ["/", "/docs/cli.md", "/docs/index.md", "/install.sh", "/install.ps1", "/llms.txt", "/llms-full.txt", "/og.png", "/robots.txt", "/sitemap-index.xml", "/_vercel/insights/view", "/about/", "/privacy/", "/compare/", "/aboutx", "/about/x", "/comparex"]) {
    assert.equal(resolve(path), null, `${path} must not redirect`);
  }
});

test("every_route_sends_the_security_headers", async () => {
  const config = JSON.parse(await read(join(siteRoot, "vercel.json")));
  const all = config.headers.find((entry) => entry.source === "/(.*)");
  assert.ok(all, "expected a catch-all headers entry");
  const headers = Object.fromEntries(all.headers.map(({ key, value }) => [key, value]));
  assert.equal(headers["X-Content-Type-Options"], "nosniff");
  assert.equal(headers["Referrer-Policy"], "strict-origin-when-cross-origin");
  assert.match(headers["Strict-Transport-Security"], /^max-age=\d+; includeSubDomains$/);
  const csp = Object.fromEntries(
    headers["Content-Security-Policy"].split(";").map((part) => {
      const [name, ...values] = part.trim().split(/\s+/);
      return [name, values];
    }),
  );
  assert.deepEqual(csp["frame-ancestors"], ["'none'"]);
  assert.deepEqual(csp["object-src"], ["'none'"]);
  assert.deepEqual(csp["base-uri"], ["'self'"]);
  // The board demo, docs search (WebAssembly), Vercel analytics, fonts, and the star count.
  assert.ok(csp["script-src"].includes("'self'") && csp["script-src"].includes("'wasm-unsafe-eval'"));
  assert.ok(!csp["script-src"].includes("'unsafe-inline'"), "inline scripts are allowed by hash only");
  // Every inline script the build emits, and nothing else, is allowed by its hash.
  ensureDist();
  const built = new Set();
  for (const file of await distFiles()) {
    if (!file.endsWith(".html")) continue;
    for (const [, attrs, body] of (await read(file)).matchAll(/<script([^>]*)>([\s\S]*?)<\/script>/g)) {
      if (/\bsrc=|application\/ld\+json/.test(attrs)) continue;
      built.add(`'sha256-${createHash("sha256").update(body).digest("base64")}'`);
    }
  }
  const allowed = new Set(csp["script-src"].filter((value) => value.startsWith("'sha256-")));
  assert.deepEqual(
    [...built].filter((hash) => !allowed.has(hash)),
    [],
    "add these inline-script hashes to script-src in vercel.json",
  );
  assert.deepEqual(
    [...allowed].filter((hash) => !built.has(hash)),
    [],
    "remove these stale hashes from script-src in vercel.json",
  );
  assert.ok(!csp["style-src"].includes("https://fonts.googleapis.com"));
  assert.deepEqual(csp["font-src"], ["'self'"]);
  assert.ok(csp["connect-src"].includes("https://api.github.com"));
  for (const rel of ["index.html", "docs/index.html"]) {
    const html = await read(join(distDir, rel));
    assert.doesNotMatch(html, /fonts\.googleapis\.com|fonts\.gstatic\.com/, `${rel} still references Google Fonts`);
    const preload = html.match(
      /<link\b(?=[^>]*\brel="preload")(?=[^>]*\bas="font")(?=[^>]*\btype="font\/woff2")(?=[^>]*\bcrossorigin\b)[^>]*\bhref="(\/_astro\/[^"]+\.woff2)"[^>]*>/,
    );
    assert.ok(preload, `${rel} must preload a local /_astro/*.woff2 font`);
    const fontPath = join(distDir, preload[1].slice(1));
    assert.equal(existsSync(fontPath), true, `missing preloaded font ${fontPath}`);
    const fontSize = statSync(fontPath).size;
    assert.ok(fontSize > 0 && fontSize < 12 * 1024, `${preload[1]} is ${fontSize} B (expected < 12 KB)`);
  }
});

test("outbound_herdr_and_rex_links_point_at_their_final_urls", async () => {
  ensureDist();
  const stale = ["https://herdr.dev/docs/", "https://www.superlogical.com/rex/"];
  for (const file of [...(await distFiles()), join(repoRoot, "README.md")]) {
    if (!/\.(html|md|txt)$/.test(file)) continue;
    const text = await read(file);
    for (const url of stale) assert.ok(!text.includes(url), `${file} links ${url}`);
  }
});

test("markdown_twin_formatter_omits_the_updated_line_when_no_date_is_known", () => {
  const rendered = formatTwin({
    title: "CLI",
    slug: "cli",
    sourcePath: "site/src/content/docs/docs/cli.md",
    updatedIso: null,
    body: "Body.\n",
  });
  assert.doesNotMatch(rendered, /updated/);
  assert.match(rendered, /- source: [^\n]+\n\nBody\.\n$/);
});

test("generated_pages_take_the_newest_date_across_skill_and_generators_other_pages_their_own", () => {
  // No git, as on Vercel: every date comes from a hand-written manifest, so each file in turn
  // can be the newest.
  const root = mkdtempSync(join(tmpdir(), "tsk-gen-dates-"));
  const siteDir = join(root, "site");
  const moduleUrl = new URL("../src/lib/agent-docs.mjs", import.meta.url).href;
  const sources = [SKILL_OF.agents, ...TOPICS, SKILL_OF.coordinator, ...GENERATORS];
  const old = "2026-01-01T00:00:00.000Z";
  const newest = "2026-06-01T00:00:00.000Z";
  const cliDate = "2026-02-01T00:00:00.000Z";
  try {
    for (const winner of [SKILL_OF.agents, ...TOPICS, ...GENERATORS]) {
      mkdirSync(join(siteDir, "src"), { recursive: true });
      const dates = { "site/src/content/docs/docs/cli.md": cliDate };
      for (const path of sources) dates[path] = path === winner ? newest : old;
      writeFileSync(join(siteDir, "src/docs-dates.json"), JSON.stringify(dates));
      const script = `
        const m = await import(${JSON.stringify(moduleUrl)});
        console.log(JSON.stringify({
          agents: m.twinSource("agents", "src/content/docs/docs/agents.md"),
          coordinator: m.twinSource("coordinator", "src/content/docs/docs/coordinator.md").updatedIso,
          cli: m.twinSource("cli", "src/content/docs/docs/cli.md"),
        }));`;
      const result = spawnSync(process.execPath, ["--input-type=module", "-e", script], {
        cwd: siteDir,
        encoding: "utf8",
        env: { ...process.env, GIT_DIR: join(tmpdir(), "tsk-no-such-git-dir") },
      });
      assert.equal(result.status, 0, result.stderr);
      const seen = JSON.parse(result.stdout);
      assert.equal(seen.agents.updatedIso, newest, `agents with ${winner} newest`);
      assert.equal(seen.agents.sourcePath, SKILL_OF.agents);
      // The coordinator skill is old here, so its page follows a newer generator, never the agents skill.
      const coordinator = GENERATORS.includes(winner) ? newest : old;
      assert.equal(seen.coordinator, coordinator, `coordinator with ${winner} newest`);
      assert.equal(seen.cli.updatedIso, cliDate, `cli with ${winner} newest`);
      assert.equal(seen.cli.sourcePath, "site/src/content/docs/docs/cli.md");
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("newest_commit_iso_across_ignores_undated_files_and_is_null_when_none_is_dated", () => {
  const dir = mkdtempSync(join(tmpdir(), "tsk-across-"));
  const orphan = join(dir, "orphan.md");
  writeFileSync(orphan, "hi\n");
  try {
    assert.equal(newestCommitIsoAcross([orphan]), null);
    const cli = join(docsDir, "cli.md");
    assert.equal(newestCommitIsoAcross([orphan, cli]), newestCommitIso(cli));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

function runDocsDates(args, env = {}) {
  return spawnSync(process.execPath, ["scripts/docs-dates.mjs", ...args], {
    cwd: siteRoot,
    encoding: "utf8",
    env: { ...process.env, ...env },
  });
}

test("docs_dates_script_records_git_dates_keeps_the_file_without_git_and_strict_refuses", () => {
  const datesPath = join(siteRoot, "src/docs-dates.json");
  // With full history it writes every docs source's last commit date.
  const full = runDocsDates(["--strict"]);
  assert.equal(full.status, 0, full.stderr);
  const dates = JSON.parse(readFileSync(datesPath, "utf8"));
  assert.equal(dates["site/src/content/docs/docs/cli.md"], newestCommitIso(join(docsDir, "cli.md")));
  assert.equal(dates["skills/tsk-cli/SKILL.md"], newestCommitIso(join(repoRoot, "skills/tsk-cli/SKILL.md")));
  assert.equal(dates["skills/tsk-coordinator/SKILL.md"], newestCommitIso(join(repoRoot, "skills/tsk-coordinator/SKILL.md")));
  for (const path of [...TOPICS, ...GENERATORS]) {
    assert.equal(dates[path], newestCommitIso(join(repoRoot, path)), path);
  }
  // The Vercel build has no .git: the prebuild keeps the file CI uploaded.
  const before = readFileSync(datesPath, "utf8");
  const noGit = { GIT_DIR: join(tmpdir(), "tsk-no-such-git-dir") };
  const kept = runDocsDates([], noGit);
  assert.equal(kept.status, 0, kept.stderr);
  assert.match(kept.stdout, /keeping the existing dates file/);
  assert.equal(readFileSync(datesPath, "utf8"), before);
  // The deploy step must not go on without dates.
  const strict = runDocsDates(["--strict"], noGit);
  assert.equal(strict.status, 1);
  assert.equal(readFileSync(datesPath, "utf8"), before);
});

test("vercel_deploy_records_docs_dates_from_full_history_before_deploying", async () => {
  const workflow = yaml.load(await read(join(repoRoot, ".github/workflows/vercel.yml")));
  const steps = workflow.jobs.deploy.steps;
  const checkout = steps.find((step) => String(step.uses).startsWith("actions/checkout@"));
  assert.equal(checkout?.with?.["fetch-depth"], 0, "the checkout needs full history");
  const record = steps.findIndex(
    (step) => step["working-directory"] === "site" && /node scripts\/docs-dates\.mjs --strict/.test(String(step.run)),
  );
  const deploy = steps.findIndex((step) => /vercel deploy/.test(String(step.run)));
  assert.ok(record >= 0, "missing the docs-dates --strict step");
  assert.ok(deploy > record, "docs dates must be recorded before vercel deploy");
  assert.ok(steps.indexOf(checkout) < record);
});

test("tech_article_leaves_date_modified_out_when_no_date_is_known", () => {
  const dated = techArticleJsonLd({ headline: "CLI", description: "d", dateModified: "2026-09-09T00:00:00.000Z" });
  assert.equal(dated.dateModified, "2026-09-09T00:00:00.000Z");
  for (const dateModified of [null, undefined]) {
    const article = techArticleJsonLd({ headline: "CLI", description: "d", dateModified });
    assert.equal("dateModified" in article, false);
    assert.equal(article["@type"], "TechArticle");
    assert.equal(article.author.name, "Saeed Marzban");
  }
});
