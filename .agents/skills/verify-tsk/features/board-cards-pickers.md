# Board cards and pickers

A user can block a task with `ctrl+b` and unblock it by replying on the task page, send a task to review with `ctrl+r` and cycle its review check, assign a task with `@`, link a prerequisite with the `after` picker, and view due/overdue and artifact badges on live board rows alongside full due dates and the `ARTIFACTS` section on the task page.

## Sub-features

- `board-block-unblock` opens the block card (`ctrl+b`), records a blocker reason, and replies on the task page (`r` then `ctrl+s`) to unblock the task back to `ready`.
- `board-review-checks` opens the review card (`ctrl+r`), records a summary and check item (`Tab` into `check`), and cycles the check (`open` → `passed`) on the task page with `Enter`.
- `board-assign-picker` opens the assignee picker with `@` and assigns a person from the board.
- `board-after-picker` opens the `after` picker (`:` then `set after`), searches for a prerequisite, pins it with `Enter`, and saves with `shift+enter`.
- `board-due-artifacts` renders due/overdue (`due Jun 15 2099` / `overdue Jan 15 2020`, omitted on done tasks) and artifact (`◆1`) badges on live board rows, plus ISO due dates (`due YYYY-MM-DD`) and the `ARTIFACTS` section on the task page.

## How to get to it (user POV)

- Select a task on the board and press `ctrl+b` to block it; open its task page with `Enter`, press `r` to type a reply, and save with `ctrl+s` to unblock.
- Select a task and press `ctrl+r` to send it to review; press `Tab` to move between `done`, `check`, `next`, and `on`, then press `Enter` to save. Open the review task page and press `Enter` on a check to cycle its state.
- Select a task and press `@` to pick or type an assignee (`Enter` saves, `Esc` cancels).
- Select a task and open the command palette (`:`) → `set after` to pin prerequisite tasks (`Enter` toggles a pin, `shift+enter` saves, `Esc` cancels).
- Add a due date (`tsk edit <id> --due YYYY-MM-DD`) or artifact (`tsk artifacts <id> add <target> --label <label>`) and view the due/overdue and artifact badges on live board rows (omitted on done rows) and the full `due YYYY-MM-DD` date plus `ARTIFACTS` section on the task page.

## Driving it with control-tsk

Preconditions:

- `.agents/skills/verify-tsk/scripts/control-tsk doctor --run <run-id>` exits `0` with `"ok": true`.
- The run store is empty (`.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>`).

- **Seed three tasks, future and past due dates, and an artifact.** Run:
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name cards-seed-1 -- add -t "Cards primary task" --status ready --due 2099-06-15 --desk --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name cards-seed-2 -- add -t "Cards dependent task" --status ready --due 2020-01-15 --desk --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name cards-seed-3 -- add -t "Cards done dated" --status ready --due 2020-01-15 --desk --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name cards-seed-3-done -- status T3 done --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name cards-artifact -- artifacts T1 add "https://github.com/example/repo/pull/42" --label "PR 42"`
  The three `add` calls exit `0` with `"number":1`, `"number":2`, and `"number":3`, `status T3 done` exits `0`, and `artifacts` exits `0`.
- **Start the board, confirm live due/overdue badges and done-drawer omission, and select `T1`.** Run `.agents/skills/verify-tsk/scripts/control-tsk board start --run <run-id>`, then `.agents/skills/verify-tsk/scripts/control-tsk board wait --run <run-id> "Cards primary task"`. Repeat `board keys --run <run-id> j` and dump until `▸` sits on `Cards primary task` (stepping past the seeded starter notices), then save `.agents/skills/verify-tsk/scripts/control-tsk board dump --run <run-id> --name cards-selected` (confirms `due Jun 15 2099`, `◆1` on `T1` and `overdue Jan 15 2020` on `T2`). Toggle the done drawer open with `d`, scroll down with `j` until `Cards done dated` is visible under `DONE`, dump `--name cards-done-drawer` (confirms `Cards done dated` shows no `due` or `overdue` badge), close the drawer with `d`, and move `▸` back to `Cards primary task` with `k`.
- **Block `T1` via `ctrl+b` card.** Run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> ctrl-b`, wait for `"block T1"`, then run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> 'text:Waiting on API spec' enter`. Wait for `"Waiting on API spec"` and dump `--name cards-blocked`. Confirm via `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name cards-blocked-json -- list T1 --json`: `"status":"blocked"` and `"why":"Waiting on API spec"`.
- **Inspect due date, artifact, and unblock via reply on the task page.** Open `T1`'s page with `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> enter`, wait for `"blocked on you"`, and dump `--name cards-page-blocked` (confirms `due 2099-06-15`, `ARTIFACTS · 1`, and `PR 42` alongside the block section). Reply and unblock with `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> r 'text:Spec merged' ctrl-s`, wait for `--absent "blocked on you"`, and dump `--name cards-page-unblocked`. Confirm via `list T1 --json` (`--name cards-unblocked-json`): `"status":"ready"`, `"block"` is absent, and `"past_blocks"` contains `"text":"Spec merged"` under `"replies"`. Return to the board with `board keys --run <run-id> esc`.
- **Send `T1` to review via `ctrl+r` card and cycle its check.** Ensure `▸` is on `Cards primary task`, press `ctrl-r`, wait for `"review"`, then run `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> 'text:Ready for check' tab 'text:Smoke green' enter`. Wait for `"Ready for check"` and dump `--name cards-review`. Confirm via `list T1 --json` (`--name cards-review-json`): `"status":"review"` with one check `"text":"Smoke green"`, `"state":"open"`. Open `T1` with `enter`, wait for `"Smoke green"`, press `enter` to cycle the auto-selected check from `open` to `passed`, and dump `--name cards-check-passed` (`✓ Smoke green`). Confirm via `list T1 --json` (`--name cards-check-json`): `"state":"passed"`. Close the page with `esc`.
- **Assign `T2` with the `@` picker.** Repeat `board keys --run <run-id> j` (or `k`) and dump until `▸` sits on `Cards dependent task`, press `@`, wait for `"assign"`, then send `'text:alex' enter`. Dump `--name cards-assigned` and confirm via `list T2 --json` (`--name cards-assigned-json`): `"assignee":"alex"`.
- **Set `T2` after `T1` with the `after` picker.** With `▸` on `Cards dependent task`, open the palette and pick `set after`: `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> : 'text:set after' enter`. Wait for `"T2 runs after"`, search for `T1` and pin it with `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> 'text:Cards primary' enter`, then save with `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> shift-enter`. Wait with `--absent "shift+enter save"`, dump `--name cards-after`, and confirm via `list T2 --json` (`--name cards-after-json`): `"after":[{"task":1,"done":false}]`.
- **Proof.** Capture `.verify/<run-id>/cards-selected.txt`, `cards-done-drawer.txt`, `cards-blocked.txt`, `cards-page-blocked.txt`, `cards-page-unblocked.txt`, `cards-review.txt`, `cards-check-passed.txt`, `cards-assigned.txt`, and `cards-after.txt`, paired with `cli-cards-blocked-json.json`, `cli-cards-unblocked-json.json`, `cli-cards-review-json.json`, `cli-cards-check-json.json`, `cli-cards-assigned-json.json`, and `cli-cards-after-json.json`.
- **Restore.** Run `.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>`.

## Gotchas

- The blocked task page prints lowercase `blocked on you`, not `BLOCKED`.
- On the review card, the field order is `done` → `Tab` → `check` → `Tab` → `next` → `Tab` → `on`. Sending a second `Tab` moves focus to `next` instead of `check`, which leaves zero checks on the review round.
- Opening a review task page with an unmarked check automatically focuses that check so `Enter` cycles it; pressing `Enter` when no check or step is focused closes the task page, and a following `Esc` on the root board quits the TUI.
- The `after` picker starts empty until you type a number or words from the prerequisite's title. `Enter` toggles a pin; `shift-enter` saves. After saving, the board footer toasts `T2 runs after T1`, so wait on `--absent "shift+enter save"` rather than `--absent "T2 runs after"`.
- Opening an artifact in the external browser (`o` / system opener in `src/open.rs`) is intentionally outside local automated drives so runs never launch a browser; confirm the rendered artifact target on the task page instead.

## Source

- `crates/tsk-domain/src/domain/after.rs`
- `crates/tsk-domain/src/domain/artifact.rs`
- `crates/tsk-domain/src/domain/block.rs`
- `crates/tsk-domain/src/domain/due.rs`
- `crates/tsk-tui-ui/src/ui/board/apply/cards.rs`
- `crates/tsk-tui-ui/src/ui/board/block.rs`
- `crates/tsk-tui-ui/src/ui/board/draw/cards_vm.rs`
- `crates/tsk-tui-ui/src/ui/board/model/cards.rs`
- `crates/tsk-tui-ui/src/ui/board/model/task_pickers.rs`
- `crates/tsk-tui-ui/src/ui/render/overlays/`

## Automated coverage

- `board-block-unblock`: partly (in-process `BoardModel` + `apply_intent` + `TestBackend`, below PTY) in `tests/board_blocks.rs` (`ctrl_b_card_blocks_on_another_task_which_rides_in_motion_until_that_task_is_done`, `an_empty_card_blocks_with_no_reason_and_esc_changes_nothing`, `ctrl_s_in_the_reply_box_saves_and_unblocks_to_ready`, `palette_set_status_blocked_opens_the_block_card`), run with `cargo test --test integration board_blocks::`.
- `board-review-checks`: partly (in-process app/model tests, below PTY) in `src/app/tests/quick_assign/review.rs` (`enter_cycles_checks_in_place_and_passed_checks_fold_on_return`, `a_review_page_opens_on_its_first_unmarked_check`), run with `cargo test --lib quick_assign::review::`.
- `board-assign-picker`: partly (in-process app/model tests, below PTY) in `src/app/tests/quick_assign/assign_picker.rs` (`esc_in_the_at_picker_changes_nothing`, `a_typed_name_assigns_a_person_whose_start_never_dispatches`), run with `cargo test --lib quick_assign::assign_picker::`.
- `board-after-picker`: partly (in-process app/model tests, below PTY) in `src/app/tests/quick_assign/after_picker.rs` (`the_task_picker_keys`, `the_task_picker_searches_pins_several_and_refuses_a_loop`), run with `cargo test --lib quick_assign::after_picker::`.
- `board-due-artifacts`: partly (in-process render and CLI tests, below PTY) in `tests/board_artifacts.rs` (`a_board_row_counts_its_artifacts_beside_its_label_and_none_paints_nothing`, `an_artifact_paints_its_target_once_with_who_and_when`), `tests/board_due.rs` (`live_board_rows_show_due_and_overdue_monochrome_and_omit_done`, `due_badge_orders_between_steps_and_artifacts_moves_into_peek_and_wraps_narrow`, `wide_rail_carries_due_badge_page_keeps_iso_and_idle_schedules_midnight_wakeup`), and `tests/cli_due.rs` (`the_human_listing_and_the_task_detail_show_the_due_day`), run with `cargo test --test integration board_artifacts::`, `cargo test --test integration board_due::`, and `cargo test --test integration cli_due::`.
