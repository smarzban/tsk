# tsk verification map

This directory is the maintained map of user-facing `tsk` behaviour and how to prove it against the running binary.

## Baseline
- Build `target/release/tsk` (`cargo build --release`) and ensure `.verify/env/` exists (`.agents/skills/verify-tsk/scripts/control-tsk setup`).
- Allocate one isolated run with `.agents/skills/verify-tsk/scripts/control-tsk init` and pass `--run <run-id>` to every command.
- Run `.agents/skills/verify-tsk/scripts/control-tsk doctor --run <run-id>` and require exit `0` with `"ok": true`, `"pyte_available": true`, and a non-home `state_dir`.
- Reset the store between recipes with `.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>` so every recipe starts from an empty `state/` directory.
- Never drive an instance that this run did not start, and never touch `~/.tsk`.

## Conventions
- Start every recipe from the baseline unless its preconditions say otherwise.
- Treat every command as literal. Quote `'text:<string>'` whenever the string contains spaces.
- Prefer stable CLI flags (`--desk`, `--json`, `--status`) and board text (`NEEDS YOU`, `IN MOTION`, `ON DECK`, `add to desk`) over coordinates.
- On an empty store, the first full board open seeds four starter notice tasks (`N1`–`N4`) on `desk` and selects Welcome (`N1`, `review`). `tsk list` never includes notices. Always confirm `▸` sits on the target row before sending a mutating key.
- Return to the baseline with `control-tsk reset --run <run-id>` between recipes, and run `control-tsk cleanup --run <run-id>` at the end. Leave captured evidence under `.verify/<run-id>/`.

## Proof
- CLI proof captures argv, cwd, stdout, stderr, and exit code in `.verify/<run-id>/cli-*.json`, plus a second read (`list --json` or `control-tsk store`).
- TUI proof captures before/after decoded screens and raw ANSI (`board dump`) under `.verify/<run-id>/`, plus a second read via `control-tsk cli -- list --json` or `control-tsk store` whenever a task changes.
- Report any unreachable path (such as live Herdr or Rex panes when `HERDR_ENV` is unset) with the command tried and the missing precondition. Never report a skipped path as verified through another entry point.

## Features
| Feature | Covers | Automated |
|---|---|---|
| [CLI add and list](cli-add-list.md) | `tsk add`, `tsk list`, `tsk status`, `tsk steps`, `--json`, persistence | partly |
| [Board status verbs](board-status-verbs.md) | board navigation, `ctrl+s` start, `ctrl+d` done, `d` done drawer, `ctrl+u` undo | partly |
| [Quick add](quick-add.md) | `+` quick-add line, inline `!` token completion, save, cancel | partly |
| [Task page](task-page.md) | `Enter` open page, read notes, `Tab`+`Enter` step toggle, `Esc` close | partly |
| [Desk and projects tabs](desk-projects-tabs.md) | `1`/`2`/`3` tabs, opening a project from the index, `/` search | partly |

## Not mapped yet
- Board blocks, review cards, artifacts, due dates, dependencies, and pickers (`crates/tsk-domain/src/domain/after.rs`, `crates/tsk-domain/src/domain/artifact.rs`, `crates/tsk-domain/src/domain/block.rs`, `crates/tsk-domain/src/domain/due.rs`, `crates/tsk-tui-ui/src/ui/board/apply/cards.rs`, `crates/tsk-tui-ui/src/ui/board/block.rs`, `crates/tsk-tui-ui/src/ui/board/draw/cards_vm.rs`, `crates/tsk-tui-ui/src/ui/board/model/cards.rs`, `crates/tsk-tui-ui/src/ui/board/model/task_pickers.rs`, `crates/tsk-tui-ui/src/ui/board/typed_card.rs`, `crates/tsk-tui-ui/src/ui/render/overlays/`, `src/open.rs`)
- Board command palette, help overlay, mouse clicks, and text selection (`crates/tsk-tui-ui/src/ui/board/commands.rs`, `crates/tsk-tui-ui/src/ui/board/model/gesture.rs`, `crates/tsk-tui-ui/src/ui/input/help_catalog.rs`, `crates/tsk-tui-ui/src/ui/mouse.rs`, `crates/tsk-tui-ui/src/ui/selection.rs`, `crates/tsk-tui-ui/src/ui/text_select.rs`, `src/app/routing/mouse.rs`, `src/app/selection_drag.rs`)
- CLI edit, archive, trash, artifacts, checks, clean, reply, watch, guide, and help (`crates/tsk-cli/src/cli/archive.rs`, `crates/tsk-cli/src/cli/artifacts.rs`, `crates/tsk-cli/src/cli/checks.rs`, `crates/tsk-cli/src/cli/clean.rs`, `crates/tsk-cli/src/cli/edit.rs`, `crates/tsk-cli/src/cli/guide.rs`, `crates/tsk-cli/src/cli/presenter/help.rs`, `crates/tsk-cli/src/cli/presenter/help_board.rs`, `crates/tsk-cli/src/cli/presenter/help_tasks.rs`, `crates/tsk-cli/src/cli/presenter/project.rs`, `crates/tsk-cli/src/cli/reply.rs`, `crates/tsk-cli/src/cli/trash.rs`, `crates/tsk-cli/src/cli/watch.rs`)
- Agent dispatch, going to an agent, worktree cleanup, and base branch resolution (`crates/tsk-cli/src/cli/dispatch.rs`, `crates/tsk-cli/src/cli/focus.rs`, `crates/tsk-dispatch/src/`, `crates/tsk-store/src/agents.rs`, `crates/tsk-store/src/delivery.rs`, `crates/tsk-store/src/process.rs`, `crates/tsk-store/src/process/`, `crates/tsk-store/src/repository.rs`, `crates/tsk-store/src/worker_hub.rs`, `crates/tsk-tui-ui/src/ui/board/cleanup_card.rs`, `crates/tsk-tui-ui/src/ui/board/dispatch_card.rs`, `crates/tsk-tui-ui/src/ui/board/launch_card.rs`, `crates/tsk-tui-ui/src/ui/board/model/runs.rs`, `src/app/cleanup/`, `src/app/dispatch_flow/`)
- Paired devices, multi-Home boards, offline sync, and remote runners (`crates/tsk-cli/src/cli/approve.rs`, `crates/tsk-cli/src/cli/home/`, `crates/tsk-cli/src/cli/join.rs`, `crates/tsk-cli/src/cli/presenter/approve.rs`, `crates/tsk-cli/src/cli/presenter/home.rs`, `crates/tsk-cli/src/cli/presenter/runner.rs`, `crates/tsk-cli/src/cli/presenter/serve.rs`, `crates/tsk-cli/src/cli/presenter/sync.rs`, `crates/tsk-cli/src/cli/runner.rs`, `crates/tsk-cli/src/cli/serve/`, `crates/tsk-cli/src/cli/status/at_home.rs`, `crates/tsk-domain/src/device.rs`, `crates/tsk-domain/src/domain/approval.rs`, `crates/tsk-domain/src/domain/env.rs`, `crates/tsk-domain/src/domain/handle.rs`, `crates/tsk-domain/src/placement.rs`, `crates/tsk-domain/src/queue/all.rs`, `crates/tsk-store/src/devices.rs`, `crates/tsk-store/src/homes.rs`, `crates/tsk-store/src/runner.rs`, `crates/tsk-store/src/signing.rs`, `crates/tsk-store/src/spool.rs`, `crates/tsk-transport/src/`, `crates/tsk-tui-ui/src/ui/board/apply/envs.rs`, `crates/tsk-tui-ui/src/ui/board/model/all.rs`, `crates/tsk-tui-ui/src/ui/board/model/envs.rs`, `crates/tsk-tui-ui/src/ui/board/model/homes.rs`, `crates/tsk-tui-ui/src/ui/board/sync_card.rs`, `crates/tsk-tui-ui/src/ui/envs.rs`, `crates/tsk-tui-ui/src/ui/render/all_rows.rs`, `src/app/backend/remote.rs`, `src/app/home_picker.rs`, `src/app/home_shell.rs`, `src/app/home_shell/`)
- Backups and release update checks (`crates/tsk-cli/src/cli/backup.rs`, `crates/tsk-cli/src/cli/update.rs`, `crates/tsk-store/src/backup/`, `crates/tsk-store/src/net.rs`, `crates/tsk-store/src/update.rs`)
- Host setup, Herdr and Rex launchers, and agent skill installation (`crates/tsk-cli/src/cli/presenter/setup.rs`, `crates/tsk-cli/src/setup.rs`, `crates/tsk-cli/src/setup/`, `crates/tsk-cli/src/setup_agent/`, `herdr-plugin.toml`, `scripts/open-board.sh`, `scripts/open-capture.sh`, `scripts/open-board.ps1`, `scripts/open-capture.ps1`, `src/board_pane.rs`)

## Paths with no feature
- `.editorconfig`, `.gitattributes`, `.github/`, `.gitignore`, `AGENTS.md`, `CHANGELOG.md`, `CLAUDE.md`, `CODEOWNERS`, `CONTEXT.md`, `CONTRIBUTING.md`, `Cargo.lock`, `Cargo.toml`, `LICENSE`, `README.md`, `SECURITY.md`, `rust-toolchain.toml`
- `crates/tsk-cli/Cargo.toml`, `crates/tsk-cli/src/lib.rs`, `crates/tsk-dispatch/Cargo.toml`, `crates/tsk-dispatch/src/lib.rs`, `crates/tsk-domain/Cargo.toml`, `crates/tsk-domain/src/lib.rs`, `crates/tsk-store/Cargo.toml`, `crates/tsk-store/src/lib.rs`, `crates/tsk-transport/Cargo.toml`, `crates/tsk-transport/src/lib.rs`, `crates/tsk-tui-ui/Cargo.toml`, `crates/tsk-tui-ui/src/lib.rs`, `crates/tsk-tui-ui/src/ui/mod.rs`, `crates/tsk-tui-ui/src/ui/board/paint_oracle.rs`
- `crates/tsk-cli/src/cli/presenter/tests.rs`, `crates/tsk-store/src/devices/tests.rs`, `crates/tsk-store/src/homes/tests.rs`, `crates/tsk-store/src/spool/tests.rs`, `crates/tsk-tui-ui/src/ui/board/model/tests.rs`, `crates/tsk-tui-ui/src/ui/render/age_change_tests.rs`, `crates/tsk-tui-ui/src/ui/render/put_line_tests.rs`, `crates/tsk-tui-ui/src/ui/render/tests.rs`, `crates/tsk-tui-ui/src/ui/text_parity_tests.rs`, `src/app/tests/`
- `docs/`, `packaging/`, `scripts/ci-rust-changes.sh`, `scripts/ci-tree-verified.sh`, `scripts/parity-pty-smoke.py`, `scripts/parity-requirements.txt`, `scripts/release.py`, `scripts/run-packaging-tests.py`, `site/`, `skills/`, `tests/`
