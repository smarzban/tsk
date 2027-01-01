# Palette and help overlay

A user can open the board command palette with `:`, filter commands by typing, execute a command on the selected task or cancel with `Esc`, and open the keyboard help overlay with `?` to filter bindings and dismiss it cleanly.

## Sub-features

- `palette-filter-run` opens the command palette with `:`, filters commands by subsequence, and runs the highlighted command with `Enter`.
- `palette-cancel` closes the command palette with `Esc` without mutating the selected task.
- `help-filter-close` opens the help overlay with `?`, filters bindings by typing, clears the filter on the first `Esc`, and closes the overlay on the second `Esc`.

## How to get to it (user POV)

- Press `:` on the board (or task page) to open the command palette, type to filter commands, press `Enter` to run the selected command, or press `Esc` to close without running.
- Press `?` on the board (or task page) to open the keyboard help overlay, type to filter bindings, press `Esc` to clear an active filter, and press `Esc` again to return to the board.

## Driving it with control-tsk

Preconditions:

- `.agents/skills/verify-tsk/scripts/control-tsk doctor --run <run-id>` exits `0` with `"ok": true`.
- The run store is empty (`.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>`).

- **Seed a ready task and start the board.** Run `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name pal-seed -- add -t "Palette verify task" --status ready --desk --json`, then `.agents/skills/verify-tsk/scripts/control-tsk board start --run <run-id>` and `.agents/skills/verify-tsk/scripts/control-tsk board wait --run <run-id> "Palette verify task"`. Repeat `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> j` and dump until `▸` sits on `Palette verify task` (stepping past the seeded starter notices), then save `.agents/skills/verify-tsk/scripts/control-tsk board dump --run <run-id> --name pal-selected`.
- **Open the palette and cancel with `Esc`.** Run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> : 'text:started'`, wait for `"set status: started"`, dump `--name pal-cancel-open`, then cancel with `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> esc`. Confirm via `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name pal-after-cancel -- list T1 --json` that `"status":"ready"` is unchanged.
- **Filter and run a command from the palette.** Run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> : 'text:started'`, wait for `"set status: started"`, dump `--name pal-filter-started`, then run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> enter`. Dump `--name pal-after-run` and confirm via `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name pal-after-run-json -- list T1 --json` that `"status":"started"`.
- **Open, filter, clear, and close the help overlay.** Run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> '?'`, wait for `"search keys or actions"`, dump `--name help-open`. Type a filter: `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> 'text:undo'`, wait for `"ctrl+u"`, dump `--name help-filtered`. Clear the filter with `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> esc` (help overlay stays open), then close it with a second `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> esc`. Wait for `--absent "esc clear / close"` and verify the board still shows `Palette verify task` via `--name help-closed`.
- **Proof.** Capture `.verify/<run-id>/pal-cancel-open.txt`, `pal-filter-started.txt`, `pal-after-run.txt`, `help-open.txt`, `help-filtered.txt`, and `help-closed.txt`, paired with `cli-pal-after-cancel.json` and `cli-pal-after-run-json.json`.
- **Restore.** Run `.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>`.

## Gotchas

- In the help overlay (`?`), when a search query is active, the first `Esc` clears the filter and keeps help open; a second `Esc` closes the overlay. Sending a third `Esc` on the root board quits the TUI.
- The command palette lists task commands (including all five `set status:` entries) whenever any task or starter-notice row is selected, and omits them when no task is selected (such as on the `projects` tab or an empty board); always confirm `▸` sits on the seeded task before opening `:`, so a status command mutates `T1` rather than a starter notice.
- Always quote `'?'` when calling `control-tsk board keys` from `zsh` or `sh`, otherwise the shell treats `?` as a filename glob.

## Source

- `crates/tsk-tui-ui/src/ui/board/commands.rs`
- `crates/tsk-tui-ui/src/ui/input/help_catalog.rs`

## Automated coverage

- `palette-filter-run`, `palette-cancel`: partly (in-process `BoardModel` + `apply_intent` + `TestBackend`, below PTY) in `tests/queue_board_verbs.rs` (`palette_lists_exactly_m1_commands_for_selection_filters_by_subsequence_and_dispatches_same_intents_as_keys`, `palette_excludes_park_resume_link_dispatch`) and `tests/docs_parity.rs` (`board_md_palette_table_matches_the_palette_catalog`), run with `cargo test --test integration queue_board_verbs::` and `cargo test --test integration docs_parity::`.
- `help-filter-close`: partly (in-process model/layout tests, below PTY) in `tests/queue_board_verbs.rs` (`help_card_lists_every_binding_scrolls_and_closes_on_esc`, `help_card_uses_one_binding_per_row_and_opens_from_the_task_page`) and `tests/v1_keymap_guard.rs` (`help_card_lines_fit_the_modal_body_at_every_size`), run with `cargo test --test integration queue_board_verbs::` and `cargo test --test integration v1_keymap_guard::`.
