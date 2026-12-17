#!/usr/bin/env node
// Record the last commit date of each file a docs page is dated from (its markdown, or a
// skill and the skill pages' generators) in src/docs-dates.json (gitignored).
// Needs full git history: CI runs it after a full checkout, before `vercel deploy`
// uploads the tree without .git. Elsewhere it keeps the file it finds.

import { readdirSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import {
  DOCS_DATES_PATH,
  docsSourcePaths,
  gitCommitIso,
  hasFullGitHistory,
} from "../src/lib/agent-docs.mjs";

const repoRoot = join(process.cwd(), "..");
const strict = process.argv.includes("--strict");

if (!hasFullGitHistory()) {
  const message = "docs-dates: no full git history; keeping the existing dates file";
  if (strict) {
    console.error(message);
    process.exit(1);
  }
  console.log(message);
  process.exit(0);
}

const docsNames = readdirSync(join(process.cwd(), "src/content/docs/docs")).filter((name) =>
  /\.(md|mdx)$/.test(name),
);
const dates = {};
const missing = [];
for (const path of docsSourcePaths(docsNames)) {
  const iso = gitCommitIso(join(repoRoot, path));
  if (iso) dates[path] = iso;
  else missing.push(path);
}
if (strict && missing.length) {
  console.error(`docs-dates: no commit for ${missing.join(", ")}`);
  process.exit(1);
}
writeFileSync(`${DOCS_DATES_PATH}.tmp`, `${JSON.stringify(dates, null, 2)}\n`);
renameSync(`${DOCS_DATES_PATH}.tmp`, DOCS_DATES_PATH);
console.log(`docs-dates: ${Object.keys(dates).length} dates written`);
