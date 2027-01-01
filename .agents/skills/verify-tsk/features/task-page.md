# Task page

A user can open a task from the board with `Enter`, read its notes and steps, toggle a stored step with `Tab` and `Enter`, and close back to the board with `Esc`.

## Sub-features

- `page-open` opens the selected task full-frame at 80×24 with `Enter`.
- `page-read` displays the task's notes and checklist steps.
- `page-step-toggle` moves focus to a stored step with `Tab` and toggles it with `Enter`, persisting `done: true`.
- `page-close` returns to the board with `Esc`.

## How to get to it (user POV)

- Select a task on the board and press `Enter` (or double-click it).
- At 110 columns or wider, `→`/`l` opens the task beside the board; at 80×24, `Enter` opens it full-frame.
- Press `Tab` to focus steps, `Enter` to toggle the selected step, and `Esc` to close.

## Driving it with control-tsk

Preconditions:

- `.agents/skills/verify-tsk/scripts/control-tsk doctor --run <run-id>` exits `0` with `"ok": true`.
- The run store is empty (`control-tsk reset --run <run-id>`).

- **Seed a task with notes and one step.** Run `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name page-seed -- add -t "Verify task page" -n "plain note" --status ready --desk --json`, then `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name page-seed-step -- steps T1 add "first step"`.
- **Start the board and select the task.** Run `.agents/skills/verify-tsk/scripts/control-tsk board start --run <run-id>` (default 80×24), wait for `Verify task page`, and send `j` until `board dump` shows `▸` on `Verify task page`. Save `--name page-selected`.
- **Open the task page.** Run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> enter`, then wait for `plain note` and `first step`. Dump with `--name page-open`.
- **Toggle the step.** Run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> tab enter`. Dump with `--name page-toggled` and confirm via `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name page-after-toggle -- list T1 --json`: `steps[0].text == "first step"` and `steps[0].done == true`.
- **Close the page.** Run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> esc`, then `.agents/skills/verify-tsk/scripts/control-tsk board wait --run <run-id> "ON DECK"`. Dump with `--name page-closed`.
- **Proof.** Capture `.verify/<run-id>/page-selected.txt`, `page-open.txt`, `page-toggled.txt`, and `page-closed.txt` alongside `cli-page-after-toggle.json`.
- **Restore.** Run `.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>`.

## Gotchas

- Pressing `Enter` before moving `▸` off the Welcome notice (`N1`) opens Welcome instead of the seeded task.
- `Tab` before `Enter` is required to toggle a step: pressing `Enter` on the task page with no step selected closes the page.
- `tsk list --desk --json` omits the `steps` array; always read `tsk list T1 --json` to confirm step completion.
- Do not wait for `"desk"` to prove the page closed: the page header/scope also displays `desk`. Wait for `"ON DECK"`.

## Source

- `crates/tsk-tui-ui/src/ui/board/apply/form.rs`
- `crates/tsk-tui-ui/src/ui/board/apply/stage.rs`
- `crates/tsk-tui-ui/src/ui/board/apply/steps.rs`
- `crates/tsk-tui-ui/src/ui/board/draw/task_page_rows.rs`
- `crates/tsk-tui-ui/src/ui/board/draw/task_page_vm.rs`
- `crates/tsk-tui-ui/src/ui/board/draw/wide.rs`
- `crates/tsk-tui-ui/src/ui/board/model/form.rs`
- `crates/tsk-tui-ui/src/ui/board/model/steps.rs`
- `crates/tsk-tui-ui/src/ui/input/forms.rs`
- `crates/tsk-tui-ui/src/ui/input/keymap.rs`
- `crates/tsk-tui-ui/src/ui/input/normal.rs`
- `crates/tsk-tui-ui/src/ui/markdown.rs`
- `crates/tsk-tui-ui/src/ui/render/task_page.rs`

## Automated coverage

- `page-open`, `page-read`, `page-step-toggle`, `page-close`: full through the real compiled binary in `tests/board_pty_smoke.rs` (`task_page_opens_toggles_stored_step_and_closes_in_real_pty`, Unix PTY; skipped on Windows), run with `cargo test --test integration board_pty_smoke::`; in-process coverage (`board_keyboard_intent` + `apply_intent` + `TestBackend`, all OSes) also runs in `tests/queue_board_verbs.rs` (`enter_opens_the_task_page_and_enter_again_closes_it_without_mutating`), `tests/wide_task_split.rs`, `src/app/tests/keyboard_paste.rs` (`bare_enter_on_a_stored_step_resolves_to_toggle_step_at_the_keyboard_boundary`), and `tests/queue_board_edit.rs`, run with `cargo test --test integration queue_board_verbs::`, `cargo test --test integration wide_task_split::`, `cargo test --lib bare_enter_on_a_stored_step`, and `cargo test --test integration queue_board_edit::`.
