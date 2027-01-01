# CLI add and list

A user or script can create a task, list tasks as JSON, update status, add a step, and verify that every change persisted to `tsk.json`.

## Sub-features

- `cli-add` creates a desk task via `tsk add -t <title> --desk --json` and returns its number.
- `cli-list` reads tasks back via `tsk list --desk --json` and `tsk list <number> --json`.
- `cli-status` moves a task to `started` via `tsk status <id> started --json`.
- `cli-steps` appends a checklist step via `tsk steps <id> add <text>`.
- `cli-persist` writes the task, status, and step into the isolated `tsk.json`.

## How to get to it (user POV)

- Run `tsk add -t "<title>" --desk --json` in any terminal.
- Run `tsk list --desk --json` or `tsk list T1 --json` to inspect stored tasks.
- Run `tsk status T1 started --json` and `tsk steps T1 add "<text>"` to update state.

## Driving it with control-tsk

Preconditions:

- `.agents/skills/verify-tsk/scripts/control-tsk doctor --run <run-id>` exits `0` with `"ok": true`.
- The run store is empty (run `.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>` if a prior recipe ran).

- **Create a task.** Run `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name cli-add -- add -t "Verify CLI add" --desk --json`. Exit code is `0`; stdout holds `"outcome":"created"`, `"number":1`, `"title":"Verify CLI add"`, and `"project":null`.
- **List the desk.** Run `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name cli-list -- list --desk --json`. Exit code is `0`; stdout holds one task with `"number":1`, `"status":"open"`, and `"title":"Verify CLI add"`.
- **Change status.** Run `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name cli-status -- status T1 started --json`. Exit code is `0`; stdout holds `"number":1`, `"previous":"open"`, and `"status":"started"`.
- **Add a step.** Run `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name cli-step -- steps T1 add "first step"`. Exit code is `0`; stdout prints `added <short-id> first step`.
- **Read full task JSON.** Run `.agents/skills/verify-tsk/scripts/control-tsk cli --run <run-id> --name cli-list-one -- list T1 --json`. Exit code is `0`; stdout holds `"status":"started"`, `"steps_total":1`, and `"text":"first step"` with `"done":false`.
- **Proof.** Run `.agents/skills/verify-tsk/scripts/control-tsk store --run <run-id> --name cli-add-list`. `tsk.json` contains `"title": "Verify CLI add"`, `"status": "started"`, and `"text": "first step"`, matching `.verify/<run-id>/cli-add.json` through `.verify/<run-id>/cli-list-one.json`.
- **Restore.** Run `.agents/skills/verify-tsk/scripts/control-tsk reset --run <run-id>` before the next recipe.

## Gotchas

- `tsk add` creates tasks in status `open` unless `--status ready` is passed.
- `tsk list --desk --json` returns summary fields (`steps_total`, `steps_done`) and omits the `steps` array; use `tsk list T1 --json` to read step text and completion state.
- `tsk list` never returns seeded starter notice tasks (`N1`–`N4`).

## Source

- `crates/tsk-cli/src/cli/add.rs`
- `crates/tsk-cli/src/cli/args.rs`
- `crates/tsk-cli/src/cli/common.rs`
- `crates/tsk-cli/src/cli/context.rs`
- `crates/tsk-cli/src/cli/list.rs`
- `crates/tsk-cli/src/cli/mod.rs`
- `crates/tsk-cli/src/cli/parser.rs`
- `crates/tsk-cli/src/cli/presenter/error.rs`
- `crates/tsk-cli/src/cli/presenter/human.rs`
- `crates/tsk-cli/src/cli/presenter/json.rs`
- `crates/tsk-cli/src/cli/presenter/list_human.rs`
- `crates/tsk-cli/src/cli/presenter/list_json.rs`
- `crates/tsk-cli/src/cli/presenter/mod.rs`
- `crates/tsk-cli/src/cli/router.rs`
- `crates/tsk-cli/src/cli/status.rs`
- `crates/tsk-cli/src/cli/steps.rs`
- `crates/tsk-domain/src/domain/index.rs`
- `crates/tsk-domain/src/domain/made.rs`
- `crates/tsk-domain/src/domain/mod.rs`
- `crates/tsk-domain/src/domain/origin.rs`
- `crates/tsk-domain/src/domain/task.rs`
- `crates/tsk-domain/src/domain/thread.rs`
- `crates/tsk-domain/src/domain/time_serde.rs`
- `crates/tsk-domain/src/scope.rs`
- `crates/tsk-store/src/fsperm.rs`
- `crates/tsk-store/src/fsperm/owner_only.rs`
- `crates/tsk-store/src/store.rs`
- `src/lib.rs`
- `src/main.rs`

## Automated coverage

- `cli-add`, `cli-list`, `cli-persist`: full for piped/file JSON `add` and `list --json` via `tests/cli_router_process.rs` and `tests/cli_add.rs` (`CARGO_BIN_EXE_tsk`), run with `cargo test --test cli_router_process` and `cargo test --test integration cli_add::`; partly (in-process `cli::run_with`, below argv/process launch) for flag `add` and `list` options in `tests/cli_add.rs` and `tests/cli_list.rs`, run with `cargo test --test integration cli_list::`.
- `cli-status`: partly (in-process `cli::run_with`) in `tests/cli_status.rs` (`status_sets_each_agent_status_and_repeat_is_idempotent`, `status_done_sets_done_and_repeat_is_idempotent`), run with `cargo test --test integration cli_status::`.
- `cli-steps`: partly (in-process `cli::run_with`) in `tests/cli_steps.rs` (`steps_add_then_toggle_round_trips_step_state`), run with `cargo test --test integration cli_steps::`.
