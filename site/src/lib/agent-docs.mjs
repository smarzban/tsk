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
  "agents",
  "coordinator",
  "cli",
  "storage",
];
export const SOURCE_REPO_BASE = "https://github.com/smarzban/tsk/blob/main";
export const AGENTS_SKILL_REPO_PATH = "skills/tsk-cli/SKILL.md";
export const COORDINATOR_SKILL_REPO_PATH = "skills/tsk-coordinator/SKILL.md";

// Docs pages generated from a skill (scripts/sync-agents-page.mjs), keyed by slug.
export const SKILL_PAGES = {
  agents: {
    skillPath: AGENTS_SKILL_REPO_PATH,
    title: "tsk for agents",
    description:
      "The agent workflow printed by tsk guide, including what to do if tsk is not installed.",
    lead: DEFINITION_SENTENCE,
  },
  coordinator: {
    skillPath: COORDINATOR_SKILL_REPO_PATH,
    title: "Coordinator skill",
    description:
      "How an agent runs builder agents, review, and live tests for you, with the tsk-coordinator skill that tsk setup installs.",
    lead: "This skill turns your agent into a coordinator of builder agents. `tsk setup` installs it beside the tsk skill, which supplies the board commands.",
  },
};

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

// Repo-relative paths of every docs source, for scripts/docs-dates.mjs.
export function docsSourcePaths(docsFileNames) {
  return [
    ...docsFileNames
      .filter((name) => !SKILL_PAGES[name.replace(/\.(md|mdx)$/, "")])
      .map((name) => `site/src/content/docs/docs/${name}`),
    ...Object.values(SKILL_PAGES).map((page) => page.skillPath),
  ];
}

export function twinSource(slug, filePath) {
  const skillPage = SKILL_PAGES[slug];
  if (skillPage) {
    return {
      sourcePath: skillPage.skillPath,
      updatedIso: newestCommitIso(resolve(REPO_ROOT, skillPage.skillPath)),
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
