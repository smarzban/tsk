---
name: verify-tsk
description: "Drive tsk (terminal task board TUI and CLI) the way a user does, through headless CLI commands and a real PTY board session. Use to prove a change to CLI task commands, board status verbs, block/review cards and pickers, command palette and help overlay, quick-add capture and completion, the task page, or desk and project tabs in the running app, and after changing any file a feature in its map covers."
---

# verify-tsk

`tsk` is a terminal task board with a headless CLI (`tsk add`, `tsk list`, `tsk status`, `tsk steps`) and a full-screen TUI board (`tsk`). This skill drives both surfaces against a freshly built binary in an isolated run directory.

It never touches `~/.tsk`, the user's real Herdr or Rex session, or any live remote machine.

## Which features to drive

Before driving the app, ask the feature map which recipes cover your diff:

```sh
.agents/skills/verify-tsk/scripts/features-for
```

- Drive every feature printed as `DRIVE <feature file>` by following that file's recipe.
- If a `NOT-MAPPED <feature>` line appears for behaviour your change altered, write its feature file and drive it; if it appears only because of a shared file, note it in your report.
- Treat any `UNMAPPED <path>` under `src/` or `crates/` as a feature that may need a map entry.

## Launch

Build the binary once from the repo root, set up the pinned PTY decoder environment (`.verify/env/`, containing `pyte==0.8.2` and `wcwidth==0.8.3`), and allocate one isolated run:

```sh
cargo build --release
.agents/skills/verify-tsk/scripts/control-tsk setup
.agents/skills/verify-tsk/scripts/control-tsk init
```

`init` prints JSON containing `run_id` and records run metadata at `.verify/<run-id>/run.json`. Pass `--run <run-id>` to every later command; shell variables may not persist across commands. Override the binary with `TSK_BIN=/path/to/tsk` when needed.

Each run creates a disposable scratch folder outside the repo with an empty `state/` directory, a `config/` directory with `walkthrough.json` dismissed, an empty non-git `cwd/` directory (so the board opens on `desk` rather than treating this checkout as the active project), and a scratch `verify-alpha` project directory (`project_dir`) for project-tab recipes. Between recipes, clear the store back to empty while keeping captured evidence:

```sh
.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>
```

For TUI recipes, start and stop the board PTY explicitly:

```sh
.agents/skills/verify-tsk/scripts/control-tsk board start --run <run-id>
.agents/skills/verify-tsk/scripts/control-tsk board quit --run <run-id>
```

The board is ready when `board start` returns exit `0` after seeing the rendered frame (`desk`, `NEEDS YOU`, `ON DECK`, or `no open tasks`). On an empty store, the first full board open seeds four starter notice tasks (`N1`–`N4`) on `desk` and selects Welcome (`N1`, `review`); when tasks were already seeded via the CLI beforehand, it also seeds `N5 What's new in tsk` above `N1` and selects `N5` first. `tsk list` never includes notice tasks.

## Doctor

Run before the first drive and whenever anything looks off:

```sh
.agents/skills/verify-tsk/scripts/control-tsk doctor --run <run-id>
```

Doctor is strictly read-only. It checks that the binary exists, `state_dir`/`config_dir`/`cwd`/`evidence_dir` are real non-symlink directories, `state_dir` does not resolve to `~/.tsk`, `walkthrough.json` is present, `pyte` is importable, and any recorded board process is alive. Exit `0` with `"ok": true` means safe to drive; exit `2` refuses.

## Drive

Read `.agents/skills/verify-tsk/features/README.md`, then open and follow the recipe in each mapped feature file. A feature is proven only by its own file's recipe.

CLI invocations run through `control-tsk cli` (which strips `HERDR_*`/`REX_*`/`TSK_*`/`PI_*`/`OMP_*`, isolates `HOME`, `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `HERDR_SOCKET_PATH`, `HERDR_CONFIG_PATH`, and `ZDOTDIR` inside the run's scratch directory, refuses any `--state-dir` outside this run's store, injects `--state-dir` for store verbs, and captures JSON evidence):

```sh
.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name add-task -- add -t "Verify title" --desk --json
.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name list-desk -- list --desk --json
.agents/skills/verify-tsk/scripts/control-tsk store --run <run-id> --name after-add
```

Board actions drive the PTY by named keys (`enter`, `shift-enter`, `esc`, `tab`, `backspace`, `space`, `up`, `down`, `left`, `right`, `ctrl-a`..`ctrl-z`, `shift-m`, single characters, or `'text:<string>'` quoted when it contains spaces) and stable screen text rather than coordinates:

```sh
.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> j
.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> ctrl-s
.agents/skills/verify-tsk/scripts/control-tsk board wait --run <run-id> "IN MOTION"
.agents/skills/verify-tsk/scripts/control-tsk board dump --run <run-id> --name after-start
```

## Evidence

All proof artifacts are written under `.verify/<run-id>/` at the repo root (gitignored) and never inside `.agents/skills/verify-tsk/`.

- Drive the real user path (CLI argv or board PTY keys), not internal setters or hand-edited `tsk.json`.
- Capture both the action and the resulting state, not only the last screen (`cli-*.json` records argv, cwd, stdout, stderr, and exit code; `board dump` writes both decoded `.txt` and raw `.ansi`).
- Confirm every mutation through a second, read-only view (`control-tsk cli -- list --json` or `control-tsk store`).
- Mock only where production already isolates an external system (Herdr/Rex host integration and live remote SSH/tailnet hosts are out of scope for local PTY recipes; note when live host smoke was not run).

## Cleanup

Tear down the run when finished (and after any failed attempt):

```sh
.agents/skills/verify-tsk/scripts/control-tsk cleanup --run <run-id>
```

Cleanup stops only the board and PTY proxy PIDs recorded for `<run-id>` (never kills by process name), deletes the temporary scratch directory and `.verify/<run-id>/run.json`, and preserves both `.verify/<run-id>/` evidence and `.verify/env/`.

## Keeping the map current

- A change that adds or alters a user-facing feature updates that feature's file in the same change, including its **Source** paths.
- A new proof recipe written for a task is added to the feature file, not left in the chat.
- For a full check of the map against the app, run the maintain pass of `verification-skill` if it is installed.

## Helpers

| Command | Purpose |
| --- | --- |
| `.agents/skills/verify-tsk/scripts/features-for [--all]` | List features touched by a diff, or validate the map (`--all`) |
| `.agents/skills/verify-tsk/scripts/control-tsk setup` | Create pinned `.verify/env/` with `pyte==0.8.2` |
| `.agents/skills/verify-tsk/scripts/control-tsk init [--run-id <id>]` | Allocate isolated scratch state and `.verify/<run-id>/` |
| `.agents/skills/verify-tsk/scripts/control-tsk doctor --run <id>` | Read-only check of binary, isolation, `pyte`, and board PID |
| `.agents/skills/verify-tsk/scripts/control-tsk cli --run <id> [--cwd <dir>] [--name <label>] -- <args>` | Run `tsk` CLI and record JSON evidence |
| `.agents/skills/verify-tsk/scripts/control-tsk board start\|keys\|wait\|dump\|quit --run <id>` | Drive the live TUI board in a PTY and capture screens |
| `.agents/skills/verify-tsk/scripts/control-tsk store --run <id> [--name <label>]` | Read `$state_dir/tsk.json` directly |
| `.agents/skills/verify-tsk/scripts/control-tsk reset --run <id>` | Stop board and reset store to empty while keeping evidence |
| `.agents/skills/verify-tsk/scripts/control-tsk cleanup --run <id>` | Stop recorded processes and remove scratch; keep evidence |
