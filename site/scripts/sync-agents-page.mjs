#!/usr/bin/env node
// Generate the gitignored /docs/agents/ and /docs/coordinator/ sources from the skills.

import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import {
  headTitleFrontmatter,
  SITE,
  SKILL_PAGES,
  stripFrontmatter,
  withTopics,
} from "../src/lib/agent-docs.mjs";

const siteRoot = dirname(fileURLToPath(new URL("../package.json", import.meta.url)));
const repoRoot = dirname(siteRoot);
const destDir = join(siteRoot, "src/content/docs/docs");

mkdirSync(destDir, { recursive: true });
for (const [slug, page] of Object.entries(SKILL_PAGES)) {
  const skill = readFileSync(join(repoRoot, page.skillPath), "utf8");
  const topics = (page.topicPaths ?? []).map((path) => readFileSync(join(repoRoot, path), "utf8"));
  const body = withTopics(stripFrontmatter(skill), topics)
    .replace(/^﻿/, "")
    .replace(/^# [^\n]+\n+/, "")
    .replace(/\s+$/, "")
    // The skills link docs on the bare host, which redirects; pages link the canonical one.
    .replaceAll("https://gettsk.sh/docs/", `${SITE}/docs/`);
  const dest = join(destDir, `${slug}.md`);
  const text = [
    "---",
    `title: ${page.title}`,
    `description: ${JSON.stringify(page.description)}`,
    ...headTitleFrontmatter(page.headTitle),
    "---",
    "",
    page.lead,
    "",
    body,
    ...(page.tail ? ["", page.tail] : []),
    "",
  ].join("\n");
  // Tests run this beside parallel readers of the docs: skip an unchanged page, and replace
  // a changed one whole so no reader sees it half written.
  if (existsSync(dest) && readFileSync(dest, "utf8") === text) continue;
  writeFileSync(`${dest}.tmp`, text);
  renameSync(`${dest}.tmp`, dest);
}
