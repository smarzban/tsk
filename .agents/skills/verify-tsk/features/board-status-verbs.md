# Board status verbs

A user can navigate tasks on the live TUI board, start a ready task with `ctrl+s`, mark it done with `ctrl+d`, inspect it in the done drawer (`d`), and undo the completion with `ctrl+u`.

## Sub-features

- `board-select` moves the `▸` cursor with `j`/`k` (or arrows) onto a target row.
- `board-start` moves the selected ready task to `started` under `IN MOTION` with `ctrl+s`.
- `board-done` marks the selected task `done` with `ctrl+d`, removing it from live lanes.
- `board-done-drawer` opens the done drawer with bare `d` to show `DONE` tasks.
- `board-undo` reverses the last board mutation with `ctrl+u`.

## How to get to it (user POV)

- Open the board with `tsk` (or `prefix+t` in Herdr, `alt+t` in Rex).
- Move to a task with `j`/`k` or `↑`/`↓`.
- Press `ctrl+s` to start, `ctrl+d` to mark done, `d` to toggle the done drawer, and `ctrl+u` to undo.

## Driving it with control-tsk

Preconditions:

- `.agents/skills/verify-tsk/scripts/control-tsk doctor --run <run-id>` exits `0` with `"ok": true`.
- The run store is empty (`control-tsk reset --run <run-id>`).

- **Seed a ready task.** Run `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name verbs-seed -- add -t "Verify board verbs" --status ready --desk --json`. Exit code is `0` and stdout holds `"number":1`.
- **Start the board and confirm paint.** Run `.agents/skills/verify-tsk/scripts/control-tsk board start --run <run-id>`, then `.agents/skills/verify-tsk/scripts/control-tsk board wait --run <run-id> "Verify board verbs"`. Dump with `.agents/skills/verify-tsk/scripts/control-tsk board dump --run <run-id> --name verbs-initial`. `Verify board verbs` appears under `ON DECK`, while `▸` starts on the `What's new in tsk` notice (`N6`).
- **Select the seeded row.** Send `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> j` and dump until `▸` sits on the `Verify board verbs` line. Save `.agents/skills/verify-tsk/scripts/control-tsk board dump --run <run-id> --name verbs-selected`.
- **Start the task.** Run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> ctrl-s`. Dump with `--name verbs-started` and verify `Verify board verbs` now sits under `IN MOTION` with `●`. Confirm via `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name verbs-started-json -- list T1 --json`: `"status":"started"`.
- **Mark done and open the done drawer.** Run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> ctrl-d`, then `.agents/skills/verify-tsk/scripts/control-tsk board wait --run <run-id> --absent "Verify board verbs"`. Confirm via `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name verbs-done-json -- list T1 --json`: `"status":"done"`. Press bare `d` (`.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> d`), wait for `DONE`, and scroll down with `j` until `Verify board verbs` is visible under `DONE`. Dump with `--name verbs-done-drawer`.
- **Undo the done transition.** Close the drawer (`board keys --run <run-id> d`), send `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> ctrl-u`, and wait for `Verify board verbs` to reappear on the board. Dump with `--name verbs-undone`. Confirm via `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name verbs-undone-json -- list T1 --json`: `"status":"started"`.
- **Proof.** Capture `.verify/<run-id>/verbs-selected.txt`, `verbs-started.txt`, `verbs-done-drawer.txt`, and `verbs-undone.txt` alongside `cli-verbs-started-json.json`, `cli-verbs-done-json.json`, and `cli-verbs-undone-json.json`.
- **Restore.** Run `.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>`.

## Gotchas

- First full board open seeds five starter notices (`N1`–`N5`), and when the store already has a CLI-seeded task it also seeds `N6 What's new in tsk`. Because a notice already sits under `IN MOTION`, waiting for `"IN MOTION"` alone does not prove `ctrl+s`; always check `▸` and verify via `list T1 --json`.
- At 80×24 with starter notices present, the `DONE` drawer row opens below the bottom line; scroll down with `j` to bring the done row into view.
- Bare `d` toggles the done drawer; mutating done is `ctrl+d`.
- Tasks added without `--status ready` start in `open` (under `inbox`); seeding with `--status ready` puts the task directly under `ON DECK`.

## Source

- `crates/tsk-domain/src/activity.rs`
- `crates/tsk-domain/src/age.rs`
- `crates/tsk-domain/src/context.rs`
- `crates/tsk-domain/src/domain/events.rs`
- `crates/tsk-domain/src/domain/undo.rs`
- `crates/tsk-domain/src/queue.rs`
- `crates/tsk-domain/src/text.rs`
- `crates/tsk-domain/src/wrap.rs`
- `crates/tsk-tui-ui/src/save_recovery.rs`
- `crates/tsk-tui-ui/src/ui/board/apply/mod.rs`
- `crates/tsk-tui-ui/src/ui/board/apply/navigation.rs`
- `crates/tsk-tui-ui/src/ui/board/apply/verbs.rs`
- `crates/tsk-tui-ui/src/ui/board/chrome.rs`
- `crates/tsk-tui-ui/src/ui/board/draw/mod.rs`
- `crates/tsk-tui-ui/src/ui/board/draw/verbs.rs`
- `crates/tsk-tui-ui/src/ui/board/mod.rs`
- `crates/tsk-tui-ui/src/ui/board/model/chrome_state.rs`
- `crates/tsk-tui-ui/src/ui/board/model/mod.rs`
- `crates/tsk-tui-ui/src/ui/board/model/navigation.rs`
- `crates/tsk-tui-ui/src/ui/board/model/recovery.rs`
- `crates/tsk-tui-ui/src/ui/board/model/state.rs`
- `crates/tsk-tui-ui/src/ui/board/model/view.rs`
- `crates/tsk-tui-ui/src/ui/board/selector.rs`
- `crates/tsk-tui-ui/src/ui/board/snapshot.rs`
- `crates/tsk-tui-ui/src/ui/board/view_cache.rs`
- `crates/tsk-tui-ui/src/ui/input/intent.rs`
- `crates/tsk-tui-ui/src/ui/input/keymap.rs`
- `crates/tsk-tui-ui/src/ui/input/mod.rs`
- `crates/tsk-tui-ui/src/ui/input/normal.rs`
- `crates/tsk-tui-ui/src/ui/render/chrome.rs`
- `crates/tsk-tui-ui/src/ui/render/frame.rs`
- `crates/tsk-tui-ui/src/ui/render/header_verbs.rs`
- `crates/tsk-tui-ui/src/ui/render/list.rs`
- `crates/tsk-tui-ui/src/ui/render/list_build.rs`
- `crates/tsk-tui-ui/src/ui/render/mod.rs`
- `crates/tsk-tui-ui/src/ui/render/primitives.rs`
- `crates/tsk-tui-ui/src/ui/render/row.rs`
- `crates/tsk-tui-ui/src/ui/render/types.rs`
- `crates/tsk-tui-ui/src/ui/scheduler.rs`
- `crates/tsk-tui-ui/src/ui/scrollbar.rs`
- `crates/tsk-tui-ui/src/ui/tier.rs`
- `src/announcements.rs`
- `src/announcements/catalog.toml`
- `src/app/backend/mod.rs`
- `src/app/bootstrap.rs`
- `src/app/mod.rs`
- `src/app/orchestrator.rs`
- `src/app/persistence.rs`
- `src/app/routing/mod.rs`
- `src/app/runtime.rs`
- `src/app/session.rs`
- `src/app/terminal.rs`
- `src/guides.rs`

## Automated coverage

- `board-select`, `board-start`, `board-done`, `board-done-drawer`, `board-undo`: full through the real compiled binary in `tests/board_pty_smoke.rs` (`board_status_verbs_drive_start_done_drawer_and_undo_in_real_pty`, Unix PTY; skipped on Windows), run with `cargo test --test integration board_pty_smoke::`; in-process coverage (`map_key` + `apply_intent` + `TestBackend`, all OSes) also runs in `tests/queue_board_verbs.rs` (`d_completes_non_done_and_o_reopens_done`, `z_toggles_done_drawer_membership_on_list`, `one_undo_reverses_bulk_done_and_a_stale_batch_refuses_atomically`), `tests/queue_board_model.rs`, `tests/queue_board_loop.rs`, and `tests/queue_board_render.rs`, run with `cargo test --test integration queue_board_verbs::`.
