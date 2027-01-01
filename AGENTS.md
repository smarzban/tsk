# AGENTS.md

Standing rules for agents working in this repo. Product behaviour is documented on the
site, not here: when you need to know what the board does, read the docs; when you need
to know how to change it safely, read this file.

## Routing

Would this instruction make sense to a stranger who cloned this repo? If no, it
belongs in `AGENTS.local.md`.

A gitignored `AGENTS.local.md` may exist beside this file; if present, read it
before starting. Edits go to `AGENTS.md` or `AGENTS.local.md`, never `CLAUDE.md`
(a frozen pointer). The `@AGENTS.local.md` line below is Claude Code include syntax;
other agents read the file manually.

If private-routed content appears and no `AGENTS.local.md` exists yet, create one.
The committed `.gitignore` already covers it.

A gitignored `HANDOFF.md` may hold this clone's live working state. Read it first if
present, and refresh it when you stop mid-work.

@AGENTS.local.md

## What this is

**tsk** is a terminal task board: a queue board for capture and human-status verbs
(`open` · `ready` · `started` · `blocked` · `review` · `done`). It ships as the herdr plugin
`herdr-tsk`; the built binary (`tsk`) also runs standalone.

For scriptable board work use `tsk add`, `tsk list`, `tsk status`, `tsk edit`,
`tsk steps`; run `tsk guide` first for retry and scope-check rules. It matches the installed
`tsk`, which this checkout's `skills/tsk-cli/SKILL.md` can be ahead of.

### Product reference

Docs pages live in `site/src/content/docs/docs/`.

| Topic | Source of truth |
| --- | --- |
| Board surfaces, tabs, drawer, archive, wide slider | `board.md` |
| Task page, editing, steps, block and review sections, paper trail | `task-page.md`, `steps.md` |
| Quick-add and `tsk capture` | `capture.md` |
| Every key of every surface | `keys.md`, code in `crates/tsk-tui-ui/src/ui/input/` |
| CLI verbs, exit codes, error codes | `cli.md`, code in `crates/tsk-cli/src/cli/` |
| Terms | `CONTEXT.md` |
| Storage, env vars, update check, `config.toml` profiles, backups | `storage.md` |
| Home and paired devices: roles, `tsk serve`, `tsk join`, the board on a device, offline work, `tsk sync` | `environments.md`, code in `crates/tsk-cli/src/cli/serve/` and `crates/tsk-cli/src/cli/home/` |
| Assignee, dispatch, cleanup | `dispatch.md`, code in `crates/tsk-dispatch/src/dispatch/` |
| Runners and approvals | `dispatch.md`, code in `crates/tsk-dispatch/src/dispatch/exec/` and `runner.rs` and `approve.rs` in `crates/tsk-cli/src/cli/` |
| Install, Homebrew, `tsk setup herdr` | `install.md` |
| Packaging, release steps, installer contracts | `packaging/README.md` |
| Agent skill | `skills/tsk-cli/SKILL.md` and its `topics/` (`tsk guide`, `/docs/agents/`) |
| Coordinator skill | `skills/tsk-coordinator/SKILL.md` (`/docs/coordinator/`) |
| Exact rendered output | golden fixtures in `tests/fixtures/` (`tests/queue_board_render.rs`) |

If the docs and the code disagree, the code is the bug or the docs are; fix one in the
same PR, never leave them apart.

### Where things live

Non-virtual 7-crate Cargo workspace (`default-members = [".", "crates/*"]`):
`tsk-domain <- tsk-store <- tsk-dispatch <- {tsk-cli, tsk-tui-ui} <- tsk-tui` (root), and
`tsk-domain <- tsk-transport <- {tsk-dispatch, tsk-cli}`. `tsk-cli`, `tsk-dispatch` and
`tsk-transport` have zero `ratatui*` or `crossterm` dependency (normal or dev), and no crate has
an async runtime. Root `src/lib.rs`
re-exports every member module so root `tests/` integration suites keep their import paths.
Do not add `crates/*/tests/` directories (`tests/cli_discovery.rs` keeps root targets bounded).

| Path | What |
| --- | --- |
| `src/main.rs`, `src/lib.rs` | `tsk` binary entry (enables background backups & release checks); facade re-exports |
| `src/app/` | application orchestration split by concern: `backend/` (where a session's board is), `bootstrap`, `cleanup/`, `dispatch_flow/`, `home_picker` (which Home a quick capture is for), `home_shell` (the boards of several Homes in one terminal, with the list of all of them in `home_shell/all.rs` and who each intent is for in `home_shell/intents.rs`), `orchestrator`, `persistence`, `routing/`, `runtime`, `selection_drag`, `session` (board loop), `terminal` |
| `src/board_pane.rs` | board pane lookup, and the installed plugin's launchers (`tsk --open-board`, `tsk --open-capture`) |
| `src/open.rs` | the shell-free system opener for artifacts, behind the `Opener` seam in `SessionEnv` so tests never launch a browser |
| `src/guides.rs`, `src/announcements.rs`, `src/announcements/catalog.toml` | seeded notice tasks (kept in root so only full board open seeds them, and `parity-pty-smoke.py` reads them directly) |
| `crates/tsk-domain/src/` | pure core: `domain/` (`after`, `approval` (what the owner signs), `artifact`, `block`, `due`, `env`, `events`, `handle`, `index`, `made`, `origin`, `project`, `task`, `thread`, `time_serde`, `undo`), `scope`, `context`, `device` (a paired device's role, and the secret type that never shows), `text` (escaping, width, base64), `wrap` (the one wrap engine), `age`, `activity`, `placement` (which machine each task and project is on), `queue` |
| `crates/tsk-store/src/` | `store` (`tsk.json` format, migrations, trash), `fsperm`, `process`, `repository` (a worktree's main checkout, and `origin`), `delivery`, `devices` (Home's `devices.json` and `pairing.json`, a device's `home.json`), `homes` (a device's named Homes: which there are, which one a command is for, and every change to that), `signing` (the owner's key), `runner` (what a machine that runs agents keeps, and the doors on Home), `backup/`, `agents` (`config.toml` profiles), `spool` (a device's `mirror.json`, `outbox.jsonl`, `aliases.json`, `refusal.json` and `retry.json`), `update` (release check), `net` (shared HTTPS/PowerShell helpers), `worker_hub` |
| `crates/tsk-transport/src/` | the link to tsk on another machine: `frame` (JSON lines), `message` (hello, requests), `connection` (both ways at once, `heartbeat`), `child`, `ssh` (the one command line), `auth` (a device and its Home prove themselves), `upgrade/` (the link over HTTPS: `dial`, `listen`, `tls`, `head`) |
| `crates/tsk-dispatch/src/` | `dispatch.rs` + `dispatch/` (host seam, `claim`, launch, `record`, launcher, naming, cleanup, `pr`, `review`, `rex`, `batch`, `released`, `reply`, `route`, `system/`, `exec/` for the machine an operation runs on, with the runner in `exec/server.rs` and the way to it in `exec/door.rs`), `git_base` |
| `crates/tsk-cli/src/` | `cli/` (headless verbs, `context` for who runs one and where, `serve/` and `join` for paired devices, with `serve/rpc/` for what each role may ask, change and see and `serve/runner.rs` for a runner that is connected, `runner` and `approve` for agents on other machines, `home/` for the verbs on a device that has joined, with and without a link (`offline`), `home/route.rs` and `home/words.rs` for which Home a command is for, `home/everywhere.rs` for `--all-homes`, `parser`, `router`, `presenter/`), `setup.rs` + `setup/` (`tsk setup herdr`, `tsk setup rex`, `rex.lua`), `setup_agent/` (skill install for `tsk-cli` and `tsk-coordinator`) |
| `crates/tsk-tui-ui/src/` | `ui/` (`input/`, `mouse`, `render/`, `edit` re-exporting `tsk_domain::wrap`, `markdown`, `tier`, `board/` with `model/`, `apply/`, `draw/`, cards, commands, selector), `capture`, `linked_branches` (branches of joined machines), `save_recovery` |
| `scripts/open-board.sh`, `scripts/open-capture.sh`, `scripts/*.ps1` | Herdr launchers for a source checkout's `herdr plugin link .`; `tsk setup herdr` registers the native flags instead |
| `scripts/release.py`, `.github/workflows/release.yml`, `packaging/` | native packaging |
| `site/` | landing page + Starlight docs (Astro), shell and PowerShell installers, `llms.txt`, `board-demo.js` |
| `tests/` | root integration tests, golden fixtures, `tests/packaging/` (Python) |

## Build, test, verify

| Job | Command |
| --- | --- |
| Build | `cargo build --release` |
| Test | `cargo test` (plain, parallel; 1000+ tests, well under a minute warm) |
| Green bar | `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` |
| One integration suite | `cargo test --test integration <module>::` |
| Targeted run | `cargo test --lib` or `cargo test --test <name>` |
| Regenerate golden fixtures | `cargo test --test integration queue_board_render::regenerate_golden_fixtures -- --ignored` |
| Packaging tests | `python3 scripts/run-packaging-tests.py` (or `python3 -m unittest discover -s tests/packaging`, Python 3.11+) |
| Site | `npm ci && npm test && npm run build` in `site/` |

- To prove a change in the running app, follow `.agents/skills/verify-tsk/SKILL.md`. `.agents/skills/verify-tsk/scripts/features-for` lists the features a diff touches.

### Run the green bar

1. `pgrep -lx 'cargo|rustc'` must print nothing: a second cargo holds the `target/` lock.
   Wait; do not kill a process you did not start.
2. Run the green bar once at the end, as a single chain, not after every edit. It takes
   under a minute warm, about three after a lib change.
3. Add `cargo build --release` only before a live smoke or packaging work.

CI runs the same checks and is the gate that matters ([CI](#ci) has the split).

### Rules

- `herdr-plugin.toml` launches `./target/release/tsk`: rebuild before live smoke. A running
  board keeps the old binary until you quit it.
- `cargo test <filter>` still compiles every test binary; use `--lib` or `--test <name>`.
- Integration suites share `tests/integration.rs`. Six process-state-mutating suites keep
  dedicated targets, as do `queue_board_bench` and the site's `demo_parity` reference
  generator, so parity jobs do not compile unrelated suites.
- `autotests = false` prevents duplicate binaries: register a new suite in the shared
  harness, or as an explicit `[[test]]` when isolation is necessary. The layout regression
  test checks every root suite is registered.
- Toolchain is pinned in `rust-toolchain.toml` and matched by CI (`rustfmt` + `clippy`
  on ubuntu). `clippy::if_same_then_else` fails the bar: merge the conditions.
- Temp state dirs need a per-binary atomic counter, not just `SystemTime::now()`.
- `tests/multi_home_isolation.rs` is the proof that nothing of one Home reaches another. A new way
  to act on a Home gets a case there that ends with `Isles::sealed`, and a new place where a Home
  keeps something is one more that `leaks` looks at.
- Golden fixtures only regenerate (command above); never hand-edit the `.txt` files.
- Packaging tests: set `TSK_TEST_BINARY` to a built binary to include the installer and
  setup PTY smoke. Installer tests must isolate `HOME` and `ZDOTDIR`, never touch the
  caller's startup files.
- `npm test` validates `site/vercel.json` with Vercel's own route parser. Never edit that
  file without it: a bad pattern fails every production deploy silently.

A regression test must fail without its fix:

1. Write the test, with content that actually crosses the boundary under test.
2. Revert the fix hunk by hand. Never `git checkout <file>`: it discards every other edit
   in that file.
3. Watch the test fail.
4. Restore the fix.

### CI

- CI runs on pushes to `main` and PRs targeting `main`.
- `Verify` runs `cargo test` with debug-only `TSK_TEST_NO_FSYNC=1` on ubuntu, macOS and
  Windows x64, and on pushes to `main` also on Windows ARM64, all without debug info. After
  a merge, check that the ARM64 leg passed: no PR runs it. Windows points `TMP`, `TEMP`,
  `CARGO_HOME` and `RUSTUP_HOME` at `runner.temp`, on the faster drive.
- Only ubuntu runs `cargo fmt --check`, clippy, and
  `cargo check --locked --workspace --lib --bins`. One clippy call and one check call each
  take all three targets (Linux, macOS, Windows): the source has no `target_arch` or
  `target_env` cfg. Keep the two apart: `check` builds the shipped code without
  `test-support`.
- A PR smokes the packaging tests (`scripts/run-packaging-tests.py`) against
  `target/debug/tsk`, which `cargo test` already built. A push to `main` runs
  `cargo build --release` on every OS and smokes that binary. `release.yml` never sets
  `TSK_TEST_NO_FSYNC`.
- A push to `main` skips lint, tests and bench on a leg that already passed on the merged PR
  with an identical tree (`scripts/ci-tree-verified.sh`). It runs them when anything is in
  doubt, and when the Rust cache has no exact hit: that run saves the cache PRs restore.
- The ubuntu bench and the `Demo parity` workflow build the release profile with LTO off
  and 16 codegen units; parity also skips the optimizer. Local builds keep `Cargo.toml`'s
  thin LTO; `release.yml` uses fat.
- A site-only push skips the Rust matrix. A site-only PR still runs it (the `Verify` checks
  are required), but a change probe skips every expensive step, so each job goes green in
  seconds.
- Installer-only changes run the `Installer` workflow (packaging tests, ShellCheck, and
  native x86-64 and ARM64 Windows PowerShell smokes) on the PR and again on the push:
  gettsk.sh serves both installers straight from `main`. On PRs and pushes, only this
  workflow runs the ARM64 `install.ps1 -Help` smoke; `Verify` repeats it on x64 only.
- Only `main` saves the Rust cache in `Verify`; PRs restore it. A PR that changes the
  toolchain or a `CARGO_*` variable builds cold on every push until it merges.
- Vercel production deploys only on pushes to `main`.

### Troubleshooting

- **Slow bar on macOS.** If the bar takes tens of minutes with idle CPU, Gatekeeper is
  scanning each freshly linked test binary on first launch.
  `cp target/debug/deps/<any test binary> /tmp/x && time /tmp/x` shows seconds instead of
  milliseconds. The fix is the maintainer's: add the terminal app under System Settings →
  Privacy & Security → Developer Tools, then relaunch it and any server under it (herdr).
  Report and stop; do not keep polling.
- **Large `target/`.** Never delete anything under `target/` unasked. Cargo does not
  garbage-collect old artifacts, so the directory grows with every branch. If
  `du -sh target` is above 10 GB, say so and suggest the maintainer run
  `rm -rf target/debug/incremental` at session end, when no cargo is running (then
  optionally `cargo test --no-run` in the background so the next session is warm).
  `cargo clean` is the full reset and costs one cold build of everything.

### Isolated state

Anything that writes tasks or touches herdr config runs against isolated roots:
`TSK_STATE_DIR` for tsk; additionally `XDG_CONFIG_HOME`, `XDG_STATE_HOME` **and**
`HERDR_SOCKET_PATH` for `tsk setup herdr`. Neither the state override nor
`HERDR_CONFIG_PATH` alone isolates Herdr's running session or plugin registry. Never smoke
setup against, or relink, a daily plugin.

### Live herdr smoke

When the change touches the board, host integration, or panes, unit and render tests
alone are not enough. If `HERDR_ENV=1`: rebuild in-repo, drive the real path with herdr,
read the pane, and fix anything that only fails live. If `HERDR_ENV` is unset, say that
live smoke was not run. Wide (110 columns or more) smoke needs a full-width Herdr tab, not
a split pane; splitting the smoke pane right is the cheap way to drive it below 110 and
back.

## Docs ship with the feature

A change that adds, removes, or alters user-visible behaviour lands in the same PR as its
docs. User-visible means a key, verb, palette command, mouse target, status message, CLI
flag or output, exit code, board section, file, or env var. The agent skills count too:
`tsk-cli` is also `tsk guide` and `/docs/agents/`; `tsk-coordinator` is `/docs/coordinator/`.

In the same PR:

- [ ] The page under `site/src/content/docs/docs/` that owns the fact
      ([one owner per fact](#one-owner-per-fact)).
- [ ] The landing page (`site/src/pages/index.astro`) and demo (`site/src/scripts/board-demo.js`),
      when they show it.
- [ ] `site/public/llms.txt`.
- [ ] The README, when the claim lives there.
- [ ] `CHANGELOG.md` under Unreleased, in the right subsection (Breaking · Added · Changed ·
      Fixed; format at the top of that file, line rules [below](#per-surface)).
- [ ] The skill version, when the skill changed ([below](#agent-skill-version)).
- [ ] The docs diffed against source: keymaps in `crates/tsk-tui-ui/src/ui/input/`, palette in
      `crates/tsk-tui-ui/src/ui/board/commands.rs`, CLI in `crates/tsk-cli/src/cli/`.

Remove docs for what you remove. Docs describe only what ships; upcoming work is marked as
such.

The web demo uses bare verb keys on purpose (browsers reserve control chords); do not
"fix" that to match the TUI.

### Agent skill version

The skills' frontmatter `version:` moves **once per release**, not once per edit.
`tsk setup <agent>` rewrites an installed skill only when the version differs, so a skill
edit without a bump since the last release leaves every installed copy silently stale.

`skills/tsk-cli` and `skills/tsk-coordinator` share one version, though `tsk setup`
installs each on its own (`--cli`, `--coordinator`, `--all`, `--installed`): an edit to
either moves both `version:` lines together. The installer probe keeps one row per agent so
old installers keep working; its state counts only installed skills, so a declined
`tsk-coordinator` never reads `outdated`. The installers probe `tsk setup --help` for
`--installed` and keep the one-question flow for a release without it.

1. Find the version the last release shipped: `git show vX.Y.Z:skills/tsk-cli/SKILL.md`.
2. On the first skill change after that release, bump to one minor above it. Never go
   below a shipped version: those copies are on users' disks.
3. On every further edit while that number is unreleased, keep it.
4. After every edit, refresh the FNV-1a content hash pin in `embedded_skill_declares_semver`
   or `embedded_coordinator_skill_shares_the_version_and_pins_its_hash`
   (`crates/tsk-cli/src/setup_agent/tests.rs`). On failure the assertion's `left` value is
   the new hash; paste it in.

`skills/tsk-cli/topics/*.md` are what `tsk guide refine` and `tsk guide dispatch` print. They
are built into `tsk` and never installed, so an edit there needs no bump and no pin. The skill
keeps a short section under the same heading with the hard gates; `/docs/agents/` prints the
topic in its place.

The default prompt (`DEFAULT_PROMPT` in `crates/tsk-store/src/agents.rs`) and the reviewer
prompt (`review_prompt_template` in `crates/tsk-dispatch/src/dispatch/review.rs`) name every
command their agent needs. Never send a reviewer to `tsk guide worker`: it says to start the
task and set it to review.

## Writing docs

Every page, notice, and changelog line is written for its reader, in this shape.

### Shape

- Open with one or two sentences: what this page covers and who it is for.
- One heading per surface or task. A screen of text without a heading is too long.
- Keys, verbs, flags, options, refusal codes: tables. Procedures: numbered steps. Everything
  else: short lists.
- Paragraphs ≤ 60 words, one idea each. Sentences ≤ 25 words. No semicolon chains, no
  nested parentheses.

### Content

- Present tense, what happens. Not why it was built, not what it used to do ("no longer",
  "before, …", "now also").
- Edge cases only when a user will hit them. Exhaustive cases belong in tests.
- Quote exact output only where the reader must recognise it; one example, not the
  catalogue.
- No internals in user docs: no file paths, Rust names, store field names, store versions,
  locking, retry timings.
- Examples use the canonical tasks (T12, T202, T205) and `PR #42`. Never real task, PR, or
  review-finding numbers; issue numbers only in changelog credits.
- Words: maintainer, not owner, except for the `owner` role of a device. No brief, coordinator, golden, fixture, or invariant in
  user-facing text.

### One owner per fact

Each fact lives on one page, the one [Product reference](#product-reference) names; other
pages link to it instead of repeating it.

### Notation and terms

- Keys: `ctrl+d`, `alt+←`, `shift+M`, `Enter`, `Esc`, `Tab`, `Space` (lowercase
  modifiers, named keys capitalised).
- One name per thing: desk, project, thread, assignee, agent profile, environment, Home, device,
  role, runner, approval, dispatch, worktree, workspace, block, review, check, round, paper trail, Projects view.

### Per surface

- **CHANGELOG**: one line per user-visible change, ≤ 30 words; details live in the docs. A
  fix to something first added in the same Unreleased section is not an entry.
- **Agent skill**: workflow first (numbered), then one-line rules that link to `cli.md`. No
  human-only material.
- **In-app text** (starter tasks, What's new, starter config): shorter than the docs, keys
  in backticks.
- **Contributor docs** (this file, `CONTEXT.md`, `packaging/README.md`): the same shape;
  file paths and code names are fine here.

## Invariants

Things that look like bugs or cleanups but are load-bearing. Change them only with the
migration or design work they imply. What the behaviour *is* lives in the docs
(`storage.md`, `board.md`, `keys.md`); this list is only the *why not to touch it*.

### Store and state

- Human status is source of truth. Never auto-complete tasks from agent status. The one
  automatic status change is a `ready` task whose last `after` prerequisite became done: it
  starts through `dispatch::start_route`, like any start. Undoing a reopen back to done
  releases nothing: the release belonged to the original done.
- A done and the starts it releases land together. Every done path (board, cleanup card,
  missing-worktree converge, CLI) saves through `save_releasing_planned` (the board, then
  launching off the event loop) or `save_releasing_with_host` and its CLI twin, which decide
  the release under the save's lock on the merged state, never a stale copy. The done and
  every released start share one save and one undo entry.
- The host is asked about released tasks after that save (`PlannedRelease::ask_host`), never under
  the store lock: the answer changes the message, not what was saved.
- A released assigned task's agent launches after that save; a failed launch puts the task
  back to ready unless its status changed meanwhile. Quit waits for the launches. The
  mechanism is in the doc comments of `crates/tsk-dispatch/src/dispatch/released.rs`.
- Board host work (dispatch launches, released launches, replies, workspace closes, cleanup card inspections,
  merged checks, the update check's mark) runs off the event loop through the
  `DispatchHost::begin_*` seam and wakes the board through `tsk_store::worker_hub`. An inline
  host must land the work before `begin_*` returns, which the tests rely on.
- A delete drops its number from every other task's `after` in the same undo entry
  (`UndoEntry::SetAfter` leaves); trash purge drops leftovers as bookkeeping. A number no
  live task carries waits on nothing. A delete never rewrites a task already soft-deleted:
  its own delete's undo entry must keep matching.
- The projectless scope displays as `desk` but serializes as `global` and is
  `TaskScope::Global` internally. Do not rename either without a store migration.
- Existing task scopes never move when scope resolution rules change.
- A project that is only on another machine has a `tsk-env://<env-id>/<path>` key. `scope.rs`
  compares it as text and never asks the local disk: the same path here is another directory.
- A `tsk-proj://<uuid>` key belongs to no one machine: its record alone says where the project is,
  the board's own machine included. Ask `scope::is_local_project_path` before a key goes to the
  disk or to git, and take the directory from `checkout_for`. "Not a remote key" is not enough. The
  directory of a checkout leads back to its project, or work there would start a second one.
- A project may have several checkouts on one machine, and the first is where its tasks run there.
  `add_checkout` only notes another: no request of a device moves where the tasks run.
- `origin` is a hint for finding clones, and only that remote is read. Anyone can write any address
  into a clone: it never allows a launch, a path or a change. One a person set (`by_hand`) stays.
- `board_generation` is made by `TaskStore::ensure_board_generation`, never by a migration: two
  loads of an unsaved document have to agree. A whole-store restore replaces it, so changes queued
  for the board before are not taken for changes to this one.
- `after_ids` names prerequisites the board has not numbered. An id it does not know is waited on,
  unlike an unknown number: its task may still be on its way. A save moves each to `after`.
- `env` is absent for the board's own machine, so a one-machine store carries no environment
  key. Reading the environment id (`backup::known_env_id`) never creates one; only a backup,
  `tsk serve` and `tsk serve pair` do.
- `ssh` gets one fixed command line (`tsk_transport::ssh_home_command`): a connect timeout, the
  destination after `--`, and a checked, quoted path of `tsk`. Task text and every other value travel in messages.
- A connection sends and serves nothing before the other side's hello passed the version and
  machine-id check. The id of a machine that is gone stays on its tasks and checkouts: clearing it
  would run them here.
- Only a connection's writer thread touches its stream, and a request keeps its place until the
  writer takes the answer: a peer that stops reading then costs a bounded queue and loses the
  connection, and never blocks a caller past its timeout.
- A verb reads who runs it, from where and on which board from its `InvocationContext`, never
  from the process.
- `home.json` or anything kept in `homes/` is what makes a machine a joined device. With it no command and
  no board opens a store here, not even an empty one (`cli::home::resolve` is asked first), and one
  that cannot be read is an error. `backup`, `clean`, `dispatch`, `focus`, `restore`, `trash` and
  `list --deleted` refuse there.
- A verb on a device is the verb of Home on a copy (`HomeSession`). `Made` is what it changed and
  `home/translate.rs` says it as typed changes. That file names every field of `Task`: a difference
  it has no word for refuses the whole change, which would otherwise seem saved and be lost.
- A change that Home finds overtaken runs the verb again on the board as it is now, never the change
  itself: the verb decides on what is there.
- `Change::Undo` names the entry that was seen as the last one, and `Change::ProjectTitle` the title
  that was there. Home refuses when another one is by then: neither has a revision that would tell.
- What is sent again after a lost answer has to be recognised (`translate::is_there`), and only that is
  looked for (`HomeLink`: `unanswered`). By then who and when are Home's words. They are taken over
  where Home signed for this device, never where someone else said the same: that is `task-changed`.
  Two devices of the owner's are signed the same, so a reply and a record must also have the id they
  were given here (`Reply::id`, `Block::id`). Home keeps it.
- An undo or a title whose answer was lost goes again only while Home still shows what it was made on
  (`HomeLink`: `undoing`, `titling`). An undo beneath something newer is refused, never made of that.
  A title that was changed and changed back looks untouched: sent again it names the board it was
  seen on (`board_version`), which Home compares under the lock. One that is there is not sent.
- An undo entry of a title or of a name on the assignee picker has a `nonce`: without a revision, the
  same thing undone and done again would be the same entry to whoever saw the first.
- A named Home has a directory of its own (`homes/<slot>/`), laid out like the state directory of a device
  with one Home. `HomeSession`, `HomeLink`, `Keeper` and `OwnerKey` get that directory and know of no
  other. `config.toml` and `update.json` stay in the state directory (`BoardBackend::machine_dir`), and
  neither names a Home: `config.toml` is pushed by backups.
- With named Homes, `home.json` in the state directory is a list with version 2, which an older tsk
  refuses. `read_home` fails there and never gives `None`: whoever began before would open a board.
- `ClientRoot::resolve` refuses rather than guess, and a `TSK_HOME` that names none never falls back to a
  board here.
- Which Home a command, a board or a quick capture is for is found by `home/route.rs` alone, before anything
  is asked, sent or run. It reads the list of Homes and the kept copies, without a lock
  (`spool::read_mirror`). Never open a session to find it: that sends what waits, and tells a Home that has
  nothing to do with the command.
- A repository that no Home has goes to none, also not to the default Home: a new task would tell that one
  where the repository is and what it is a clone of. A copy that cannot be read stops the guess. Nor does
  the default one hear of a task for a project by a name that is not on its board.
- A sole named Home needs `Claim::Here` for an unqualified repository or project path. A forgotten
  Home may have had a clone with the same origin. Keep no record of it. The board withholds the
  directory until `Routed::hear` confirms the checkout. An unnamed Home keeps its automatic routing.
- How a board knows a place is a `Claim`: `Here` for that very checkout, `Origin` for a project with the same
  address. `Here` wins the choice of a Home. And it alone lets a Home be told of a place that another one
  has: anyone may have a project with that address, and it says nothing of a checkout of somebody else.
- A Home is never told of a directory that another one has (`Others::objection`). `Routed::launch` is then
  `None`, for the board and quick capture too. A session gets its place from there, never from the process.
  Only a relative path that a person typed, and `project link` without one, go by the directory of the process.
  Only a person who names both, the directory and the Home, has it told (`check_out`). `check_told` refuses
  before the first dial, for directories, files and every project of a plan. The name of a file tells of every
  directory above it, so `Launch::around` goes on above a repository.
- What a plan is about is read from the items that `add::sound_items` leaves, by the rules of `run_plan`
  itself. It takes a task of any Home for one: were it stricter than the run, a directory would pass unseen.
- The kept copy of a Home may be older than its checkout. `Routed::hear` looks again on the board that came,
  for a command, a quick capture and a board alike.
- With several Homes and no `TSK_HOME`, one terminal has a seat for each (`HomeShell`). A seat is a whole `BoardSession`:
  its own link, state, model, watch and save recovery. Two states are never merged, and nothing goes from
  one seat to another but the size of the terminal.
- The owner's name is one value for each thread. Whatever reads or paints a board on a device goes through
  `BoardSession::scoped` or `as_owner_of`, with the name of its own Home. Never call `set_owner_name` there: a seat
  behind the one that shows would rename the owner on it.
- Which seat shows first says nothing of who hears of the directory (`route::boards`). A seat has it only with a claim
  of its own, or when `--home` or the directory itself led to it. In a repository that no Home has, the list of all Homes
  shows, and all of them are at their desk.
- The list of all Homes (`AllView`) is made of each seat's own `QueueView` and never of a merged state. A seat makes its
  rows under its own name and places (`Seat::with`): rows are kept, so one that is made outside of that stays wrong.
- A row, a click, a mark, a fold and a project there are a slot and an id. Two Homes may have the same id, number, title
  and conflict number, as a restored copy of a board has. Never look one up by its id alone.
- One seat has the cursor of that list, and does what is asked with its own session. `intents::on_list` says who each
  intent is for, without a `_`: a new one is decided on there. How the list is looked at (`Lens`) is all that goes from it
  to the others. Each seat has two views, for the list and for its own board, and they never share a selection. It is
  kept as a board closes (`Seat::lens`) and while the board of one Home shows (`AllHomes::lens`), and is never for the latter.
  What the list led to is one Home's: a kept one is of the tab that it was on, never of one project (`Lens::on_the_list`).
- A verb there is for the task that was seen, or for none (`NO_LONGER_HERE`). What comes to its place may be another Home's:
  a click compares what was under it as the button went down, and a save what the store has by then.
- Marks are in one Home. Each way to mark asks `other_marks`, and a verb looks again (`marked_at`).
- `ctrl+u` on the list takes back the very entry that this terminal made last (`AllHomes::done`: a slot and the name that
  Home gave the entry), never what that Home has last by then. `undo_target` alone says what it is for, for the key and
  the palette. An entry that nobody can tell from another terminal's is kept without a name, and refuses. So is one of a
  change that was sent twice, or whose board is a later one than Home made of it: by then the new entry may be of whoever
  did the same again. One of no task (a title, a hidden
  name) is known by its word alone, and only while the board has what it says (`link::own_entry`).
- No plain `Undo` runs on the list (`UndoElsewhere` in the orchestrator): it is for whatever is the last thing there. The
  undo of a delete notice names its Home (`UndoDeleteIn`), and the notice goes once that entry does, from every seat, view
  and project beside the list (`forget_said`).
- A delete notice is only for the last change of its Home. Whatever is done or taken back there from this terminal takes
  the others down, also on a view that does not show (`HomeShell::end_notices`), and so does what has no entry to take back
  (`Past::Changed`: a change that waits, a conflict that was settled). On the list the click looks again (`Done::has_notice`).
  Two views of a Home never say that of two deletes.
- On the board of another machine the click is never a plain undo (`BoardIntent::UndoDelete`). `RemoteBoardBackend::undo_delete`
  names the entry of that delete, as another terminal, or a change that waited, may be the last by then. A refusal for good
  ends the notice. One that may pass keeps both, so the next click is for the same delete. On a local board it is `ctrl+u`.
- What may pass keeps that entry, and only what Home refuses for good drops it (`link::ends_an_undo`). One of a closed Home
  stays the last: an older one, of another Home, is not what a person means then.
- An archived row is restored by `ctrl+u` only when a person went there (`is_led`; a press is going there), and only while
  the store still has it archived. The cursor of a deleted row goes on to one that nobody chose.
- A new task on the list is for the Home that `route::add_to` says, or a person is asked before anything is typed. The
  default one is never told of, nor gets a task for, a repository that no Home has.
- A `SyncTrouble` has the slot, the `Link` and the number of its change, and is compared whole: two Homes have a change 5.
- What one board says on the row of another has the slot of its Home (`say_of`, `Said`, `DeleteNotice::of`). A Home that
  closes is forgotten on every seat, in both views and under a shorter message (`forget_home`), before anything else is said.
  A new place for such words belongs there.
- As a board closes under the list, and as another seat shows, what the mouse began and a key that waits for its frame are let
  go (`drop_input`): they were for rows that are gone.
- A project on the list is clicked by `project_row_id` and never by its place, which is another one's after a refresh.
- A Home without a board to show has a closed seat: an empty model that takes no draft
  (`BoardModel::set_home_closed`), so its board can take that place at any time.
- A Home that says no closes its seat at once, whatever is open on it (`Failure::closes_the_board`, for a code that nobody
  knows too). Only a file, a queue or a length in the way does not. A draft that began empty is kept by itself, to the
  letter (`BoardModel::typed_text`). A field that the board had filled in goes with the board, edits and all. Never compare
  the two to keep what was typed: parts of the board's words would stay on the screen and get to the clipboard. A new place for typed text belongs there.
- A link that was refused stays so until its Home lets the device in, also when nobody answers after that or a store is busy
  (`Shared::failed`, `Failure::holds_the_board_closed`). Else the kept board would come back with the end of the network, and
  nobody may have looked in between. Only what a network in between can say ends with it. It is in memory only.
- An open link that is refused, as it looks or gets the board, is let go: only a new one tells whether the device is let in.
- The pane that a board was opened from may be about another Home. Its selected text is a title only for a seat with that
  directory, and for a quick capture, which is of that text.
- The switcher searches names alone. How a Home is doing changes under the cursor, which stays on its Home.
- The shell never waits for a Home once it is on the screen. All links open at once, and each has `OPEN_PATIENCE` before its
  kept copy shows.
- An open board asks once more before it tells of its directory (`Guard`), and the picker compares the slot
  and the id of what it showed: names and claims change while they are open.
- `approve` and `sync resolve` need a Home that somebody named (`Needs::Said`). On a board it is the one whose name
  the header or the page shows, the palette and the answer say it too, and it signs with the key in that seat's `home_dir`. Each Home has its own
  `owner-key.json`, and the text that is signed begins with the Home and its id: the digest of one is
  never that of another.
- `--all-homes` runs one session for each Home, and none is told of another or of where the command was
  given. One that failed is an error in the answer, never an empty list.
- A plan is read once, before its Home is looked for: its projects say which that is, and whoever pipes it may
  take their time. It is refused whole when it is for two Homes.
- Every change to the Homes goes through `ClientRoot::locked`. It writes `homes/pending.json` first, and
  replaces `home.json` in one step. That file alone says which Homes there are: `settle` finishes or takes
  back what was noted by it. Without the note nothing of a Home is ever removed. With it a slot goes only
  when it was never listed, or once its own `home.json` is gone or the list leaves it out. Nothing goes
  while `home.json` is of a newer tsk, nor for a note that the list contradicts.
- A Home that goes (`forget`, or `--replace` by another one) loses its `home.json` first, while its send,
  spool and key locks are held. Whoever waits for those then finds no Home, and keeps nothing there that
  would be deleted. For the same reason `OwnerKey::read_or_make_of` never makes the directory again.
- Another Home by the same name gets a new `homes/<slot>/`, also when nobody can read which Home it was. In
  the old one it would sign with the key of the one before.
- The entries of `homes/` are synced before `home.json` lists a slot. On Windows `homes/` and each slot
  have an access list of their own (`fsperm::ensure_owner_only_dir`).
- Giving the unnamed Home a name copies its files under the send, spool and key locks, so a change is
  in the copy or is refused, never in an outbox that nobody reads.
- `TaskStore` makes no `tsk.json` on a joined machine, under the lock that `tsk join` holds as it writes
  `home.json`. Of a machine with named Homes `backup::run` pushes nothing.
- A machine with `runner.json` has one Home, without a name: its approvals and dispatches are of that one.
- `tsk join` writes `home.json` under the store's lock and only while there is no `tsk.json`
  (`TaskStore::while_there_is_no_board`): the code may take minutes to type.
- Whoever only ran out of time waiting for a board on its way never ends the link (`Shared::fetch`).
- A wait of `HomeSession` hangs up on a Home that says nothing for `ANSWER`: only a new link tells
  whether it is there. One whose own time was up before that (`Waited::CutShort`) says nothing
  against Home.
- Where a command was given on a device leads to a project through `home/place.rs`: by its checkout,
  then by its `origin`, always from the main checkout of its worktree. The device says where it is,
  and Home alone decides which project that is. A new one is called after its directory, or `api-2`
  when that name is taken. With `NewCheckout::new` a person chose the name, and a directory or a
  repository that has its project is refused.
- Home asks git again for a project that had no `origin` (`serve/origins.rs`), once its `.git/config`
  is another one or a minute went by: nothing in the store says that a remote was added.
- A device works without its Home only when every way there is out of reach (`Failure::may_pass`). A
  Home that said no (`revoked`, `wrong-home`, `board-restored`) and a way that is not safe
  (`redirected`, `not-secure`) end the command: the kept board would hide that. So do another host
  key at `ssh`, and a hello of another machine or protocol.
- A Home that let this device in no more (`revoked`, `board-restored`) is noted in `refusal.json`,
  and the kept board stays closed until Home lets it in again (`Keeper::heard`, `Keeper::entered`):
  leaving the network would open it otherwise. Of several ways it is told before any other failure
  (`home::says`), or it would not be noted. Nothing proves who refused, so the outbox stays. What
  a network in between can answer (`redirected`, `not-secure`) is not noted.
- The ways to Home are its `https://` addresses, which share `CONNECT_TIMEOUT` between them
  (`tsk_transport::race`), then ssh. That time is for getting there only, never for what was sent.
  The first address that works is taken, also when a later one is quicker. A later one starts once
  the one before failed or took its share of the time, so the last still has its turn.
  An `http://` address is never dialled, and no address comes from what a server says.
- What a device keeps belongs to one `spool::Link`: Home, history of its board, and device. A copy of
  another link is never shown. An outbox of another one that still has changes is set aside.
- `mirror.json` is the board exactly as Home sent it to this device, so the role filter of
  `rpc/view.rs` is what keeps a worker's file to its own tasks. Never write a board put together here.
- A change made without Home goes through `rpc::rehearse`, Home's own rules, and into `outbox.jsonl`
  under one hold of `spool.lock` (`Keeper::queue`). `Change::cannot_wait` names every one that may not
  wait. It is kept with an `operation_id` and with its tasks as they were (`TaskBase`), and is measured
  there: one that is too long to be sent would be stuck for good.
- The oldest change goes first (`with_send_lock`), as `replay` and never as `change`. One that Home
  does not take stays first and stops the others. It is never dropped, forced or sent past by itself.
- Nothing is applied twice: `Board::replay` counts a change (`EnvRecord::applied_seq` and `last`) in the
  very save that makes it, and knows it again by its `operation_id`. That is asked before the role is
  looked at: what is there already must not be told as refused. One that left nothing to make is counted
  too. A refusal or a conflict is not, or it could not come again.
- `EnvRecord::last` holds one change alone. That is enough because a device goes on only once the one
  before was answered. A number that was used by another change (`Admission::Behind`) says that the outbox
  was lost: the device numbers what waits past it (`spool::number_past`).
- `merge_environments` takes the disk's environments, so a count set on a copy of the state is only saved
  through `DomainState::env_counts`.
- `rpc/merge.rs` compares three ways, by what a field says and not by revisions or clocks: what only one
  side changed is taken, what both changed is a `Conflict` and changes nothing. A new field of a task that
  can be changed from elsewhere needs a `Field` there. It runs before `make_all` and the judge, which look
  at the merged result like at any change.
- Assignee, base, env and project are one thing in a merge, and with title, notes, steps, `after` and
  status they are one for a task whose agent starts by itself (`SETTINGS`, `LAUNCH`): two halves would
  launch what neither side chose.
- A task that is not on the board, or not for this device, is a conflict in the same words
  (`Field::Task`). Nothing makes it again, `--keep-mine` included.
- `--keep-mine` (`home/sync.rs`) only puts what Home had in the conflict in the place of the base. Home
  compares again, so what is changed there after that is another conflict. Only the parts in conflict are
  taken, and what an agent starts by: the rest may have grown past what can be sent (`rpc::can_be_sent`,
  which is asked at the end). It writes nothing unless all of the change can be kept. What is offered to a person comes from `keep_mine` itself, tried on a copy.
- Ticks and replies go by their place on the open record, and new words by the record that is open. A base
  gets another record only through `merge::on_record_of`, which finds the reply again by its id, or says
  that it is about something else there. Without that a change from here lands on someone else's reply.
- A conflict that nobody settled stays the one that was told first (`offline::still_shown`), also when Home
  went on since or refused for something else in between. `--keep-mine` names no conflict, so a newer one
  would be written over by someone who never saw it. One that left no choice but to drop the change is
  replaced: a task that was deleted may be back, and `--keep-mine` was never offered for it.
- A change that was stopped is noted in `retry.json` before it is sent again, and the note goes once the
  answer is written down (`Keeper::answered`). While it is there nobody may drop the change: Home may have
  it. `spool_stamp` leaves that file out, or each retry would be news and be followed by another at once.
- `rpc::is_bounded` looks at a replay before any lock is taken. The lists in a base are bounded together
  (`MAX_BASE_ITEMS`) and not one by one: a task gathers more steps and replies than a change may name, and
  its title could not be changed offline then. `rehearse` has the same bound, so nothing waits for good.
- Only a change that Home said no to can be settled. Any other may be there already. The card gives back
  what it showed, and nothing is decided when that is another conflict by then.
- `settle` puts what Home has of a change in the base of those that were made right on top of it, only for
  the fields that the change said. For any other field a later change meets Home's as it is.
- What Home said to a change is written once (`spool::change_waiting`): a file that changes at each try
  looks like news to `HomeLink`, which would send it all again at every look.
- A set-aside outbox is never written over (`free_name`), and `tsk sync status` reads all of them. It opens
  no board, so it works for a device that Home let in no more.
- The kept board has a numbered task only while Home's last copy has it (`lay_over`): one that is
  gone from there was deleted, or is another machine's by now. The change made on it still waits. An
  open board drops it too (`DomainState::is_copy`), as a worker is not told how far the numbers got.
- A kept change shows every field that it does not set as Home's last copy has it (`offline::follow`). The
  task then has a revision made of both, or an open board would take the one for the other. It shows
  no more than the role in that copy may see (`view::as_seen_by`): it may have been made in another role.
- A copy without a number (`revision` 0) is shown and never kept. The names given here go on it too.
- A damaged `aliases.json` holds nothing up: the names of tasks that wait are made again, never as
  one that another task in the mirror or the outbox may have. No error quotes a file of the spool.
- `HomeLink` reads `Keeper::stamp` before what it stands for: before a change is kept, and before
  the waiting ones are sent. Read after it, what another command keeps in between stays unseen.
- A board opens on what is kept once its patience is over, and the link goes on opening
  (`HomeLink::wait_no_longer`).
- A change leaves the outbox once a board shows it that was asked for after its answer
  (`Mirror::applied_seq`, read before the request).
- Outbox numbers only grow, also when a device is paired again.
- `L-<hex>` is a name and never a key: `Task::handle` is not stored, and changes name a task by its id.
  A name that was given stays that task's (`aliases.json`), also once it has a number.
- Copies are ordered by a number given under the same lock as the read of the store
  (`spool::number_copy`), never by `applied_seq`: that one does not move for the board's own edits.
- A board session reaches its tasks through `BoardBackend` (`src/app/backend/`). Whatever runs
  something for a task takes `local_store()`, a `TaskStore`, so a board shown on another machine
  cannot start it. Such a session has no terminal host, router or background work either.
- The version of a served board names its store and its settings (`config.toml`), and is read before
  the document. Read after it, a save in between would never show there.
- TLS uses `rustls` with the `graviola` provider, named in every config and never the process's
  default. It needs only `rustc`. `ring` and `aws-lc-rs`, also as dev-dependencies, run a C
  compiler for each target and break the lint of all three from Linux.
- `upgrade/listen.rs` binds 127.0.0.1 only. It refuses Tailscale Funnel, an `Origin` header and an
  unknown `Host` before it looks at what is asked for. A caller keeps its `Slot` until it proved
  who it is, or until the thread that works for it has ended: `admit` gives up on it earlier.
- `upgrade/tls.rs` holds the TLS state only for bytes in memory, never while it waits for the
  socket, and only its writer sends.
- A socket of `upgrade/` ends through `Socket::end`. Winsock's `shutdown` leaves a call that
  already waits waiting, so a plain `shutdown` leaks its thread on Windows, and only there.
- A device gets in through `tsk_transport::admit` alone, over HTTPS and `tsk serve --stdio` alike,
  before the hellos and before a frame longer than 4 KiB is read. Loopback, an ssh login and a
  `Tailscale-User-*` header prove nothing.
- In that exchange Home proves first that it has the digest of the secret, and only then the device
  sends the secret, under a mask that takes the digest to make. The other way round, whoever got
  the port of a stopped server would learn something.
- Both sides bind the exchange to Home's `https://` authority, each as it knows it by itself: what
  was dialled, and what is served. Someone who passes the frames on from an address of their own
  fails there, so that address is never kept. Over ssh it is `None`: ssh has checked the host.
- Home's welcome is proven with the secret, and a new token crosses under a mask made with it.
  Whoever is in the middle at Home's own address can neither read the token nor change the welcome.
- The exchange protects no more than itself. What follows is protected by TLS or ssh, up to Home's
  loopback port: a process that takes that port's place can read and change it.
- What a device proved holds for the board it proved it to. Its `generation` in `devices.json` is
  Home's word, never the caller's, and is compared at every step. The save that takes a device in
  holds the store's lock as well (`TaskStore::while_generation_is`), so no restore comes between the
  last look at the board and the change. Always `devices.lock` first, then the store's: nothing that
  holds the store's may wait for `devices.lock`.
- Whoever is on the way in waits for both locks until the deadline of the exchange, and the time is
  read once they are there. The change then has to pass the `ExchangeGate` right before it is
  written, and the timeout has to pass it before it hangs up. Only one of them can: a caller that is
  gone uses up no code, and one that is let in still gets its token.
- `devices.json` has the digest of a token and never the token. It is written, like `pairing.json`
  `home.json` and every file of `signing.rs` and `runner.rs`, through `write_secret_file`, which gives it an access list of its own on Windows
  and refuses a volume that keeps none.
  A secret is a `device::Secret`, and no error quotes one of these files.
- A pairing attempt counts when it starts, not when it fails, or many at once would get past the
  limit. A code is used up before its device is written.
- Making a code, listing and revoking devices have no RPC method, and `tsk serve` refuses on a joined machine.
  A running server learns of a revoke from the file, and each request asks it again.
- `serve/rpc/` is the one place where a paired device's request is decided, over HTTPS, over ssh and
  for a change that waited (`Board::replay`, by the role of today). `Operation` and `Change` name what
  there is, with `deny_unknown_fields` on every part. `Change::needs` names the least role for each, so
  a new one is decided on there.
- It takes a `Caller`: the device that proved itself and the board it proved itself to. The role is
  read from `devices.json` before anything is done, and again under the locks of the save.
- A change holds `devices.lock` and then the store's lock until it is saved (`Board::save`). A revoke
  that has returned is then never followed by a change of that device, and a restore never comes
  between the look at `board_generation` and the save.
- What a device reads is loaded first, and then the device is read from `devices.json`
  (`Board::look`), role included. The other way round, a revoke and a save in between would show it
  what was saved after. In this order no lock is needed: it was still a device after the board was
  read.
- An answer to a change is measured before the save (`fits`), and has each task once. One that is too
  long for a frame would tell the device of a failure after its change is saved.
- No device makes the board too long for a frame (`stays_readable`): it would be lost to all of
  them. The owner's view of it is measured before each save. One that is too long already may only get
  shorter. The lists in a change have 256 entries at most (`Change::is_bounded`), and name a check or
  a step once. A request ticks 256 of those at most: each stays on the task as an event.
- A device's machine on the board is `Device::machine`, made from the id that Home gave it. The
  `machine_id` of its hello is its own word and decides nothing. Only `tsk serve revoke` ends a
  device.
- A worker has the tasks that Home wrote down as its own: a live dispatch on its machine, else the
  task's own `env`. A project that is only there makes nothing its own. Only those does it change
  (`Viewer::works_on`), and nothing on one that is done. The tasks right before them it
  reads. Any other task answers `unknown-task`, like one that never was, and what it reads does not
  name one either (`TaskView::leave_out_hidden`).
- Nothing in `serve/rpc/` reaches an agent, a terminal host or git on Home, for the owner's role too. A
  start is a plain status change, and a released task with an agent stays ready
  (`save_releasing_elsewhere`). Two things go on to a runner. A released task that the owner approved
  for one launches there after the save (`Board::launch_approved`), and `check-base` asks one for its
  branches. Neither has a word from whoever asked in it but the name of a base.
- `rpc/judge.rs` looks at what came of a worker's or an editor's change, not at what was asked: no
  dispatch record, no owner's words, and no ready task whose agent starts by itself is different. Such
  a task also stays on its machine when a checkout is noted. A record that the owner opened stays as
  they left it, what is empty in it too: it is signed with their name.
- The views in `rpc/view.rs` take each record apart field by field, so a new field is shown or left
  out on purpose. Never send a `Task`, a `Dispatch`, an `UndoEntry` or the document itself.
- A worker's or an editor's change is signed `<device>` or `<device>/<agent>`, never with a name of
  the owner's, and leaves no undo entry: `ctrl+u` at Home stays the owner's.
- Whoever saves only notes the new version and wakes the links (`Live::saved`), under `devices.lock`,
  so that versions are noted in the order of their saves. Each link tells its own device on a thread
  of its own: `Peer::notify` waits for a device that stopped reading.
- A device that watches is told each version that this server saved, up to the last 64. What another
  process saves is only seen by a look at the file every 250 ms: of several saves in between, the
  last one is told.
- No request of a device is answered before it is among those that are here (`Session::arriving`).
- Presence says whether it is `complete`. `tsk serve --stdio` knows of its own link only, and a worker
  is told of itself only: whoever is missing there is not known to be offline.
- `tsk serve` holds its route by a `tailscale serve` in the foreground: tailscaled keeps that apart
  from every other route and drops it with the command. Never `--bg`, `off` or `reset`. The route
  goes before the loopback port does. A `process::Leash` ends the command when tsk is killed.
  On Linux the system does as well, when the thread that started it ends: `Route::open` and `keep`
  stay on one thread. The watchdog is run by any `sh`, so signals are sent with `kill -s NAME --`:
  `dash` takes no `--` after `-INT`.
- The listener takes its first caller only after the route is there and Funnel was seen to be off
  with it. Whoever came earlier waits in the socket.
- No link of `tsk serve` prints: it leaves a line in `serve/log.rs`, which drops what does not fit.
  A terminal that is held would otherwise keep a revoked device connected.
- Raw TCP Funnel puts no header on what it passes on, so only `AllowFunnel` in the serve status
  tells of it, at each look for the new route and every 15 seconds.
- An open board and a running `tsk watch` stay with the Home they began with, also when this machine
  joins another one: `HomeLink` keeps its credentials, and `HomeSession::watch` compares `home_id`.
- A device's board never writes a `tsk.json`. While Home is away it shows the board that is kept here,
  and its thread sends what was made on that once there is a link. With a Home that said no, or
  nothing kept, it is `read-only`.
- Paths of a board on another machine are text (`scope::with_projects_elsewhere`): the same path
  on this disk is another directory. This machine's own project is found by its environment id.
- The machine a board is looked at for (`BoardModel::view_machine`), where a task is sent (`Task::env`)
  and where its agent runs (`Dispatch::env`) are three things. Looking never writes one of the others.
- How a link is doing is never in a file. Who is there is what `tsk serve` answers now, and what
  failed in a session is in that session's memory only.
- Archive is a flag, never a move: archived tasks and projects stay in `tsk.json`.
- A save drops a local task the disk no longer has only when it is unchanged here and was
  numbered there (`drop_tasks_trashed_elsewhere`): another process moved it to trash. Unsaved
  changes, restored deletes, and new tasks stay.
- An agent's hand-back (`block`, `review`, and their edits) pushes no undo entry, with artifacts
  or without: it would take over the person's `ctrl+u` and let their last delete go to trash.
- Store format is versioned (`STORE_FORMAT_VERSION`). Any schema change bumps it and adds
  a `vN → vN+1` step to `MIGRATIONS` in `crates/tsk-store/src/store.rs`. `deny_unknown_fields` stays on
  `Task` and `DomainState` so an older binary refuses a newer file instead of dropping
  fields. Migrated loads write `tsk.json.v<N>` beside the live file on first save.
- `DomainState` tasks are private `Arc<Task>`s behind accessors. Every change goes through
  one that drops the cached `DomainIndex` (`tasks_mut`, `task_at_mut`, `update_tasks_where`,
  `task_mut`); a direct write would leave lookups and dependents stale.
- Trash (`trash.jsonl`) is durable before the live document loses a task, is rewritten
  atomically, and readers dedupe by id and skip torn lines. Nothing on the board reads it.
- A bulk verb on a marked set is one domain transaction, one save, and one undo entry
  (`UndoEntry::Batch`, store v5). Never persist it as per-task entries: one `ctrl+u`
  reverses the whole set, and a stale batch refuses without touching any task. The one
  exception is a start that dispatches: its launches land one by one and are not undoable
  (see Assignee and dispatch).
- A missing `tsk.json` beside `tsk.json.1` is `StoreError::Missing`, never an empty board: two
  saves from empty would replace both copies. Only a state that was read from the lost file
  (an open board, a launch under way) writes it back.
- A store that cannot be read never ends an open board: exiting would drop its drafts and any
  launch under way. `load_baseline` (`src/app/runtime.rs`) refuses the key instead, so call it
  before the key changes anything in memory. `BoardModel::set_store_trouble` holds the reason,
  and only a read that succeeds clears it. It hands the reason to the Projects preview too, a
  board of its own that paints its own status row.
- The pushed `config.toml` is rebuilt from keys and values alone
  (`backup::config::without_comments`): a comment can hold a secret nothing can recognise.
- The state dir must be a real directory on a local disk (flock plus rename replace);
  permission hardening refuses a symlink rather than chmodding its target. Host-injected
  `HERDR_PLUGIN_*` dirs are ignored on purpose.
- Search is an in-memory filter over `DomainState`. Do not migrate to SQLite until open
  or save is felt-slow, or the file is regularly above ~10 MB.
- Starter tasks and announcements seed on the full board open only, never quick capture,
  the CLI, or the installer, and dedupe by catalog id so a lost `delivery.json`
  converges. `src/announcements/catalog.toml` ids are positive and increasing in file
  order and the changelog link lives in `notes`, never `title`; the parser refuses
  otherwise. Append one entry per release worth a board notice.

### UI

- Mutating verbs always take Ctrl. Bare letters do nothing unless they carry a bare
  route; the keymap resolves one letter by modifier class (`d` drawer vs `ctrl+d` done).
  The one exception is `alt+↑`/`alt+↓` (move the selected step on the task page): macOS
  takes ctrl+arrows for Mission Control. Do not add another non-Ctrl mutating chord.
- Mono modifiers only, no colour, at every width. There is no theme module.
- Text wraps, never truncates. One wrap engine (`tsk_domain::wrap::wrap_text`, re-exported by
  `ui::edit`) feeds every surface; `escaped_draft_rows` remains only for single-line
  Title/Thread editors.
- The standalone capture screen has no production caller and stays that way, but the module's
  `CaptureField` and `TITLE_REQUIRED_MESSAGE` are live and the file stays. Creation detail
  lives on the task page and the expanded quick-add draft owns the whole frame.
- `Enter` on a stored step is `ToggleStep`, resolved at the keyboard boundary in
  `src/app/routing/` so the save baseline loads first.
- `map_edit` and `map_board_form_key` share `map_form_edit_key`. Save-recovery
  `r`/`c`/Esc must reach Retry/Cancel even if a form is allocated (`src/app/routing/`
  allowlist).
- Help is a presentation override, not the underlying input state. Checks such as
  `has_unsaved_work` use `base_mode_without_help_or_search`; its scroll horizon is measured in
  wrapped screen rows recorded by the renderer, never unwrapped catalog rows.
- A centered overlay in wide split owns mouse input across the whole frame before the
  focused-column gate runs; otherwise its task-column half is visibly inert.
- A form and its input mode must outlive the save call. Never clear the form or switch
  mode before the persistence boundary confirms: a cancelled failed save otherwise
  leaves an edit mode with no form, which no key can escape.
- A task page saves a `TaskEdit` of the drafts that differ from the form's `task_snapshot`,
  never a field the user left alone. The stored task is merged first, so the store's revision
  guard cannot see a conflict: that snapshot is the only record of what the user started from.
  A sync goes through `BoardForm::follow_task`. Replacing it with the stored task takes every
  draft as meant for that task, so only a landed save, a cancel, or a refusal the user has seen
  does that.
- The project picker paints and acts on one list, `ProjectPickerState`, which
  `sync_from_domain` refreshes. Never rebuild the options while painting.
- A drag copies by position, never by matching text. Painters declare what can be copied
  (`QueueHitMap::copyable`) and which rows scroll (`scrolled`), for the focused column only.
- Anything painted on the status-row slot hides `status_message`. A surface living
  there owns its own refusals and clears them on close, or the message is invisible and
  then leaks onto the board afterwards.
- Selection may only rest on a row the current lens paints. `seed_selection` and
  reanchor fallbacks must never pin an invisible task. The same holds for marks: the
  multi-select set is session-only, lives beside the cursor, and clears at every verb and
  lens boundary rather than pinning hidden rows. Status verbs act on the set when it is
  non-empty; `Enter`, `ctrl+e`, and task-page actions stay cursor-only.
- Board search is a per-lens filter applied in `queue_view` after `queue::query_board`,
  never a second row source. Overview rows filter by project name; everything else by task
  content. `Enter` pins the query and hands keys back to the board; `Esc` clears it first.
- `sync_from_domain` never moves the user's tab or selection for tasks merged from disk;
  the one exception is an otherwise-empty view surfacing the first arriving task. A
  pinned save pins the selection only when the current lens renders the saved task.

### Assignee and dispatch

- Assignee is a label naming a `config.toml` profile; it never changes status or triggers
  anything by itself, it only decides what a start does (below). Names normalize with the
  thread normalizer and exact-match a defined profile at the boundary; a task keeps a name
  whose profile was removed and renders it as-is.
- Profiles are argv templates plus an optional prompt. tsk substitutes
  `{number} {title} {notes} {steps} {artifacts} {worktree} {branch} {base} {on}` and nothing
  else; the prompt is appended as the last argument; the launch is a per-workspace launcher script in
  the state dir (`launchers/`, owner-only on Unix): POSIX `sh` on Unix, PowerShell on
  Windows. The pane types only the fixed line that runs it (`sh_launch_line`,
  `powershell_launch_line`); task text and `env` values never go through the pane's shell,
  whichever it is. On Unix the script re-runs itself through `$SHELL -l -c` (a fixed string)
  for the login environment, then execs the argv. tsk carries no knowledge of any harness's flags. A malformed
  `config.toml` never blocks the board or CLI work that does not assign.
- Starting an assigned task that was never dispatched dispatches it. Every start goes
  through `dispatch::start_route`:
  - unassigned, a running agent, or the assignee's own start (`TSK_AGENT`) is a plain
    status change;
  - uncertainty (the host cannot answer, outside Herdr or Rex) never launches;
  - a gone agent asks (board) or refuses `agent-gone` (CLI).

  Outside Herdr or Rex (neither `HERDR_ENV=1` nor a non-empty `REX_BLOCK` or `REX_SESSION`),
  local `tsk dispatch` refuses and a local start, or a desk task, is plain and says why
  (`dispatch::launch_unavailable`). A task sent to another machine needs no terminal host here:
  its runner has one.
- A Rex record keeps the session its tab opened in, never rewritten on a read (launcher and
  removal-mark files key on it). Every recorded-tab lookup goes through `rex::locate_window`,
  which follows a moved tab by window id; only a readable "no session holds it" reads as gone.
  `REX_BLOCK` wins over `REX_SESSION`, resolved to a session only when a tab opens.
- A Rex record names a tab (`session:…/window:…`), or one pane of a tab the agent shares
  (`session:…/block:…`, `rex::Place::Pane`). Of a shared tab only that pane is the agent's, or one
  labelled for the task that runs in its worktree once the recorded one is not. A neighbour under
  any other label is never asked what it runs.
- Labels carry a task number, and two boards may share a tab: beside a recorded pane, one counts or
  is closed only when it runs in the record's worktree (`rex::runs_where`). On macOS Rex shows only
  `login` of an agent, so its resume record tells. An agent whose place stays unknown refuses. A
  reviewer blocks nothing: it stays open, and the result names its pane.
  In a tab of the agent's own, its only pane with the number is the agent. Of several, those that run
  outside the worktree are another board's (`rex::theirs`).
- A recorded pane is closed with `block.close`, after the task's reviewer panes, and never with the
  tab. Reviewers are looked for in every session, since they outlive a pane that was closed by hand:
  a cleanup and a relaunch into a new tab close them first (`rex::close_reviewers`). One that has
  exited runs nowhere, and is closed only while the recorded pane leads to its tab.
- The tab of an agent that dispatches from it may hold another task's agent by now, or the pane
  tsk runs in. Closing such a tab closes only the task's own panes (`rex::close_agent_tab`), and unsure leaves the tab. A pane
  labelled for another task is never read as this one's agent under another label (`rex::without_agent`).
  So a cleaned record may name a tab that is still open: a relaunch refuses only when the agent itself may
  run there (`rex::refuse_open`).
- Taking a launch back goes by the number of its task, never by a label (`DispatchHost::close_launched`).
  When it finds no pane of its own in a shared tab, the agent may still run: worktree and claim stay.
- That look at every session never runs on the event loop: confirming a card asks
  `inspect_still_missing`, and the close finds out what is open.
- A relaunch into a new pane records that one (`rex::record_id`), as nothing leads from the old one
  to the agent. It closes one whose agent exited (`Reuse::Replace`), and leaves one that lost its
  label (`Reuse::Add`). So launchers are named by `launcher_key`, not by the session.
- `DispatchHost::placement` says what a launch opens before its note is written, since the note has to
  say it too. `placement` in `config.toml` counts only where tsk knows its own pane: never on a
  runner. A split or minimized launch records its pane, never the tab.
  In a batch each split anchors on the one before (`last_split`), so the board's pane is halved once.
- A Herdr record is a workspace, or `<workspace>/<pane>` for a split (`herdr_pane.rs`). Git makes and
  removes that worktree: `herdr worktree remove` would close the workspace. Herdr may give a closed
  pane's id to another, so a pane counts only with the task's agent name, never by its id alone. One that
  still has the recorded id and cannot be ruled out is an error, never a gone agent
  (`herdr_pane::agent_pane`): gone would start a second agent, or remove the worktree under it.
  Of a pane that its workspace does not list, only the code `pane_not_found` says that it is gone.
- A split in the workspace of a Herdr dispatch outlives it: with another task's pane there, cleanup
  closes only the task's own panes (`DispatchHost::shares_workspace`) and git removes the worktree. The
  store tells of such a pane also when its label is gone, read at that moment and not when the cleanup
  was planned: one before it in the same run may have ended the neighbour.
- Herdr opens a checkout in a workspace that is open on its path already, and answers with its root pane,
  which may be another task's. So every launch that has Herdr open one lists all panes first
  (`DispatchHost::open_panes`). A root pane from before is not the launch's: the agent gets a pane beside it
  (`launch::not_ours`). The launch note keeps that list for whoever picks the launch up. Never go by the
  recorded workspace or an equal id instead. Without the list nothing launches.
- A Herdr pane may move to another workspace, tsk's own too. The workspace of a split is the one that
  `pane split` answers with, never `HERDR_WORKSPACE_ID`.
- An interrupted launch into a shared tab is picked up as its pane, which only the note can tell
  (`LaunchNote::shares_tab`). Read as a tab, its cleanup would close the neighbours.
- A launch is recorded only through `dispatch::record_launch` inside `save_recording`: on the
  merged state, under the save's lock, never on the copy it was checked with. A status, archive,
  or delete made meanwhile stays.
- A launch holds its task's lock in `launching/` from before it creates anything until its record
  is saved, and notes each step there first. A note nobody holds is an interrupted launch: the
  next dispatch or `tsk clean` picks it up. Clear a claim only once the record is saved or
  nothing is left to pick up (`leave_for_next`, `crates/tsk-dispatch/src/dispatch/claim.rs`).
- A worktree is picked up by the path its launch asked for, never by branch alone: the user may
  have that branch checked out. A Rex tab is picked up only when Rex shows its agent running in
  that worktree: another board's task can have the same agent name. Unsure refuses.
- A launcher deletes itself as its agent starts, so one still in `launchers/` proves no agent
  did, and a missing one reads as an agent that started. An interrupted launch's worktree is
  used again only once its launcher is gone (`retire_launcher`): a tab slow to start could
  still run it. Note what is left before deleting one, and keep it when that note fails. A Rex
  launch has a launcher name of its own (`own_launcher`): a tab that is slow to start must
  never run a later launch's.
- A launch checks the stored task again under its claim (`still_to_launch`): what a person did
  to the task meanwhile wins. A released task is held to how its done left it, since the ones
  before it may have launched for minutes.
- Dispatch sets `started` in the same save as the record; a failed launch leaves the task
  unstarted. Only a single-task start that dispatched is undoable (`UndoEntry::Start`:
  status only, the agent keeps running).
- A marked set gets one confirm card, then every listed task takes the single-task path
  (check, launch, commit in `crates/tsk-dispatch/src/dispatch/`) off the event loop and is saved as it lands.
  Quit and further dispatches wait for a running batch, or launched agents lose their
  record. Relaunch (the relaunch card, `dispatch again`) stays cursor-only; dispatched
  tasks in a marked set only start.
- The dispatch record stays on the task through every later status change. `◉` is derived
  only from `record present && !record.cleaned && status == started`, never from agent or
  pane state.
- Cleanup never deletes uncommitted work or a branch it cannot confirm is merged into the
  recorded base (a failed fetch keeps the branch), and only removes the recorded worktree
  (registered with git, matching the herdr entry's path, never the project root). It runs
  off the event loop after the completion is saved; quit waits for it. A missing worktree
  converges to `cleaned`. CLI `status done` never prompts.
- Every `git worktree remove` is marked in `cleanups/`, may take minutes, and outlives tsk, on
  every platform. The mark names git's process id. While that process runs, within the
  removal's deadline, a look keeps the mark. Once it has ended, a look that finds every tracked
  file clears it, or it would blame git for later deletions. Ask whether it runs before looking
  at the worktree, never after.
- Herdr removes its worktree itself, so tsk checks for uncommitted work again right before that
  call.
- Every git call starts from `process::git_command`, in every crate, and every program that runs
  git itself (`gh`) goes through `process::forget_git_repository`. A git hook exports `GIT_DIR`,
  which beats `git -C`: without them tsk acts on the hook's repository.
- Every herdr and git call that a dispatch, reply, or cleanup makes goes through the
  `DispatchHost` seam so tests use a fake host. The CLI and the board call `git_base` directly
  to list branches and check a task's base, for a repository on this machine only.
  Changes to the real host need a live herdr smoke against a throwaway repo under `/tmp`,
  never this one.

### Dispatch on another machine

The mechanism is in the doc comments of `crates/tsk-dispatch/src/dispatch/exec/`. A runner
(`tsk runner start`) dials Home and does there what the owner signed. Nothing dials a runner.

**Who may what**

- A runner goes by its own files and by the owner's signature, never by what Home says. Home may be in
  someone else's hands: it can hold a launch back and never make one.
- `launch`, `relaunch`, `deliver`, `clean` and `merge-pr` each need a `LaunchManifest` signed by a key in
  the runner's `runner-trust.json` (`signing::verify`). Whatever else changes something there needs one
  too. A new field that decides what is done goes into the manifest.
- What is signed is text, and what is verified is that same text. It is read only after that. Never
  verify one that was written again from its fields.
- The owner's private key is in `owner-key.json` of the machine that they sign on. It is never sent, never
  in a backup, and never in an error or a log.
- An approval is used once. `runner::use_approval` writes it to `runner-approvals.jsonl`, and syncs that,
  before anything is done. The same request for the same approval gets the answer it got before, and any
  other is `approval-used`. Never act first and note it later. One that failed is used up as well: what
  was in its way may be gone by the time it comes again.
- Two requests for one approval take turns (`ExecServer::turn`), over all connections of the runner
  (`RunnerLinks`). The second gets the answer that the first noted.
- Of one task, an approval of an earlier `execution_generation` than one that was seen is out of date.
- Whoever sits at the runner is asked for each one, unless its own `config.toml` has `confirm = false`.
  Nobody there to ask is a no. The answer has a deadline (`CONFIRM_TIMEOUT`), so none is acted on late.
  The question ends with the connection that asked it.
- What they read is the approval, and beside it the dispatch as the runner has it on record. A number or
  an agent in an approval that is not that of the dispatch is `not-approved` (`ExecServer::allowed`).
- A person may take minutes. `ExecServer::use_up` looks at everything that allowed the request again
  right before the approval is used: the settings, the board, the key, the place and the connection.
- A request over a connection that ended does nothing (`ExecServer::is_live`). That is asked as it
  comes, also for one that wants no answer, once it has waited for its turn or for a person, and once
  more right before anything is done. `tsk runner` says that a link ended before it does anything else.
- A machine is a runner only as the device that its `home.json` says it is (`RunnerCredentials::is_of`).
  After `tsk join --replace` what is left in `runner.json` is for nothing.
- A device has two tokens. The one for the board opens no session as a runner, and the other way round
  (`Claim::Device`, `Claim::Runner`). A runner's session answers nothing about the board.
- Home counts the connections of a runner (`Device::runner_link`), also when it gets a new token. Every
  request names the one it is meant for, and only the last one has a door. A session that slept never
  gets what is meant for the next. `Devices::seen_runner` compares the digest that was proven once more
  under the lock, and `end_runner` ends the open code of that device too.
- Home sends the generation that the board has now (`Approved::execution_generation`), never the one in the
  manifest. A Home in the wrong hands can still keep a withdrawal to itself: what stops that launch is the
  question on the runner.
- A merge is of the signed number and the signed commit (`pr::merge_here`). A look at GitHub that fails or
  says something else merges nothing.

**What an approval is about**

- `Task::execution_generation` goes up with every change to what a launch goes by, an undo and a restore
  included, and never down. A new field that a launch goes by has to move it, and belongs in `Brief`.
- It also goes up when an approval leaves the task, for another one or for none (`Task::end_approval`): the
  one before may be out there still. So one that is kept on the task is made by `manifest_to_keep`.
- What is done to a dispatch is approved for the agent that was launched, which the `dispatched` event
  names, whoever has the task by now.
- An approval holds only for the generation that it names (`DomainState::approval_of`). Ask that and never
  `Task::approval`, which may be about an earlier one.
- A released task for another machine launches only with an approval that holds under the lock of that
  save. Any other stays ready and says so (`ReleasedStart::NeedsApproval`), whoever finished the last
  prerequisite. It starts with the approval, not before (`paused_after`).
- An agent gets the brief that was approved, out of the manifest, at the end of its prompt (`approved_brief`), and is
  told to go by that where the board says something else. Nothing else in the prompt is Home's word.
- `OwnerApprovals` signs on the spot only for the owner in person on a machine with the key. A launch
  that nobody asks for right then, and any by an agent, needs the approval on the task. On a board
  `SessionEnv::actor` says who that is.
- The owner signs only what they were shown. `Draft` is compared word for word with the board as it is
  right before it is signed (`says_the_same`), never by generation or revision alone: those are Home's
  word too. The CLI says `task-changed`, and the board shows what is there now and signs nothing.
- On a joined device `tsk approve` shows all that is signed and asks. In place of a yes it takes
  `--confirm` with the digest of what was shown. Nothing may sign what comes in the place of that: there
  is no flag that says yes to anything, and `approve` never runs again by itself (`home/run.rs`).
- The digest is all of a SHA-256. Home writes both texts, and finds two that agree in 16 digits in seconds.
- Taking an approval back signs nothing and needs no key.
- An approval that is good for nothing any more leaves the task (`Approver::is_over`), and the owner is
  asked for another: one that the runner refuses for good (`wire::NEVER_TAKEN`), one that was used up by
  what then failed (`wire::refuse_spent`, `RemoteExecutor::ask_done`), or one whose request was given up.
  A board reads the store again once a launch failed, or it would not offer to approve the next.

**Where it goes**

- `DispatchHost::router` picks the machine: whole operations (launch, reply, clean, merge) go
  there, never single git or herdr calls. A launch goes where `resolve_target_env` says. Everything about an
  existing dispatch goes where its record's `env` says, wherever the task was sent since.
- A task whose project is only on several other machines, with nothing to say which one, launches
  on none of them (`TargetEnv::Ambiguous`). `check_inner` refuses it before it asks anything of
  one of them. Only the board asks a person, and goes on only with the answer it saved.
- A path of another machine never reaches this machine's disk or git. Group work by
  `batch::Repository`, not by path alone, and check a base with `BaseChecks` (CLI) or
  `LinkedBranches` (board). Only what the machine itself says is no branch is refused. One that is away
  says nothing, and the launch looks again.
- No path, command, prompt or `env` value goes to a runner. What comes back is the record of a launch
  without its command (`answer_of`). A project is named by its key and a dispatch by its `operation_id`. The runner
  has the place of each project in `runner-trust.json`, and its dispatches in `runner-dispatches.json`.
- A runner works only in a repository whose own directory, main checkout and git directory are all under
  its `[serve] allowed_roots`, with every link followed (`ExecServer::project`). It looks each time.
- It launches with its own `[agent.<name>]`, worktree root and host.
- The board and the CLI reach a runner through its door, a loopback port that `tsk serve` keeps
  for as long as the runner is connected. The port proves nothing: both sides prove the secret in
  `runner-door-<device>.json`. The door passes on what it gets and decides nothing.

**When an answer is lost**

- Silence is not an answer. A machine out of reach reads as `AgentCheck::Unreachable`: never
  gone, never relaunched, never cleaned. Nothing is kept to be sent once it is back.
- A launch request is noted with its `operation_id` before it is sent, and the note goes only when
  the answer is known. The next dispatch or cleanup asks `lookup_launch` first. Skipping that
  starts a second agent.
- `lookup_launch` that finds nothing ends the request there (`launching/over/`), so one that
  arrives late launches nothing. Never answer "nothing" without ending it, nor for a worktree
  without an agent: `tsk clean` needs `FoundLaunch::Worktree` to be rid of it.
- Whoever is at the other end may ask after any number of requests. At most `REMEMBERED_NOTHING` of those
  that launched nothing are remembered there, for a month each. One more is refused, and never takes the
  place of another: that one may still arrive. An approval has one answer in `runner-approvals.jsonl`.
- A launch goes on in the worktree of an interrupted one only while that is at the commit that was
  approved. Any other is `base-moved`, and `tsk clean` takes it away.
- Once an agent was started, no failure after that may read as a refusal. It is `internal`, which keeps the
  board's note, and the next look finds the launch.
- What an interrupted launch left on one machine is settled before the task launches on another
  (`reconcile`): an agent is recorded, a worktree without one is removed, or the launch refuses.
- A launch asks the store for the task again once the other machine is ready: connecting may take
  half a minute.
- `undo-launch` takes back only what was cut off before its launcher ran. It has no signature, so it ends no
  agent and removes no worktree of one. The board says that the agent may run, and the request stays open.
- Whether the launcher ran is `Run::launched` in `runner-dispatches.json`, written right before
  the host is told to run it, and nothing launches when that cannot be written. `Run::acknowledged` says
  that the board has it. Never go by what can be seen instead: an agent that ended left its work, and
  `launching/over/` is forgotten after a month.
- The other machine holds its claim until `ack-launch`, or `undo-launch` of a launch without an agent. A
  lost ack is harmless: its note names a dispatch the task has moved on from.
- Never open a link on the event loop or under the store lock. The board's host has an
  `at_once` router there, and a `waiting` one in its workers.
- Replies land one by one, in a lane for each machine, so a slow one holds up no other. One that was refused
  (`Delivery::Refused`) says why, and is not told as a machine that is away.
- Closing the workspace of a worktree that is gone is a cleanup on that machine, with a question to whoever
  sits there. It goes through `DispatchHost::begin_workspace_closes`, and quit waits for it.

### Host integration

- `tsk setup herdr` registers embedded plugin assets from `crates/tsk-cli/src/setup.rs` using the stable
  invoked executable path, not a canonicalized Cellar path. Re-running does not duplicate
  bindings; a noninteractive conflict aborts before writes. Herdr 0.9+ required. The
  registered manifest is the only asset: its actions run `<tsk> --open-board` and
  `<tsk> --open-capture`. Cleanup still recognises and removes an intact root from a tsk
  that wrote `scripts/`, so `SCRIPT_ASSET_NAMES` and their order never change.
- `prefix+t` opens or focuses the board within the invoking workspace, across tabs.
  `tsk --open-board` (`board_pane::plan_open_board`) and a checkout's
  `scripts/open-board.{sh,ps1}` keep one contract, held call for call by
  `tests/host_scripts.rs`. Each scopes lookup with `HERDR_WORKSPACE_ID`, activates
  `HERDR_TAB_ID` before creation, and anchors the split to `HERDR_PANE_ID` (Herdr rejects
  `--workspace` for split placement). It refuses missing context or a failed pane
  listing. On reuse call `herdr tab focus` before `plugin pane focus`; API `focused: true`
  alone is not visible-navigation evidence, confirm the displayed tab.
- Pane label matching is exact against `board_pane::BOARD_PANE_LABEL`; the manifest pane
  title must equal it.
- `tsk setup --skill-states` and `tsk setup herdr --check` are installer probes: the site
  serves the newest platform installer to every `tsk update`, and each update path parses
  these stable probes. Keep their output shape stable, and keep the installers' fallback
  for a binary that lacks them (empty probe output means "old binary", never "no agents").
- The outdated-skill notice prints from `src/main.rs` after a board verb, for a person at a
  terminal only: never from `cli::run_with`, `setup`, `update`, `guide`, `--version`, or beside
  `--json`. Installers and agents parse those.
- `tsk setup herdr` never adds the default chord for a plugin command the user bound on
  another key; a binding on the default key still goes through conflict repair. `tsk update`
  refreshes a bound plugin noninteractively and relies on both.

## Cutting a release

[`packaging/README.md`](packaging/README.md#release-steps) owns the release steps. Hard
rules:

- Tags are `vX.Y.Z` only, never `-rc`; push one only with maintainer approval.
- `Prepare release` makes a draft and never publishes; publishing is a maintainer step.
- Rehearse as a pre-release with isolated state, then promote; the tap updates only after.
- Never run `tsk update` on a pre-release copy: see the
  [rehearsal traps](packaging/README.md#rehearsal-traps).
