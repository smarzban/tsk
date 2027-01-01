---
title: CLI
description: "Reference for the tsk command: add, list, status, edit, steps, dispatch, backup, and the rest, with flags, JSON output, refusal codes, and exit codes."
head:
  - tag: title
    content: "tsk CLI reference: commands, flags, output, and exit codes"
  - tag: meta
    attrs:
      property: og:title
      content: "tsk CLI reference: commands, flags, output, and exit codes"
---

The `tsk` command reads and changes the same tasks as the board, and a running board shows each change. This page is the reference for every command, flag, output, and exit code. Agents start with [tsk for agents](/docs/agents/), the workflow `tsk guide` prints.

```sh
tsk add -t "Fix login timeout"
tsk list
```

## Commands

| Command | Does |
| --- | --- |
| [`tsk [--home <name>]`](#the-board) | Open the board. Any other argument before a command is a usage error, exit 2 |
| `tsk capture [--home <name>] [--state-dir <dir>]` | Open [quick capture](/docs/capture/#in-the-terminal); saving or discarding exits. Any other argument is a usage error, exit 2 |
| [`tsk add`](#add) | Add a task, or every task in a JSON plan |
| [`tsk list`](#list) | Read tasks |
| [`tsk watch`](#watch) | Wait until matching tasks change |
| [`tsk status`](#status) | Set a task's status, block it, or put it up for review |
| [`tsk edit`](#edit) | Change a task's title, notes, assignee, thread, base, environment, due date, after list, or who its block or review waits on |
| [`tsk steps`](#steps) | Add, toggle, rename, move, or remove a step |
| [`tsk checks`](#checks) | Mark a review check open, passed, or failed |
| [`tsk artifacts`](#artifacts) | List, attach, or remove a task's URLs and file paths |
| [`tsk reply`](#reply) | Answer a block, or give feedback on a review |
| [`tsk dispatch`](#dispatch) | Launch a task's assigned agent, in its own worktree by default |
| [`tsk approve`](#approve) | Sign what an agent on another machine may do |
| [`tsk clean`](#clean) | Remove a dispatched task's worktree and merged branch |
| [`tsk archive`](#archive) / [`unarchive`](#unarchive) | Hide a task, or put it back |
| [`tsk project`](#project) | Archive, unarchive, or title a project, or say which directory is one |
| [`tsk serve`](#serve) | Serve the board to the devices you paired with it |
| [`tsk join`](#join) | Pair this machine with a board served elsewhere |
| [`tsk home`](#home) | Name, list, or forget the Homes this machine is paired with |
| [`tsk sync`](#sync) | Send what a device changed offline, and settle conflicts |
| [`tsk runner`](#runner) | Run agents on this machine for the board it joined |
| [`tsk trash`](#trash) | Restore a deleted task |
| [`tsk backup`](#backup) | Back the store up to git repositories |
| [`tsk restore`](#restore) | Put a backed-up version of the store back |
| [`tsk setup`](#setup) | Register Herdr or Rex, or install the agent skills |
| [`tsk update`](#update) | Install the latest stable release |
| [`tsk guide`](#guide) | Print the agent workflow, or one topic of it |

- `tsk --help` lists the commands. `tsk help <command>` and `tsk <command> --help` print the same reference for one command: usage, flags, examples, refusals, and exit codes. Help wraps at 80 columns.
- `-h` is the same as `--help`, for `tsk` and every command.
- An unknown flag prints a `hint:` line above the usage, such as `hint: use -n or --notes for the notes` or `hint: did you mean --thread?`.
- `add`, `status`, `edit`, `steps`, `checks`, `artifacts`, `reply`, `dispatch`, `clean`, `archive`, and `unarchive` take `--json` for a [receipt](#receipts) of the change.
- On a [paired device](/docs/environments/#work-on-a-device), commands about tasks work on Home's board. The ones that belong to Home refuse with `home-only`.
- `tsk --version` (or `-V`) prints `tsk <version>`. It takes no command.
- Every command that reads or writes tasks or pairs machines takes `--state-dir <dir>` to use another [state directory](/docs/storage/#location). `setup`, `update`, and `guide` do not.
- Commands about tasks, `approve`, `sync`, and `capture` take `--home <name>` on a machine with [named Homes](#which-home).
- A flag value starting with `-` needs the `=` form (`--title="-fix parser"`, `--notes="-5 degrees"`). [`tsk reply`](#reply) and [`tsk steps`](#steps) take `--` before such text instead.
- Human output escapes terminal control characters stored in tasks. JSON keeps the text as stored.

## Statuses

| Status | Meaning |
| --- | --- |
| `open` | Captured, not yet picked (inbox) |
| `ready` | Picked, up next (on deck) |
| `started` | In motion |
| `blocked` | Waiting on something |
| `review` | Done by the agent, waiting on you |
| `done` | Closed |

New tasks start `open`. Nothing sets `done` automatically.

## Addresses

`T12`, `t12`, `12`, and the task's UUID all name the same task, in any project.

A task added on a device [without Home](/docs/environments/#while-home-is-out-of-reach) has a name such as `L-a3f2` until Home numbers it. Every command on that device takes it, also afterwards.

On a machine with several Homes, `work:T12` and `work:L-a3f2` name a task of the Home called `work` ([which Home](#which-home)).

Rows the board paints as `N1`, `N2`… are notices: starter tasks and release notes. No command addresses them and `tsk list` leaves them out.

## Scope

`add` and filtered `list` use the repository you run them in, or the desk outside Git. A command given a task address ignores the scope.

| Flag | Scope |
| --- | --- |
| `--desk` | The desk |
| `-p <name>`, `--project <name>` | The project with that [title](/docs/board/#project-titles), else the one project on the board with that basename, ignoring case |
| `-p <path>` | An existing absolute directory (`/…`, `~/…`, `C:\…`, `~\…`) |
| `--all` (`list` and `watch` only) | Every project and the desk |

- A bare name for `add` must match exactly one project the board knows: one with tasks, an archived one, or the repository you are in. Otherwise it refuses with `unknown-project`.
- Only an absolute path to an existing directory creates a new project. Relative and missing paths refuse. On a [paired device](/docs/environments/#work-on-a-device), a path that starts with `./` or `../` works too.
- `tsk list -p <name>` lists nothing for an unknown name. When two or more projects share a name, it refuses with `unknown-project` and prints their paths (`Title (path)` when titled); pass a path instead.
- A title matches before a basename, so `-p atlas` names the project titled `atlas` even when another project's folder is `atlas`.

## Which Home

A device with [named Homes](/docs/environments/#several-homes) chooses a Home before contacting it. The first match decides where the command goes.

| Order | The command goes to |
| --- | --- |
| 1 | The Home you name: `--home work`, or a task such as `work:T12` |
| 2 | The Home in `TSK_HOME` |
| 3 | An unnamed Home, or the only named Home when no checkout is involved (`--desk` or outside Git without a project path) |
| 4 | The one Home that has this repository as a checkout. A worktree counts as its main checkout |
| 5 | With several Homes, the only one with a project that shares this Git `origin` |
| 6 | Outside of Git repositories, the one Home that has the project you name with `-p atlas` |
| 7 | Outside of Git repositories, the default Home: [`tsk home default work`](#home) |

**`TSK_HOME` is a fence.** While it is set, a command that names another Home refuses with `home-pinned`: by `--home`, by `work:T12`, or by `--all-homes` on a machine with several.

- It goes by the copies of the boards on this machine, so it works offline too. While it looks, no Home hears of your directory.
- A path in `-p <path>` or a JSON plan's `project` replaces the current directory, even outside Git. An omitted `project` uses the current directory.
- `--desk` and `"project": null` select the desk. With several Homes, the current repository still decides which Home's desk. With one named Home, the repository plays no part.
- All projects in a plan must lead to one Home. An item that fails by itself, such as one without a title, does not count.
- An unknown repository gives `unknown-home`, even with a default. Add one task with `--home work`, and `work` knows the checkout from then on.
- With one named Home, only the exact checkout counts. A matching Git `origin` alone gives `unknown-home`. [Quick capture](/docs/capture/#in-the-terminal) asks before you type.
- A Home is not told of a directory that is another Home's. `tsk add --home work` there adds to the desk of `work`, and a line on stderr says so. The same `origin` does not change that.
- To have two Homes share a directory, say it to the second one: `tsk project link atlas ~/code/atlas --home work`.
- A file in a directory that is another Home's refuses as an artifact with `other-home`. So does one in a repository inside of that directory.
- One command changes tasks of one Home. `--after work:T12` on a task of another Home refuses with `other-home`, and so does a plan with tasks of two. Nothing is saved then.
- With several Homes, name one for `approve` and `sync resolve`, or set `TSK_HOME`.
- `tsk list --all-homes` and [`tsk sync --all-homes`](#sync) ask every Home.

```sh
tsk status work:T12 done
```

| Code | Cause |
| --- | --- |
| `home-required` | Nothing says which Home it is |
| `unknown-home` | No Home here has that name, this checkout, or the project you named |
| `ambiguous-home` | More than one Home has this checkout, its `origin`, or a project of that name |
| `home-mismatch` | `--home` and the task name different Homes |
| `home-pinned` | `TSK_HOME` is another Home than the one the command names, or the command has `--all-homes` or `--home all` |
| `other-home` | The command is about tasks of two Homes, or tells one Home of another one's directory |
| `home-unreadable` | The copy of a Home's board is missing or damaged, so nobody can tell. `tsk list --home <name>` gets it again |

### The board

With several Homes, `tsk` opens the board of each one in one window. `shift+H` [switches between them](/docs/board/#switch-home). The first of these that applies shows first:

1. The Home in `tsk --home work`, or the list of [all Homes](/docs/board/#all-homes) with `tsk --home all`.
2. The Home that this directory leads to, as in steps 4 and 5 above.
3. The list of all Homes.

- With `TSK_HOME` set, the board opens for that Home alone. `--home` with another name, or with `all`, refuses with `home-pinned`.
- On a machine with one Home or none, `tsk --home all` opens the one board there is.
- With one named Home, `tsk` opens on the desk in an unknown checkout. Use `tsk --home personal` to work in that checkout.

## add

Creates one task from flags, or every task in a JSON plan.

```text
tsk add -t <title> [-n <notes>] [-p <project> | --desk] [--thread <name>] [--assignee <name> | --unassign] [--base <branch> | --clear-base] [--checkout worktree|branch | --clear-checkout] [--env <name> | --clear-env] [--due <date>] [--step <text>]... [--after <task>]... [--status open|ready] [--json] [--compact] [--home <name>] [--state-dir <dir>]
tsk add [--file <path|->] [--home <name>] [--state-dir <dir>]
```

| Flag | Meaning |
| --- | --- |
| `-t`, `--title <title>` | Title, required without a plan |
| `-n`, `--notes <notes>` | Notes; blank notes are left out |
| `-p`, `--project`, `--desk` | [Scope](#scope) |
| `--thread <name>` | A [thread name](/docs/capture/#thread-names) |
| `--assignee <name>` | An agent profile from [`config.toml`](/docs/storage/#configuration), `me`, or a person ([names](/docs/dispatch/#assignee-names)) |
| `--unassign` | No assignee |
| `--base <branch>` | Dispatch from this existing branch of the project ([base branch](/docs/dispatch/#base-branch)) |
| `--clear-base` | Dispatch from the project's default branch |
| `--checkout worktree\|branch` | Where its agent [works](/docs/dispatch/#worktree-or-branch): in a worktree, or on a new branch in the project folder |
| `--clear-checkout` | Leave that to [`config.toml`](/docs/storage/#checkout) |
| `--env <name>` | Run on this [other machine](/docs/environments/#choose-where-a-task-runs), by its name on the board |
| `--clear-env` | Run where the project does |
| `--due <date>` | The day it is due, as `YYYY-MM-DD`. No time of day (`invalid-due`) |
| `--step <text>` | A step, in order; repeat for more. Empty or control characters refuse (`empty-step-text`, `invalid-step-text`) |
| `--after <task>` | A task it [runs after](/docs/board/#after); repeat for more. A missing or done task refuses (`invalid-after`) |
| `--status open\|ready` | The status it starts in: `open` (the default) or `ready`. Any other status is a usage error |
| `--file <path>`, `--file -` | Read a JSON plan from a file, or from stdin |
| `--json` | Print the result as one JSON object |
| `--compact` | With `--json`: leave out null and empty fields |

An add is safe to repeat. A live task with the same title, project, thread, assignee, base, checkout, environment, and due date counts as already there, even when done or archived. The add changes nothing, steps and prerequisites included, and reports `existing`. Adding into an archived project refuses with `project-archived`.

The environment compared is the one `--env` set. A task that only follows its project to `devbox` is not the same as one added with `--env devbox`: adding both makes two tasks.

One add can carry the steps, prerequisites, and `ready` status that would otherwise take a call each:

```sh
tsk add -t "Ship the API" --step "routes" --step "tests" --after T12 --status ready --json
```

Output is `added <title>`, or `task already exists`. An assignee that is not a profile adds a line, so a typo shows: `assigned T12 to @dana (not an agent profile)`. With `--json`:

| Field | Value |
| --- | --- |
| `outcome` | `created` or `existing` |
| `id`, `number`, `title` | The task |
| `project` | Project path, or `null` on the desk |
| `project_title` | The project's title. Absent when it has none |
| `assignee`, `assignee_kind` | As in [list](#json-fields) |
| `status` | The task's status. Absent when it is `open` |
| `env` | The other machine it runs on. Absent on Home |
| `after` | Task numbers it runs after. Absent when there are none |
| `steps` | Each step's `short_id`, `text`, and `done`. Absent when there are none |

**Refusals:** codes and exits in the [exit contract](#exit-contract).

```sh
tsk add -t "Fix login timeout" -n "Reproduce on a slow connection" -p atlas --thread auth
```

### JSON plans

A plan is a JSON array of task objects, read from `--file` or piped to `tsk add`.

```json
[
  {"title": "Reproduce login timeout", "project": "atlas", "thread": "auth", "assignee": "claude"},
  {"title": "Draft release notes", "notes": "Include migration steps", "after": [202]},
  {"title": "Fix the timeout", "ref": "fix", "after": ["T202"], "steps": ["Write the failing test"]},
  {"title": "Ship the fix", "after": ["@fix"], "status": "ready"}
]
```

| Field | Value |
| --- | --- |
| `title` | Required |
| `notes` | Notes |
| `project` | A project name or path. Omitted: the default [scope](#scope). `null`: the desk |
| `thread` | Thread name, or `null` |
| `assignee` | An assignee name, as for `--assignee`, or `null` |
| `base` | Dispatch base branch, or `null` for the default branch |
| `checkout` | `worktree`, `branch`, or `null` for what the settings say |
| `due` | The day it is due, as `YYYY-MM-DD`, or `null` for none |
| `after` | Tasks this one [runs after](/docs/board/#after), such as `[202]` or `["T202"]`, in any project, or `"@<ref>"` for another item of the plan |
| `ref` | A name other items use in `after` as `"@<ref>"`: letters, digits, `-`, or `_`, once per plan |
| `steps` | Steps, in order, such as `["Write the failing test"]` |
| `status` | `open` (the default) or `ready` |

The result is one JSON object with three arrays: `created`, `existing`, and `failed`. Each entry carries the item's index `i`, and its `ref` when it has one. Created and existing entries add `id`, `number`, and `title`; failed ones add `title`, `code`, and `error`.

A whole graph of tasks takes one call: items name each other by `ref`, in any order, and each is created after the items it names.

- Valid items save even when others fail. To retry, resend the whole plan: saved items return in `existing`. A `@ref` names only an item of the same plan.
- An item's refusal codes include `invalid-item`, `invalid-thread`, `invalid-assignee`, `invalid-after` (an unknown or done task), `invalid-due`, `empty-step-text`, and `invalid-step-text`.
- A field that is not in the table refuses its item with `invalid-item`.
- A `ref` that is not letters, digits, `-`, or `_`, or that two items share, refuses with `invalid-ref`.
- An `"@<ref>"` that names no item, the item itself, an item that failed, or a loop of items refuses with `invalid-after`. So does each item that runs after it.
- Item flags and `--file` do not mix. With item flags, piped input is ignored.
- A leading byte order mark, which Windows PowerShell 5.1 writes, is ignored.

```sh
cat plan.json | tsk add
```

## list

Reads the tasks in a scope, or tasks in full.

```text
tsk list [-p <project> | --desk | --all] [--thread <name> | --no-thread] [--assignee <name>] [--env <name>] [--open | --ready | --on-deck | --done | --deleted | --archived] [--status <list>] [--needs-you | --in-motion] [--on <who>] [-q <words>] [--since <when>] [--group <by>] [--sort <by>] [--limit <n>] [--offset <n>] [--json] [--compact] [--fields <keys>] [--format tsv] [--count | --summary] [--home <name> | --all-homes] [--state-dir <dir>]
tsk list <task>... [--json] [--compact] [--include <parts>] [--fields <keys>] [--format tsv] [--home <name>] [--state-dir <dir>]
```

| Flag | Lists |
| --- | --- |
| none | Live tasks: `open`, `ready`, `started`, `blocked`, and `review`, not archived |
| `<task>...` | Each task in full, in the order given, wherever it is, including done and archived. A deleted task shows until it moves to [trash](#trash). Takes no scope, filter, or arrange flag |
| `--thread <name>` | Tasks on that thread. With `--all`, across every project and the desk |
| `--no-thread` | Tasks without a thread |
| `--assignee <name>` | Tasks assigned to that name. `me`, `you`, or your [`[board] me`](/docs/storage/#board-defaults) name lists yours |
| `--all-homes` | The tasks of every [Home](#which-home) of this machine: all of each, or its desk or project with `--desk` or `-p`. Takes no task and no `--home` |
| `--env <name>` | Tasks that run on that [other machine](/docs/environments/), by its name or id. After you revoke it, only the id works, while a task still names it |
| `--open`, `--ready` | Only that status. `--on-deck` is the same as `--ready` |
| `--done` | Done tasks |
| `--archived` | Archived tasks, and tasks in archived projects, in any status |
| `--deleted` | Deleted tasks, newest first, kept for 30 days ([deleted tasks](/docs/storage/#deleted-tasks)). A device refuses it with `home-only` |
| `--status <list>` | Only these statuses, comma-separated, such as `started,review` |
| `--needs-you` | Blocked and review tasks waiting on you: the board's Needs you section |
| `--in-motion` | Started tasks, and blocked or review tasks waiting on someone else: the board's In motion section |
| `--on <who>` | Blocked and review tasks waiting on `you`, a task (`T202`), an agent (`@pi`), or other text |
| `-q`, `--search <words>` | Tasks matching every word, like the board's [search](/docs/board/#search) |
| `--since <when>` | Tasks changed since a time (`2026-12-01T09:00:00Z`), a day (`2026-12-01`), or an age (`30m`, `24h`, `7d`, `2w`) |
| `--group <by>` | Live tasks under each status, grouped by `none`, `project`, `thread`, or `assignee`, hottest group first |
| `--sort <by>` | Live tasks ordered by `recent` (the default), `project`, `thread`, `title`, `assignee`, or `due` (earliest first, undated last) |
| `--limit <n>`, `--offset <n>` | At most `n` rows, and skip the first `n` |
| `--json` | JSON instead of text |

`--group` and `--sort` work like the board's [group and sort](/docs/board/#group-and-sort). They never arrange by something every row shares: `project` needs `--all`, and `thread` and `assignee` do not combine with a thread or assignee filter.

These are usage errors (exit 2):

- `--group` or `--sort` with `--done`, `--archived`, or `--deleted`
- two scope flags, two status filters, or `--thread` with `--no-thread`
- `--status`, `--needs-you`, `--in-motion`, or `--on` with a status filter they cannot meet, or `--needs-you` with `--in-motion`
- a task address with a scope, filter, or arrange flag
- `--count` with `--summary`, or either with a task, `--limit`, `--offset`, `--compact`, `--fields`, or `--format tsv`
- a value flag given twice, or a word that is not a task address

**Refusals:** `unknown-task` when a task is not on the board. `unknown-project` when `-p <name>` is ambiguous. `unknown-environment` when `--env` names no machine of the board, or more than one. All exit 1. Bad flags are usage errors, exit 2 ([exit contract](#exit-contract)).

```sh
tsk list --all --thread release --json
```

### Every Home

`tsk list --all-homes` lists one Home after the other, by name, and writes each task with its Home: `work:T12`. With `--json` it prints one object per Home:

```json
[{"home":"personal","result":[]},{"home":"work","error":{"code":"revoked","message":"…"}}]
```

`--on work:T12` finds what waits on T12 of `work`, and nothing in any other Home.

A `result` is what `tsk list --json` prints for that Home. When a Home cannot answer, the others are still listed, and the exit is 1.

### Short output

These flags cut what a read costs an agent. Plain `--json` output stays as described under [JSON fields](#json-fields).

| Flag | Prints |
| --- | --- |
| `--compact` | With `--json`: leaves out ids and [whatever says nothing](#what-compact-leaves-out) |
| `--fields <keys>` | With `--json`: only these keys, comma-separated, such as `number,title,status`. `block.why` keeps one key inside `block`, `review`, `last_closed`, or `dispatch` |
| `--include <parts>` | With a task and `--json`: adds parts back. `last-closed`, `history` (or `history:<n>`, the newest `n`), `past`, `dispatch`, `argv`, `ids` |
| `--format tsv` | One tab-separated line per task: `T<n>`, status, project, thread, assignee, title. An empty value reads `-` |
| `--count` | Only the number of matching tasks |
| `--summary` | Only the counts per status and how many need you. With `--json`: `total`, `needs_you`, and `by_status` |

`last_closed` is the block or review round that closed last, with `kind` (`block` or `review`). Its `replies` hold the answer to a block. A round sent back keeps its `feedback` and only its failed `checks`.

```sh
tsk list T12 --json --compact --include last-closed
tsk list --all --summary
```

```text
89 tasks · 3 need you · 76 open · 5 ready · 3 started · 2 blocked · 3 review
```

A key inside an object prints inside it, and a row without that object leaves it out:

```sh
tsk list --all --needs-you --json --fields number,block.why,review.done
```

```json
[{"block":{"why":"Which timeout?"},"number":12},{"number":205,"review":{"done":"Fixed the login timeout"}}]
```

#### What compact leaves out

- `null` values, empty lists, zero step counts, and an `answered` or `edited` that is `false`.
- `assignee_kind`, except for a named person other than `you`.
- In a task in full, the paper trail and closed records. `activity_count`, `past_blocks_count`, and `past_reviews_count` say how many there are.
- In `dispatch`, everything but `host`, `session`, `worktree`, `branch`, `base`, and `cleaned`. `--include dispatch` adds the rest except the launch command, which is `argv`.
- In `last_closed`, who it waited on, when it was asked, and when and by whom it was closed. `by` still says who asked.

### Text output

- Tasks group by status in the order `STARTED`, `READY`, `OPEN`, `BLOCKED`, `REVIEW`, and keep the board's order inside each status.
- A row reads `- 12 Fix login timeout @claude ⎇ main due 2026-03-15 #auth`. A task on another machine adds `env devbox`, then `needs your approval` or `approved` when its agent is still to launch. A blocked row adds `blocked: <why>` beneath.
- A started, blocked, or review task with steps adds its count: `- 12 Fix login timeout #auth · steps 2/5`.
- With `--all`, each status groups its rows by project and desk. A sort other than `recent` lists the rows flat instead, each ending with its scope.
- With `--group`, sub-headings name each group as the board paints it. A titled project reads as its title. Projects that share a name read as their shortest distinct path, such as `site-a/wordpress/wp-content`.
- One task in full adds its notes, steps, `@assignee`, `⎇ base`, `env` name, `due` day, `after` and `before` tasks, and `#thread`. Its latest five [paper trail](/docs/task-page/#paper-trail) entries come last.
- Text wraps to the terminal width. Redirected output keeps each line whole.

### JSON fields

`--json` prints one array in the listed order. Every row has these fields:

| Field | Value |
| --- | --- |
| `id` | Task UUID |
| `number` | Task number: `12` for T12. `null` until Home has numbered the task |
| `handle` | A name such as `L-a3f2`, only while `number` is `null` |
| `title`, `status` | Title and status |
| `project` | Project path, or `null` on the desk |
| `project_title` | The project's [title](/docs/board/#project-titles). Absent when it has none |
| `thread`, `assignee`, `base` | Thread, assignee name, and explicit base branch, each `null` when unset. An assignee of `you` is you |
| `due` | The due day as `YYYY-MM-DD`. The key is absent when the task has none |
| `env` | The other machine it runs on. The key is absent on Home |
| `checkout` | `worktree` or `branch`, when the task says where its agent works. Absent otherwise |
| `approval` | `needed` or `approved`, for a task whose agent is still to launch on another machine. Absent otherwise, and on a device that is not an `owner` |
| `assignee_kind` | `agent` for an agent profile, `person` for you or a named person, `null` when unassigned |
| `after` | Tasks this one runs after, in order, each `{"task": 202, "done": false}`. A task gone from the board reads as done. One without a number has `"task": null` and its `handle` |
| `before` | Numbers of the tasks that run after this one |
| `steps_done`, `steps_total` | Checked steps and all steps, `0` for a task without steps |
| `block` | The open block, below. Absent when there is none |
| `review` | The open review round, below. Absent when there is none |
| `archived` | With `--archived`: `archived` or `project archived` |
| `group` | With `--group`: the group label |

A task waits while any `after` entry has `done: false`.

`tsk list T12 --json` returns a one-element JSON array containing the task in full: the fields above plus these. `tsk list T12 T205 --json` returns one element per task.

| Field | Value |
| --- | --- |
| `notes` | Notes, or `null` |
| `steps` | Each step's `id`, `done`, `short_id` (for [`tsk steps`](#steps)), and `text` |
| `artifacts` | Each artifact's `target`, `label` (or `null`), `by`, `round` (the review round it came with, `0` for none), and `at` |
| `dispatch` | Present once dispatched: `argv`, `worktree`, `branch`, `host` (`herdr` or `rex`), `session` (Herdr workspace, or Rex `<session>/<window>` where the tab opened), `at`, and `cleaned: true` once cleaned. Includes `base`, `base_ref`, `base_commit`, `base_remote` when set, `herdr_workspace_id` on Herdr, and `env`, the id of the other machine it ran on |
| `past_blocks`, `past_reviews` | Closed blocks and rounds, oldest first. Each adds `closed_at` and `closed_by`. Absent when empty |
| `activity` | Every event on the task, newest first, below |

On a [paired device](/docs/environments/#work-on-a-device), part of `dispatch` stays on Home. `argv`, `session`, and `herdr_workspace_id` are empty, and `base_ref` and `base_remote` are left out. `worktree` is empty too, except on an `owner` device and on the machine the agent ran on.

Times such as `at` are `[seconds, nanoseconds]` since the Unix epoch.

**Block**

| Field | Value |
| --- | --- |
| `why`, `needs` | What stops the work, what would unblock it; `null` when unset |
| `options` | Suggested answers |
| `on` | Who it waits on: `you`, `task:<number>`, `agent:<profile>`, or `other:<text>` |
| `by`, `at`, `edited` | Who opened it, when, and whether it was edited since |
| `replies` | Each `at`, `by`, `text`, plus `edited: true` and `sent: true` when they apply |
| `answered` | `true` when the last reply is yours |

**Review round**

| Field | Value |
| --- | --- |
| `round` | Round number, from 1 |
| `done`, `next` | What was done and what comes next; `null` when unset |
| `checks` | Each `text` and `state`: `open`, `passed`, or `failed` |
| `on` | Who reviews: `you`, `agent:<profile>`, or `other:<text>` |
| `by`, `at`, `edited`, `answered` | As on a block |
| `feedback` | Shaped like a block's `replies` |
| `resolution` | On a closed round: `sent_back` when a start closed it, `approved` when done did |

**Activity**

| Field | Value |
| --- | --- |
| `at` | When |
| `by` | `you`, the agent profile that made the change, or `null` on old events |
| `kind` | `created`, `edited`, `status_set`, `completed`, `reopened`, `soft_deleted`, `restored`, `archived`, `unarchived`, `step_added`, `step_checked`, `step_unchecked`, `step_renamed`, `step_removed`, `assigned`, `base_set`, `env_set`, `dispatched`, `cleaned`, `block_edited`, `replied`, `reply_edited`, `reply_deleted`, `review_edited`, `check_set`, `on_set`, `artifact_added`, `artifact_labeled`, or `artifact_removed` |
| `detail` | What changed, below, or `null` |

| Event | `detail` |
| --- | --- |
| A status change | `from` and `to`, plus `after` when finishing that prerequisite started the task |
| `assigned` | `assignee`; absent when unassigned |
| `base_set` | `base`; absent when cleared |
| `checkout_set` | `checkout`; absent when cleared |
| `env_set` | `env`, the machine's id; absent when cleared |
| `dispatched` | `branch`, `base`, `sha`, `relaunch: true` on a relaunch, `env` on another machine, and `after` as above |
| `cleaned` | `outcome`: `removed`, `branch_kept`, `missing`, or `project_folder` |
| `on_set` | `on_from` and `on_to`, shaped like a block's `on` |
| `artifact_added`, `artifact_labeled`, `artifact_removed` | `artifact` (the target), and `label` when it has one |
| `edited` | `fields`: any of `title`, `notes`, `thread`, `project`, `after`, `due` |

## watch

Waits until a task that a `tsk list` filter matches changes, then prints what changed and exits. An agent waits on it instead of running `tsk list` again and again.

```text
tsk watch --once [-p <project> | --desk | --all] [--thread <name> | --no-thread] [--assignee <name>] [--env <name>] [--open | --ready | --done | --archived] [--status <list>] [--needs-you | --in-motion] [--on <who>] [-q <words>] [--immediate] [--timeout <secs>] [--interval-ms <ms>] [--json] [--compact] [--fields <keys>] [--home <name>] [--state-dir <dir>]
tsk watch --once <task>... [--status <list>] [--needs-you | --in-motion] [--on <who>] [-q <words>] [--immediate] [--timeout <secs>] [--interval-ms <ms>] [--json] [--compact] [--fields <keys>] [--home <name>] [--state-dir <dir>]
```

The [scope](#scope) and filter flags pick tasks exactly as in [list](#list). With task addresses it watches only those tasks, and `--status`, `--needs-you`, `--in-motion`, `--on`, or `-q` narrow them.

| Flag | Meaning |
| --- | --- |
| `--once` | Required. Print the first change, then exit |
| `--immediate` | If tasks already match, print them at once as `matched` instead of waiting. With a task address it needs a filter |
| `--timeout <secs>` | Give up after this many seconds, `0` to `3600`. Default `240` |
| `--interval-ms <ms>` | Check the board every `ms`, `1` to `1000`. By default checks start 100 ms apart and slow to one a second while the board is quiet |
| `--json` | One JSON object instead of text |
| `--compact`, `--fields <keys>` | With `--json`: shape each task as [short output](#short-output) does. `change` is always kept |

The default timeout of 240 seconds ends a wait inside a five-minute prompt cache. Pass `--timeout 600` or more for a longer cache.

### Events

A watch ends with one event, always exit 0:

| `event` | When | Text output |
| --- | --- | --- |
| `changed` | A task started matching, changed, or stopped matching | One line per task: `changed T12 review Fix login timeout` |
| `matched` | With `--immediate`, the tasks that already matched | One line per task: `matched T12 review Fix login timeout` |
| `timeout` | Nothing matching changed in time | `timeout` |

`tasks` holds each task's row as `tsk list --json` prints it ([JSON fields](#json-fields)), by task number, plus `change`:

| `change` | The task |
| --- | --- |
| `added` | Started matching: new, or moved into the filter |
| `changed` | Still matches, and it changed. A prerequisite going done counts |
| `removed` | Stopped matching, such as a review that went done. The row shows it as it is now |
| `matched` | Already matched, with `--immediate` |

```sh
tsk watch --once --json --compact --all --needs-you --immediate
```

```json
{"event":"changed","tasks":[{"change":"added","number":12,"status":"review","title":"Fix login timeout"}]}
```

A timeout prints `{"event":"timeout"}`. Edits to tasks outside the filter never end a watch.

To wait for an agent's hand-back, run the same watch again after each timeout. `--immediate` with a filter catches a change made between two watches:

```sh
tsk watch T12 --once --json --needs-you --immediate
```

These are usage errors (exit 2), printed before any wait:

- no `--once`
- `--count`, `--summary`, `--format`, `--limit`, `--offset`, `--group`, `--sort`, `--include`, `--deleted`, or `--since`
- `--immediate` with a task address and no filter
- a `--timeout` or `--interval-ms` out of range, or an unknown `--fields` key
- any flag combination `list` refuses

**Refusals:** `unknown-task`, `unknown-project`, and `unknown-environment`, exit 1, as for `list`. A store that cannot be read exits 3.

## status

Sets a task's status. Starting an assigned task launches its agent, and done starts the ready tasks that wait on it.

```text
tsk status <task>... <status> [--json] [--compact] [--home <name>] [--state-dir <dir>]
tsk status <task>... started [--no-dispatch | --again] [--force]
tsk status <task> started --reply <text> [--send]
tsk status <task> done [--clean | --merge]
tsk status <task> blocked [--why <text>] [--needs <text>] [--option <text>]... [--artifact <url|path>]... [--on <who>]
tsk status <task> review [--done <text>] [--check <text>]... [--next <text>] [--artifact <url|path>]... [--on <who>]
```

`<status>` is `open`, `ready`, `started` (or `start`), `blocked`, `review`, or `done`. The command sets that status directly, and repeating it is safe. Output is `status T12 <status> <title>`, sometimes followed by a second line that says what else happened.

When an agent dispatched by tsk runs the command, it acts as that agent. Blocks, reviews, and replies carry its profile name, and its own start never launches another copy. Everyone else acts as `you`. See [storage](/docs/storage/) for the `TSK_AGENT` variable behind this.

**Refusals:** codes and exits in the [exit contract](#exit-contract), by status and flag.

```sh
tsk status T12 ready
```

### Several tasks

`tsk status T12 T205 ready` sets every task named in one save, as one undo on the board. Every task is checked first: an unknown or deleted task refuses the whole set, and nothing changes.

- Output is one `status` line per task, in the order given. `--json` prints a JSON array of [receipts](#receipts).
- `done` starts what waited on the set, as a single done does.
- `started` never launches an agent for a set. A task whose start would launch one refuses the set with `would-dispatch`. Start it on its own, or add `--no-dispatch`.
- `--again`, `--reply`, `--clean`, `--merge`, and the block and review flags take one task.

```sh
tsk status T12 T205 T202 done
```

### Start

`started` does what starting does on the board: an assigned task gets its agent going.

| Task | `tsk status T12 started` |
| --- | --- |
| Unassigned, already started, done, or archived | Sets the status |
| Assigned, never dispatched | [Dispatches](#dispatch) it and prints `dispatched T12 to @claude in <worktree>` |
| Assigned, never dispatched, but outside Herdr or Rex, or on the desk | Sets the status and prints `no launch: <reason>` |
| Assigned, sent to [another machine](/docs/dispatch/#on-another-machine) | Dispatches it there, from any terminal. Without your approval it refuses with `not-approved` |
| Assigned, on a [device](/docs/environments/#work-on-a-device) | Sets the status and prints `no launch: <reason>`. Only Home launches agents |
| Assigned, in a project on several other machines and none chosen | Refuses with `ambiguous-environment` |
| Dispatched, agent still running, the host cannot tell, or outside Herdr or Rex | Sets the status. Starting from `blocked` or `review` also tries to send your replies or feedback, with a second line saying whether they went |
| Dispatched in the other host (Herdr or Rex) | Sets the status. Replies and feedback are not sent: only that host reaches the agent |
| Dispatched, agent gone | Refuses with `agent-gone` |
| Runs after a task that is not done | Refuses with `after-not-done`, unless `--force` |

| Flag | Meaning |
| --- | --- |
| `--no-dispatch` | Only set the status: never launch or send |
| `--again` | Relaunch a dispatched task whose agent is gone, like [`tsk dispatch --again`](#dispatch) |
| `--force` | Start even though tasks it runs after are not done |

A launch that fails leaves the task unstarted. `ready` on a blocked task whose dispatched agent still runs sends that agent your replies, as the board does.

`--reply <text>` answers the open block or review and starts the task in one save. The start then sends the record's replies, this one included, as an unblock or send-back does. A second line says whether they went.

| Flag | Meaning |
| --- | --- |
| `--reply <text>` | Answer the open block or review, then start. No open record refuses with `not-blocked` |
| `--send` | With `--reply`: say whether the agent got it. The reply is never sent twice |

A start with `--reply` that would launch the agent refuses with `would-dispatch`: reply with [`tsk reply`](#reply), then start, or add `--no-dispatch`.

```sh
tsk status T12 started --reply "Use the v2 endpoint" --send
```

### Done

`done` closes the task. Each `ready` task that [runs after](/docs/board/#after) it, and now has every prerequisite done, starts the way `started` starts it. A second line says what happened, such as `T205 dispatched to @claude · T12 done`. The done stands even when such a start fails.

| Flag | Meaning |
| --- | --- |
| `--clean` | After done, [clean](#clean) the task's dispatch. With none, it prints `nothing to clean`. A cleanup refusal exits 1 and leaves the task done |
| `--merge` | First merge the task's pull request, then set done and clean |

`--merge` runs `gh pr merge` on the task's branch with the method set under `[merge]` in [`config.toml`](/docs/storage/#configuration). It never passes `--admin`, `--auto`, or `--delete-branch`, and it marks the task done only once GitHub shows the pull request merged. The first line names it: `merged T12 pull request #42 (squash)`. More in [merge the pull request](/docs/dispatch/#merge-the-pull-request).

| Refusal | When | Changed |
| --- | --- | --- |
| `not-dispatched`, `already-cleaned`, `dirty-worktree` | No live dispatch, or uncommitted changes in its worktree | Nothing |
| `gh-unavailable` | `gh` missing or not logged in, or no GitHub remote | Nothing |
| `no-pr`, `pr-not-open` | No pull request for the branch, or it is not open | Nothing |
| `pr-base-mismatch` | The pull request targets another branch than the dispatch base | Nothing |
| `merge-config` | The `[merge]` setting is invalid | Nothing |
| `merge-failed` | GitHub refused, the head is not the local branch tip, or a merge queue only accepted it | Nothing |

Cleanup and task refusals from [`tsk clean`](#clean) also apply ([exit contract](#exit-contract)).

After a merge, a failure still exits non-zero: 3 when saving done failed, 1 for a cleanup refusal. If done was not saved, the pull request is merged and the task is not done: run `tsk status T12 done --clean`. A pull request that is already merged refuses `--merge` with `pr-not-open`; clean it with `tsk clean T12`.

```sh
tsk status T12 done --merge
```

### Block

`blocked` opens a block that says what stops the work. Answers come back as [replies](#reply).

| Flag | Meaning |
| --- | --- |
| `--why <text>` | What stops the work |
| `--needs <text>` | What would unblock it |
| `--option <text>` | One suggested answer; repeat for more |
| `--artifact <url\|path>` | An [artifact](#artifacts) to attach to the task; repeat for more |
| `--on <who>` | Who it waits on: `you` (the default), another task (`T202`), an agent profile (`pi` or `@pi`), or any other text |

- Each text is at most 4 KB (`text-too-long`). A task number for `--on` must name another task on the board (`invalid-blocker`).
- A task has one open block. Running the command again edits it, replacing only the fields given.
- `blocked` with no flags opens a block with no reason.
- Leaving `blocked` by any route closes the block into `past_blocks`.
- Blocking from the CLI, with or without artifacts, adds no undo step: `ctrl+u` on the board still reverses the last change before it.
- `me` and your [configured name](/docs/storage/#board-defaults) also mean you, on a block and a review.
- A block on you shows under NEEDS YOU. One on another task stays IN MOTION until that task is done or gone, then needs you. One on anything else stays IN MOTION ([sections](/docs/board/#sections-and-status)).

```sh
tsk status T12 blocked --why "Which database?" --option postgres --option sqlite
```

### Review

`review` opens a review round with what was done and what to check. Feedback comes back as [replies](#reply).

| Flag | Meaning |
| --- | --- |
| `--done <text>` | What was done |
| `--check <text>` | One thing to check; repeat for more |
| `--next <text>` | What comes after |
| `--artifact <url\|path>` | An [artifact](#artifacts) to attach to this round; repeat for more |
| `--on <who>` | Who reviews: `you` (the default), an agent profile (`pi` or `@pi`), or any other text |

- Each text is at most 4 KB (`text-too-long`).
- Running the command again during the round edits it, replacing only the fields given. A check with unchanged text keeps its state.
- Mark a check with [`tsk checks`](#checks).
- `--artifact` adds to the round's artifacts and never replaces them. A target already on the task stays where it is. One refused target refuses the whole command.
- Leaving `review` closes the round into `past_reviews`. The next review opens the next round.
- Like a block, a review from the CLI adds no undo step.
- A review on you shows under NEEDS YOU. One on an agent or on anything else stays IN MOTION.

```sh
tsk status T12 review --done "Opened PR #42" --check "tests pass" --artifact https://example.com/pull/42
```

## edit

Changes a task's title, notes, assignee, thread, dispatch base, checkout, environment, due date, or the tasks it runs after. It also changes who an open block or review waits on. Scope stays as it is: to move a task, add it again in the right scope and archive the old one.

```text
tsk edit <task>... [--title <title>] [--notes <notes> | --append-notes <text>] [--assignee <name> | --unassign] [--thread <name> | --clear-thread] [--base <branch> | --clear-base] [--checkout worktree|branch | --clear-checkout] [--env <name> | --clear-env] [--due <date> | --clear-due] [--after <task>]... [--clear-after] [--on <who>] [--json] [--compact] [--home <name>] [--state-dir <dir>]
```

| Flag | Meaning |
| --- | --- |
| `-t`, `--title <title>` | Replace the title |
| `-n`, `--notes <notes>` | Replace the notes. Blank clears them; newlines and tabs are kept |
| `--append-notes <text>` | Add text below the notes after one blank line, or set it as the notes when there are none |
| `--assignee <name>` | Assign an agent profile from [`config.toml`](/docs/storage/#configuration), `me`, or a person ([names](/docs/dispatch/#assignee-names)) |
| `--unassign` | Clear the assignee |
| `--thread <name>` | Put the task on this [thread](/docs/capture/#thread-names), replacing any other |
| `--clear-thread` | Take the task off its thread |
| `--base <branch>` | Dispatch from this existing branch, not a tag or commit (`unknown-base`) |
| `--clear-base` | Dispatch from the project's default branch |
| `--checkout worktree\|branch` | Where its agent [works](/docs/dispatch/#worktree-or-branch): in a worktree, or on a new branch in the project folder |
| `--clear-checkout` | Leave that to [`config.toml`](/docs/storage/#checkout) |
| `--env <name>` | Run on this [other machine](/docs/environments/#choose-where-a-task-runs), by its name on the board |
| `--clear-env` | Run where the project does |
| `--due <date>` | Set the day it is due, as `YYYY-MM-DD`. No time of day (`invalid-due`) |
| `--clear-due` | Remove the due date |
| `--after <task>` | Run after this task; repeat for more. Replaces the list |
| `--clear-after` | Run after nothing |
| `--on <who>` | Change who the open block or review waits on, as for [block](#block) and [review](#review) `--on` |

- `--due` takes a calendar day that exists: `2028-02-29` is accepted, `2027-02-29` is not. A one-digit month or day works too: `2020-8-8` is stored as `2020-08-08`. A time, a time zone, or a word such as `tomorrow` refuses with `invalid-due`. A due date changes neither the status nor `--after`.
- `--after` takes tasks in any project. It refuses the task itself, missing tasks, or done tasks (`invalid-after`), and links that form a loop (`after-loop`). There is no `--before`: set the other task's `--after`.
- `--env` and `--clear-env` refuse with `active-dispatch` when they would change the setting of a task whose dispatch is not cleaned up. Repeating the setting it has is safe.
- `--checkout` on a dispatched task does not move its agent. It counts after a cleanup.
- `--on` keeps the round, its text, checks, and replies. A task with no open block or review refuses with `not-blocked`.
- Output is `edited T12 <title>`, plus `assigned T12 to @dana (not an agent profile)` for a person. Repeating the same values is safe.
- `--append-notes` is not safe to repeat: a second run adds the text again. Read the task before retrying an uncertain result.
- Several tasks, such as `tsk edit T12 T205 --assignee claude`, change in one save, as one undo on the board. They take `--assignee`, `--unassign`, `--base`, `--clear-base`, `--checkout`, `--clear-checkout`, `--env`, `--clear-env`, `--after`, `--clear-after`, and `--on`. Other flags take one task. Output is one `edited` line per task; `--json` prints a JSON array.

**Refusals:** codes and exits in the [exit contract](#exit-contract).

```sh
tsk edit T205 --after T202 --after T12
```

## steps

Adds, toggles, renames, moves, or removes one step, or checks or unchecks several. [Steps on the board](/docs/steps/).

```text
tsk steps <task> add <text> [<place>] [--json] [--compact] [--home <name>] [--state-dir <dir>]
tsk steps <task> toggle <step-short-id> [--json] [--compact] [--home <name>] [--state-dir <dir>]
tsk steps <task> check|uncheck <step-short-id>... [--json] [--compact] [--home <name>] [--state-dir <dir>]
tsk steps <task> rename <step-short-id> <text> [--json] [--compact] [--home <name>] [--state-dir <dir>]
tsk steps <task> move <step-short-id> <place> [--json] [--compact] [--home <name>] [--state-dir <dir>]
tsk steps <task> remove <step-short-id> [--json] [--compact] [--home <name>] [--state-dir <dir>]
```

`<place>` is `--before <step-short-id>`, `--after <step-short-id>`, `--first`, or `--last`. `add` appends without one and `move` needs one. A step's `short_id` comes from `tsk list T12 --json`; any prefix of its id that only it has works too.

Put `--` before step text that starts with `-`, after any flags: `tsk steps T12 add --first -- "-5 degrees"`.

| Action | Output | Safe to repeat |
| --- | --- | --- |
| `add` | `added <short-id> <text>` | No: adds another step |
| `toggle` | `toggled <short-id> [x] <text>` | No: flips it back |
| `check`, `uncheck` | `checked <short-id> [x] <text>` per step | Yes: a step already so stays as it is |
| `rename` | `renamed <short-id> <text>` | Yes |
| `move` | `moved <short-id> to <position>/<count> <text>` | Yes |
| `remove` | `removed <short-id> <text>` | No: refuses the second time |

A moved step keeps its id and its checked state. Read the task before retrying an uncertain result.

`check` and `uncheck` take one or more steps. Every id is checked first: an unknown or ambiguous one refuses, and no step changes.

**Refusals:** codes and exits in the [exit contract](#exit-contract).

```sh
tsk steps T12 add "Write the failing test" --first
```

## checks

Marks checks of a task's open review round. [Reviewing on the board](/docs/task-page/#review).

```text
tsk checks <task> set <n> open|passed|failed [--json] [--compact] [--home <name>] [--state-dir <dir>]
tsk checks <task> set <n>=<state>... [--json] [--compact] [--home <name>] [--state-dir <dir>]
```

`<n>` is the check's position in the round, from 1, in the order `tsk list T12 --json` prints `checks`. Several `<n>=<state>` pairs, such as `1=passed 3=failed`, set together in one save; one unknown position refuses them all.

| Action | Output | Safe to repeat |
| --- | --- | --- |
| `set` | `check <n> <state>: <text>`, one line per check | Yes: a check already in that state stays as it is |

- The output names the check's text. Running `tsk status T12 review --check …` again replaces the list, so a position read earlier may point at another check.
- The task's status never changes. Approve or send back on the board, or with [`tsk status`](#status).

**Refusals:** codes and exits in the [exit contract](#exit-contract).

```sh
tsk checks T12 set 2 passed
```

## artifacts

Lists, attaches, or removes a task's artifacts: URLs and file paths kept with the task. [Artifacts on the task page](/docs/task-page/#artifacts).

```text
tsk artifacts <task> [--json] [--compact] [--home <name>] [--state-dir <dir>]
tsk artifacts <task> add <url|path> [--label <text>] [--json] [--compact] [--home <name>] [--state-dir <dir>]
tsk artifacts <task> remove <n> [--json] [--compact] [--home <name>] [--state-dir <dir>]
```

| Action | Output | Safe to repeat |
| --- | --- | --- |
| none | `<n> <label> · <target>`, one line per artifact | Yes |
| `add` | `added <n> …`, `labeled <n> …`, or `unchanged <n> …` | Yes: a target already attached is never added twice |
| `remove` | `removed <n> …` | No: the ones after it move up |

- The target is an `http://` or `https://` URL with a host and no spaces, or an absolute path on this computer. Anything else refuses with `invalid-artifact`, network shares such as `\\server\share` included.
- `<n>` is the artifact's position, from 1, as the list prints it.
- Adding a target again with a new `--label` changes its label.
- A target or label is at most 4 KB.
- To attach while handing a task over, use `--artifact` with [`tsk status`](#review).

**Refusals:** codes and exits in the [exit contract](#exit-contract).

```sh
tsk artifacts T12 add https://example.com/pull/42 --label "PR #42"
```

## reply

Adds a reply to a task's open block, or feedback to its open review round.

```text
tsk reply <task> <text> [--send] [--json] [--compact] [--home <name>] [--state-dir <dir>]
```

| Flag | Meaning |
| --- | --- |
| `--send` | Also send this reply, and only it, to the task's running agent. The status stays |

- Each run adds a reply, so read the task before retrying.
- Put `--` before text that starts with `-`.
- A task with no open block or round refuses with `not-blocked`. Empty text refuses with `empty-reply`, text over 4 KB with `text-too-long`.
- Output is `replied T12 as <author> <title>`.
- `<author>` is your [`[board] me`](/docs/storage/#board-defaults) name, `you` by default, or the agent profile's name.
- With `--send`, a second line says `sent to @claude` or `not sent: <reason>`. The reply is stored either way and the exit is 0. A reply that was not sent goes out later, when you unblock the task or send the review back.
- `--send` only sends your own replies, from the host the task was dispatched in, to the agent tsk dispatched for the task. To answer and unblock in one step, use the board's [reply box](/docs/board/#block-review-reply).

**Refusals:** codes and exits in the [exit contract](#exit-contract).

```sh
tsk reply T12 "Use postgres" --send
```

## dispatch

Launches an assigned task's agent in its own Git worktree, or [on a branch in the project folder](/docs/dispatch/#worktree-or-branch), and a Herdr workspace or Rex tab. Then it sets the task `started`. [Dispatch](/docs/dispatch/#dispatch) explains names, prompts, and what the agent gets.

```text
tsk dispatch <task> [--again] [--base <branch>] [--json] [--compact] [--state-dir <dir>]
tsk dispatch <task> --show-prompt [--base <branch>] [--state-dir <dir>]
```

| Flag | Meaning |
| --- | --- |
| `--base <branch>` | Start from this existing branch, for this launch only. The task's base stays |
| `--again` | Relaunch a dispatched task. Keeps the recorded base and recreates a cleaned worktree |
| `--show-prompt` | Print the command and [prompt](/docs/storage/#prompt-and-placeholders) a dispatch would send. Launches nothing and saves nothing |

- A task that runs on another machine is dispatched there, once you [approve](#approve) it: [on another machine](/docs/dispatch/#on-another-machine).
- Dispatch needs Herdr or Rex, a task in a project that is a Git repository, and an assignee with a profile in [`config.toml`](/docs/storage/#configuration).
- The base is `--base`, else the task's base, else the repository's default branch. Never the branch you run the command in. [Base branch](/docs/dispatch/#base-branch).
- A dispatched task refuses with `already-dispatched`. Use `--again` to relaunch on purpose. A task whose agent is launching right now refuses with the same code.
- After a launch that stopped halfway, dispatch the task again: tsk [picks it up](/docs/dispatch/#interrupted-launches).
- A status set while the agent launches stays, and a warning says so. `--json` prints that status.
- A task dispatched in the other host (Herdr or Rex) refuses `--again` with `other-host` until its dispatch is cleaned. Relaunch it from that host.
- Output is `dispatched T12 to @claude in <worktree>`.
- A refusal changes nothing. A launch that fails removes what it created ([Dispatch](/docs/dispatch/#dispatch)).
- Exit 3 after a launch means its record was not saved. tsk takes the launch back and prints `launch undone` or names what stayed. If it says `the agent may still run`, look for it in Herdr (`herdr agent get t12-claude`) or in the Rex tab `t12-claude`. The next `tsk dispatch T12` records that agent instead of starting a second one. The same holds for `tsk status T12 started`.
- On Windows dispatch is a preview ([Windows](/docs/dispatch/#windows-preview)).

**Refusals:** codes and exits in the [exit contract](#exit-contract).

```sh
tsk dispatch T12 --base main
```

### Preview the prompt

`--show-prompt` works for any status, on the desk, and outside Herdr or Rex. It still needs an assignee with a profile: otherwise it refuses with `no-assignee`, `assignee-not-agent`, or `unknown-agent`. A task sent to another machine refuses with `other-environment`: that machine builds the prompt from its own `config.toml`.

- A dispatched task with a live worktree shows its recorded worktree, branch, and base. `--base` does not change them.
- A cleaned dispatch keeps its recorded branch and base, and predicts its worktree from the current [worktree location](/docs/storage/#worktree-location).
- Any other project task shows the branch, worktree, and base a first dispatch would pick, and says so. It picks them the same way, skipping branch names already taken, from what was last fetched: the preview never fetches.
- Before a dispatch and after a cleanup, a `checkout:` line says `worktree` or `branch`, and what decided: the task or a [setting](/docs/storage/#checkout).
- Project tasks print a `worktree:` line above `prompt:`. For `branch` it names the project folder. Predicted paths (before dispatch, or after cleanup) note whether they come from `[project] worktrees`, `[dispatch] worktrees`, or the default location. An active dispatch prints its recorded path with no note.
- A desk task keeps `{worktree}`, `{branch}`, and `{base}` as written, and says so.
- `env` values never print, only their names.

```text
T12 for @claude, nothing launched
command: claude
env: TSK_AGENT (values not shown)
checkout: worktree (default)
worktree: ~/.tsk/worktrees/app/tsk-t12-fix-the-parser (default; set [dispatch] or [project] worktrees in config.toml)
not dispatched yet: worktree and branch are what a dispatch would pick
prompt:
You were dispatched to T12 (Fix the parser) in worktree …
```

## approve

Signs what an agent on another machine may do for a task, as the task is now. [Approve a launch](/docs/dispatch/#approve-a-launch) explains when you need it. An agent cannot approve anything.

```text
tsk approve <task> [--again | --clean] [--confirm <digest>] [--home <name>] [--state-dir <dir>]
tsk approve <task> --merge --pr <number> --head <commit> [--method merge|squash|rebase] [--confirm <digest>] [--home <name>] [--state-dir <dir>]
tsk approve <task> --withdraw [--home <name>] [--state-dir <dir>]
tsk approve --key [--home <name>] [--state-dir <dir>]
```

| Flag | Approves |
| --- | --- |
| none | The first launch |
| `--again` | Another launch of a task that was dispatched |
| `--clean` | Removing its worktree there |
| `--merge` | Merging pull request `--pr` at commit `--head`, all of its digits. `--method` is `merge` by default, whatever [`[merge]`](/docs/storage/#configuration) on Home says. Pass the method that is set there. With another one, and your key not on Home, `tsk clean --merge` refuses with `merge-failed` |

| Flag | Meaning |
| --- | --- |
| `--withdraw` | Take back an approval that was not used. Needs no key |
| `--key` | Print your public key for [`tsk runner trust`](#runner). Makes a key when there is none |
| `--confirm <digest>` | Sign without a question, and only what has this digest |

On a machine with [several Homes](#which-home) each Home has a key of its own. Name the Home, also for `--key`: `tsk approve work:T12`. `TSK_HOME` names one too. Otherwise it refuses with `home-required`. `--key` prints the key alone on stdout, and on stderr which Home it is for.

On Home it signs at once. On a device it first shows, on stderr, all that you sign and the Home it is for, then a `Digest:` line and `Sign it? [y/N]`. Where nobody can answer, it refuses with `needs-terminal`. Read the text, then sign exactly that:

```sh
tsk approve T12 --confirm <digest>
```

When the task says anything else by then, it refuses with `task-changed` and shows the new text. No flag says yes to whatever is there.

Output is `approved T12 for devbox: launch, once, as it is now`, or `T12 is not approved any more`. A ready task that waited only for the approval starts, and a second line says so.

| Code | Cause |
| --- | --- |
| `owner-only` | An agent asked |
| `no-key` | Your key for this Home is not on this machine |
| `nothing-to-approve` | The task runs on no paired machine, or no agent is assigned |
| `unknown-task`, `already-dispatched`, `not-dispatched` | The task is not on the board, needs `--again`, or has no dispatch there |
| `task-changed` | The task is not what you looked at any more. Nothing was signed |
| `not-confirmed`, `needs-terminal` | You did not say yes, or nobody could answer |
| `home-unreachable` | An approval cannot wait for Home |

## clean

Removes a dispatched task's worktree, and inside Herdr or Rex its workspace or tab, without changing its status. To finish and clean in one step, use `tsk status T12 done --clean`.

```text
tsk clean <task> [--merge] [--json] [--compact] [--state-dir <dir>]
```

| Flag | Meaning |
| --- | --- |
| `--merge` | First merge the task's pull request, then set done and clean, as [`tsk status T12 done --merge`](#done) does |
| `--json` | Print the result as one JSON object |
| `--compact` | With `--json`: leave out null and empty fields |

- Uncommitted changes refuse with `dirty-worktree` and nothing is touched.
- A dispatch [in the project folder](/docs/dispatch/#worktree-or-branch) only loses its workspace or tab. Files and branches stay.
- A dispatch made in the other host (Herdr or Rex) refuses with `other-host`. Clean it up from that host.
- The branch is deleted only when it is merged into the recorded base. With `gh`, a pull request merged at the branch tip counts too. Otherwise the branch stays and the output says why.
- A worktree already gone counts as cleaned.
- What an [interrupted launch](/docs/dispatch/#interrupted-launches) left is cleaned like any dispatch.
- A dispatch on another machine is cleaned there, once you [approve](#approve) it. Without approval, or with that machine out of reach, it refuses with `host-failed` and nothing changes.
- The task keeps its dispatch record, marked `cleaned`.
- What counts as merged, and what stays: [complete and clean up](/docs/dispatch/#complete-and-clean-up).

Output is one line: `cleaned T12: worktree <path> (removed), branch <name> (kept, <reason>), workspace <id> (removed)`. With `--json`:

| Field | Value |
| --- | --- |
| `number`, `title` | The task |
| `worktree` | `path`, and `outcome`: `removed`, `missing`, or `kept` for the project folder |
| `branch` | `name`, `outcome` (`removed` or `kept`), and `reason` for a kept branch |
| `workspace` | The dispatch's Herdr workspace or Rex tab: `id`, and `outcome`: `removed`, `kept`, or `missing` |
| `warning` | A failed fetch, or a workspace the host would not close; `null` otherwise |
| `merge` | With `--merge`: `pr`, `url`, `method`, and `remote_branch` (`kept`, `deleted`, or `null`) |
| `status` | With `--merge`: `done` |

When a step after the merge fails, `--merge --json` prints `number`, `merge`, `status`, and `error`. `status` is `null` when done was not saved. `error` has `stage` (`done` or `cleanup`), `code`, and `message`.

**Refusals:** codes and exits in the [exit contract](#exit-contract).

```sh
tsk clean T12 --json
```

## archive

Hides a task from the working views. It keeps its status and number, and `tsk list --archived` still shows it.

```text
tsk archive <task>... [--json] [--compact] [--home <name>] [--state-dir <dir>]
```

Output is `archived T12 <title>`. Repeating it is safe. Several tasks archive in one save, as one undo on the board, with one line each.

**Refusals:** codes and exits in the [exit contract](#exit-contract).

```sh
tsk archive T12
```

## unarchive

Puts an archived task back in the working views, in its status.

```text
tsk unarchive <task>... [--json] [--compact] [--home <name>] [--state-dir <dir>]
```

Output is `unarchived T12 <title>`. Repeating it is safe. Several tasks unarchive in one save, with one line each.

**Refusals:** codes and exits in the [exit contract](#exit-contract).

```sh
tsk unarchive T12
```

## project

Archives, unarchives, or titles a whole project, by title, basename, or path, or says which directory of this machine is one. Its tasks keep their statuses, and tasks archived on their own stay archived.

```text
tsk project archive <name> [--home <name>] [--state-dir <dir>]
tsk project unarchive <name> [--home <name>] [--state-dir <dir>]
tsk project title <name> <title> [--home <name>] [--state-dir <dir>]
tsk project title <name> --clear [--home <name>] [--state-dir <dir>]
tsk project link <name> [<path>] [--home <name>] [--state-dir <dir>]
tsk project add <title> [<path>] [--home <name>] [--state-dir <dir>]
```

Output is `archived project <name>` or `unarchived project <name>`. Repeating it is safe. A name with no tasks refuses: `no project named <name> has tasks`. A name that two or more projects share refuses with `project <name> is ambiguous: <paths>`: pass one of the paths.

**Refusals:** a message with no code, exit 1 ([exit contract](#exit-contract)).

```sh
tsk project archive atlas
```

### Title

`title` gives a project the name it shows under ([project titles](/docs/board/#project-titles)). `--clear` gives it back its folder name. Output is `titled project <title> (<path>)` or `cleared title of project <folder> (<path>)`. Repeating it is safe.

| Code | Cause |
| --- | --- |
| `unknown-project` | No project of that name has tasks, or the name is ambiguous |
| `title-taken` | Another project has that title, ignoring case: `title Site A is used by <path>` |
| `invalid-title` | The title contains `/` (or `\` on Windows) or a control character, is `desk` or `global`, or is longer than 80 characters |

```sh
tsk project title ~/sites/a/wp-content "Site A"
```

### On this machine

`link` says that a directory of this machine is a project the board has already. `add` makes a new project of it, under `<title>`. Without `<path>`, both take the repository you are in. A worktree counts as its main checkout. tsk finds most projects [by itself](/docs/environments/#projects-on-several-machines).

Output is `linked project app (/home/sam/code/app)` or `added project Tools (/home/sam/code/tools)`. Repeating `link` is safe.

| Code | Cause |
| --- | --- |
| `invalid-path` | No directory is at that path |
| `checkout-taken` | The directory has a project already. With `add` on a paired device, also a clone of a project the board has |
| `unknown-project` | With `link`: no such project, or the name is ambiguous |
| `title-taken`, `invalid-title` | With `add`: as for [title](#title) |

```sh
tsk project link app ~/code/app
```

## serve

Serves this machine's board to the devices paired with it, and pairs them. [Pair a device](/docs/environments/#pair-a-device) has the steps.

```text
tsk serve --tailscale-serve [--https-port <n>] [--port <n>] [--state-dir <dir>]
tsk serve --stdio [--state-dir <dir>]
tsk serve pair --name <name> --role read-only|worker|editor|owner [--state-dir <dir>]
tsk serve pair --name <name> --runner [--state-dir <dir>]
tsk serve devices [--json] [--compact] [--state-dir <dir>]
tsk serve revoke <name> [--runner] [--state-dir <dir>]
```

| Action | Does |
| --- | --- |
| `--tailscale-serve` | Serves the board on this machine's tailnet name until you stop it with `ctrl+c` |
| `--stdio` | Answers one device over ssh. [`tsk join --ssh`](#join) runs it: you never do |
| `pair` | Shows a one-time code for a new device. Only in a terminal on this machine |
| `devices` | Lists the devices, revoked ones too |
| `revoke <name>` | Ends a device, or an open code for that name. Its open links close at once |

| Flag | Meaning |
| --- | --- |
| `--https-port <n>` | The port on the tailnet name. Default `18443` |
| `--port <n>` | The local port behind it. By default a free one |
| `--name <name>` | What the device is called, by the [thread name](/docs/capture/#thread-names) rules |
| `--role <role>` | What the device may do: its [role](/docs/environments/#roles) |
| `--runner` | With `pair`: a code that lets a paired device [run agents](/docs/dispatch/#set-up-a-runner). With `revoke`: end only that |

`devices --json` prints one object per device: `id`, `name`, `role`, `runner`, `created`, `last_seen`, and `revoked`. Times are seconds since the Unix epoch, or `null`.

| Code | Cause |
| --- | --- |
| `not-the-home` | This machine works on another machine's board |
| `needs-terminal` | `pair` runs only in a terminal |
| `device-exists` | A device has that name. Revoke it first |
| `unknown-device` | No device has that name, or with `--runner` it runs no agents |
| `read-only` | `pair --runner`: the device only reads the board |
| `funnel-on` | Tailscale Funnel opens this machine to the internet |
| `port-in-use` | Something is served on that port already |
| `tailscale-failed` | Tailscale is missing, not connected, or refused |
| `unsupported` | This processor lacks instructions the encryption needs |
| `not-let-in`, `no-link` | `--stdio`: the caller is no device, or it left |

```sh
tsk serve pair --name laptop --role editor
```

## join

Pairs this machine with the board another one serves. It asks for the code, or reads it from stdin. On a paired machine it checks the address and keeps it as [one more way](/docs/environments/#more-than-one-way) to the same Home. With `--home` it pairs with [another Home](/docs/environments/#several-homes) beside that one.

```text
tsk join <https-url> [--home <name>] [--replace] [--state-dir <dir>]
tsk join --ssh <target> [--tsk <path>] [--home <name>] [--replace] [--state-dir <dir>]
```

| Flag | Meaning |
| --- | --- |
| `--ssh <target>` | Go over ssh: `studio`, `sam@studio`, or a `Host` of your ssh config |
| `--tsk <path>` | With `--ssh`: `tsk` on that machine, when ssh does not find it on the `PATH` |
| `--home <name>` | What this machine calls that Home, by the [name rules](#home). A name that is here already adds a way to that Home. It wins over `TSK_HOME` |
| `--replace` | Pair again with a new code, and forget the Home this machine had. With `--home`, only that one |

`tsk join` also gets a first copy of the board, so this machine can work offline at once. When that fails the pairing still holds, and stderr says so.

Without `--home`, `TSK_HOME` says which Home the address is for. It has to be here already: only `--home` pairs a new one.

With `--home` and `--replace`, pairing with the same Home keeps your [approval key](/docs/dispatch/#approve-a-launch). Another Home by that name gets nothing of the first one. The same holds when tsk cannot read which Home it was.

Output is `joined <home> as laptop (editor) over <address>`. With `--home`, more lines say what this machine calls it, and the name that a Home without one got.

| Code | Cause |
| --- | --- |
| `has-a-board` | This machine has a local board. [Move it aside first](/docs/environments/#a-machine-that-has-tasks) |
| `invalid-code` | What you typed is no pairing code. It costs no try |
| `wrong-code` | It is not the code that is open there |
| `no-pairing` | No code is open there: it was used, ran out, or was tried too often |
| `runner-code` | The code is for [`tsk runner enroll`](#runner), and is used up now |
| `unreachable` | Nobody answers at that address |
| `not-secure`, `redirected` | The address does not prove to be Home, or sends you elsewhere |
| `revoked` | That Home lets this machine in no more |
| `wrong-home` | Another Home answers than the one this machine is paired with |
| `home-exists` | `--home`: this machine has that Home already, or another one by that name |
| `home-required` | This machine has several Homes. Say which with `--home` |
| `unknown-home` | `TSK_HOME` names no Home of this machine |
| `changes-waiting` | `--replace`: this machine has changes for the old Home that no board has. Send them, or move the file it names away |
| `inside-a-home` | `--state-dir` is where this machine keeps a named Home. Use the state directory of the machine |
| `runner-enrolled` | `--home`: this machine [runs agents](#runner) for its Home |
| `board-restored` | The board there was restored since. Pair again |
| `protocol-mismatch` | One of the two tsk needs an update |
| `not-let-in`, `busy`, `unsupported` | Home could not let it in, another `tsk join` runs here, or the processor lacks instructions |

```sh
tsk join https://studio.example.ts.net:18443
```

## home

Names the [Homes](/docs/environments/#several-homes) this machine is paired with, and lists or forgets them. No Home is asked anything.

```text
tsk home list [--json] [--compact] [--state-dir <dir>]
tsk home name <name> [--state-dir <dir>]
tsk home default <name> | --clear [--state-dir <dir>]
tsk home rename <old> <new> [--state-dir <dir>]
tsk home forget <name> [--state-dir <dir>]
```

| Action | Does |
| --- | --- |
| `list` | Shows each Home, what it calls this machine, and how many changes wait |
| `name <name>` | Names the one Home that has no name yet |
| `default <name>` | Makes one Home the one for commands [outside of Git repositories](#which-home) that name none. `--clear` leaves none |
| `rename <old> <new>` | Calls a Home something else |
| `forget <name>` | Removes the Home's secret, board copy and approval key from this device. [Checkout rules](#which-home) still apply to a remaining named Home |

A name has 1 to 16 lowercase letters, digits, and hyphens, and begins with a letter. These are taken: `all`, `local`, `task`, `agent`, `other`, `you`, and the device names of Windows, such as `con` and `com1`.

`list --json` prints one object per Home: `name` (`null` without one), `home`, `default`, `device`, `waiting`, and `error`.

| Code | Cause |
| --- | --- |
| `not-joined` | This machine is paired with no Home |
| `unknown-home` | No Home here has that name |
| `home-exists` | Another Home here has that name |
| `has-a-name` | `name`: every Home has one. Use `rename` |
| `changes-waiting` | `forget`: this machine has changes that no board has. Send them, or move the file it names away |
| `runner-enrolled` | This machine [runs agents](#runner), and keeps one Home without a name |
| `has-a-board` | This machine has a board of its own beside that Home |
| `busy` | Another tsk works on the same files. Try again |
| `inside-a-home` | As for [`tsk join`](#join) |

```sh
tsk home rename work acme
```

## sync

Sends what this device changed while its Home was out of reach, and settles what Home did not take. [While Home is out of reach](/docs/environments/#while-home-is-out-of-reach) explains what waits and why.

```text
tsk sync [--json] [--home <name> | --all-homes] [--state-dir <dir>]
tsk sync status [--json] [--home <name> | --all-homes] [--state-dir <dir>]
tsk sync resolve <number> --keep-mine | --keep-home | --drop [--json] [--home <name>] [--state-dir <dir>]
```

| Action | Does |
| --- | --- |
| none | Sends what waits, oldest first, and shows what is left |
| `status` | Only shows what waits, without asking Home |
| `resolve <number>` | Settles the change with that number, then sends the rest |

| Flag | Meaning |
| --- | --- |
| `--keep-mine` | Make your change on what Home has now |
| `--keep-home`, `--drop` | Drop your change, and print its text once more |
| `--home <name>` | The Home it is for. `resolve` needs it on a machine with [several Homes](#which-home): each numbers its own changes |
| `--all-homes` | Every Home, one after the other. Not with `resolve` |

| Exit | Means |
| --- | --- |
| `0` | Nothing is left to settle. `status` exits 0 also when something is |
| `1` | A change is stopped, Home is out of reach, or `resolve` refused |
| `2` | Invalid arguments |
| `3` | A file could not be read or written |

`--json` prints one object. With `--all-homes` it prints a list of `{"home": "work", "result": …}`, one per Home, with `error` in place of a `result` that there is not.

| Field | Value |
| --- | --- |
| `home` | What Home is called |
| `sent` | How many changes Home took |
| `named` | Tasks that got a number, each `{"name": "L-a3f2", "number": 205}` |
| `dropped` | The change that `resolve` dropped, or `null` |
| `error` | Why nothing more was sent: `code` and `message`, or `null` |
| `waiting` | The changes that wait, oldest first, below |
| `set_aside` | Changes from before this machine was paired again: `file`, `error`, and `changes`. Never sent |

Each entry of `waiting` has `seq` (its number), `state` (`waiting`, `conflict`, or `refused`), `code`, `message`, `can_keep_mine`, `at`, `operation_id`, and `tasks`. A task's `conflicts` give the `field`, and its value as `base`, `mine`, and `home`.

| Code | Cause |
| --- | --- |
| `not-joined` | This machine works on a board of its own |
| `unknown-change` | No change with that number waits |
| `not-stopped` | Home has not refused that change, so there is nothing to settle |
| `task-deleted` | The task is gone, and `--keep-mine` does not bring it back |
| `cannot-keep-mine` | Your change would mean something else by now. Copy what you need, then `--drop` |
| `home-unreachable`, `no-answer` | Home is away, or did not say whether it took a change. It is sent again later |
| `not-taken` | Home cannot take a change right now. It is sent again later |
| `sync-conflict` | In `waiting`: both sides changed the same field |
| `revoked`, `board-restored` | Home lets this device in no more. What waits stays here to read |

```sh
tsk sync resolve 5 --keep-mine
```

## runner

Runs agents on this machine for the board it joined. [Set up a runner](/docs/dispatch/#set-up-a-runner) has the steps.

```text
tsk runner enroll [--state-dir <dir>]
tsk runner trust <owner-key> [--remove] [--state-dir <dir>]
tsk runner project <project> [<path>] [--state-dir <dir>]
tsk runner project <project> --remove [--state-dir <dir>]
tsk runner start [--host herdr|rex] [--state-dir <dir>]
tsk runner status [--json] [--compact] [--state-dir <dir>]
```

| Action | Does |
| --- | --- |
| `enroll` | Takes the code that `tsk serve pair --runner` shows on Home. Asks for it, or reads it from stdin |
| `trust <owner-key>` | Goes by approvals made with this key, which [`tsk approve --key`](#approve) prints |
| `project <project> [<path>]` | Says where a project of the board is here. Without a path, the repository you are in |
| `start` | Connects to Home and runs agents until you stop it with `ctrl+c` |
| `status` | Shows what this machine goes by, and what is missing |

| Flag | Meaning |
| --- | --- |
| `--remove` | With `trust` and `project`: take it back. Name a project as `status` shows it |
| `--host herdr\|rex` | With `start`: where agents launch. By default the one it runs in, else the one installed |

`status --json` prints `home`, `name`, `enrolled`, `enabled`, `confirm`, `keys`, `projects`, and `allowed_roots`.

| Code | Cause |
| --- | --- |
| `not-joined` | This machine has not [joined](#join) a board |
| `named-homes` | The Homes of this machine have [names](#home). Pair another state directory to run agents |
| `not-enrolled`, `no-runner` | It runs no agents for that board yet, or no more. Run `enroll` with a new code |
| `runner-off` | [`[runner]` `enabled`](/docs/storage/#runner-settings) is not `true` |
| `needs-terminal` | It asks before each launch, and nobody can answer here |
| `busy` | A runner or a `tsk join` runs here already |
| `inside-a-home` | As for [`tsk join`](#join) |
| `invalid-code`, `wrong-code`, `no-pairing` | As for [`tsk join`](#join) |
| `other-code` | The code was for something else, and is used up now |
| `unknown-project` | No one project has that name. A `worker` knows only the projects of tasks [sent to it](/docs/environments/#choose-where-a-task-runs) |
| `needs-git-project` | The directory is in no Git repository |
| `home-unreachable`, `unreachable` | Home does not answer |
| `revoked`, `board-restored`, `wrong-home`, `not-secure`, `protocol-mismatch`, `unsupported`, `not-let-in` | As for [`tsk join`](#join) |

```sh
tsk runner start --host herdr
```

## trash

Restores a deleted task with its number, or the next free one.

```text
tsk trash restore <task> [--state-dir <dir>]
```

A deleted task first stays on the board, where undo brings it back. It moves to trash later ([deleted tasks](/docs/storage/#deleted-tasks)). A task that is not in trash refuses: `T12 is not in trash`. `tsk list --deleted` shows both kinds.

Output is `restored T12 <title>`. When another task already holds that number, the task takes the next free one: `restored T205 <title> (was T12: another task holds that number)`.

**Refusals:** a message with no code, exit 1 ([exit contract](#exit-contract)).

```sh
tsk trash restore T12
```

## backup

Backs the task store and `config.toml` up to git repositories. Targets, frequency, and what is pushed: [git backups](/docs/storage/#git-backups). `backup` and `restore` print a URL's credentials as `***` ([credentials](/docs/storage/#credentials)).

```text
tsk backup setup [--repo <name>] [--state-dir <dir>]
tsk backup [now] [--state-dir <dir>]
tsk backup add <git-url> [--every <when>] [--state-dir <dir>]
tsk backup list [--state-dir <dir>]
tsk backup remove <target> [--state-dir <dir>]
```

| Action | Does |
| --- | --- |
| `setup [--repo <name>]` | Creates a private GitHub repository with `gh` (default `<you>/tsk-backup`), or reuses an empty one or one that holds tsk backups, then adds it. `--repo` takes `name`, `owner/name`, or `host/owner/name`. Refuses a public repository or one with other content |
| `now`, or nothing | Backs up to every target now. Exits 1 if any target failed |
| `add <git-url> [--every save\|daily]` | Adds a target to `config.toml` and tests it with a first backup. A failed first backup keeps the target and says what to fix. `--every` defaults to `save` |
| `list` | Shows each target with its frequency, last backup, and last error |
| `remove <target>` | Removes a target by its number in `list`, URL, or path. Backups already pushed stay |

**Refusals:** a message with no code, exit 1 ([exit contract](#exit-contract)).

```sh
tsk backup add git@gitlab.com:me/tsk-backup.git --every daily
```

## restore

Lists the backed-up versions of the store, or puts one back. [Restore](/docs/storage/#restore).

```text
tsk restore [<version>] [--all] [--state-dir <dir>]
```

| Flag | Meaning |
| --- | --- |
| `<version>` | Restore this version without asking, including one only `--all` lists |
| `--all` | List every version, not the newest 20 per machine |

- The list shows each version's id, time, machine, task count, and target, newest first. In a terminal it then asks which to restore; Enter cancels.
- A restore keeps the replaced store beside it and prints its path. It never changes `config.toml`.
- It refuses and replaces nothing when there are no targets or the id is unknown. It also refuses while a board or quick capture is open, and for a version from a newer tsk.
- `tsk restore T12` is not a version: it points at `tsk trash restore T12`. A bare number, such as a `#` from the list, refuses and asks for the id.

**Refusals:** a message with no code, exit 1 ([exit contract](#exit-contract)). A failure while replacing the store exits 3.

```sh
tsk restore 3f9a1c2e
```

## setup

Registers tsk with Herdr or Rex, or installs the agent skills: `tsk-cli` works the board, and `tsk-coordinator` ([coordinator skill](/docs/coordinator/)) runs builder agents.

```text
tsk setup [--json]
tsk setup herdr [--check]
tsk setup rex --check
tsk setup rex [--board-key <key>] [--capture-key <key>]
tsk setup agents [--yes [<skills>] [--force]] [--json]
tsk setup <agent> [<skills>] [--force] [--json]
tsk setup --skill-dir <path> [<skills>] [--force] [--json]
tsk setup --detected-ids | --skill-states
```

| Action | Does |
| --- | --- |
| none | In a terminal, asks about each skill for every detected agent: `tsk-cli`, then `tsk-coordinator`. The answers are independent. Otherwise prints the targets |
| `herdr` | Registers the plugin and its shortcuts with Herdr 0.9 or later. [Herdr setup details](/docs/install/#herdr-setup-details) |
| `herdr --check` | Prints `bound` when both plugin commands are in the Herdr config, otherwise `unbound`. Changes nothing |
| `rex` | Adds the board and quick-capture actions and keys to the Rex config, then reloads it. [Rex setup details](/docs/install/#rex-setup-details) |
| `rex --check` | Prints `bound` when the Rex config loads tsk's actions, otherwise `unbound`. Changes nothing |
| `agents` | Installs or updates the skills for every detected agent. `--yes` skips the questions |
| `<agent>` | Installs the skills for one agent, below |
| `--skill-dir <path>` | Installs the skills as `<path>/<skill>/SKILL.md` |

`<skills>` picks what `agents --yes`, `<agent>`, and `--skill-dir` install:

| Flag | Installs |
| --- | --- |
| none, `--cli` | `tsk-cli` only. With no flag, a `hint:` line on stderr names `--coordinator` and `--all` |
| `--coordinator` | `tsk-coordinator` only |
| `--all` | Both skills |
| `--installed` | Only the skills already installed, so it never adds one. With none installed it refuses |

| Agent | Skills directory |
| --- | --- |
| `claude` | `~/.claude/skills/` |
| `pi` | `~/.pi/agent/skills/` |
| `omp` | The active OMP profile's skills directory (via `OMP_PROFILE`, `PI_PROFILE`, `PI_CONFIG_DIR`, or `PI_CODING_AGENT_DIR`), normally `~/.omp/agent/skills/` |
| `cursor` | `~/.cursor/skills/` |
| `grok` | `~/.grok/skills/` |
| `codex` | `~/.agents/skills/` |
| `opencode` | `~/.config/opencode/skills/` |

`tsk setup herdr` adds `prefix+t` (board) and `prefix+a` (quick capture) to the Herdr config:

- The config is `HERDR_CONFIG_PATH`, else `$XDG_CONFIG_HOME/herdr/config.toml`, else `~/.config/herdr/config.toml`. On Windows it is `HERDR_CONFIG_PATH`, else `%XDG_CONFIG_HOME%\herdr\config.toml`, else `%APPDATA%\herdr\config.toml`, else `%USERPROFILE%\AppData\Roaming\herdr\config.toml`.
- A plugin command you already bound to another key keeps that key.
- A shortcut that clashes with yours asks first. Without a terminal to ask in, setup stops before writing anything.

`tsk setup rex` adds `alt+t` (board) and `alt+a` (quick capture) to the Rex config:

- `--board-key <key>` and `--capture-key <key>` pick other keys, in Rex notation: `--board-key ctrl+b>t` is `ctrl+b`, then `t`. `none` leaves the action without a key.
- A rerun without these flags keeps the keys the last setup chose.
- A key that clashes with yours asks first. Without a terminal to ask in, setup stops before writing anything.
- Setup reads your keys from the running Rex. After editing `init.lua` by hand, run `rex config reload` before setup.

For the skill:

- Both skills share one version. When every chosen skill is installed at this version, setup refuses with `skill-exists`; `--force` rewrites them. Otherwise it writes whichever is missing or different.
- Setup refuses a symlinked skills root, skill folder, or skill file.
- Each install prints one line per agent: its skills directory, then the skills written there.
- `--json` prints a machine-readable report.
- For installers, `--detected-ids` prints the detected agent ids on one line. `--skill-states` prints `embedded<TAB><version>`, then one tab-separated `id state version path` line per detected agent.
- An agent's state is `blocked-symlink` when any skill path is a symlink, `missing` when no skill is installed, `outdated` when an installed skill is, and otherwise `current`. A skill you left out never makes it `outdated`. The version and path name the skill that decided the state.

**Refusals:** `skill-exists`, `--installed` with no skill installed, and failed setups exit 1. Invalid arguments exit 2.

```sh
tsk setup claude --all
```

```text
/Users/me/.claude/skills  (tsk-cli, tsk-coordinator)
```

## update

Installs the latest stable release over a copy the installer put there, then refreshes a registered Herdr plugin, bound Rex keys, and outdated agent skills. It refreshes only the skills already installed and never adds one. When Herdr or Rex is installed but not set up, it offers setup. A Homebrew copy prints the `brew` command instead, and the one that updates the agent skills. Reopen a running board afterwards. [Upgrade](/docs/install/#upgrade).

```text
tsk update
```

**Refusals:** an update that could not be installed exits 1.

```sh
tsk update
```

## guide

Prints the [agent skill](/docs/agents/), the workflow `tsk setup` installs, without its frontmatter. A topic prints one part. `refine` and `dispatch` say more than the skill, which keeps only their rules.

```text
tsk guide [worker | refine | dispatch]
```

| Topic | Prints |
| --- | --- |
| `worker` | The workflow for working one task, and the exit codes |
| `refine` | How to refine a task |
| `dispatch` | Dispatch and cleanup, and the exit codes |

**Refusals:** none. An unknown topic is a usage error, exit 2.

```sh
tsk guide worker
```

## Receipts

`--json` on a command that changes tasks prints one JSON object: what changed. Given several tasks, `status`, `edit`, `archive`, and `unarchive` print a JSON array instead, one receipt per task in the order given. `--compact` leaves out `null` and empty fields. `--compact` without `--json` is a usage error.

| Command | Fields |
| --- | --- |
| `status` | `number`, `status`, `previous`. When they apply: `released` (tasks a done started), `dispatch` (as for `dispatch`), `no_launch` (why an assigned start launched nothing), `delivered`, and `clean` (the `clean` receipt, or `null`). With `--reply`: `reply` (`kind`, `by`); with `--send` also `sent` and `send_note` |
| `edit` | `number`, `status`, `title`, `updated` (the fields changed), and the new value of each changed `assignee`, `thread`, `base`, `checkout`, `env`, `due`, `after`, or `on` |
| `steps` | `number`, `action`, `step` (`short_id`, `text`, `done`), `steps_done`, `steps_total`. `check` and `uncheck` give `steps`, a list, in place of `step` |
| `checks` | `number`, `check`, `state`, and every check's `index`, `text`, and `state`. Pairs give `set` (each `check` and `state`) in place of `check` and `state` |
| `artifacts` | `number`, `action`, `changed`, `artifact` (its `index` and the fields in [`list`](#list)), and `artifacts_total`. Without an action: `number` and `artifacts`, a list |
| `reply` | `number`, `kind` (`block` or `review`), `by`; with `--send`, `sent` and `send_note` |
| `dispatch` | `number`, `status`, `assignee`, `host`, `session`, `worktree`, `branch`, `base` |
| `archive`, `unarchive` | `number`, `archived` |
| `add`, `clean` | Their `--json` output, above |

```sh
tsk status T12 ready --json
```

```json
{"number":12,"previous":"open","status":"ready"}
```

On a device [without Home](/docs/environments/#while-home-is-out-of-reach), a receipt is the same and the exit is 0. A line on stderr adds that the change waits: `1 change to be sent`. A task without a number has `"number": null` and its `handle`, such as `L-a3f2`.

## Exit contract

| Exit | Meaning | Next step |
| --- | --- | --- |
| `0` | Done, or it was already so | Continue |
| `1` | Refused. In a plan, other items may have saved | Fix the cause, then retry. Resend a plan whole |
| `2` | Invalid arguments or input, or an invalid assignee profile in `config.toml`. Nothing saved | Fix the command or `config.toml` |
| `3` | Store error. The write may have saved | Read the task back before retrying |

A refusal prints `tsk <command>: <code>: <message>` on stderr, such as `tsk status: unknown-task: T202 is not on the board`. Branch on the code; the message may change.

| Command | Refusal codes |
| --- | --- |
| `add` | `empty-title`, `invalid-title`, `unknown-project`, `project-archived`, `unknown-base`, `unknown-environment`, `invalid-due`, `invalid-after`, `empty-step-text`, `invalid-step-text`; in a plan also `invalid-item`, `invalid-ref`, `invalid-thread`, `invalid-assignee` |
| `list`, `watch` | `unknown-task`, `unknown-project`, `unknown-environment` |
| `status` | `unknown-task`, `soft-deleted-task`, `text-too-long`, `invalid-blocker`; with `--artifact` also `invalid-artifact`, `artifact-too-long` |
| `status … started` | `after-not-done`, `agent-gone`, `would-dispatch` (several tasks, or `--reply`); with `--reply` also `not-blocked`, `empty-reply`; and the `dispatch` codes `already-dispatched`, `other-host`, `other-environment`, `ambiguous-environment`, `needs-git-project`, `unknown-agent`, `agent-config`, `unknown-base`, `no-default-base`, `host-failed`, `unsafe-state-dir`; on Windows `unsupported-platform`; for another machine the codes [below](#codes-about-other-machines) |
| `status … done --clean` | The `clean` codes except `not-dispatched` and `already-cleaned` |
| `status … done --merge` | Every `clean` code, with `--merge` |
| `edit` | `unknown-task`, `soft-deleted-task`, `empty-title`, `invalid-title`, `unknown-base`, `unknown-environment`, `active-dispatch`, `invalid-due`, `invalid-after`, `after-loop`; with `--on` also `not-blocked`, `invalid-blocker`, `text-too-long` |
| `steps` | `unknown-task`, `soft-deleted-task`, `empty-step-text`, `invalid-step-text`, `unknown-step`, `ambiguous-step`, `same-step` |
| `checks` | `unknown-task`, `soft-deleted-task`, `not-in-review`, `unknown-check` |
| `artifacts` | `unknown-task`, `soft-deleted-task`, `unknown-artifact`, `invalid-artifact`, `artifact-too-long`, `empty-artifact-label`, `artifact-label-too-long` |
| `reply` | `unknown-task`, `soft-deleted-task`, `not-blocked`, `empty-reply`, `text-too-long` |
| `dispatch` | `unknown-task`, `soft-deleted-task`, `done-task`, `archived-task`, `no-assignee`, `assignee-not-agent`, `unknown-agent`, `agent-config`, `already-dispatched`, `other-host`, `no-host`, `other-environment`, `ambiguous-environment`, `needs-git-project`, `unknown-base`, `no-default-base`, `host-failed`, `unsafe-state-dir`; on Windows `unsupported-platform`; for another machine the codes [below](#codes-about-other-machines) |
| `clean` | `unknown-task`, `not-dispatched`, `already-cleaned`, `dirty-worktree`, `worktree-mismatch`, `other-host`, `host-failed`, `removal-timed-out`, `partly-removed`. Windows: `files-in-use`, `path-too-long`. With `--merge`: `gh-unavailable`, `no-pr`, `pr-not-open`, `pr-base-mismatch`, `merge-failed`, `merge-config` |
| `archive`, `unarchive` | `unknown-task`, `soft-deleted-task` |
| `project title` | `unknown-project`, `title-taken`, `invalid-title` |
| `project link`, `project add` | [On this machine](#on-this-machine) |
| `approve`, `serve`, `join`, `sync`, `runner` | Their own tables: [approve](#approve), [serve](#serve), [join](#join), [sync](#sync), [runner](#runner) |

On Home, `project archive`, `project unarchive`, `trash`, `backup`, and `restore` refuse with a message only: `tsk <command>: <message>`, exit 1. A store that cannot be read or written exits 3 from `project`, `trash`, and `restore`. `dispatch` and `clean` print `store-error` as the code of an exit 3.

Every command that reads tasks exits 3 when `tsk.json` is missing but its last copy is there. [Recover it](/docs/storage/#a-missing-tskjson) before retrying.

After an uncertain `add`, check `tsk list --all --json`, and `--done` or `--archived` when a match could be there. With a task number, read the task directly.

### Codes about other machines

These come from a dispatch, a start, or an edit of a task that runs [on another machine](/docs/dispatch/#on-another-machine):

| Code | Cause |
| --- | --- |
| `other-environment` | The task's machine is paired but may not run agents yet: `tsk serve pair --name <name> --runner` lets it. Or it has not joined, or was revoked |
| `ambiguous-environment` | The project is on several other machines and nothing says which one runs the task. Choose with `tsk edit T12 --env <name>` |
| `active-dispatch` | The task's dispatch is not cleaned up, so where it runs stays |
| `unreachable` | No runner of that machine is connected, or it did not answer. After a launch it may still have started the agent: dispatch again, and tsk finds it |
| `not-approved` | The task needs [your approval](#approve), or the approval is for something else |
| `approval-stale`, `approval-used` | The task changed since you approved it, or the approval was used before. Approve it again |
| `base-moved` | The base branch is at another commit than the one you approved. Approve it again |
| `not-confirmed` | Whoever sits at the runner said no, or nobody answered |
| `runner-off`, `other-home` | That machine runs no agents, or runs them for another board |
| `not-allowed` | The project is not under [`allowed_roots`](/docs/storage/#runner-settings) there, or not where it was |
| `unknown-project` | Nobody said on that machine where the project is: [`tsk runner project`](#runner) |
| `no-host` | The machine has neither Herdr nor Rex, or both and `--host` does not say which |
| `stale-link` | The runner connected again meanwhile. Repeat the command |

`unknown-agent`, `agent-config`, `host-failed`, and the codes about a base are then about that machine.

### Codes on a device

Any command about tasks can end with one of these on a [paired device](/docs/environments/#work-on-a-device):

| Code | Exit | Cause |
| --- | --- | --- |
| `home-only` | 1 | Only Home does this. Run it there |
| `home-required`, `unknown-home`, `ambiguous-home`, `home-mismatch`, `home-pinned`, `other-home`, `home-unreadable` | 1 | As for [which Home](#which-home) |
| `role-refused` | 1 | The device's [role](/docs/environments/#roles) may not do this |
| `owners-words` | 1 | The change would alter your words, or what you answered |
| `armed-task` | 1 | The change is about a ready task whose agent starts by itself. Only an `owner` device sets one up |
| `home-unreachable` | 1 | This cannot wait for Home, or the device has no copy of the board yet |
| `task-changed` | 1 | The task kept changing meanwhile. Nothing was saved |
| `ambiguous-project` | 1 | Several projects are clones of this repository. Pass `-p`, or use `tsk project link` |
| `change-too-long`, `answer-too-long` | 1 | Too much at once. Change fewer tasks |
| `revoked`, `board-restored`, `wrong-home`, `not-secure`, `redirected`, `protocol-mismatch` | 1 | As for [`tsk join`](#join) |
| `no-answer` | 3 | Home did not answer, so the change may be saved. Read the task before you retry |
