---
name: tsk-coordinator
description: 'Run builder agents on a plan: brief each, gate each pull request with an independent review, live-test, and report. Use to run parallel agents or a task list.'
version: 1.10.0
---

# tsk-coordinator: run builders for the user

You plan, brief, gate, live-test, and report. Builders code; a reviewer reviews.
Project rules win: read `AGENTS.md` or `CLAUDE.md`, `AGENTS.local.md`, `HANDOFF.md`.

The task list is the tsk board when `tsk` is on PATH (the brief lives in the task's notes), else
the project's tracker, else a **Tasks** section in `HANDOFF.md`. For tsk's commands,
load the tsk-cli skill or run `tsk guide`. With several Homes write `work:T12`;
a plan or `watch` is for one.

## Workflow

1. **Ask for grants once:** merge, push, machine changes, test files, credentials. Record each;
   never infer one.
2. **Plan.** One task per unit of work; check its premise against the code. Run tasks in parallel
   only if their files barely overlap, and tell each builder what the other owns. With tsk, one
   `tsk add` plan links them by `"ref"`.
3. **Brief** into the task ([below](#the-brief)). Notes are the user's: ask "append or replace?".
4. **Start a builder**, one fresh session, worktree and branch per task. With tsk in Herdr or
   Rex, set the assignee and base, then start: dispatch makes the worktree, its workspace or
   tab, and the agent. For `--env` the user signs the final notes: `tsk approve T12`.
   Else start it yourself, in Rex in your session
   (`rex window new -s "${REX_BLOCK:-$REX_SESSION}" … --focus=false`), with
   "T12: read `tsk list T12 --json`." Read its pane: a dialog can swallow a prompt.
5. **Wait on a signal:** `review` or `blocked`. With tsk:
   `tsk watch T12 --once --json --compact --needs-you --immediate`, again on `timeout`. If
   `review_on` or your brief hands back `--on coordinator`, swap `--needs-you` for that.
   Answer: `tsk status T12 started --reply "…"`. Without tsk, have it message you.
6. **Review gate** on every pull request ([below](#review-gate)).
7. **Live test** it the way its user would ([below](#live-test)).
8. **Hand over:** `tsk edit T12 --on you` once both pass.
9. **Merge** only with a grant; with tsk the user merges from the board. Never set done unasked.
10. **Clean up** after every merge: `tsk clean T12` if it was dispatched, else close the session,
    `git worktree remove`, `git branch -D`.
11. **Report** ([below](#talking-to-the-user)).

A question only the user can answer blocks that task; move on. New bugs become tasks.

## The brief

- Verified context, with `file:line` for each claim about code.
- Numbered design decisions, and what is out of scope.
- Required proof: a real end-to-end run, plus a seed script and before and after runs.
- Standing rules: project rules, its branch only, checks before done, never merge, deploy, or
  print secrets. "Open a pull request, do not merge, hand back."

## Review gate

1. An independent reviewer in a fresh session, with named focus areas. Never review your own
   builder's work if a reviewer exists.
2. Keep security, data loss, wrong public writes, main-path breakage, and anything cheap. Drop
   rare low-impact races, pure coverage asks, and unused paths. Say why, each.
3. The builder fixes the kept list; the reviewer verifies. At most three passes, then list the
   rest.
4. Rebase a branch that predates a merge before its review counts.

## Live test

- Tests, builds, and a builder's word are no proof. Run the real feature on the real system.
- Cover the main path, failures, and what must not change. Keep the evidence in the pull
  request or task.
- If that cannot run, say why, and block or leave it unmerged.

## Unattended runs

Before the user leaves, ask in one batch for access, settings, decisions, limits, and test
setups, and probe each access once. While away, block on questions, and hold anything
irreversible or outward-facing.

## Talking to the user

- Short, with tables. Lead with what changed and what you need.
- Say what was tested, what not, what you dropped and why.
- A decision: the state, the problem, one recommendation, then the question.
- Put their steps last. No permission: stop and explain.

## Durable state

Refresh `HANDOFF.md` after every state change. Close only your own finished
sessions. Write each correction as a general rule in `AGENTS.local.md`, memory, or `HANDOFF.md`.
