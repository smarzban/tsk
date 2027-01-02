# Desk and projects tabs

A user can switch between `desk` (`1`), the active project tab (`2`), and the `projects` index (`3`), open a project from the index with `Enter`, and filter tasks on a board with `/` search.

## Sub-features

- `tab-projects` switches to the `projects` index with `3` and lists projects with open tasks.
- `tab-open-project` opens a selected project row with `Enter` and displays only that project's tasks.
- `tab-desk` returns to `desk` with `1`.
- `board-search` filters visible rows with `/` and restores the full list on `Esc`.

## How to get to it (user POV)

- Press `1` for `desk`, `2` for the active project tab, or `3` for `projects` (or click a tab / press `p`).
- In `projects`, select a project row with `j`/`k` and press `Enter` to open its board.
- Press `/` on a board, type a query, and press `Esc` to clear the filter.

## Driving it with control-tsk

Preconditions:

- `.agents/skills/verify-tsk/scripts/control-tsk doctor --run <run-id>` exits `0` with `"ok": true`.
- The run store is empty (`control-tsk reset --run <run-id>`).

- **Seed one desk task and one project task.** Run `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name tabs-seed-desk -- add -t "Verify desk item" --status ready --desk --json`, and `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name tabs-seed-proj -- add -t "Verify alpha item" --status ready -p "<project_dir>" --json` (using `project_dir` printed by `control-tsk init` or `doctor`, which ends in `verify-alpha`).
- **Start the board on desk.** Run `.agents/skills/verify-tsk/scripts/control-tsk board start --run <run-id>` and wait for `Verify desk item`. Dump with `--name tabs-desk`.
- **Switch to `projects`.** Run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> 3` and wait for `verify-alpha`. Dump with `--name tabs-projects`.
- **Open the project row.** Move `▸` onto `verify-alpha` with `j` if needed (on a fresh run, slot 2's `cwd` row may appear above `verify-alpha`), then send `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> enter`. Wait for `Verify alpha item` and `--absent "Verify desk item"`. Dump with `--name tabs-project-open`.
- **Return to `desk` and test `/` search.** Send `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> 1` and wait for `Verify desk item`. Send `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> / 'text:Verify desk'` and confirm `Verify desk item` stays visible while starter notice rows filter out; dump with `--name tabs-search`. Send `esc` to clear search and confirm starter notices return.
- **Proof.** Capture `.verify/<run-id>/tabs-desk.txt`, `tabs-projects.txt`, `tabs-project-open.txt`, and `tabs-search.txt` alongside `cli-tabs-seed-desk.json` and `cli-tabs-seed-proj.json`.
- **Restore.** Run `.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>`.

## Gotchas

- Do not wait for `"desk"` to confirm you switched to the desk tab: the tab bar prints `desk` on every surface. Wait for a desk-only task title.
- Project rows in the `projects` index are navigation entries, not tasks; do not send status verbs there.
- The harness `cwd` is a real non-git directory, so `projects` includes a `cwd` (`here`) row alongside seeded project paths. Always check `▸` before pressing `Enter`.

## Source

- `crates/tsk-domain/src/domain/project.rs`
- `crates/tsk-tui-ui/src/ui/board/apply/checkout.rs`
- `crates/tsk-tui-ui/src/ui/board/apply/pickers.rs`
- `crates/tsk-tui-ui/src/ui/board/apply/search.rs`
- `crates/tsk-tui-ui/src/ui/board/model/filter_pickers.rs`
- `crates/tsk-tui-ui/src/ui/board/model/project_picker.rs`
- `crates/tsk-tui-ui/src/ui/board/project_title.rs`
- `crates/tsk-tui-ui/src/ui/input/keymap.rs`
- `crates/tsk-tui-ui/src/ui/input/normal.rs`
- `crates/tsk-tui-ui/src/ui/render/projects_index.rs`

## Automated coverage

- `tab-projects`, `tab-open-project`, `tab-desk`: partly (in-process `apply_intent` + `TestBackend`) in `tests/queue_board_verbs.rs` (`t64_root_esc_quits_on_each_navigation_tab_without_resetting_it`, `project_scope_chip_and_dropdown_filter_all_visible_sections_matching_ac5`), `tests/wide_task_split.rs` (`selecting_a_project_row_stays_in_the_index_until_stage_right`), and `src/app/tests/projects_view.rs`, run with `cargo test --test integration queue_board_verbs::`, `cargo test --test integration wide_task_split::`, and `cargo test --lib projects_view`.
- `board-search`: partly (in-process `apply_intent` + `TestBackend`) in `tests/queue_board_render.rs` (search goldens) and `tests/queue_board_model.rs`, run with `cargo test --test integration queue_board_render::`.
