---
title: Storage
description: "Where tsk keeps tasks and settings: ~/.tsk on macOS and Linux, config.toml, git backups to a private repository, restore, deleted tasks, the update check."
head:
  - tag: title
    content: "tsk storage: files, config.toml, git backups, and restore"
  - tag: meta
    attrs:
      property: og:title
      content: "tsk storage: files, config.toml, git backups, and restore"
---

Where tsk keeps your tasks and settings, how to configure it, and how to back it up. The board, the CLI, and the Herdr and Rex shortcuts share one store.

## Location

| Platform | State directory |
| --- | --- |
| macOS, Linux | `~/.tsk` |
| Windows | `%LOCALAPPDATA%\tsk`, or `%USERPROFILE%\.tsk` when `LOCALAPPDATA` is not set |

- `TSK_STATE_DIR` moves it. `--state-dir <dir>` moves it for one data command.
- With no home directory and no `TSK_STATE_DIR`, tsk refuses to run rather than pick a directory.
- Inside Herdr or Rex, tsk uses the same directory, so their board and a bare terminal show the same tasks.
- Keep it on a local disk. Network drives and synced folders such as Dropbox, iCloud Drive, or OneDrive are not supported; use a [git backup](#git-backups) instead.
- It must be a real directory, not a symlink or a Windows junction.

## Files

| File | Contains |
| --- | --- |
| `tsk.json` | Your tasks, including archived tasks and projects |
| `tsk.json.1` | The previous good copy of `tsk.json`, to [recover](#a-missing-tskjson) from |
| `tsk.json.v<N>` | The store as it was before tsk upgraded its format ([store version](#store-version)) |
| `tsk.json.pre-restore-<time>` | The store a [restore](#restore) replaced; the newest five are kept |
| `config.toml` | Your [settings](#configuration) |
| `trash.jsonl` | [Deleted tasks](#deleted-tasks) |
| `delivery.json` | Which [starter tasks](#starter-tasks) and release notes this directory has received |
| `backup-status.json` | Each backup target's last success, last attempt, and last error |
| `machine-id` | This directory's id, which names its folder in a backup repository and this machine to its [paired devices](/docs/environments/). Set once, from the host name |
| `backup-repos/` | Local clones of backup targets |
| `update.json` | The cached [update check](#update-check) |
| `skill-notice` | The newest agent skill version tsk has checked your installed skills against ([agent skill](/docs/install/#agent-skill)). Safe to delete |
| `fetch-stamps.json` | When each repository's remote was last fetched. Dispatch, the base picker, and cleanup reuse a fetch from the last 60 seconds. Safe to delete |
| `launchers/` | Dispatch launchers. Each one deletes itself once its agent starts |
| `launching/` | Marks of launches under way. One left by an [interrupted launch](/docs/dispatch/#interrupted-launches) tells the next dispatch what to pick up |
| `cleanups/` | Marks of worktree removals under way. After an interrupted removal, the next cleanup refuses and says how to finish by hand |
| `worktrees/` | [Dispatch](/docs/dispatch/#names) worktrees, one folder per repository, unless [`[project."<path>"]`](#project-settings) or [`[dispatch]`](#worktree-location) moves them. Never backed up |

Machines that [share a board](/docs/environments/) keep [more files](#files-of-paired-machines).

`tsk.json` is plain JSON with each task on a line of its own, so a change to one task is a one-line diff in a [git backup](#git-backups).

### Files of paired machines

Only your own user can read these files, and they are never in a backup. On Windows, tsk refuses a volume that cannot protect them.

| File | On | Contains |
| --- | --- | --- |
| `devices.json`, `pairing.json` | Home | The paired devices with their roles, and the digest of an open code. Never a device's secret or the code itself |
| `home.json` | A device | Its Home, and the secret that lets it in. With this file, `tsk` works on Home's board. When its [Homes have names](/docs/environments/#several-homes), only the list of them |
| `homes/` | A device | One folder for each Home that has a name, with that Home's own `home.json`, copy, waiting changes, and key. Never delete it by hand: [`tsk home forget`](/docs/cli/#home) does |
| `mirror.json` | A device | The last board it saw, for when Home is out of reach |
| `outbox.jsonl` | A device | Changes that wait for Home. Never delete it by hand |
| `aliases.json` | A device | Names such as `L-a3f2` and the tasks they stand for |
| `refusal.json` | A device | That Home let this device in no more. The kept board stays closed until it does again |
| `retry.json` | A device | The stopped change that was sent again last |
| `outbox-<device>.jsonl` | A device | Changes from before it was paired again. Never sent, and shown by [`tsk sync status`](/docs/cli/#sync). Safe to delete once you read them |
| `owner-key.json` | Where you approve | Your key for [approvals](/docs/dispatch/#approve-a-launch). Anyone who has it can approve as you |
| `runner.json`, `runner-trust.json` | A runner | Its own secret, the keys it trusts, and where its projects are |
| `runner-approvals.jsonl` | A runner | Every approval it used up, with the text of the task or message you approved. Kept for good, also when the task is deleted and purged on Home. Never delete it by hand: it stops a used approval from working twice |
| `runner-dispatches.json` | A runner | The agents it launched. Never delete it by hand |
| `runner-door-<device>.json` | Home | The way to a runner while it is connected |
| `mirror-revisions.json` | Home | For each device, the number of the last copy of the board made for it |

### A missing `tsk.json`

When `tsk.json` is gone and `tsk.json.1` is still there, every command that reads tasks exits 3 and a new board does not open. Nothing is written, so an empty board never replaces your tasks. Do one of these:

- Copy `tsk.json.1` to `tsk.json`. It holds your tasks as they were before the last save.
- Run [`tsk restore`](#restore) to bring back a version from a backup.
- Move `tsk.json.1` away to start with an empty board.

A board that was already open still holds your tasks: its next save writes `tsk.json` again.

## Configuration

`config.toml` in the state directory holds agent profiles, project settings, the worktree location, the merge method, board defaults, [runner settings](#runner-settings), and [backup targets](#settings).

- The first full board open writes a starter file when none exists. It lists every setting of that version with its options and default, and holds commented examples that take effect only when you uncomment them.
- `tsk backup setup` and `tsk backup add` also create the file when they have an entry to write. Quick capture, setup, and every other command never do. tsk never replaces an existing file, even an empty one.
- tsk never edits profiles or other settings: edit the file yourself. Only the [backup verbs](#git-backups) write to it, and only `[[backup]]` entries.

### Agent profiles

Each `[agent.<name>]` table is a profile you can [assign](/docs/dispatch/#assign) to a task.

```toml
[agent.implementer]
command = ["pi"]
prompt = "Work on T{number}: {title}\n\n{notes}\n\n{steps}"

[agent.implementer.env]
PI_PROVIDER = "anthropic"
```

| Key | Required | Value |
| --- | --- | --- |
| `command` | Yes | The program and its arguments, as a list of strings |
| `prompt` | No | The agent's first message. Replaces project `prompt`, `[dispatch] prompt`, and the default |
| `prompt_append` | No | Text added after the prompt, after `[dispatch]` and project `prompt_append`. A table sets `prompt` or `prompt_append`, not both |
| `env` | No | Environment variables for this agent only, as strings |
| `placement` | No | `tab`, `split`, or `minimized`: where this agent [opens](#placement). Overrides the project's and `[dispatch]` `placement` |

- A name follows the thread rules: lowercase letters, digits, `-` and `.`, starting with a letter or digit, up to 32 characters. Quote a name with dots: `[agent."review.strict"]`.
- tsk sets `TSK_AGENT` to the profile name, so the agent's blocks, reviews, and replies carry that name.

#### Using `direnv`

To load a project's `.envrc` when an agent launches, wrap the command with `direnv exec`:

```toml
# direnv.toml
[whitelist]
prefix = ["/home/you/.tsk/worktrees/app/"]
```

```toml
# config.toml
[agent.implementer]
command = ["direnv", "exec", "{worktree}", "pi"]
```

The whitelist trusts every `.envrc` under that prefix, so scope it to one repository. Use an absolute path with a trailing `/` so direnv skips sibling folders such as `app-fork`. A leading `~/` strips the trailing slash in direnv.

### Prompt and placeholders

The prompt goes to the command as its last argument. `command`, every `prompt`, and every `prompt_append` can use these placeholders; tsk replaces nothing else.

| Placeholder | Value |
| --- | --- |
| `{number}` | Task number, without the `T` |
| `{title}` | Title |
| `{notes}` | Notes |
| `{steps}` | Steps, one per line as `[ ]` or `[x]` |
| `{artifacts}` | [Artifacts](/docs/task-page/#artifacts), one per line as `- <label>: <target>`, or `- <target>` without a label |
| `{worktree}` | The task's worktree path |
| `{branch}` | The task branch |
| `{base}` | The short base branch name, such as `dispatch` for `origin/dispatch` |
| `{on}` | Who the agent hands review to: the project's [`review_on`](#project-settings), or `you` |

Without any `prompt`, tsk sends this default. A `prompt` replaces the default and any broader `prompt`. To keep the base prompt and add to it, use `prompt_append`.

```text
You were dispatched to T{number} ({title}) in worktree {worktree} on branch {branch}, based on {base}. tsk sets its status on launch: do not start it yourself.

1. Read the task: `tsk list {number} --json --compact --include last-closed`. The notes are your brief. On a relaunch, start with `last_closed`, the record that closed last: its `replies`, or its `feedback` and failed `checks` when it was `sent_back`.
2. Follow the repo's agent instructions: read AGENTS.md or CLAUDE.md, unless it is already in your context.
3. Work only on {branch}. Tick steps as you finish them: `tsk steps {number} check <short_id>... --json`. Run the project's checks before saying you are done.
4. Push and open a pull request into {base}, unless the lines after this list say otherwise. Never merge it.
5. Hand back: `tsk status {number} review --on {on} --done "…" --check "…" --json`, one short `--done`, one `--check` per thing to verify, `--next` for what comes after, `--artifact <url|/abs/path>` per link. When you need a decision, block it with your question: `tsk status {number} blocked --on {on} --why "…" --json`, adding `--needs` and one `--option` per choice. If your notes name someone else to hand it to, use that name instead of {on}. Then stop and wait.
6. `[tsk T{number} unblocked] …` answers your block, and `[tsk T{number} reply] …` is a reply. `[tsk T{number} sent back] …` is review feedback, with any failed checks: address it, then set review again.
7. Never set the task to done; the person who reviews it does.

These commands are all you need; `tsk guide worker` has the rest. Exit 1 is a refusal: fix the cause it names. Exit 2 saved nothing: fix the command. Exit 3 is unsure: read the task before you retry.
```

The base prompt is the first one set:

1. The profile's `prompt`.
2. The project's `prompt`.
3. `[dispatch]` `prompt`.
4. The default prompt above.

Then tsk adds each non-empty `prompt_append`, with a blank line between parts:

1. `[dispatch]` `prompt_append`.
2. The project's `prompt_append`.
3. The profile's `prompt_append`.

[`tsk dispatch T12 --show-prompt`](/docs/cli/#dispatch) prints the result for one task without launching anything.

### Pull requests

`pull_request` says whether the default prompt asks the agent for a pull request. Set it for every project under `[dispatch]`, or for one under [`[project."<path>"]`](#project-settings), which wins:

```toml
[dispatch]
pull_request = "off"   # "auto" (the default) or "off"
```

| Value | The agent is asked to |
| --- | --- |
| `auto` | Push and open a pull request when the repository has a Git remote, and only commit when it has none or Git cannot answer |
| `off` | Only commit, always |

Without a pull request, line 4 of the default prompt reads:

```text
4. Commit your work on {branch}. Do not push it or open a pull request, unless the lines after this list say otherwise. Never merge it.
```

- The setting changes the default prompt only. A `prompt` of your own is sent as written.
- Any configured remote address counts under `auto`, including a local path. Set `pull_request = "off"` for repositories that do not use pull requests.
- A task dispatched to another machine uses that machine's `config.toml` and repository. Home's setting is not sent, and changing `pull_request` does not end a signed approval.
- It is an instruction to the agent, not a lock. A task's notes or the repository's agent instructions can still ask for a pull request.

### Project settings

A `[project."<path>"]` table holds dispatch settings for one repository. It lives only in your `config.toml`, so your workflow never lands in the repository.

```toml
[project."~/code/my-app"]
review_on = "coordinator"
prompt_append = "Run `make check` before review."
worktrees = "~/code/my-app-worktrees"
```

| Key | Value |
| --- | --- |
| `review_on` | Who agents hand review to (`{on}`): `you` (default, also written `me`), an agent profile name, or a name matching [thread rules](/docs/capture/#thread-names) (lowercase letters, digits, `-`, `.`, up to 32 characters; does not expand `[board] me`) |
| `prompt` | Prompt replacing `[dispatch]` `prompt` and the default for this project |
| `prompt_append` | Text added after the prompt, after `[dispatch]` `prompt_append` and before the profile's own `prompt_append`. A table sets `prompt` or `prompt_append`, not both |
| `pull_request` | `auto` or `off`, overriding [`[dispatch]` `pull_request`](#pull-requests) |
| `placement` | `tab`, `split`, or `minimized`, overriding [`[dispatch]` `placement`](#placement) |
| `worktrees` | Worktree root for this repository, overriding [`[dispatch]` `worktrees`](#worktree-location). Must be absolute or start with `~`, outside the project |

- The key is the repository's path. `~` is your home folder, and a trailing slash or a symlinked spelling of the same folder still matches.
- When two keys name the same repository, the first one in the file wins.
- Desk tasks have no project, so they get no project settings and `{on}` is `you`.
- An unknown key, a `review_on` that is not a valid name, a `pull_request` other than `auto` or `off`, a `placement` other than `tab`, `split`, or `minimized`, or setting both `prompt` and `prompt_append` is an [error](#errors) like a broken profile.
- A bad `worktrees` value inside `[project."<path>"]` keeps profiles usable and only refuses dispatch and `--show-prompt` with `agent-config`.

How tsk launches the command:

- **macOS and Linux:** the command and `env` go into a private launcher file that runs once, then deletes itself. The pane shows only `/bin/sh "…/launchers/dispatch-….sh"`. The command starts with your login shell's environment, so any shell works. No task text or `env` value is typed into your shell or its history.
  - The program must be an executable on your login shell's `PATH`. Shell functions and aliases are not used.
  - `env` names must be variable names: letters, digits, and `_`, not starting with a digit.
  - Dispatch refuses a [state directory](#location) whose path contains `$`, `` ` ``, `\`, `"`, or `!`.
- **Windows ([preview](/docs/dispatch/#windows-preview)):** the same command and `env` run through Windows PowerShell. Write paths as TOML literal strings so backslashes stay as typed: `command = ['C:\Users\you\.local\bin\claude.exe']`.

### Worktree location

The `[dispatch]` table sets where [dispatch](/docs/dispatch/#names) puts new worktrees and sets global [prompt defaults](#prompt-and-placeholders):

```toml
[dispatch]
worktrees = "~/code/worktrees"   # the default is worktrees in the state directory
prompt_append = "Skip opening a pull request until tests pass."
```

| Key | Value |
| --- | --- |
| `worktrees` | Worktree root for all projects, unless [`[project."<path>"]` `worktrees`](#project-settings) overrides it |
| `prompt` | Prompt replacing the default for every dispatch |
| `prompt_append` | Text added after the prompt for every dispatch, before project and profile `prompt_append`. A table sets `prompt` or `prompt_append`, not both |
| `pull_request` | `auto` (default) or `off`: whether agents are asked for a [pull request](#pull-requests) |
| `placement` | `tab` (default), `split`, or `minimized`: where agents [open in Rex](#placement) |

- tsk picks the worktree root from `[project."<path>"]` `worktrees`, then `[dispatch]` `worktrees`, then `worktrees` in the state directory.
- Each worktree goes under `<worktrees>/<repo>/`, such as `~/code/worktrees/app/tsk-t12-fix-login-timeout`.
- The path must be absolute or start with `~`.
- Worktrees must land outside the task's project. The project's parent folder is refused because `<worktrees>/<repo>` lands on the project itself. Use a sibling folder such as `~/code/app-worktrees` instead.
- Inside-project paths are refused to avoid embedded repositories after `git add -A`. They also keep file watchers, builds, searches, and parent config lookups away from nested checkouts.
- A task already dispatched keeps its worktree where it is. Cleanup removes it from there.
- A relaunch after cleanup recreates the worktree under the current setting.

### Placement

`placement` says where a dispatched agent opens in Rex or Herdr. Set it for every project, for one project, or for one agent:

```toml
[dispatch]
placement = "split"   # "tab" (the default), "split", or "minimized"

[agent.planner]
command = ["claude"]
placement = "tab"
```

| Value | In Rex, the agent opens | In Herdr, the agent opens |
| --- | --- | --- |
| `tab` | In a new tab | In a new workspace |
| `split` | In a new pane to the right of the one you dispatch from | The same |
| `minimized` | In a minimized floating pane of the tab you dispatch from | In a new workspace, as with `tab` |

The first one set decides:

1. `placement` in the assignee's [`[agent.<name>]`](#agent-profiles).
2. `placement` in [`[project."<path>"]`](#project-settings).
3. `placement` in `[dispatch]`.
4. `tab`.

- No value takes the focus from the pane you work in.
- With several tasks marked, each one gets its own tab, workspace, or pane. With `split`, each pane opens beside the one before it, so yours keeps half of the space.
- `tab` applies when tsk does not know its own Rex or Herdr pane, and always on [another machine](/docs/dispatch/#on-another-machine).

What a pane means for relaunch and cleanup: [tab or pane](/docs/dispatch/#tab-or-pane).

### Merge method

`m` on the [cleanup card](/docs/dispatch/#merge-the-pull-request), and `--merge` on [`tsk status … done`](/docs/cli/#status) and [`tsk clean`](/docs/cli/#clean), merge the task's pull request with the GitHub CLI. The `[merge]` table picks how:

```toml
[merge]
method = "squash"   # "merge" (the default), "squash", or "rebase"
```

### Board defaults

The `[board]` table sets the initial [group and sort](/docs/board/#group-and-sort) layout, whether [live lines](/docs/board/#rows) show under rows, and the name the board calls you:

```toml
[board]
group = "assignee"        # desk: none, project, thread, or assignee
sort = "recent"           # desk: recent, project, thread, title, assignee, or due
project_group = "thread"  # project boards: none, thread, or assignee
project_sort = "title"    # project boards: recent, thread, title, assignee, or due
messages = "hidden"       # live lines under rows: shown or hidden
me = "sam"                # your name on the board; the default is you
```

- A missing key keeps its default: `none`, `recent`, and `shown`.
- The project keys also set the wide Projects preview.
- `g`, `s`, and `z` change the layout for the session only. Nothing is written back.

`me` replaces `@you` wherever the board names you. That covers assignee labels, pickers, filter, group, and sort, who a block or review waits on, your replies, and the paper trail.

- Sentences addressed to you keep "you". `tsk list --json` still says `you`.
- The CLI takes `you`, `me`, or your name for yourself, in `--assignee` and `--on`.
- The name follows the [thread name](/docs/capture/#thread-names) rules.
- A name that is also an agent profile is an error: the board says so on its status row and calls you `you`.

### Runner settings

These tables go in the `config.toml` of a machine that [runs agents for another one's board](/docs/dispatch/#on-another-machine):

```toml
[runner]
enabled = true
confirm = true

[serve]
allowed_roots = ["~/code"]
```

| Key | Default | Meaning |
| --- | --- | --- |
| `[runner]` `enabled` | `false` | Whether this machine runs agents for the board at all |
| `[runner]` `confirm` | `true` | Ask at the runner's terminal before each launch, message, cleanup, and merge. `false` is for a machine nobody sits at |
| `[serve]` `allowed_roots` | None | Folders with the repositories agents may work in, absolute or starting with `~` |

A repository counts as allowed when it, its main checkout, and its Git directory are all inside one of those folders, with every symlink followed.

### Errors

An unknown key or a bad value in one table never blocks the others. A file that is not valid TOML breaks them all.

| Mistake | What happens |
| --- | --- |
| Unknown top-level key or table | Ignored, so a file written for a newer tsk still loads |
| Unknown key inside `[agent.<name>]`, `[project."<path>"]`, `[dispatch]`, `[merge]`, `[board]`, `[runner]`, `[serve]`, or `[[backup]]` | That table is an error |
| Broken profile or `[project."<path>"]` | The board opens without profiles and shows the error on its status row. `tsk add` and `tsk edit` with an assignee exit 2 without saving |
| Broken `[dispatch]`, any invalid `[project."<path>"]` `worktrees`, or a `worktrees` folder that puts worktrees inside the project | Only dispatch and `--show-prompt` refuse, with `agent-config`. The board, profiles, assignment, and cleanup still work |
| Broken `[merge]` | Only merging refuses: the cleanup card says why, and the CLI refuses with `merge-config` |
| Broken `[board]` | The board opens at the default layout and shows the error on its status row. A bad `me` leaves the layout alone and names you `you` |
| Broken `[runner]` or `[serve]` | This machine launches nothing for its board, and `tsk runner status` exits 3 with the error |
| Broken `[[backup]]` | No backup runs. Every full board open shows `backup off:` and the error on its status row. `tsk backup`, `tsk backup list`, and `tsk restore` exit 1 with the error |

## Git backups

`tsk.json.1` and `tsk.json.v<N>` sit on the same disk as the store. A backup target keeps copies in a git repository somewhere else, such as a private GitHub repository.

```sh
tsk backup setup                                  # make (or reuse) a private GitHub repository and add it
tsk backup add git@gitlab.com:me/tsk-backup.git   # any other git repository
tsk backup list                                   # targets, last backup, last error
tsk backup                                        # back up to every target now
tsk backup remove 2                               # by number in list, URL, or path
```

Every flag: [`tsk backup`](/docs/cli/#backup).

### Set up with GitHub

`tsk backup setup` needs the [GitHub CLI](https://cli.github.com) (`gh`), installed and logged in with `gh auth login`. On Windows, install it with `winget install GitHub.cli`.

It uses `<your GitHub user>/tsk-backup`, or the repository you name with `--repo`: `name`, `owner/name`, or `host/owner/name` for GitHub Enterprise.

| The repository | Setup |
| --- | --- |
| Does not exist | Creates it, private and empty |
| Is private and empty, or already holds tsk backups | Uses it |
| Is private and holds other content | Refuses |
| Is internal (enterprise) | Uses it, and notes that everyone in the enterprise can read it |
| Is public | Refuses: backups hold your task notes |

Setup then adds the repository like `tsk backup add`, using the clone URL that matches your `gh` git protocol. Running it again changes nothing. On a new machine with an empty store, it says when the repository holds other machines' backups and suggests `tsk restore`. It never restores by itself.

### Add any repository

`tsk backup add` takes a git URL (`git@host:me/repo.git`, `https://…`, `ssh://…`, `file://…`) or the path of a local repository.

- It runs the first backup straight away and prints where it went. With nothing to back up yet, it still clones the repository, so a wrong URL shows at once.
- If the first backup fails, the target stays in `config.toml` and the command exits 1. Fix the problem, then run `tsk backup`.
- Adding a target that already exists only updates its `every`.

A local bare repository inside a Dropbox, iCloud Drive, OneDrive, or Google Drive folder works for **one machine only**. Two machines pushing to the same synced folder can corrupt it. For several machines, use a hosted repository.

### Settings

The backup verbs write `[[backup]]` entries to `config.toml`. You can also edit them by hand:

```toml
[[backup]]
url = "git@github.com:me/tsk-backup.git"
every = "save"             # "save" (the default) or "daily"
```

| Key | Default | Meaning |
| --- | --- | --- |
| `url` | Required | A git URL or a local path |
| `every` | `save` | `save`: after every save. `daily`: on the first save or full board open 24 hours after the last backup; a failed attempt is retried ten minutes later |
| `kind` | `git` | Optional. `git` is the only kind |

### What is pushed

Each machine writes its own folder, `machines/<machine-id>/`, such as `machines/devbox-664a1c4a/`: the host name plus eight random characters. The name is set once and stays when the host is renamed. Two machines with the same host name get different folders.

The folder holds:

- `tsk.json`, byte for byte.
- `config.toml`, [without its secrets](#what-is-left-out-of-configtoml).
- `machine.toml`: the host name and tsk version.

Each backup is one commit on the repository's default branch, so its history holds every version. Several machines can share one repository.

- Backups are not encrypted and contain your task notes: keep the repository private.
- Trash is not backed up, nor are the [files of paired machines](#files-of-paired-machines).
- A store or `config.toml` that does not parse is not pushed. A store unchanged since the last backup is not pushed again.
- tsk never deletes a machine folder that stopped receiving backups, or a clone under `backup-repos/`. Delete them by hand when you no longer need them.

Once the store holds 10 tasks with no backup target set, the board shows `No backup yet: run tsk backup setup` once per state directory.

### What is left out of `config.toml`

| Setting | In the backup |
| --- | --- |
| Comments | Left out |
| Values under `[agent.<name>.env]` | `"<not backed up>"` |
| `url` of a backup target | Without its credentials |
| `[runner]`, and `allowed_roots` in `[serve]` | As written |
| In `[runner]` or `[serve]`: an unknown key, or a value that is neither `true` or `false` nor a list of strings | `"<not backed up>"` |

Everything else is pushed as you wrote it, the arguments of a profile's `command` included. Keep keys and tokens out of those: put them under `[agent.<name>.env]`. Fill in what was left out by hand after copying a table over.

### Troubleshooting

Saves and board opens never wait for a backup: when a target is due, tsk backs it up in the background.

- A failure shows in `tsk backup list`, and on the status row at every full board open until the target succeeds.
- A broken `[[backup]]` table stops every backup until you fix it ([errors](#errors)).
- `tsk backup` runs every target in the foreground and exits 1 if any failed.
- Background backups have no terminal, so git must reach the repository without a prompt. After a first backup that worked, `add` and `setup` check that a background backup can reach it too, and say so when it cannot.
- The usual cause is an ssh key with a passphrase and no ssh-agent visible to the board (such as a board started in Herdr without `SSH_AUTH_SOCK`). Load the key into a shared agent (on macOS, `UseKeychain yes` and `AddKeysToAgent yes` in `~/.ssh/config`), or use https with a credential helper.
- tsk runs your own `git` with your credentials. Background backups commit as `tsk`, without signing or hooks.

### Credentials

Prefer ssh or a credential helper to a token in a backup URL. A URL such as `https://me:TOKEN@github.com/me/tsk-backup.git` works, with these limits:

- `config.toml` keeps the URL as you wrote it, token included.
- Backups never push the token: the pushed `config.toml` has it removed.
- git gets the token privately, never on its command line or in the backup's local clone. Other local users cannot see it in the process list.
- Any user name or token in the URL is the only login git tries for that target. Your credential helper is not asked and stores nothing.
- For Azure DevOps or Bitbucket URLs that start with a user name, such as `https://org@dev.azure.com/org/p/_git/tsk-backup`, leave the `org@` part out of the backup URL. Your credential manager (Git Credential Manager, osxkeychain) then logs you in.
- Every command prints the URL with its credentials as `***`, such as `https://***@github.com/me/tsk-backup.git`. `tsk backup remove` takes that form too, unless two targets share it: then give the number or the full URL.

## Restore

```sh
tsk restore             # list versions, then choose one
tsk restore 3f9a1c2e    # restore one version without asking
```

`tsk restore` lists the versions every target holds, newest first, with an id, time, host name, task count, and target. It shows the newest 20 per machine; `--all` shows every one. An id restores the version it names, shown or not. In a terminal it asks which to restore.

- Quit every board and quick capture on the store first: restore refuses while one is open.
- A command still running when the restore lands, such as a `tsk dispatch` mid-launch, keeps nothing and says the store was restored. When its launch was undone, run it again. When an agent it started may still run, check or stop it first.
- The store it replaces is kept as `tsk.json.pre-restore-<time>`, in UTC. The newest five copies are kept.
- A version from an older tsk migrates on the next open. One from a newer tsk is refused until you update.
- Task numbers never go backwards: new tasks continue after the highest number the replaced store or trash held.
- When a target is out of reach, tsk says so and offers the versions it fetched from it before. Restoring one needs no network.
- Restore never changes `config.toml`. It prints the `git show` command for the `config.toml` saved with that version, so you can copy settings over by hand.
- A task number such as `T12` is not a version. To bring back a deleted task, use `tsk trash restore T12`.

On a new machine, add the same repository, then restore:

```sh
tsk backup setup        # or: tsk backup add <git-url>
tsk restore
```

## Store version

Some releases change how `tsk.json` is written. The first save after such an update keeps the file from before as `tsk.json.v<N>`, and an older tsk cannot open the new one.

This version does so: tsk 0.15 and older cannot open its `tsk.json`. The copy from before is `tsk.json.v8`.

To roll back: quit every board, then copy `tsk.json.v<N>` over `tsk.json`. Changes made since the upgrade are lost.

## Deleted tasks

A deleted task moves to `trash.jsonl` once undo can no longer bring it back, or after seven days. Trash is purged 30 days after deletion.

```sh
tsk list --deleted --all
tsk trash restore T12
```

`tsk list --deleted` shows recent deletions and trash together. `tsk trash restore` reads trash only: use `ctrl+u` on the board for a deletion that has not moved there yet.

## Starter tasks

The first full board open puts four starter tasks on your desk, painted `N1`…. They arrive once per state directory: mark one done, archive it, or delete it, and it never returns.

After an upgrade with unseen release notes, the first board open adds one `What's new in tsk` task to your desk in review under **NEEDS YOU**. Missed releases stack in that one task, newest first, with a changelog link. A new install shows none. Clear it like a starter task.

## Update check

When the board opens, tsk asks GitHub for the latest release if its last check is more than 24 hours old. A board left open checks again once a day. A newer version shows on the status row as `vX.Y.Z available, run tsk update` as soon as the check finishes.

The check sends no task data, and a failed check stays silent. Quick capture and the CLI never check.

| Setting | Effect |
| --- | --- |
| `TSK_STATE_DIR` | Override the [state directory](#location) |
| `TSK_HOME=<name>` | The [Home](/docs/environments/#several-homes) that `tsk` works with. A name that is not here refuses, also with `tsk join` |
| `TSK_MODE=capture` | Open [quick capture](/docs/capture/) instead of the board |
| `TSK_AGENT` | Set automatically inside a dispatched agent so CLI writes carry its profile name |
| `HERDR_ENV`, `REX_BLOCK`, `REX_SESSION` | Set by Herdr (`HERDR_ENV=1`) or Rex to enable [dispatch](/docs/dispatch/) and cleanup (Herdr takes precedence when both are set) |
| `TSK_NO_UPDATE_CHECK` | Turn off the release check and update notice |
| `TSK_UPDATE_CURL=/path/to/curl` | macOS and Linux: absolute path to `curl` for update checks and `tsk update` (default `/usr/bin/curl`). Windows uses a built-in HTTPS client |

[Upgrade tsk](/docs/install/#upgrade).
