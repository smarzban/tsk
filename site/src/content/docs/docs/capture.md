---
title: Capture
description: "Add a task without leaving your work: quick-add on the tsk board, the Herdr or Rex popup, tsk capture in a terminal, and title tokens such as !p."
head:
  - tag: title
    content: "Capture a task in tsk: quick-add, Herdr or Rex popup, CLI"
  - tag: meta
    attrs:
      property: og:title
      content: "Capture a task in tsk: quick-add, Herdr or Rex popup, CLI"
---

Add a task without leaving your work: quick-add on the board, the Herdr or Rex popup, or `tsk capture`. New tasks land in the **inbox** with status `open`. Every key: [Quick-add keys](/docs/keys/#quick-add).

## Quick-add

1. Press `+` or click **+ add**. The board stays visible.
2. Type a title, with [title tokens](#title-tokens) if you like.
3. Press `Enter` to save, or `shift+Enter` to save and add another.

- The saved task flashes and is selected when the current view shows it.
- Invalid input keeps the line open and says why.
- Clicking a task while the line is open discards the draft and selects that task.

## Details

Press `Tab` on the line to open the full draft in Notes. It holds the task page's fields in the same [order](/docs/task-page/#edit): notes, steps, assignee, environment when other machines have joined, base, due, after, thread, and scope.

- `shift+Enter` saves.
- `Esc` returns to the line. `Tab` brings your details back while the line is unchanged.
- `Enter` on the line saves it without the details.

## Destination

| Where you add | Default destination |
| --- | --- |
| Project board | That project |
| Desk or Projects view | The board's launch repository inside Git; desk outside Git |
| Herdr or Rex popup | The focused pane's repository inside Git; desk outside Git |

When a named Home opens on the desk because it cannot recognise the checkout, quick-add defaults to the desk. Run `tsk --home <name>` to confirm the checkout.

Title tokens or the draft's Scope field change the destination. Archived projects cannot receive new tasks. Launching inside an archived project: [Done drawer and archive](/docs/board/#done-drawer-and-archive).

## Title tokens

Set a project, thread, assignee, environment, base branch, due day, or the tasks to run after while you type the title:

```text
Fix login timeout +atlas #auth @reviewer =main
Fix login timeout !p atlas !t auth !a reviewer !b main
Ship the release notes !w T202 !w T205 !d 2026-11-30
Buy coffee !p !a
```

| Token | Sets |
| --- | --- |
| `!p` | Desk |
| `!p name` | The project with that one-word [title](/docs/board/#project-titles), else the existing project with that basename, ignoring case |
| `!p /path` | An existing absolute directory, creating a project there if needed |
| `!t` | No thread |
| `!t name` | That thread |
| `!a` | Unassigned |
| `!a name` | That agent profile, you (`!a me`), or a person, by the [assignee name](/docs/dispatch/#assignee-names) rules |
| `!e` | Wherever the project runs |
| `!e devbox` | That [other machine](/docs/environments/), by name or id |
| `!b branch` | The dispatch base: an existing local or remote branch in the task's repository |
| `!d 2026-11-30` | The due day, written `YYYY-MM-DD`, or `2026-8-8` with a one-digit month or day |
| `!w T202` | Run after T202 ("wait for"). Repeat for several. `!w 202` works too |

Five tokens also have a one-sign form:

| Sign | Same as |
| --- | --- |
| `+atlas` | `!p atlas` |
| `#auth` | `!t auth` |
| `@reviewer` | `!a reviewer` |
| `=main` | `!b main` |
| `>T202` | `!w T202` |

- A sign counts only for a name the board knows, or for one you pick from the [list](#name-list). Any other word stays in the title, such as `#123` or `@someone`.
- The row above the line names the signs that count, such as `add to atlas · #auth · @reviewer`.
- Pasted signs stay in the title, unless the line has the same word as a token already.
- `=main` for a project on another machine is looked up there, as `!b main` is. Until it answers, the save asks you to try again.

- Each token takes one word. Put a bare `!p`, `!t`, `!a`, `!e`, or `!b` at the end, or before another token or a `#word`, to clear that field.
- Tokens leave the saved title, and the remaining words join with single spaces. A title is required.
- `!p name` must match one project the board knows: one with tasks, or the launch repository. Otherwise the draft stays open and says so, such as `project atlss is not on the board`. An archived project refuses with `project atlas is archived`.
- `!p` creates a project only from an existing absolute directory, `/…` or `~/…`. A relative path or a file keeps the draft open.
- `!e` must name a machine that has joined the board. Otherwise the draft stays open and says so: `the board knows no environment nas`.
- `!b` is checked against the branches on disk, without fetching. An unknown branch refuses on save and keeps the draft open. For a task on another machine, tsk asks that machine's [runner](/docs/dispatch/#on-another-machine): the first save may say `asking devbox for its branches`, then press `Enter` again. [Base branch](/docs/dispatch/#base-branch).
- `!d` needs a real calendar day. A missing value, wrong format, or nonexistent date keeps the draft open (`due 2026-02-30: that day does not exist in the calendar`).
- `!w` takes any task number on the board, in any project. A missing or done task refuses and keeps the draft open. [After](/docs/board/#after).

## Name list

A list of names opens over the line while you type a token or a sign. A lone `!` lists the tokens.

| Action | Key |
| --- | --- |
| Put the marked name into the line | `Tab`, or click a name |
| Move through the names | `↑` / `↓` |
| Save as typed; after `↑` or `↓`, put the marked name into the line | `Enter` or `shift+Enter` |
| Close the list, and keep a word with a sign as text | `Esc` |

- Typing narrows the list. Names that start with what you typed come first.
- Up to 8 names show at once. A count such as `3/24` says there are more, and the list scrolls.
- `>` and `!w` also search task titles.
- A project goes in by its title, or by its folder name when the title has several words.
- A name the board does not know, such as `#later` or `@dana`, is offered last as a new thread or a person. Pick it to use it.
- Branches come from the disk, without fetching.

## Thread names

Thread names are lowercased and must:

- Start with an ASCII letter or digit.
- Contain only ASCII letters, digits, `-`, or `.`.
- Be at most 32 characters.

An invalid name keeps the draft open and says which rule failed.

## Herdr quick capture

In Herdr, press `prefix+a` after [setup](/docs/install/#add-to-herdr). A popup opens with the title focused, prefilled with any text selected in the pane you came from.

- `Enter` on Title moves to Notes; `shift+Enter` saves and closes the popup.
- Click inside Title or Notes to place the text cursor.
- `Esc` or `ctrl+c` discards the popup, after first closing an open step editor or picker.
- A failed save keeps the draft open to retry or cancel.

To open the popup from a script, invoke the plugin action for your platform:

| Platform | Command |
| --- | --- |
| macOS, Linux | `herdr plugin action invoke quick-capture --plugin herdr-tsk` |
| Windows | `herdr plugin action invoke quick-capture-windows --plugin herdr-tsk` |

## Rex quick capture

In Rex, press `alt+a` after [setup](/docs/install/#add-to-rex). A floating popup opens over the focused pane with the title focused. Its keys are the Herdr popup's.

The title starts empty: Rex cannot pass along selected text. To open the popup from a script, run `rex do tsk_capture`.

## In the terminal

`tsk capture` opens the same capture flow in your terminal, as does `TSK_MODE=capture tsk`. It exits after a save or a discard. `--state-dir <dir>` saves into another store ([`tsk capture`](/docs/cli/#commands)).

On a machine with [named Homes](/docs/environments/#several-homes), the task goes to the Home that has the directory you are in. `--home work` names one. This holds for the Herdr and Rex popups too.

When tsk cannot tell which Home it is, it asks before the draft opens:

| Key | Does |
| --- | --- |
| `↑` / `↓` | Move to a Home |
| `Enter` | Open the draft for that Home |
| `Esc`, `ctrl+c` | Discard |

The list of [all Homes](/docs/board/#all-homes) on the board asks in the same way when you press `+`.

No Home hears of the directory until you save. If a Home was renamed or replaced while tsk asked, nothing opens: run it again.

## From an agent or script

```sh
tsk add -t "Fix login timeout" --thread auth
```

The task starts `open`. [`tsk add`](/docs/cli/#add) lists every option.
