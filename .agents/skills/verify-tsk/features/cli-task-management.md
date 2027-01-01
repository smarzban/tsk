# CLI task management

A user or script can edit task fields, archive and unarchive tasks and projects, manage artifacts and review checks, record replies, restore trashed tasks, watch board snapshots, and read built-in CLI help and agent guides.

## Sub-features

- `cli-edit` updates title, notes, assignee, due date, and `after` prerequisites via `tsk edit`.
- `cli-archive` archives and unarchives a task via `tsk archive` and `tsk unarchive`.
- `cli-artifacts-checks` attaches, lists, and removes artifacts (`tsk artifacts`) and marks review checks (`tsk checks set`).
- `cli-reply` records a reply on a blocked task via `tsk reply`.
- `cli-trash` lists flushed deleted tasks (`tsk list --deleted`) and restores one via `tsk trash restore`.
- `cli-project` titles, archives, unarchives, and clears a project title via `tsk project`.
- `cli-watch` prints a JSON board snapshot via `tsk watch --once --immediate --desk --json`.
- `cli-guide-help` prints the embedded agent workflow guide (`tsk guide`, `tsk guide <topic>`) and top-level/verb help (`tsk help`, `tsk help <verb>`).

## How to get to it (user POV)

- Run `tsk edit <id>` with `--title`, `--notes`, `--assignee`, `--due`, or `--after`.
- Run `tsk archive <id>` / `tsk unarchive <id>` and `tsk project title|archive|unarchive <project>`.
- Run `tsk artifacts <id> [add|remove]`, `tsk checks <id> set <n> passed|failed|open`, and `tsk reply <id> "<text>"`.
- Delete a task on the board (`ctrl+x ctrl+x` followed by another board change so the delete flushes to `trash.jsonl`), inspect it with `tsk list --deleted`, and restore it with `tsk trash restore <id>`.
- Run `tsk watch --once --immediate --desk --json`, `tsk guide [topic]`, and `tsk help [verb]`.

## Driving it with control-tsk

Preconditions:

- `.agents/skills/verify-tsk/scripts/control-tsk doctor --run <run-id>` exits `0` with `"ok": true`.
- The run store is empty (`.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>`).
- Read `project_dir` from `.verify/<run-id>/run.json` for the `tsk project` steps.

- **Seed tasks and run `edit`.** Run:
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-seed-1 -- add -t "Mgmt task one" --status ready --desk --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-seed-2 -- add -t "Mgmt task two" --status ready --desk --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-edit -- edit T2 --title "Mgmt task two edited" --notes "Edited note" --assignee alex --due 2027-07-01 --after T1 --json`
  Exit code is `0`. Confirm via `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-edit-list -- list T2 --json`: `"title":"Mgmt task two edited"`, `"notes":"Edited note"`, `"assignee":"alex"`, `"due":"2027-07-01"`, and `"after":[{"task":1,"done":false}]`.
- **Archive and unarchive a task.** Run:
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-archive -- archive T2 --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-list-archived -- list --desk --archived --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-unarchive -- unarchive T2 --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-after-unarchive-desk -- list --desk --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-after-unarchive-archived -- list --desk --archived --json`
  `mgmt-list-archived` includes `"number":2`; after `unarchive`, `mgmt-after-unarchive-desk` includes `"number":2` and `mgmt-after-unarchive-archived` no longer includes `"number":2`.
- **Manage artifacts and review checks.** Run:
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-art-add -- artifacts T1 add "https://github.com/example/repo/pull/42" --label "PR 42"`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-art-list -- artifacts T1 --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-art-rm -- artifacts T1 remove 1`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-review -- status T1 review --done "Ready" --check "Smoke green" --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-check-set -- checks T1 set 1 passed --json`
  `artifacts T1 --json` holds `"label":"PR 42"`, `remove 1` exits `0`, and `list T1 --json` (`--name mgmt-check-list`) shows `"state":"passed"` and empty `"artifacts":[]`.
- **Block and reply.** Run:
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-block -- status T1 blocked --why "Need approval" --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-reply -- reply T1 "Approved" --json`
  Confirm via `list T1 --json` (`--name mgmt-reply-list`): `"status":"blocked"`, `"answered":true`, and `"block"."replies"` contains `"text":"Approved"`. Return `T1` to `ready` with `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-unblock -- status T1 ready --json`.
- **Soft-delete, flush to trash, list deleted, and restore.** Start the board (`.agents/skills/verify-tsk/scripts/control-tsk board start --run <run-id>`), wait for `"Mgmt task two edited"`, repeat `board keys --run <run-id> j` and dump until `▸` sits on `Mgmt task two edited` (stepping past the seeded starter notices), save `board dump --name mgmt-pre-delete`, and delete it with `.agents/skills/verify-tsk/scripts/control-tsk board keys --run <run-id> ctrl-x ctrl-x`. Wait for `--absent "Mgmt task two edited"`. Perform one more mutating board action on another task (repeat `board keys --run <run-id> j` or `k` and dump until `▸` sits on `Mgmt task one`, then send `ctrl-s` so the delete leaves the top undo slot and flushes to `trash.jsonl`), confirm `T1` is `started`, and quit the board (`board quit`). Then run:
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-list-deleted -- list --deleted --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-trash-restore -- trash restore T2`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-after-restore -- list T2 --json`
  `list --deleted --json` lists `"number":2`, `trash restore T2` exits `0`, and `list T2 --json` shows `T2` restored on the live board.
- **Manage a project via `tsk project`.** Using `<project_dir>` from `.verify/<run-id>/run.json`, run:
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-proj-add -- add -t "Project mgmt task" -p "<project_dir>" --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-proj-title -- project title "<project_dir>" "Alpha Board"`
  - `.agents/skills/verify-tsk/scripts/control-tsk store --run <run-id> --name mgmt-store-titled` (confirms `"projects"` holds `"title":"Alpha Board"` for `<project_dir>`)
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-proj-archive -- project archive "<project_dir>"`
  - `.agents/skills/verify-tsk/scripts/control-tsk store --run <run-id> --name mgmt-store-archived` (confirms `"projects"` holds `"archived":true` for `<project_dir>`)
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-proj-unarchive -- project unarchive "<project_dir>"`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-proj-clear -- project title "<project_dir>" --clear`
  - `.agents/skills/verify-tsk/scripts/control-tsk store --run <run-id> --name mgmt-store` (confirms `<project_dir>` is no longer archived or custom-titled under `"projects"`)
  Every command exits `0`, and the three store snapshots confirm each persisted transition.
- **Run `watch`, `guide`, and `help`.** Run:
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-watch -- watch --once --immediate --desk --json`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-guide -- guide`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-guide-refine -- guide refine`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-help -- help`
  - `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name mgmt-help-edit -- help edit`
  `watch` exits `0` and prints a JSON snapshot event containing `T1` and `T2`; `guide` and `guide refine` exit `0` with non-empty markdown (no YAML frontmatter); `help` and `help edit` exit `0` with usage text.
- **Proof.** Capture the `.verify/<run-id>/cli-mgmt-*.json` outputs, `mgmt-pre-delete.txt`, and `store-mgmt-store.json`.
- **Restore.** Run `.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>`.

## Gotchas

- Soft-deleting a task on the board (`ctrl+x ctrl+x`) keeps it in `tsk.json` as the top undoable entry rather than immediately writing `trash.jsonl`. Only after another mutating board action displaces that undo entry does the task flush into `trash.jsonl` where `tsk list --deleted` and `tsk trash restore <id>` see it.
- `project_dir` (`verify-alpha`) is a plain directory, not a git repo, so pass `-p "<project_dir>"` to `tsk add` rather than relying on `--cwd` auto-detection.
- `tsk watch` blocks waiting for changes unless `--once --immediate` is passed.
- `tsk reply <id> "<text>" --send` requires a live dispatched agent in Herdr; local CLI recipes drive stored replies (`tsk reply <id> "<text>"`) and report `--send` delivery outside Herdr as not applicable locally.
- `tsk clean` requires a dispatched agent worktree and is mapped under `Agent dispatch, worktree cleanup, and base branch resolution` in `features/README.md`.

## Source

- `crates/tsk-cli/src/cli/archive.rs`
- `crates/tsk-cli/src/cli/artifacts.rs`
- `crates/tsk-cli/src/cli/checks.rs`
- `crates/tsk-cli/src/cli/edit.rs`
- `crates/tsk-cli/src/cli/guide.rs`
- `crates/tsk-cli/src/cli/presenter/help.rs`
- `crates/tsk-cli/src/cli/presenter/help_board.rs`
- `crates/tsk-cli/src/cli/presenter/help_tasks.rs`
- `crates/tsk-cli/src/cli/presenter/project.rs`
- `crates/tsk-cli/src/cli/reply.rs`
- `crates/tsk-cli/src/cli/trash.rs`
- `crates/tsk-cli/src/cli/watch.rs`

## Automated coverage

- `cli-edit`: partly (in-process `cli::run_with`, below process launch) in `tests/cli_edit.rs` (`edit_title_and_notes_and_repeat_is_idempotent`, `edit_assigns_by_the_name_rule_and_unassigns`), `tests/cli_due.rs` (`due_round_trips_and_touches_neither_status_nor_after`), and `tests/cli_after.rs` (`edit_after_sets_and_clears_and_list_json_shows_after_and_before`), run with `cargo test --test integration cli_edit::`, `cargo test --test integration cli_due::`, and `cargo test --test integration cli_after::`.
- `cli-archive`, `cli-project`: partly (in-process `cli::run_with`) in `tests/cli_archive.rs` (`archive_and_unarchive_by_number_exit_0_and_repeat_is_idempotent`, `project_archive_and_unarchive_resolve_basename_and_path_exit_0_and_are_idempotent`, `project_title_sets_resolves_lists_refuses_a_duplicate_and_clears`), run with `cargo test --test integration cli_archive::`.
- `cli-artifacts-checks`: partly (in-process `cli::run_with`) in `tests/cli_artifacts.rs` (`add_list_and_remove_print_positions_labels_and_targets`, `json_receipts_and_lists_carry_the_artifact`) and `tests/cli_checks.rs` (`set_marks_one_check_by_position_and_echoes_its_text`), run with `cargo test --test integration cli_artifacts::` and `cargo test --test integration cli_checks::`.
- `cli-reply`: full for process-level non-Herdr `--send` fallback in `tests/cli_router_process.rs` (`reply_send_outside_herdr_stores_the_reply_and_says_not_sent`, `CARGO_BIN_EXE_tsk`), run with `cargo test --test integration cli_router_process::`; partly (in-process `cli::run_with`) for reply receipts in `tests/cli_receipts.rs` (`reply_and_archive_receipts`), run with `cargo test --test integration cli_receipts::`.
- `cli-trash`: partly (in-process `cli::run_with`) in `tests/cli_trash.rs` (`list_deleted_shows_a_trashed_task_with_its_number`, `trash_restore_round_trip_refusals_and_events`), run with `cargo test --test integration cli_trash::`.
- `cli-watch`: partly (in-process watcher API) in `tests/cli_watch.rs` (`a_change_to_a_matching_task_is_changed`, `a_task_entering_the_filter_is_added_and_one_leaving_is_removed`), run with `cargo test --test integration cli_watch::`.
- `cli-guide-help`: full for process-level help in `tests/cli_router_process.rs` (`top_level_help_names_subcommands_and_their_help`, `verb_help_needs_no_home`, `CARGO_BIN_EXE_tsk`) and `tests/cli_help.rs` (`help_without_an_operand_is_top_level_help`), run with `cargo test --test integration cli_router_process::` and `cargo test --test integration cli_help::`; partly (in-process `cli::run_with`) for `guide` in `tests/cli_guide.rs` (`guide_prints_skill_minus_frontmatter_and_exits_0`, `guide_topics_print_one_part_of_the_workflow`), run with `cargo test --test integration cli_guide::`.
