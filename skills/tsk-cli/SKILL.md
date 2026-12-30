---
name: tsk-cli
description: Work the user's tsk task board from the CLI. Add, list, start, block, review, and refine tasks; use for "tsk", "the board", "what's next", "what needs me".
version: 1.10.0
---

# tsk: the user's task board

Tasks have a status (`open` · `ready` · `started` · `blocked` · `review` · `done`) and live on the
**desk** or in a **project** (a Git repo). Never open the TUI. Address a task as
`T12`. Run `tsk help <command>` only for a flag not here. If
`tsk --version` fails, give the user https://gettsk.sh/docs/install.md and stop.

## Workflow

1. **Read.** `tsk list T12 --json --compact --include last-closed`: notes, steps with `short_id`,
   the open `block` or `review`, and on a relaunch `last_closed`.
2. **Start.** `tsk status T12 started --no-dispatch --json` (without `--no-dispatch` an assigned
   task launches its agent). `after-not-done`: it waits on a task; `--force` only if told.
3. **Work.** Tick steps when done: `tsk steps T12 check <short_id>... --json`.
4. **Hand back:** `tsk status T12 review --done "…" --check "…" [--next "…"] --json`, one short
   `--done` sentence, one `--check` per thing to verify, `--artifact <url|/abs/path>` per link
   or file. Never `done`: that is the user's. **Or block:**
   `tsk status T12 blocked --why "<question>" [--needs "…"] [--option "…"]... --json`.
   `--on T202` or `--on <agent>` waits elsewhere; `tsk edit T12 --on <who>` changes only that.
5. **Stop** and wait. `[tsk T12 unblocked] …` answers the block, `[tsk T12 reply] …` replies,
   `[tsk T12 sent back] …` means `started`: fix it, then review again.

`tsk reply T12 "…"` answers the open block or review (`--send` also sends it to the running
agent). `tsk checks T12 set 1=passed 2=failed` only on a review that is on you.
`tsk artifacts T12 add <url|/abs/path>` attaches a link or file.

## Rules

1. **Human status is the user's.** `done` only when they say so: it also starts ready tasks
   waiting on it.
2. **Read JSON, not presentation.** Always add `--json` to `tsk list`. Prefer `--compact`, or
   `--fields number,title,status,block.why`. Add `--json` to writes and read the receipt.
3. **Never blind-retry** `reply`, `dispatch`, `edit --append-notes`, `steps add|toggle|remove`.
4. **Projects.** `-p <project>`: a title or folder name; unknown or ambiguous names refuse. Only
   an existing absolute directory creates a project.
5. No `--state-dir` unless asked.
6. A value starting with `-` needs `=`: `--title="-x"`. Before `reply` or `steps` text, put `--`.
7. `--assignee`: a `config.toml` profile, `me`, or a person. `--base`: an existing branch.
   `--env`: a machine to run on. `--due`: `YYYY-MM-DD`. `tsk edit T205 --after T12` holds T205
   until T12 is done. It replaces the list: repeat `--after`.
8. Add steps only when the user asks. One call: `tsk add -t "…" --step "…" --after T12 --status ready`.
9. **Many tasks:** `cat plan.json | tsk add`, a JSON array:
   `[{"title":"…","notes":"…","ref":"a","status":"ready"},{"title":"…","after":["@a"]}]`, plus
   `assignee`, `base`, `project`, `thread`, `steps`, `due`. On exit 1, resend it whole.
   `tsk status|edit|archive T12 T205 …` is one save.

## Reading the board

Needs-you first. Add to `tsk list --json --compact`:

| The user asks | Add |
| --- | --- |
| what needs me / in motion | `--needs-you` / `--in-motion` |
| what's next, inbox | `--on-deck`, `--open` |
| how many | `--summary`, `--count` |
| elsewhere | `--all`, `--desk`, `-p <project>` |
| a thread, a person, words | `--thread X`, `--assignee <name>`, `-q <words>` |
| done, archived, deleted | `--done`, `--archived`, `--deleted` |

Many: `--format tsv` (no `--json`), `--limit`. Wait with these filters on
`tsk watch --once --json`, never a `list` loop.

## Exit codes

| Exit | Meaning | Do |
| --- | --- | --- |
| 0 | done, or already true | verify the `--json` receipt |
| 1 | refused; a plan saved its valid items | fix the cause, retry only what refused |
| 2 | usage error, nothing saved | fix the command; read its `hint:` |
| 3 | store error, write indeterminate | `tsk list --all --json`; redo what is missing |

A refusal starts with a code (`tsk status: unknown-task: …`): branch on it.

On a paired device `tsk` uses its Home's board. `home-only`, `role-refused`: skip it.
`1 change to be sent`: saved, never repeat it. `L-a3f2`: no number yet.
`no-answer`: read before retry. `home-unreachable`, `revoked`, a conflict: tell the user.

**Several Homes:** name one, `work:T12` or `--home work`. One per command;
only `list` and `sync` take `--all-homes`.
`home-required`, `unknown-home`, `ambiguous-home`: ask which. A wrong one hears of this repo.
`home-pinned`, `other-home`: tell the user.

## Dispatch and cleanup

Only when asked, merges too. Run `tsk guide dispatch` first. Never clean your own worktree.
`already-dispatched` can be a launch still under way: wait, reread it; `--again` only if
asked. `no_launch`, `not-approved`: tell the user. Never run `tsk approve`.

## Refine a task

Run `tsk guide refine` first. **Hard gate: propose, then write.** Show the new title and notes
and get a yes. `--notes` replaces the notes; `--append-notes` adds.
