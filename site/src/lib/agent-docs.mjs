// Shared helpers for docs markdown twins. Keep this free of astro: imports so
// site tests can load it with node --test.

import { spawnSync } from "node:child_process";
import { statSync } from "node:fs";
import { basename, dirname, resolve } from "node:path";

export const SITE = "https://gettsk.sh";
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
// `lead` comes before the skill body and `tail`, when set, after it.
export const SKILL_PAGES = {
  agents: {
    skillPath: AGENTS_SKILL_REPO_PATH,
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

export function newestCommitIso(filePath) {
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
  return statSync(absolute).mtime.toISOString();
}

export function serializeJsonLd(value) {
  return JSON.stringify(value).replace(/</g, "\\u003c");
}

export function twinSource(slug, filePath) {
  const skillPage = SKILL_PAGES[slug];
  if (skillPage) {
    return {
      sourcePath: skillPage.skillPath,
      updatedIso: newestCommitIso(resolve(process.cwd(), "..", skillPage.skillPath)),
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
    `- updated: ${updatedIso}`,
    "",
    trimmed,
    "",
  ].join("\n");
}
