// Shared helpers for docs markdown twins. Keep this free of astro: imports so
// site tests can load it with node --test.

import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { basename, dirname, relative, resolve } from "node:path";

// Builds, tests, and scripts all run from site/. Astro bundles this module, so
// import.meta.url would not point back at the repo.
const REPO_ROOT = resolve(process.cwd(), "..");
// Written by scripts/docs-dates.mjs where full git history exists (CI before deploy),
// because the Vercel build has no .git and a shallow clone dates every file to HEAD.
export const DOCS_DATES_PATH = resolve(REPO_ROOT, "site/src/docs-dates.json");

export const SITE = "https://www.gettsk.sh";
export const OG_IMAGE = `${SITE}/og.png`;
export const AUTHOR = {
  "@type": "Person",
  name: "Saeed Marzban",
  url: "https://github.com/smarzban",
  sameAs: ["https://github.com/smarzban", "https://x.com/smarzban"],
};
export const DEFINITION_SENTENCE =
  "tsk is a terminal task board for you and your agents: one shared queue, a TUI for you, a CLI for them.";
export const SIDEBAR_SLUGS = [
  "index",
  "install",
  "board",
  "dispatch",
  "keys",
  "capture",
  "task-page",
  "steps",
  "environments",
  "agents",
  "coordinator",
  "cli",
  "storage",
];
export const SOURCE_REPO_BASE = "https://github.com/smarzban/tsk/blob/main";
export const AGENTS_SKILL_REPO_PATH = "skills/tsk-cli/SKILL.md";
export const COORDINATOR_SKILL_REPO_PATH = "skills/tsk-coordinator/SKILL.md";

// Answers to the questions agents and search engines ask about tsk, on /docs/agents/.
const AGENTS_QUESTIONS = [
  "## How do I share a to-do list with Claude Code or Codex between sessions?",
  "",
  "`tsk setup claude` and `tsk setup codex` install the tsk skill. Both agents then read and write one task board through the `tsk` CLI. Tasks live in a store on disk, not in a session. A new session runs `tsk list T12 --json` and gets the task in full: notes, steps, and who did what.",
  "",
  "## How do I track coding agents' work across projects?",
  "",
  "The desk view of the board gathers blocked, review, and started tasks from every live project. NEEDS YOU lists what waits on the user, and IN MOTION holds started work. A started task with a live dispatch shows `◉`. From the CLI, `tsk list --all --group project --json` lists live tasks in every project, grouped by project.",
].join("\n");

// Docs pages generated from a skill (scripts/sync-agents-page.mjs), keyed by slug.
// `title` is the H1 and sidebar label; `headTitle` is the browser and og:title.
// `lead` comes before the skill body and `tail`, when set, after it. `topicPaths` are the
// `tsk guide` topics whose whole text replaces the short section the skill keeps of each.
export const SKILL_PAGES = {
  agents: {
    skillPath: AGENTS_SKILL_REPO_PATH,
    topicPaths: ["skills/tsk-cli/topics/dispatch.md", "skills/tsk-cli/topics/refine.md"],
    title: "tsk for agents",
    headTitle: "tsk for agents: a shared task list for Claude Code and Codex",
    description:
      "The workflow tsk guide prints for coding agents, from reading a task and ticking steps to handing it back for review or blocking with a question.",
    lead: DEFINITION_SENTENCE,
    tail: AGENTS_QUESTIONS,
  },
  coordinator: {
    skillPath: COORDINATOR_SKILL_REPO_PATH,
    title: "Coordinator skill",
    headTitle: "tsk coordinator skill: one agent runs your builder agents",
    description:
      "The tsk-coordinator skill, installed by tsk setup, lets one agent run builder agents for you through planning, review gates, live tests, and reports.",
    lead: "This skill turns your agent into a coordinator of builder agents. `tsk setup` installs it beside the tsk skill, which supplies the board commands.",
  },
};

// Frontmatter lines that set the page's <title> and og:title apart from its H1.
export function headTitleFrontmatter(headTitle) {
  const value = JSON.stringify(headTitle);
  return [
    "head:",
    "  - tag: title",
    `    content: ${value}`,
    "  - tag: meta",
    "    attrs:",
    "      property: og:title",
    `      content: ${value}`,
  ];
}

export function slugFromDocsId(id) {
  const value = String(id);
  if (value === "docs" || value === "docs/index" || value === "index") return "index";
  const rest = value.replace(/^docs\//, "");
  return rest === "" ? "index" : rest;
}

export function htmlUrlForSlug(slug) {
  return slug === "index" ? `${SITE}/docs/` : `${SITE}/docs/${slug}/`;
}

export function twinUrlForSlug(slug) {
  return `${SITE}/docs/${slug}.md`;
}

export function sourceFileName(filePath) {
  const normalized = String(filePath).replaceAll("\\", "/");
  const parts = normalized.split("/");
  return parts[parts.length - 1];
}

export function stripFrontmatter(source) {
  const match = String(source).match(/^---\r?\n[\s\S]*?\r?\n---\r?\n?/);
  if (!match) return String(source);
  return String(source).slice(match[0].length).replace(/^\r?\n/, "");
}

// A skill body with each topic's whole text in place of the section under the same heading.
export function withTopics(body, topics) {
  return topics.reduce((text, topic) => {
    const heading = topic.slice(0, topic.indexOf("\n") + 1);
    const start = text.indexOf(`\n${heading}`) + 1;
    if (!heading.startsWith("## ") || start === 0) {
      throw new Error(`the skill has no section ${JSON.stringify(heading)}`);
    }
    const next = text.indexOf("\n## ", start + heading.length);
    const rest = next === -1 ? "" : `\n${text.slice(next)}`;
    return `${text.slice(0, start)}${topic.trimEnd()}${rest}`;
  }, body);
}

function repoPath(filePath) {
  return relative(REPO_ROOT, resolve(process.cwd(), filePath)).replaceAll("\\", "/");
}

let fullHistory;
// True only when git can see the whole history: a shallow or missing clone cannot date a file.
export function hasFullGitHistory() {
  if (fullHistory === undefined) {
    const result = spawnSync("git", ["rev-parse", "--is-shallow-repository"], {
      cwd: REPO_ROOT,
      encoding: "utf-8",
    });
    fullHistory = !result.error && result.status === 0 && String(result.stdout).trim() === "false";
  }
  return fullHistory;
}

// The last commit that touched the file, or null when git has no history for it.
export function gitCommitIso(filePath) {
  const absolute = resolve(process.cwd(), filePath);
  const result = spawnSync(
    "git",
    ["log", "--format=%ct", "--max-count=1", "--", basename(absolute)],
    { cwd: dirname(absolute), encoding: "utf-8" },
  );
  const timestamp = Number(String(result.stdout || "").trim());
  if (!result.error && Number.isFinite(timestamp) && timestamp > 0) {
    return new Date(timestamp * 1000).toISOString();
  }
  return null;
}

let manifest;
function docsDates() {
  if (manifest === undefined) {
    try {
      manifest = JSON.parse(readFileSync(DOCS_DATES_PATH, "utf8"));
    } catch {
      manifest = {};
    }
  }
  return manifest;
}

// When the file's content last changed: git with full history, else the dates manifest,
// else null. Never the file's mtime, which is the checkout or upload time.
export function newestCommitIso(filePath) {
  if (hasFullGitHistory()) {
    const iso = gitCommitIso(filePath);
    if (iso) return iso;
  }
  return docsDates()[repoPath(filePath)] ?? null;
}

// A docs page's TechArticle. With no known date it leaves dateModified out rather than guess.
export function techArticleJsonLd({ headline, description, dateModified }) {
  return {
    "@context": "https://schema.org",
    "@type": "TechArticle",
    headline,
    description,
    ...(dateModified ? { dateModified } : {}),
    author: AUTHOR,
    image: OG_IMAGE,
    isPartOf: { "@type": "WebSite", url: `${SITE}/` },
  };
}

export function serializeJsonLd(value) {
  return JSON.stringify(value).replace(/</g, "\\u003c");
}

// The files that turn a skill into its docs page: their copy (lead, tail, descriptions)
// is page content too, so a change to them changes the page.
export const SKILL_PAGE_GENERATOR_PATHS = [
  "site/src/lib/agent-docs.mjs",
  "site/scripts/sync-agents-page.mjs",
];

// The newest of the files' last commits, or null when none has a date.
export function newestCommitIsoAcross(filePaths) {
  const dates = filePaths.map((filePath) => newestCommitIso(filePath)).filter(Boolean);
  return dates.length ? dates.reduce((a, b) => (Date.parse(b) > Date.parse(a) ? b : a)) : null;
}

// The skill a page is generated from, with the topics it prints whole.
export function skillPageSources(page) {
  return [page.skillPath, ...(page.topicPaths ?? [])];
}

// Repo-relative paths of every file a docs page is dated from, for scripts/docs-dates.mjs:
// each authored page's markdown, each skill and its topics, and the skill pages' generators.
export function docsSourcePaths(docsFileNames) {
  return [
    ...docsFileNames
      .filter((name) => !SKILL_PAGES[name.replace(/\.(md|mdx)$/, "")])
      .map((name) => `site/src/content/docs/docs/${name}`),
    ...Object.values(SKILL_PAGES).flatMap(skillPageSources),
    ...SKILL_PAGE_GENERATOR_PATHS,
  ];
}

export function twinSource(slug, filePath) {
  const skillPage = SKILL_PAGES[slug];
  if (skillPage) {
    return {
      sourcePath: skillPage.skillPath,
      updatedIso: newestCommitIsoAcross(
        [...skillPageSources(skillPage), ...SKILL_PAGE_GENERATOR_PATHS].map((path) =>
          resolve(REPO_ROOT, path),
        ),
      ),
    };
  }
  return {
    sourcePath: `site/src/content/docs/docs/${sourceFileName(filePath)}`,
    updatedIso: newestCommitIso(filePath),
  };
}

export function formatTwin({ title, slug, sourcePath, updatedIso, body }) {
  const trimmed = String(body).replace(/^\uFEFF/, "").replace(/\s+$/, "");
  return [
    `# ${title}`,
    "",
    `- html: ${htmlUrlForSlug(slug)}`,
    `- source: ${SOURCE_REPO_BASE}/${sourcePath}`,
    ...(updatedIso ? [`- updated: ${updatedIso}`] : []),
    "",
    trimmed,
    "",
  ].join("\n");
}
