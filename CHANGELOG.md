# Changelog

One `## vX.Y.Z` section per release, newest first, with `## Unreleased` on top. Inside a
section the subsections are, in this order and only when non-empty: `### Breaking`,
`### Added`, `### Changed`, `### Fixed`. Every user-visible change lands here in the PR
that makes it, written for a user, not a contributor: omit demo alignment, CI wiring,
review history, and other maintainer-only work. On release the version's section becomes
the GitHub release notes verbatim.

Each change is one line of at most 30 words; details live in the docs. A fix to something
first added in the same Unreleased section is not an entry: edit that entry instead.

## Unreleased

### Breaking

- This version updates your task file on its first save, and tsk 0.15 or older cannot open it afterwards. To go back, restore the `tsk.json.v8` copy beside it.

### Added

- One board for all your machines: pair each one with the machine that has the board, and `tsk` there works on it ([environments](https://gettsk.sh/docs/environments/)).
- In a worktree, wherever it is, `tsk` works on the project of the main checkout.
- `tsk project link` says which project a directory is, and `tsk project add` makes a project of it.
- Choose where a task runs with `e`, `!e devbox`, the task page's **runs on**, or `--env` and `--clear-env`.
- With other machines on the board, rows show where each task runs and which machine is offline.
- The `environments` filter looks at the board for one machine: the desk and the projects checked out there.
- `--env` on `tsk list` and `tsk watch` picks the tasks of one machine, and `--json` rows carry `env` ([list](https://gettsk.sh/docs/cli/#list)).
- `tsk serve --tailscale-serve` offers this machine's board on your tailnet, to paired devices only. It leaves other routes alone and stops when Tailscale Funnel is on.
- `tsk serve pair` shows a one-time code for a new device and its role, and `tsk join` uses it there, over https or `--ssh`.
- `tsk serve devices` lists the paired devices, and `tsk serve revoke` ends one at once ([serve](https://gettsk.sh/docs/cli/#serve)).
- A paired device that is not read-only is a machine of the board: `--env` and `e` name it.
- A paired machine keeps working while its Home is out of reach: `tsk` shows the last board, takes changes, and sends them once Home is back.
- `tsk sync` sends what a paired machine changed offline. Changes to different fields come together, and what both sides changed is never written over.
- `tsk sync resolve`, or `settle sync conflict…` on the board, shows both versions of a conflict and keeps yours or Home's ([conflicts](https://gettsk.sh/docs/environments/#settle-a-conflict)).
- A task added without Home is called `L-a3f2` until Home numbers it. Every command takes that name, also afterwards.
- One machine can join several Homes: `tsk join --home work` adds one, and `tsk home` names and lists them ([several Homes](https://gettsk.sh/docs/environments/#several-homes)).
- Commands follow your repository. In an unknown checkout, [name the Home](https://gettsk.sh/docs/cli/#which-home) with `--home work`, `work:T12`, or `TSK_HOME=work`, even with one named Home.
- With several Homes, one board window holds the board of each. `shift+H` switches, the header names the Home, and `tsk --home work` shows `work` first ([switch Home](https://gettsk.sh/docs/board/#switch-home)).
- `all` lists the tasks of every Home together, and each row names its Home. It opens outside of their repositories, or with `tsk --home all` ([all Homes](https://gettsk.sh/docs/board/#all-homes)).
- `tsk list --all-homes` lists the tasks of every Home, and `tsk sync --all-homes` sends what waits for each.
- `tsk capture` asks which Home a task is for when the directory does not tell.
- The agent skills cover several Homes: an agent names one, such as `work:T12`, and asks you when tsk cannot tell which it is.
- `tsk` tries the addresses of a Home in order, then ssh. All addresses together have three seconds to connect.
- `tsk runner` runs agents on a paired machine, by that machine's own profiles. It is off until its `config.toml` turns it on ([on another machine](https://gettsk.sh/docs/dispatch/#on-another-machine)).
- `tsk approve`, or `approve launch` on the board, signs one launch on another machine. Nothing runs there without your signature; changing what the agent launches with ends it.
- On a paired machine, `tsk approve` shows all that you sign and asks first. `--confirm <digest>` signs only the text you read ([approve](https://gettsk.sh/docs/cli/#approve)).
- A runner asks at its own terminal before each launch, message, cleanup, and merge, unless you turn that off.
- `tsk list` and the task page say which tasks need your approval.
- `pull_request = "off"` in `[dispatch]` or a project's settings: the default prompt asks agents for commits only, with no push or pull request ([setting](https://gettsk.sh/docs/storage/#pull-requests)).
- `tsk help add` shows the shape of a JSON plan.
- `--fields` on `tsk list` and `tsk watch` picks one key inside an object, such as `block.why` or `review.done` ([short output](https://gettsk.sh/docs/cli/#short-output)).
- A command in a terminal says once when an installed agent skill is older than your `tsk`, and how to update it ([agent skill](https://gettsk.sh/docs/install/#agent-skill)).
- A name list completes projects, threads, assignees, machines, branches, and tasks while you type a quick-add token ([name list](https://gettsk.sh/docs/capture/#name-list)).
- Live board rows show each due day as `due Mar 15` or `overdue Mar 15`, adding the year when different, and omit it on done tasks ([rows](https://gettsk.sh/docs/board/#rows)). Thanks @FalkWoldmann (#400).

### Changed

- JSON plans refuse an item with an unknown field as `invalid-item`, naming the field ([JSON plans](https://gettsk.sh/docs/cli/#json-plans)).
- Backups leave every comment out of the pushed `config.toml`, where a commented-out key could hide ([what is pushed](https://gettsk.sh/docs/storage/#what-is-pushed)).
- `--compact` also leaves out launch details, false `answered` and `edited`, and a closed record's dates; `--include dispatch` adds launch details ([compact](https://gettsk.sh/docs/cli/#what-compact-leaves-out)).
- `tsk list T99` and `tsk watch --once T99` refuse a task that is not on the board with `unknown-task`, exit 1.
- The default dispatch prompt and the reviewer prompt hold every command the agent needs, with no `tsk guide` call ([prompt](https://gettsk.sh/docs/storage/#prompt-and-placeholders)).
- In a repository without a Git remote, the default dispatch prompt asks for commits only, not for a push and a pull request ([setting](https://gettsk.sh/docs/storage/#pull-requests)).
- In a repository with no Git remotes, a dispatch without an explicit base starts from its checked-out branch ([base branch](https://gettsk.sh/docs/dispatch/#base-branch)). Thanks @dittoalex (#403).
- `tsk guide refine` and `tsk guide dispatch` hold the details of those jobs, and the agent skill keeps their rules ([guide](https://gettsk.sh/docs/cli/#guide)).
- `tsk update` on a Homebrew copy also names the command that updates the agent skills.
- An open task page shows changes made elsewhere as they land, in every field you have not changed.
- `tsk list` and the board's pickers are faster when projects are archived or titled.

### Fixed

- A double-click on an option of a decision card, such as cleanup or relaunch, runs it.
- Backups, dispatch, and cleanup act on their own repository when `tsk` runs from a git hook, never on the hook's.
- When `tsk.json` is missing but `tsk.json.1` is there, tsk exits 3 instead of starting an empty board over it ([recover it](https://gettsk.sh/docs/storage/#a-missing-tskjson)).
- `tsk restore` reads stores larger than 8 MB and backup histories of any length.
- `tsk restore` offers the versions already fetched when a backup target is out of reach ([restore](https://gettsk.sh/docs/storage/#restore)).
- Backups recover from a lock file that a stopped git left behind.
- Cleanup gives a worktree removal ten minutes on macOS and Linux, and says how to finish one that stopped halfway ([cleanup](https://gettsk.sh/docs/dispatch/#what-cleanup-removes)).
- Cleanup in Herdr checks for uncommitted files again right before it removes the worktree.
- `tsk status T12 done --clean` still warns about a started agent whose record did not save when the cleanup refuses.
- Two dispatches of one task at the same time never start two agents: the second refuses while the first launches.
- After a launch that stopped halfway, the next dispatch continues it instead of making a second worktree or agent ([interrupted launches](https://gettsk.sh/docs/dispatch/#interrupted-launches)).
- `tsk clean` removes the worktree of a launch that stopped before it was recorded.
- `tsk dispatch` and released tasks keep a status, archive, or delete made while the agent launches.
- A task moved to trash stays there when another open board or command saves.
- `--artifact` on a block or review leaves `ctrl+u` and your last delete alone ([block](https://gettsk.sh/docs/cli/#block)).
- Other `tsk` commands keep running while a done asks Herdr or Rex about the tasks it starts.
- The `tsk-coordinator` skill waits on the name builders hand back to, so a project's `review_on` wakes it.
- Saving a task page keeps what others changed in fields you did not touch, and refuses a field you both changed ([how](https://gettsk.sh/docs/task-page/#when-someone-else-changes-the-task)).
- The board stays open with your drafts when `tsk.json` cannot be read, and says why ([unreadable store](https://gettsk.sh/docs/board/#when-the-store-cannot-be-read)).
- The task picker keeps prerequisites that others added to the task while it was open ([task picker](https://gettsk.sh/docs/board/#task-picker)).
- The project picker's keys act on the highlighted project, also when a project is added or archived elsewhere meanwhile.
- Dragging over text copies repeated lines, wide letters, and accents as shown, and only the column you drag in on a wide board.
- Status messages also show while the Due or Thread editor is open.
- An unknown status word lists the valid ones, and `tsk add` with neither a title nor a plan says a title is required.

## v0.15.0

### Breaking

- tsk 0.15 updates your task file on its first save, and tsk 0.14 or older cannot open it afterwards. To go back, restore the `tsk.json.v7` copy beside it.

### Added

- Artifacts: attach URLs and file paths with `tsk artifacts` or `tsk status … --artifact`, then open them from the task page with `o` or a click ([artifacts](https://gettsk.sh/docs/task-page/#artifacts)). Thanks @amasso99 (#310).
- Dispatch and reviewer commands and prompts take an `{artifacts}` placeholder ([placeholders](https://gettsk.sh/docs/storage/#prompt-and-placeholders)).
- Task page: press `ctrl+w` on a review waiting on an agent profile to launch it as an independent reviewer in Herdr or Rex ([task page](https://gettsk.sh/docs/task-page/#launch-a-reviewer)). Thanks @nicococo (#313).
- Rex on Windows: `tsk setup rex`, dispatch, relaunch, replies, and cleanup work with Rex ([Add to Rex](https://gettsk.sh/docs/install/#add-to-rex)).
- `[dispatch]` accepts `prompt` and `prompt_append`, and `[project."<path>"]` accepts `prompt` and `worktrees` to override worktree location and prompt defaults ([storage](https://gettsk.sh/docs/storage/#prompt-and-placeholders)). Thanks @datner for the request (#315).
- `tsk list` filters and short output for agents: `--needs-you`, `--in-motion`, `--on`, `--status`, `-q`, `--since`, `--limit`, `--compact`, `--fields`, `--format tsv`, `--count`, `--summary`, and several tasks ([list](https://gettsk.sh/docs/cli/#list)).
- `--json` on `status`, `edit`, `steps`, `checks`, `reply`, `archive`, `unarchive`, and `dispatch` prints a receipt of the change; `--compact` trims it ([receipts](https://gettsk.sh/docs/cli/#receipts)).
- `tsk guide worker`, `refine`, and `dispatch` print one part of the agent workflow ([guide](https://gettsk.sh/docs/cli/#guide)).
- `-h` works as `--help` for every command, and an unknown flag prints a one-line hint, such as `did you mean --thread?`.
- `tsk add --step`, `--after`, and `--status open|ready` create a task with its steps and prerequisites in one call ([add](https://gettsk.sh/docs/cli/#add)).
- JSON plans link their own items with `"ref"` and `"after": ["@ref"]`, and take `steps` and `status` ([plans](https://gettsk.sh/docs/cli/#json-plans)).
- `tsk steps T12 check|uncheck` ticks several steps, safe to repeat; `tsk checks T12 set 1=passed 2=failed` marks several checks at once ([steps](https://gettsk.sh/docs/cli/#steps)).
- `tsk status`, `edit`, `archive`, and `unarchive` take several tasks, changed in one save and undone as one ([several tasks](https://gettsk.sh/docs/cli/#several-tasks)).
- `tsk status T12 started --reply "…"` answers a block or review and starts the task in one call ([start](https://gettsk.sh/docs/cli/#start)).
- `tsk watch --once` waits until a task matching `list`'s filters changes, then prints it; a 240-second default timeout prints `timeout` ([watch](https://gettsk.sh/docs/cli/#watch)).

### Changed

- `tsk setup` asks about `tsk-cli` and `tsk-coordinator` separately. Naming an agent installs `tsk-cli` only; `--coordinator`, `--all`, and `--installed` choose others ([setup](https://gettsk.sh/docs/cli/#setup)).
- The installer asks about each skill, and `tsk update` refreshes only the skills already installed, so a declined `tsk-coordinator` stays out.
- The agent skills and the default dispatch prompt are shorter; a dispatched agent reads its task with `--json --compact --include last-closed`.
- Every Herdr, Rex and Git call has a time limit, so a stuck one fails instead of hanging tsk. Dispatch base branches resolve faster, and backups run fewer Git commands.
- `tsk.json` keeps each task on one line at about half the size, so a git backup shows a change to one task as a one-line diff ([files](https://gettsk.sh/docs/storage/#files)).
- Saves and reads are faster on large boards: commands that only read run side by side, and the board skips rereading its own saves.
- The board repaints only when something changes and draws only the rows on screen, so large boards respond faster and an idle board stays quiet.
- The board stays usable while a task dispatches, a released task launches, a reply is sent, or the cleanup card checks a worktree. Quitting waits for launches and replies.
- `prefix+t` and `prefix+a` in Herdr run `tsk` directly, without a shell or PowerShell script, so they open faster; rerun `tsk setup herdr` or `tsk update` to switch ([Herdr setup](https://gettsk.sh/docs/install/#herdr-setup-details)).
- Batch dispatch and bulk cleanup run repositories side by side. `--merge` skips a fetch, and the branch-deletion wait where GitHub keeps branches. Replies use fewer Herdr and Rex calls.
- `tsk dispatch` refuses person assignees with `assignee-not-agent` instead of `no-assignee` ([refusal codes](https://gettsk.sh/docs/cli/#exit-contract)). Thanks @datner for the report (#315).
- `tsk dispatch --show-prompt` prints a `worktree:` line noting `[project]` or `[dispatch]` `worktrees`, `tsk help dispatch` names both, and inside-project refusals name the checkout path ([worktree location](https://gettsk.sh/docs/storage/#worktree-location)).
- Default dispatch prompt step 4 lets appended prompt lines override opening a pull request ([storage](https://gettsk.sh/docs/storage/#prompt-and-placeholders)).
- Sending a review back forwards unsent reviewer replies alongside your feedback and failed checks, leaving the builder's own replies out ([dispatch](https://gettsk.sh/docs/dispatch/#send-back)).

### Fixed

- Windows: `tsk setup herdr` honors `XDG_CONFIG_HOME` before `APPDATA`, matching Herdr so config and plugin registration share one directory.
- Rex 1.0.1: tsk detects Rex from `REX_BLOCK`, so dispatch works in its terminals. Thanks @materkey for the report (#314).
- Rex: a dispatched tab moved to another session stays the agent's tab, so relaunch and cleanup never treat its running agent as gone ([names](https://gettsk.sh/docs/dispatch/#names)).
- Herdr: replies and feedback reach a dispatched agent that a Herdr restart resumed without its name ([after a Herdr restart](https://gettsk.sh/docs/dispatch/#after-a-herdr-restart)). Thanks @spzSource for the report (#312).
- Agent skill setup detects an agent CLI installed on `PATH` as a symlink, as Homebrew, npm and most version managers install them.
- `tsk <verb> --help` prints its help without `HOME` set.
- `tsk add` and `tsk edit` with `--base` fetch its remote before locking the board, so a slow fetch never holds up board saves.
- A deleted task moves to the trash on schedule even when a plain task start followed the delete.
- Closing a popup also closes the launch card.
- A list-picker filter that hides the selected task moves the cursor to its nearest visible neighbour.
- Task page: a save that changes the after list confirms only once that list is stored.
- Task page: line and word editing chords do nothing on the Assignee, Base and After rows.
- Expanded quick-add: a click places the cursor in the field it landed on, measured from that field.
- Rex: cleanup removes the first-launch script, which holds the agent profile's `env` values, when a failed launch left it behind.
- `tsk setup rex` treats a `require "tsk"` inside a `--[[ ]]` block comment as commented out, and `--check` refuses a symlinked `tsk.lua` as setup does.
- Rex: opening quick capture beside a zero-size window falls back to the default size.
- Backups with `every = "save"` pack the backup clone every 500 backups, so its disk use stays bounded without a manual `tsk backup`.
- `tsk dispatch --show-prompt` on a cleaned dispatch previews the worktree from the current `worktrees` setting instead of the removed path ([preview](https://gettsk.sh/docs/cli/#preview-the-prompt)).

## v0.14.1

### Added

- `tsk edit --thread <name>` puts an existing task on a thread, and `--clear-thread` takes it off ([edit](https://gettsk.sh/docs/cli/#edit)).

## v0.14.0

### Breaking

- tsk 0.14 updates your task file on its first save, and tsk 0.13 or older cannot open it afterwards. To go back, restore the `tsk.json.v6` copy beside it.
- Two dispatch refusal codes are renamed: `not-in-herdr` is now `no-host`, and `herdr-failed` is now `host-failed` ([refusal codes](https://gettsk.sh/docs/cli/#exit-contract)).
- A backup URL with a user name, such as `https://org@host/…`, skips your credential manager. Remove `org@` from the URL so it logs you in ([credentials](https://gettsk.sh/docs/storage/#credentials)).

### Added

- Rex: `tsk setup rex` puts the board on `alt+t` and quick capture on `alt+a`. The installer and `tsk update` offer it ([Add to Rex](https://gettsk.sh/docs/install/#add-to-rex)).
- Dispatch works in Rex: each task opens in its own tab in your Rex session. Relaunch, replies, cleanup, and `--merge` work as in Herdr ([dispatch](https://gettsk.sh/docs/dispatch/)).
- A task dispatched in Herdr starts as a plain status change in Rex, and the other way round. Relaunch, replies, and cleanup there refuse with `other-host`.
- Due days: `!d 2026-11-30` in quick add, the Due field on the task page, or `tsk add --due`. `tsk list --sort due` lists the nearest first. Thanks @bnivanov-true (#271).
- Step progress: started, blocked, and review rows show `steps 2/5` on the board and in `tsk list` ([rows](https://gettsk.sh/docs/board/#rows)). Thanks @joops for the request (#273).
- Project titles: name a project with `ctrl+e` on its row or `tsk project title`, and use the name with `-p` ([project titles](https://gettsk.sh/docs/board/#project-titles)). Thanks @LukasGold for the request and @s3rgiosan for the report (#249).
- `tsk checks T12 set 2 passed` marks a review check from the command line ([checks](https://gettsk.sh/docs/cli/#checks)). Thanks @Tobi4161 for the request (#269).
- `[dispatch] worktrees` in `config.toml` chooses where new worktrees go ([worktree location](https://gettsk.sh/docs/storage/#worktree-location)).
- `tsk list T12 --json` shows where a dispatch runs as `host` and `session`. Herdr dispatches also keep `herdr_workspace_id`.

### Changed

- New worktrees go under `~/.tsk/worktrees/<repo>/`. Tasks already dispatched keep theirs.
- Dispatch messages name Herdr or Rex. Outside both, a start prints `no launch: outside Herdr or Rex`.
- Agent skills 1.7.0 cover dispatch in Herdr and Rex. The coordinator hands passed reviews to you and cleans up after each merge. `tsk update` refreshes them.
- `tsk setup` lists both installed skills, `tsk-cli` and `tsk-coordinator`, for each agent.

### Fixed

- `ctrl+l` redraws the whole board and turns mouse clicks back on after the terminal hid the pane ([keys](https://gettsk.sh/docs/keys/#esc-and-quit)).
- Two projects with the same folder name: `tsk list -p` and `tsk project archive|unarchive` refuse the name instead of matching nothing. Thanks @s3rgiosan for the report (#249).
- `tsk list --all --group project` tells same-named projects apart by path, such as `site-a/wordpress/wp-content`. Thanks @s3rgiosan for the report (#249).
- A token in a backup URL stays out of git's command line and the local clone, and is always masked in output.
- An open board shows the update notice as soon as the check finishes, and checks again daily.
- The Windows installer works on machines where `Expand-Archive` fails.

## v0.13.0

### Breaking

- Store format 6: assignees, dispatch, blocks, reviews, after, paper trail, wider undo. Older tsk refuses it; to roll back, restore the `tsk.json.v5` copy.

### Added

- Agent profiles in `config.toml`. The first board open writes a commented starter with examples for Claude Code, Codex, Pi, and Grok.
- Agent prompts: `prompt_append` adds to the default prompt, and `[project."<path>"]` adds per-repository lines and `review_on`. `tsk dispatch T12 --show-prompt` previews it.
- Assign a task to an agent profile, yourself, or a named person with `@`, `!a name`, or `--assignee`. Only an agent dispatches. `v` on Projects shows one assignee's tasks.
- Dispatch: in Herdr, starting an assigned project task (`ctrl+s`, `tsk status T12 started`, `tsk dispatch`) launches its agent in its own Git worktree and workspace. Windows: preview.
- Set the branch a dispatch starts from with `!b branch`, the task page's Base field, or `tsk add`/`tsk edit --base`; otherwise it is the repository's default branch.
- A dispatched task whose agent is gone asks before relaunching in the same worktree (`--again` in the CLI). Starting a marked set opens one card listing what launches.
- Completing a dispatched task offers to remove its worktree and merged branch; with `gh`, squash and rebase merges count. `tsk clean` does the same from a script.
- `m` on the cleanup card merges the task's pull request with `gh`, then completes the task and cleans up. `[merge] method` in `config.toml` picks the method; CLI: `--merge`.
- Block with a reason: `ctrl+b` asks why and what you need. Answer on the task page, under the row (`r`), or with `tsk reply`. Unblocking sends replies to the agent.
- Review with checks: `ctrl+r` asks what was done and what to check. Mark checks, give feedback (`r`, `tsk reply`), then approve (`ctrl+d`) or send back (`ctrl+s`).
- A block or review waiting on someone else moves to IN MOTION as `□` or `△` with `waiting on @name`, so NEEDS YOU holds only yours. Thanks @joops (#171).
- A started task with a live dispatched agent shows `◉`.
- Change who a block or review waits on, keeping its replies: `w` on its task page, palette **set waiting on…**, or `tsk edit --on`.
- A blocked or review row addressed to you shows the asker's words on a dim line under it. `z` hides these lines, leaving `✉`; `[board] messages` sets the default.
- Paper trail: the task page lists who did what, newest first, below the steps, and drops created and updated dates from its footer. `tsk list T12` shows it as `activity`.
- After: a task can wait for other tasks in any project (`!w T202`, the After field, `tsk edit --after`). When the last one is done, a waiting ready task starts. Thanks @ffittschen (#124).
- Agents block and hand back for review with `tsk status`, and use `tsk dispatch`, `tsk clean`, and `tsk reply`. Agent skill 1.6.0 covers them; `tsk update` refreshes installed copies.
- `ctrl+u` undoes status changes, step changes, and archiving; a marked set is one step. Undoing a start that launched an agent leaves the agent running. Thanks @LukasGold (#173, #252).
- Group and sort by assignee with `g` and `s` or `tsk list --group assignee` and `--sort assignee`. The `t` filter gains an `@assignees` tab.
- `[board]` in `config.toml` sets the group and sort a fresh desk or project board opens with, and `me` the name the board calls you.
- Back up tasks and `config.toml` to git on every save or daily. `tsk backup setup` makes a private GitHub repository with `gh`; `tsk backup add <git-url>` adds any other. Thanks @ari-becker (#128).
- `tsk edit --append-notes` adds text below a task's notes after a blank line, without rewriting them.
- `tsk setup` also installs the `tsk-coordinator` skill: your agent can brief builder agents, gate their pull requests with a review, live-test, and report back on the board.
- `tsk restore` lists the newest 20 backed-up versions per machine (`--all` for every one) and puts the one you pick back, keeping the replaced store.
- Sort the project picker and the Projects view by name or age with `s`. Both list projects A–Z by name by default. Thanks @LukasGold (#250).

### Changed

- `ctrl+b` and `ctrl+r` open the block and review cards; `Enter` on an empty card still blocks or sets review at once.
- A footer too narrow for its actions drops whole actions, least likely first, instead of cutting the last one with `…`.
- Board footers show `: commands` next to `? help`, and the task page's action bar ends with it; clicking it opens the command palette.
- Word jumps match macOS Option+arrow: `alt+→` or `ctrl+→` lands at the end of the next word, `alt+←` or `ctrl+←` at the start of the previous one.
- A row whose title wraps above an open peek or live line shows a dim `│` beside each wrapped line, so the row reads as one block.
- Help, footers, and the palette name each action verb first and in full (`ctrl+b` **block / unblock**). Help's **SURFACE CONTROLS** group is renamed **PICKERS & EDITING**.
- The archived-project launch card puts each option on its own line; `↑`/`↓` and `Enter` pick one, as on the cleanup card.
- `ctrl+s` starts a blocked task, closing its block; one `ctrl+u` reopens it. On a task it cannot start, the status row says why. Thanks @LukasGold (#252).

### Fixed

- `tsk help capture` and `tsk capture --help` print the capture reference instead of failing or opening the popup.
- `ctrl+u` names what it undid or why it refused, and undoing a done puts back the task's earlier status instead of open. Thanks @LukasGold (#173).
- Saving a task with a step's text cleared reopens that step with `text required` on its row, as for an empty new step. Thanks @LukasGold (#173).
- A project reached through a symlinked path, such as `/tmp/repo` and `/private/tmp/repo` on macOS, is one project.
- With tasks marked, `Esc` in the thread or view picker closes the picker and keeps the marks.
- With tasks marked, `ctrl+b` and `ctrl+r` skip done tasks, as starting does, and the status row counts them.
- `Esc` on a selected Thread on the task page cancels only the thread, not the whole edit.
- `ctrl+x` in a new step's row discards that row, instead of removing the step above it or deleting a task.
- `tsk steps` takes `--` before step text that starts with `-`, as `tsk reply` does.
- `tsk trash restore` gives a task the next free number when another task holds its old one, so no two tasks share a number.
- `tsk capture --state-dir <dir>` saves into that store instead of the default one; any other argument is refused.
- Notes keep underscores inside words, such as `file_name`, instead of turning them into emphasis.

## v0.12.0

### Added

- Board rows show their thread and project as a dim `#thread · project` label (`desk` for a desk task), leaving out whatever the view already says. Thanks @LukasGold (#175).
- Group, sort, and fold the board: `g` groups by project or thread, `s` sorts by recent, project, thread, or title, `f` folds the group under the cursor, and `Shift+F` folds every group. Group headers are cursor stops: `←` / `→` fold and unfold, `Enter` opens the group's board, and `Shift+M` marks the whole group. Also as clickable `group:` and `sort:` controls and in the `:` palette. Thanks @LukasGold and @GalShnapp (#175, #158).
- Filter the desk by thread and project with `t` (or the `all ▾` control), so a thread that spans repositories reads as one initiative. Thanks @GalShnapp (#158).
- Reorder steps: `alt+↑` / `alt+↓` moves the selected step and `ctrl+a` adds a step below it. From the CLI, `tsk steps T12 move <id> --before|--after <id>` (or `--first` / `--last`), and `tsk steps T12 add` takes the same place flags. Thanks @LukasGold (#159).
- Text editing keys in every field: macOS word moves and deletes (`alt+←` / `alt+→`, `alt+Backspace` or `ctrl+w`, `alt+Delete` or `alt+d`), and `ctrl+u` / `ctrl+k` to delete to the line start or end. The footer shows how to start a new line in Notes. Thanks @maximilliangeorge (#204).
- `tsk list --group project|thread`, `--sort recent|project|thread|title`, and `--no-thread`. `tsk list --all --thread X` lists a thread across every project and the desk.

### Changed

- In a text field `ctrl+a` moves to the line start, so macOS `Cmd+←` no longer adds a step while you type. It still adds a step when no field is open (#204).
- Bare `g` opens **group by** instead of folding the inbox or archived group; fold with `f` or `Shift+F`. `Enter` and a single click on those headings no longer fold them.
- Agent skill 1.5.0 covers threads across projects, grouping, and step reordering. Rerun `tsk setup` to update installed copies.

### Fixed

- Windows: `tsk update` and the board's update check no longer crash on the first HTTPS request, and `tsk add --file` and piped JSON plans accept the byte order mark Windows PowerShell 5.1 writes.
- Windows: characters typed with AltGr, such as `[ ] { } @` on a German layout, insert in every text field. Thanks @LukasGold (#178).
- `tsk setup herdr` follows a symlinked Herdr config, as dotfiles managers create, instead of failing with `Too many levels of symbolic links`. Thanks @yasith (#129).
- `tsk setup` shows terminal control characters in paths as visible escapes instead of printing them raw.
- `tsk list` orders tasks within each status like the board does. Thanks @dangerousdan (#123).
- `tsk list` refuses a repeated `-p`, `--thread`, or `--state-dir` (exit 2) instead of silently keeping the last one.
- A form that receives `Shift+Enter` as `ctrl+j` (such as Ghostty's `shift+enter=text:\n` binding) says so instead of ignoring the key. Thanks @WAWLixiong and @Rag0n (#125).
- Done drawer and archive: Help says where archived tasks live, `ctrl+s` on a marked set says how many done tasks it skipped, and at 110+ columns the Task view keeps the done drawer and archived fold. Thanks @LukasGold (#174).
- The `Deleted T12 "…" · ctrl+u undo` line clears on your next move or after a few seconds; the footer keeps offering undo while it applies.
- The task page's project chooser lists top to bottom, so `↓` moves down.

## v0.11.6

### Added

- Windows 10/11 support on ARM64 and x86-64: native release builds, a PowerShell installer (`irm https://www.gettsk.sh/install.ps1 | iex`), and Herdr integration as a preview.
- `h` and `l` mirror the left and right arrows for closing and opening task details in non-text board and task views. Thanks @pisceskkk.

### Changed

- `tsk update` downloads the installer completely before running it, always follows the latest stable release, refuses to downgrade, and says why a Herdr or skill refresh failed.

## v0.10.1

### Changed

- `tsk update` prints the version it replaces and the one it installs, re-registers an already set-up Herdr plugin without asking, and updates outdated installed agent skills (one `[Y/n]` ask on a terminal, unattended otherwise). It never installs a skill for an agent that had none; with nothing installed it offers the first-install ask.
- `tsk setup herdr` leaves a plugin command you bound to another key alone instead of adding the default chord beside it.

## v0.10.0

### Breaking

- Store format 5: one undo entry can cover a marked set. Rolling back refuses the file; restore `tsk.json.v4`.

### Added

- Multi-select: `Shift+M`, then `space`, `Shift+↑`/`Shift+↓`, or a click marks tasks; status, archive, and delete act on the set. One `ctrl+u` undoes a marked done or delete.
- `/` searches every board tab by title, notes, steps, thread, and task number (project names on the Projects overview). `Enter` pins the filter for normal keys; `Esc` clears it.

### Changed

- `!p name`, `tsk add -p name`, and JSON plan projects refuse unknown or ambiguous names (`unknown-project`) instead of creating a stray project. A new project needs an existing absolute path (`/…` or `~/…`).
- `ctrl+q` quits from every non-editor surface, including task pages and the wide project preview. `Esc` closes layers and wide splits, then quits at the full-board root on any tab. Unsaved drafts still block quitting.
- Agent skill 1.3.0 (`unknown-project` refusal, search and multi-select); rerun `tsk setup` to update installed copies.

## v0.9.0

### Breaking

- Store format 4: existing `ready` tasks move to the new `open` inbox on first save. Rolling back refuses the file; restore `tsk.json.v3`.
- `ctrl+n` now sets ready (it no longer opens Notes) and `ctrl+o` sets open (it no longer reopens to ready).

### Added

- `open` status for captured, untriaged tasks: an expandable `inbox` group under ON DECK, `ctrl+n` picks a task for ready, `ctrl+o` sends it back.
- `tsk status T<n> open`, `tsk list --open`, `tsk list --ready`.
- Projects tab at 110+ columns: the cursored project previews beside the index, `→` makes it a live board, `←` and `Esc` walk back.
- Projects index counts ON DECK and DONE next to NEEDS YOU and IN MOTION.
- `tsk list T<n>` prints the whole task: notes, steps, and thread, in human and JSON form.
- `tsk help <command>` as an alias for `--help`, and `tsk --version` / `-V`.

### Changed

- `tsk --help` is the CLI reference: commands grouped with a Statuses block, and one 80-column skeleton per command (usage, options, examples, refusals, exit codes). Long-form detail lives in the CLI guide.
- Refusals print as `code: message` on stderr for every task command; `archive` and `unarchive` gain stable codes.
- The agent skill (`tsk guide`, `tsk setup <agent>`) is slimmed to rules of engagement, board language, the exit contract, and workflows, reads JSON by default, and gains a `Refine a task` section. Skill 1.2.0; rerun `tsk setup` to update installed copies.
- Task page and expanded quick-add share one Tab ring: Title, Notes, steps, + step, Thread, Scope, back to Title; `Shift+Tab` reverses it.
- Task-page footer shows the thread before the project.
- Inbox heading paints in normal text with no blank row under it.
- `ctrl+s` starts open tasks as well as ready ones.
- Board help (`?`) is a searchable shortcut reference: type to filter by key or action, `Esc` clears then closes.
- Human `tsk list` output wraps to the terminal width, supported from 50 columns.
- The starter tour mentions the projects preview and `tsk help`; the upgrade notice covers this release's features.
- The upgrade notice (`What's new in tsk`) arrives in `review` under NEEDS YOU; the last starter guide seeds as `open` so a fresh board shows both ON DECK groups.
- The Homebrew caveat also points at `tsk setup agents`.

### Fixed

- `tsk setup agents --yes --force` rewrites every detected agent skill even when the version already matches.
- `tsk setup herdr` no longer prints the plugin root on success and reports a previous registration whose root is gone before re-registering.
- The selected task-page footer control is no longer dim inside its highlight.
- Expanded quick-add in a project preview keeps its draft title in the column header and styles the active notes line as an editor.

## v0.8.2

### Breaking

- Task store format 3, migrated automatically on first open. Rolling back to 0.7.x afterwards refuses the file; restore the `tsk.json.v2` backup written beside it if you need to.

### Added

- Starter tour on first board open: four desk tasks (`N1` to `N4`) that teach the tabs, sections, status keys, the task page, and the CLI, each cleared for good with `ctrl+d`, `ctrl+f`, or `ctrl+x`. Agents never see them: `tsk list` hides `N` rows.
- What's new on your desk: after an upgrade, one `N` row can summarise the release with a link to the changelog. This release carries none, so a 0.7.x upgrader sees only the tour.
- `tsk update` upgrades installer-managed copies in place; Homebrew copies print `brew update && brew upgrade tsk`. The board nudges once a day when a newer release is out (`TSK_NO_UPDATE_CHECK` disables).
- `tsk setup` detects the coding agents on your machine and offers to install the tsk skill for each; `tsk setup agents --yes` does it unattended. The curl installer asks the same question once when Herdr is on PATH.
- Added support for OMP with `tsk setup omp`, thanks @bnivanov.
- Outside Git, the current directory is available as a project: `2` opens its board, quick-add files there once it is open. The desk stays the default for capture and the CLI.

### Changed

- The agent skill (`tsk guide`, `tsk setup <agent>`) is rewritten around a quick-reference table and rules of engagement: agents hand work back with `review` and leave `done` to you. Skill version 1.1.0; rerun `tsk setup` to update installed copies.
- Sections hold their order while you work: NEEDS YOU, IN MOTION, DONE and the drawer's ARCHIVED group keep the most recent status change on top, and ON DECK lists its backlog oldest first, `N` rows leading. Editing a task or ticking a step no longer jumps it to the top.

### Fixed

- On a wide board, clicking a task opens its details beside the board and keeps board focus; a double-click during column reflow opens the task you clicked, not a newly exposed control.
- `prefix+t` opens or focuses one board per Herdr workspace, across tabs, and returns to the tab you pressed it from.
- `tsk setup herdr` on a Herdr older than 0.9 says so (`herdr 0.6.8 found; tsk needs 0.9.0 or newer`) and stops before touching the config, instead of failing on `herdr config check` with a usage dump.
- Setup errors that quote Herdr's output keep their line breaks instead of printing a literal `\u{000a}`.

## v0.7.0

### Added

- `tsk guide` prints the agent workflow, and `tsk setup <claude|pi|cursor|grok|codex|opencode|--skill-dir>` installs it as a skill. `tsk --help` ends with a pointer for agents.
- The installer adds `~/.local/bin` to PATH for Bash and Zsh.

### Fixed

- At 110 columns or wider, `Tab` on the quick-add line opened a draft page that was never painted.
- A reopen request replaced by another of the same size in the same instant could be delivered as the first one.

## v0.6.0

### Added

- Native macOS and Linux binaries, a checksum-verifying install script, and a Homebrew formula.
- `tsk setup herdr` registers the installed binary with Herdr and adds `prefix+t` (board) and `prefix+a` (capture).
- CLI: `tsk status`, `tsk edit`, and `tsk steps rename|remove`.
- **NEEDS YOU** section: blocked and review tasks at the top of the board.
- Projects index with search, per-project status counts, and persistent desk · project · projects navigation.
- Quick capture (`tsk capture`) opens the task editor in a Herdr popup; the expanded quick-add takes threads and steps.

## v0.5.0

### Added

- Wide layout: at 110 columns or wider the board and task page form a four-stage slider driven by `←` / `→`.
- Archive for tasks (`ctrl+f`) and projects (from the `p` picker), with a collapsible archived group in the done drawer and read-only focus for archived projects. CLI: `tsk archive`, `tsk unarchive`, `tsk project archive|unarchive`, `tsk list --archived`.
- Trash: deleted tasks move to `trash.jsonl` once undo can no longer reach them and purge after 30 days. `tsk list --deleted` and `tsk trash restore T<n>`.

### Changed

- State files are private on Unix: `~/.tsk` is `0700` and its files `0600`; symlinked state roots are refused.
- Store format 2: a `projects` map; a v1 store migrates on load and keeps a `tsk.json.v1` backup.
- Undo history is capped at 50 entries.
- License is MIT.

## v0.4.0

- Markdown in notes (view and peek): bold, emphasis, code, fenced blocks, headings, lists, in mono modifiers only.
- Mouse text selection: drag to highlight, release to copy via OSC 52.
- Board and task-page scrollbars with click and drag; the current section header pins under the tabs.
- Modal overlays for help, palette, and project picker share one centered card.

## v0.3.0

- Threads: an optional normalized label per task, set with `--thread` on add or in plan JSON, filtered with `list --thread`.

## v0.2.0

- Steps: an ordered checklist on the task page, with `steps <task> add|toggle` on the CLI. Step progress never changes task status.

## v0.1.0

- Queue board for capture and human status (`ready`, `started`, `blocked`, `review`, `done`) inside Herdr, with peek, task page, project scope, done drawer, and undo.
