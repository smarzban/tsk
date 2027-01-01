# Quick add

A user can press `+` on the board to open the inline quick-add input, trigger `!` token autocomplete (`!p`, `!t`, `!a`, `!b`, `!w`, `!d`), complete a known value with `Tab`, save with `Enter`, or cancel with `Esc`.

## Sub-features

- `quick-add-open` opens the one-line input with `+` while keeping the board visible.
- `quick-add-complete` opens the inline `!` menu on `!`, dismisses the list on first `Esc`, and completes a known `!t` thread with `Tab`.
- `quick-add-save` saves the new task and its lifted `!t` thread with `Enter` and selects it on the board.
- `quick-add-cancel` discards an unfinished draft on `Esc` without writing to the store.

## How to get to it (user POV)

- On the board, press `+` (or click `+ add` in the footer).
- Type a title and optional `!` tokens (`!` shows the menu; `Tab` completes a highlighted suggestion).
- Press `Enter` to save, or `Esc` to dismiss an open completion list and then discard the draft.
- `tsk capture` (`prefix+a` in Herdr, `alt+a` in Rex) opens the expanded capture view directly; that path is adjacent, not this recipe.

## Driving it with control-tsk

Preconditions:

- `.agents/skills/verify-tsk/scripts/control-tsk doctor --run <run-id>` exits `0` with `"ok": true`.
- The run store is empty (`control-tsk reset --run <run-id>`).

- **Seed a thread name.** Run `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name qa-seed -- add -t "Seed auth thread" --thread auth --desk --json` so the board knows thread `auth`.
- **Start the board and open quick add.** Run `.agents/skills/verify-tsk/scripts/control-tsk board start --run <run-id>`, wait for `Seed auth thread`, then run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> +` and `.agents/skills/verify-tsk/scripts/control-tsk board wait --run <run-id> "add to desk"`. Dump with `--name qa-open`.
- **Open and dismiss the `!` token menu.** Send `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> !`, wait for `!p project` and `!t thread`, and dump with `--name qa-bang-menu`. Press `esc` once (`.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> esc`) and wait with `--absent "!p project"` while `add to desk` stays open. Press `backspace` to clear `!`.
- **Complete `!t` with `Tab` and save.** Send `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> 'text:Verify quick add !t '` and wait for `▸ auth` (the highlighted suggestion inside the popup, which cannot match the seeded title); dump with `--name qa-thread-list`. Send `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> tab`, then `enter`, and wait for `Verify quick add` on the board. Dump with `--name qa-saved`.
- **Confirm persistence.** Run `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name qa-list-saved -- list --desk --json`. Exit code is `0`; stdout holds `"title":"Verify quick add"` with `"thread":"auth"`.
- **Cancel a draft.** Open `+` again, send `'text:Discard me'`, press `esc`, and wait with `--absent "add to desk"`. Run `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name qa-list-cancel -- list --desk --json`; stdout must NOT contain `Discard me`.
- **Proof.** Capture `.verify/<run-id>/qa-open.txt`, `qa-bang-menu.txt`, `qa-thread-list.txt`, and `qa-saved.txt` alongside `cli-qa-list-saved.json` and `cli-qa-list-cancel.json`.
- **Restore.** Run `.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>`.

## Gotchas

- When a completion popup is open, the first `Esc` closes the list and keeps the draft; a second `Esc` discards the draft.
- When no completion list is open, `Tab` expands into the full capture form instead of inserting a completion.
- Quote `'text:Verify quick add !t '` as one argv token so spaces are preserved (including the trailing space after `!t`).
- Successful save shows no toast; the new row and `list --desk --json` are the proof.

## Source

- `crates/tsk-tui-ui/src/capture.rs`
- `crates/tsk-tui-ui/src/linked_branches.rs`
- `crates/tsk-tui-ui/src/ui/board/apply/quick_add.rs`
- `crates/tsk-tui-ui/src/ui/board/model/branch_cache.rs`
- `crates/tsk-tui-ui/src/ui/board/model/complete.rs`
- `crates/tsk-tui-ui/src/ui/board/model/quick_add.rs`
- `crates/tsk-tui-ui/src/ui/capture.rs`
- `crates/tsk-tui-ui/src/ui/edit.rs`
- `crates/tsk-tui-ui/src/ui/input/capture.rs`
- `crates/tsk-tui-ui/src/ui/input/keymap.rs`
- `crates/tsk-tui-ui/src/ui/input/normal.rs`
- `crates/tsk-tui-ui/src/ui/render/completion.rs`

## Automated coverage

- `quick-add-open`, `quick-add-save`: partly (in-process `map_key` + `apply_intent`) in `tests/quick_add_capture.rs` (`plus_opens_focused_bar_regardless_of_shift_and_legacy_chord_is_unbound`), and full PTY process save for aliased launch scope in `tests/quick_capture_process.rs` (`board_quick_add_from_an_aliased_launch_repo_saves_the_stored_scope`), run with `cargo test --test integration quick_add_capture::` and `cargo test --test integration quick_capture_process::`.
- `quick-add-complete`, `quick-add-cancel`: partly (in-process `map_key` + `apply_intent` + `TestBackend`) in `tests/quick_add_names.rs` (`each_token_lists_the_names_the_board_knows`, `tab_picks_highlighted_row_after_arrows_and_only_expands_without_a_list`, `esc_closes_the_list_first_and_erasing_re_enables_completion`), run with `cargo test --test integration quick_add_names::`.
