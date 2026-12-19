---
name: tsk-cli
description: Work the user's tsk task board from the CLI. Add, list, start, block, review, and refine tasks; use for "tsk", "the board", "what's next", "what needs me".
version: 1.9.0
---

# tsk: the user's task board

Tasks have a status (`open` · `ready` · `started` · `blocked` · `review` · `done`) and live on the
**desk** or in a **project** (a Git repo). Never open the TUI: use the CLI. Address a task as
`T12`. Run `tsk help <command>` before a first use. If `tsk --version` fails, give the
user https://gettsk.sh/docs/install.md and stop.

## Workflow

1. **Read.** `tsk list T12 --json --compact --include last-closed`: notes, steps with `short_id`,
   the open `block` or `review`, and on a relaunch `last_closed`.
2. **Start.** `tsk status T12 started --no-dispatch --json` (without `--no-dispatch` an assigned
   task launches its agent). `after-not-done`: it waits on a task; `--force` only if told.
3. **Work.** Tick steps when done: `tsk steps T12 check <short_id>... --json`.
4. **Hand back:** `tsk status T12 review --done "…" --check "…" [--next "…"] --json`, one short
   `--done` sentence, one `--check` per thing to verify. **Or block:**
   `tsk status T12 blocked --why "<question>" [--needs "…"] [--option "…"]... --json`.
   `--on T202` or `--on <agent>` waits elsewhere; `tsk edit T12 --on <who>` changes only that.
5. **Stop** and wait. `[tsk T12 unblocked] …` answers the block, `[tsk T12 reply] …` is a reply,
   `[tsk T12 sent back] …` means `started` again: fix it, then review again.

`tsk reply T12 "…"` answers the open block or review (`--send` also sends it to the running
agent). `tsk checks T12 set 1=passed 2=failed` only on a review that is on you.

## Rules

1. **Human status is the user's.** Set `review` when done, `done` only when the user says so.
2. **Read JSON, not presentation.** Always add `--json` to `tsk list`. Prefer `--compact`, or
   `--fields number,title,status`. Add `--json` to writes and read the receipt.
3. **Never blind-retry** `reply`, `dispatch`, `edit --append-notes`, `steps add|toggle|remove`.
4. **Projects.** `-p <project>`: a title or folder name; unknown or ambiguous names refuse. Only
   an existing absolute directory creates a project. `--desk` is the desk.
5. Never pass `--state-dir` unless asked. Ignore `N1`… notice rows.
6. A value starting with `-` needs `=`: `--title="-x"`. Before `reply` or `steps` text, put `--`.
7. `--assignee`: a `config.toml` profile, `me`, or a person. `--base`: an existing branch.
   `--due`: `YYYY-MM-DD`. `tsk edit T205 --after T12` holds T205 until T12 is done.
8. Add steps only when the user asks. One call: `tsk add -t "…" --step "…" --after T12 --status ready`.
9. **Many tasks:** `cat plan.json | tsk add`, items linked by `"ref"` and `"after": ["@ref"]`; on
   exit 1, resend it whole (saved ones come back `existing`). `tsk status|edit|archive T12 T205 …`
   is one save.

## Reading the board

Show what needs the user first, then in motion, then on deck. Add to `tsk list --json --compact`:

| The user asks | Add |
| --- | --- |
| what needs me / in motion | `--needs-you` / `--in-motion` |
| what's next, inbox | `--on-deck`, `--open` |
| how many | `--summary`, `--count` |
| elsewhere | `--all`, `--desk`, `-p <project>` |
| a thread, a person, words | `--thread X`, `--assignee <name>`, `-q <words>` |
| done, archived, deleted | `--done`, `--archived`, `--deleted` |

Many rows: `--format tsv` (no `--json`), `--limit`, `--offset`.

## Exit codes

| Exit | Meaning | Do |
| --- | --- | --- |
| 0 | done, or already true | verify from the write's `--json` receipt |
| 1 | refused; a plan saved its valid items | fix the cause; resend a plan whole |
| 2 | usage error, nothing saved | fix the command; read its `hint:` |
| 3 | store error, write indeterminate | `tsk list --all --json`; redo what is missing |

A refusal starts with a stable code (`tsk status: unknown-task: …`): branch on the code.

## Dispatch and cleanup

Only when the user asks. `tsk dispatch T12 --json` launches the assignee's agent in a new
worktree.

- `already-dispatched`, `agent-gone`: `--again` relaunches, only if asked.
- `other-host`, `no-host`, `host-failed`, or `no_launch` in a receipt: tell the user; no retry.
- After merge: `tsk clean T12`, or `tsk status T12 done --clean`; never the worktree you run in.
  Merge only when asked: `tsk status T12 done --merge`.

## Refine a task

To refine, discuss, or rewrite a task. Shape it; do not build.

**Hard gate: propose, then write.** Show the new title and notes, and get a yes before writing.
`--notes` replaces the notes; `--append-notes` adds.

1. Read the task (`tsk list T12 --json`) and its neighbours.
2. Check it against the code; do not ask what the code answers.
3. Offer two or three approaches, your pick first.
4. Ask one multiple-choice question at a time.
5. Propose the rewrite and the exact commands; wait.
6. On a yes: `tsk edit T12 --title "…" --notes "…"` or `tsk add -t "…" -n "…"`. Keep the status.

Title: the outcome, verb first, under 60 characters. Notes: `Ask:` (the user's words), then
`Settled`, `Rules / edge cases`, `Shape`, `Open`; skip empty ones.
