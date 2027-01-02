---
title: Board
description: "Use the tsk board: the desk, project, and projects views, the NEEDS YOU, IN MOTION, and ON DECK sections, search, filters, multi-select, and archive."
head:
  - tag: title
    content: "The tsk board: views, sections, search, filters, and archive"
  - tag: meta
    attrs:
      property: og:title
      content: "The tsk board: views, sections, search, filters, and archive"
---

The board is where you see and move your tasks. This page covers its views, sections, and tools. [Keys](/docs/keys/) lists every shortcut, and [Dispatch](/docs/dispatch/) covers handing tasks to agents.

Click, or use the keyboard. The footer lists the actions for the cursor or the marked set, and each one is clickable. It ends with `: commands` and `? help`; clicking `: commands` opens the command palette.

The task page has its own [action bar](/docs/task-page/#what-the-page-shows). In a narrow pane the footer shortens its labels, then drops whole actions. It keeps the main action, the way out, `: commands`, and `? help`, dropping `: commands` only when the pane is too narrow for all four.

## Views

| View | Tab | Shows |
| --- | --- | --- |
| **desk** | `1` | Blocked, review, and started tasks from every live project; ready and open tasks from your desk |
| **project** | `2` | The selected project's tasks |
| **projects** | `3` | The [Projects view](#projects) |

Inside a Git repository the board opens on that project. Outside Git it opens on the desk and puts the current directory in the project tab. The project tab remembers the selected project; with none selected, it opens the project picker.

In Herdr, `prefix+t` opens or focuses the board in the current workspace ([Add to Herdr](/docs/install/#add-to-herdr)). In Rex, `alt+t` opens it beside the focused pane or focuses it in the session ([Add to Rex](/docs/install/#add-to-rex)). All boards share the same tasks.

## Quit and go back

- `Esc` closes the current layer: a peek, picker, search, task page, or the right column of a wide split. At the full-board root it quits, on any tab.
- `ctrl+q` quits from anywhere except text entry. `ctrl+c` quits from the board, a task page, Help, and the archived-project launch card.
- Unsaved drafts must be saved or cancelled first, and a [failed save](#save-failures) resolved.

In multi-select, `Esc` clears the marks first. The full order is under [Esc and quit](/docs/keys/#esc-and-quit).

## Projects

Press `p` for the project picker, or open the **Projects view** for an overview. Click a project to select it; double-click it or press `Enter` to open it on the project tab. The footer shows the selected project's full path.

The Projects view counts each project's work:

| Column | Counts |
| --- | --- |
| **NEEDS YOU** | Blocked or in review on you |
| **IN MOTION** | Started, or waiting on someone else |
| **ON DECK** | Ready and open, the inbox included |
| **DONE** | Done |

Archived tasks and archived projects are left out. A dim `·` means zero, and `here` marks the project the board opened in. At 100 columns or wider, the view also lists threads. At 110 it can show a project's board beside it ([Wide layout](#wide-layout)).

### Sort the projects

The project picker and the Projects view share one order:

| Order | Lists projects |
| --- | --- |
| **name A–Z** | By name, ignoring case. The default |
| **name Z–A** | By name, reversed |
| **newest first** | By when their first task was added, newest first |
| **oldest first** | The same, oldest first |

- In the project picker, `s` steps to the next order, and the footer names it: `s sort: name A–Z`. The desk and `here` stay on top, and the archived tab uses the same order.
- On the Projects view, `s` or the `sort: name ▾` control opens the orders. The `here` project stays first.
- The choice lasts for this session only.

### Project titles

A project shows under its folder name until you give it a title. A title replaces the folder name everywhere tsk names the project: tabs, picker, Projects view, row labels, and `tsk list`. The footer and `--json` keep the full path.

1. Select the project on the Projects view or in the project picker, and press `ctrl+e`. On a project tab, the palette's **set project title…** opens the picker on that project.
2. Edit the name in place. The footer shows the project's full path.
3. Press `Enter` to save, or `Esc` to cancel. Saving an empty name removes the title.

Titles are unique, ignoring case. A taken title refuses on the status row (for example `title Site A is used by ~/sites/a/wp-content`) and keeps the editor open.

- At most 80 characters, with no `/` (or `\` on Windows), no control characters, and neither `desk` nor `global`.
- A project with no tasks yet (such as a `here` row before its first task) cannot take a title.
- `ctrl+u` undoes a title change.
- `-p` accepts a title wherever it accepts a project name ([scope](/docs/cli/#scope)). Quick-add's `!p` accepts a one-word title.

## Environments

On a board that [other machines have joined](/docs/environments/), each surface says where work is. A board of one machine shows none of this.

| Where | Shows |
| --- | --- |
| Rows and the peek | The machine at the end of the label, such as `#auth · app · devbox`. A task on Home names none |
| Status row | `1/2 connected · gpu offline`, on a board opened on a [device](/docs/environments/#work-on-a-device) |
| Projects view | One row per project. At 100 columns or wider, **ENVIRONMENTS** lists its machines, such as `local · devbox` |
| Projects view and project picker | The selected project's path on every machine: `local: ~/code/app · devbox: /home/sam/code/app` |
| Start and relaunch cards | `runs on devbox` |

- `local` is Home, the machine that has the board. A board opened on a device shows Home's name instead.
- `devbox offline` replaces `devbox` when it is known to be out of reach. On Home, tsk knows it only after something failed there.
- `gpu or devbox` means that nothing says which of the two runs the task.

Press `e` to choose where the selected task or the marked set runs. The first choice, such as **default (local)**, leaves it to the project. One `ctrl+u` undoes the choice. A task with a live dispatch refuses: `clean up the active dispatch before changing where this task runs`.

## Switch Home

On a machine with [several Homes](/docs/environments/#several-homes), one board window holds the board of each Home, and [a list of all of them](#all-homes). The header names what shows, and an open task page names its Home.

1. Press `shift+H` on the board or a task page, click the Home in the header, or choose **switch Home…** in the palette.
2. Pick `all` or a Home with `↑` / `↓`, or type part of its name.
3. Press `Enter`.

| The switcher says | Means |
| --- | --- |
| `online` | The board is live |
| `offline` | The Home is out of reach; its last board shows, and changes wait |
| `opening` | No answer yet |
| `closed` | There is no board to show. Switch there to read why |
| `2 waiting` | That many changes are still to be sent |

- Each Home keeps its own tab, selection, search, filters, and open task page while another one shows.
- Your name and the agents you can assign are those of the Home that shows.
- A closed board opens by itself once its Home answers.
- A Home that [removed this device](/docs/environments/#remove-a-device), or refuses it for another reason, closes its board at once.
- New text you had not saved then stays on a "Not saved" card, exactly as typed: `c` copies it, `Esc` discards it. That is a quick-add line, a new task, a new step, a blank reply, or a new block or review.
- Changes to text that came from the board close with the board: an existing title, notes, step, reply, block, or project name.
- Text selected in a pane fills the title of a new task only on the board of the Home that has that directory.
- An unsaved draft, a failed save, or an open card holds the switch. Quitting checks the board of every Home.
- With one Home there is nothing to switch, and `shift+H` does nothing.

[What shows first](/docs/cli/#the-board) depends on where you open it.

## All Homes

`all` lists the tasks of every open Home together. Each row ends with its Home: `T12 Fix login timeout  app · work`. Two Homes can both have a `T12`: they are two rows, and nothing you do to one touches the other.

| Tab | Shows |
| --- | --- |
| Desk | What needs you and what is in motion in every Home, then every desk's backlog. Starter tasks and What's new stay on each Home's own board |
| Projects | The projects of each Home, under its name. `Enter` opens one on the board of its Home |

- A key, a click, and every list to choose from belong to the Home of the row under the cursor. The status row and cards name that Home.
- Search, sort, group, fold, and the done drawer apply to all Homes.
- A thread or assignee view opens on the board of its Home. `t` and `v` filter one Home, so they refuse here: `shift+H` goes to it.
- Clicking a task number copies it with its Home: `work:T12`.
- At 110 columns or wider, the page beside the list is the one of the row's own Home.

### Add a task

`+` adds to the Home that has the directory you opened the board in. Outside of Git repositories it adds to the default Home. When neither says which, the board asks before you type.

- The line names where the task goes, such as `work · desk`. `!p`, `!a`, `!e`, `!b`, `!t`, and `!w` look in that Home only.
- In a repository that no Home has, the task goes to the desk of the Home you pick, which does not hear of the directory. Open the board with `--home work` to add the first task of that project.

### Mark and undo

- Marks stay in one Home. The first one decides which, and marking a row of another Home refuses: `the marked tasks are in work · one verb works on one Home`.
- `ctrl+u` undoes your last change from this window, in the Home where you made it, wherever the cursor is. The status row says which, `work · undone`, and the palette says it before: **undo in work**.
- `ctrl+u` on an archived row restores that row.

`ctrl+u` undoes nothing, and says why, in these cases:

| The status row says | Do this |
| --- | --- |
| `something else was done in work since; switch to work to undo it` | `shift+H` to `work`, whose own `ctrl+u` undoes its last change |
| `work is closed · nothing undone` | Wait until `work` opens. Your earlier changes in other Homes wait too |

It skips a change that waits for its Home, and one in a Home where this device is not an `owner`. A change that you had to retry reads as the first case: only `work` itself knows which change was the last.

### When a Home is away

| The header says | Means |
| --- | --- |
| `all ▾` | Every Home is on the list |
| `all (1/2) ▾` | One of two has no board to show |

The status row says how the others are, such as `personal offline, 2 waiting` or `personal closed`. Switch to a closed Home to read why. A Home that refuses this device leaves the list at once, with any page of it that is open.

## Search

Press `/` to filter the rows the current tab shows. Typing filters at once: empty sections disappear, and section counts show only matches.

| Tab | Matches |
| --- | --- |
| Projects view, on **Overview** | Project names, paths, and [environments](#environments) |
| Desk, project board, thread or assignee view | Title, notes, step text, thread, assignee (`claude` or `@claude`), environment (`devbox`), task number (`T12`) |

In a task list, every word you type must match somewhere in the same task, ignoring case. Search narrows inside the [filter](#filter). The done drawer is searched only while it is open.

`Enter` pins the query and hands keys back to the board, so actions work on the filtered rows. `Esc` clears the query. Changing tab, project, or Projects view clears it too.

## Filter

A **thread** groups related tasks, such as `release` or `login-fix`, and can span projects and the desk. An **assignee** names who a task is for: an [agent profile, you, or a person](/docs/dispatch/#assign). Press `t` or click the filter control to narrow a board by either.

| Where | Filter |
| --- | --- |
| Project board | Two tabs: `threads · @assignees` |
| Desk | Three tabs: `threads · projects · @assignees` |
| Projects view | `v` opens one thread or one assignee across all projects |

- On a project board, the threads tab lists `all`, the threads, then **Without a thread**.
- The `@assignees` tab lists `all`, then `@you` when a task is yours, and each profile as `@name`. Other names on tasks (people, or removed profiles) follow, then `unassigned`.
- When other machines have joined, both have one more tab, `environments`: `all`, `local`, then each machine. A machine shows the desk and the projects checked out there, and moves no task.
- Choices from different tabs combine: `#release @claude` shows release tasks assigned to claude. `all` clears its own tab.

The desk's tabs work the same way, and its projects tab also offers `desk`. The desk filter lasts for the session. A project board's filter clears when you leave that board. A thread or `@name` view lists matching tasks from every project and the desk, grouped by status. There is no `unassigned` view.

Give a task a thread when you [capture](/docs/capture/) or [edit](/docs/task-page/#edit) it.

## Group and sort

Press `g` to group, `s` to sort, or click the `group: none ▾` and `sort: recent ▾` controls beside the filter.

| | Choices |
| --- | --- |
| Group by | none, project, thread, assignee |
| Sort by | recent, project, thread, title, assignee, due |

Neither offers what the view already fixes: a project board has no project choice, a thread view no thread, an `@name` view no assignee.

Grouping adds dim sub-headers inside NEEDS YOU, IN MOTION, ON DECK, and the inbox, such as `▾ #release · 2` or `▾ unassigned · 1`. Each sub-header counts its rows, and the group whose newest row changed status most recently comes first. On the desk, grouping by project leaves ON DECK and the inbox ungrouped because they hold only desk tasks. The done drawer and its archived group never group or sort.

Sorting reorders rows inside each group, or inside each live section when ungrouped. **recent** is the section's normal order. The others sort by project (desk last), thread (unthreaded last), title, assignee (yours first, unassigned last), or due day (earliest first, undated last). Notices still lead. Done and archived rows keep newest-change-first order.

The desk, project boards, thread views, and `@name` views each keep their own choice for the session. The desk and project boards start from the board defaults in [`config.toml`](/docs/storage/#configuration), if set; everything else starts ungrouped and sorted by recent. Session changes are never written back.

In a narrow pane the controls shorten to `g:none ▾ s:recent ▾`, and controls still at their default drop first.

### Fold

Every sub-header is a cursor stop. You can fold the group under the cursor, or every group at once, and the inbox and archived headings fold the same way. A folded group shows only its sub-header.

`Enter` on a sub-header opens what it names: a project's board, the desk, or a thread's or assignee's view. `no thread` and `unassigned` open nothing. `shift+M` on a sub-header marks every task in the group.

## Sections and status

| Section | Holds |
| --- | --- |
| **NEEDS YOU** | `blocked` on you, or on a task that is done or deleted; `review` on you |
| **IN MOTION** | `started`, `blocked` on another task or something else, or `review` on an agent or something else |
| **ON DECK** | `ready`, then `open` in the **inbox** |
| Done drawer | `done` |

On the desk, ON DECK holds only desk tasks. On a project board, it holds that project's.

| Glyph | Status |
| --- | --- |
| `◌` | open |
| `○` | ready |
| `●` | started |
| `◉` | started, with a live [dispatch](/docs/dispatch/#dispatch) |
| `■` / `□` | blocked on you / elsewhere |
| `▲` / `△` | review on you / elsewhere |
| `✓` | done |

NEEDS YOU, IN MOTION, and the done drawer put the most recent status change on top. ON DECK lists ready tasks oldest pick first, so a task you set ready joins the end. The inbox keeps capture order, oldest first. Editing a task or ticking a step never moves it.

The status shortcuts set open, ready, started, done, blocked, and review ([Keys](/docs/keys/#board)). Repeating the current status does nothing, except block and review: on a blocked or in-review task, they return it to ready. `ctrl+s` refuses a single `review` or `done` task on the board; a done task can go straight back to ready or open.

Status never changes on its own when steps are ticked or an agent stops. The one automatic change is a ready task starting when its last [prerequisite](#after) is done.

### Rows

Each row carries a dim label after its title: `#thread · project`, or `desk` for a desk task. The label leaves out what the view already says, such as a project board's own project. Titles and labels wrap and are never cut.

A row that waits leads its label with why:

| Lead | Means |
| --- | --- |
| `waiting on T12`, `waiting on @pi` | Blocked on another task, an agent, or something else |
| `@pi reviewing` | In review with someone else |
| `after T202, T205` | Ready or open, waiting on unfinished [prerequisites](#after) |
| `before T205` | Unfinished tasks wait on this one |

A started, blocked, or review task with [steps](/docs/steps/) shows how many are done next in its label: `waiting on @pi · steps 2/5 · #auth`. Tasks without steps, and tasks in other statuses, show no count.

A live task with a due day shows `due Mar 15` next in its label, or `overdue Mar 15` once that local calendar day has passed. When the due year differs from the current year, the label adds the year, such as `due Mar 15 2027`. Done tasks show no due day on the board.

A task with [artifacts](/docs/task-page/#artifacts) shows how many before its thread and project: `◆2 · #auth`.

A row addressed to you carries a dim **live line** under it, starting `└─`, with the asker's own words:

| Row | Live line |
| --- | --- |
| Blocked on you | Their newest reply after yours, else the block's needs or why: `@claude: the client id from the provider · 2h` |
| In review on you | Their newest reply after yours, else what was done: `@claude: Built the widget; empty input now handled. · 40m` |
| Blocked on a task that is now done or deleted | `T202 is done · unblock it · 1h`, or `T202 was deleted · unblock it · 1h` |

The age is how old the message is, and the asker is left out when it is you. A block or review with nothing said has no live line. Neither do rows waiting elsewhere, started and done rows, or notices. When a blocking task is done, the blocked task returns to NEEDS YOU, but its status does not change.

Press `z` to hide every live line so each task takes one row. A row with a hidden message ends its label with `✉`. The peek and task page still show the message, and pressing `z` again brings the lines back.

The palette names this toggle **hide agent messages**, or **show agent messages** while hidden. The choice lasts for the session; `[board] messages` in [`config.toml`](/docs/storage/#board-defaults) sets how the board opens.

### Peek

Below 110 columns, a click or `→` opens a **peek** under the row. A wider pane opens the details beside the board instead ([Wide layout](#wide-layout)). The peek shows up to five wrapped note lines, then a footer: `@assignee · ⎇ <base> · due Mar 15 · ◆2 · #thread · project`, without what is unset or already said.

A blocked task's peek shows the block instead of notes: who it waits on, the why, and the options or needs. A review's peek shows what was done and each check (`○` open, `✓` passed, `✗` failed).

A task with prerequisites lists them with their status (`after T202 · started`), followed by tasks waiting on it (`before T205`). The [task page](/docs/task-page/) shows everything.

## Multi-select

`shift+M` turns on multi-select. Mark tasks with `Space`, `shift+↑`/`shift+↓`, or a click; marked rows show `▪`.

With tasks marked, status changes, delete, archive, assignee, environment, base, after, and waiting on act on the whole set. That is one save and one undo step. `Enter`, editing, task-page actions, and relaunch stay on the cursor.

- Starting a set that would launch agents opens [one card first](/docs/dispatch/#start-a-marked-set).
- Starting moves only open, ready, and blocked tasks. It skips marked done tasks, and the status row counts them.
- Block and review also skip marked done tasks, and the status row counts them. The rest move together: if every one already has that status, all return to ready. Otherwise all move to it, through one card.

Marks last for this session only. Any action, `Esc`, or a view change clears them: fold, group, sort, filter, tab, project, or done drawer. Removing the last mark leaves the mode on.

## Block, review, reply

`ctrl+b` blocks a task and `ctrl+r` puts it up for review. Both open a card, and `Enter` on an empty card sets the status with nothing said.

| Card | Fields |
| --- | --- |
| Block | **why** it stops · **on**: you, another task, or other text · **needs**: what would unblock it |
| Review | **done**: what was done · **check**: one thing to verify per line · **next** · **on**: you, an agent profile, or other text |

A block or review on you lands in NEEDS YOU. One on another task, an agent, or something else goes to IN MOTION. Leaving `blocked` closes the block: `ctrl+b` returns the task to ready, and `ctrl+s` starts it. One `ctrl+u` reopens the block. Card keys are under [Keys](/docs/keys/#cards).

To hand an open block or review to someone else later, change who it [waits on](/docs/task-page/#waiting-on) from the task page or the palette. The block or round keeps everything else.

Agents block and ask for review from the [CLI](/docs/cli/#status). Each review is a **round**: after a send-back, the agent's next review opens the next round.

Press `r` on a blocked or review row to reply, or give feedback, right under it. The box and its keys are the [task page's](/docs/task-page/#blocked). `r` answers the cursor row only. On any other row the status row says `not blocked or in review`.

### Replies reach a running agent

You can unblock a dispatched task whose agent still runs, or send its review back. Once that is saved, tsk sends your answers to the agent:

- An unblock sends every reply you left on the block, oldest first: `[tsk T12 unblocked] <your reply>`. With no reply of yours, a start sends the bare tag and a return to ready sends nothing.
- A send-back sends every unsent feedback entry and reviewer reply of the round, then the failed checks: `[tsk T12 sent back] <feedback> Failed checks: <check>; <check>` ([send back](/docs/dispatch/#send-back)).

Two or more entries are numbered, one per line. Each reply goes out once: one already sent with [`tsk reply --send`](/docs/cli/#reply) is skipped. Saving a reply without unblocking sends nothing.

tsk sends only to the agent it dispatched, named like `t12-claude`. After a Herdr restart clears that name, tsk names the agent again when its pane still carries that name and sits in the task's worktree ([after a Herdr restart](/docs/dispatch/#after-a-herdr-restart)). The status row says how it went, for example `started · reply sent to @claude`.

When nothing was sent, the status row says why: the agent is waiting on a prompt, unreachable, or not in its pane. Nothing is sent outside Herdr or Rex.

In Rex, tsk sends only to an agent that reports its status and is not waiting on a prompt. Your reply stays saved on the task either way, and nothing relaunches or retries.

## After

A task can run **after** other tasks: it waits while any of them is not done. Task numbers are board-wide, so a prerequisite can be in any project or on the desk.

Set it with:

- the task page's **After** field,
- palette **set after (wait for)…**, for the cursor task or every marked task,
- `!w T202` in [quick-add](/docs/capture/),
- [`tsk edit --after`](/docs/cli/#edit).

Palette **chain marked tasks in order** makes each marked task run after the one marked before it, in one undo step.

When the last prerequisite is done, each waiting **ready** task starts in the same save, and an assigned one [dispatches](/docs/dispatch/#dispatch). Review does not count as done. The status row says so, for example `T205 started · T202 done`. Waiting tasks in open, blocked, or review stay put.

- On the board, the launch runs in the background: the status row reads `T205 started · dispatching to @claude… · T202 done`, then says how it went. Quitting waits for it.
- A launch that fails puts the task back to ready and never blocks the done.
- `ctrl+u` on the done reverts the statuses only. A launched agent keeps running.
- Starting a waiting task yourself asks first: `Start anyway?`.
- Deleting a task removes it from every after list, and `ctrl+u` restores the links. A ready task left waiting on nothing does not start.

### Task picker

The task picker is a search box titled `T12 runs after`, or `3 tasks run after` for a marked set. The tasks it runs after sit pinned at the top, marked `✓`, a done one also `· done`.

1. Type a task number (`202` or `T202`) or words from its title, such as `login timeout`. Matches list below the pinned tasks, this project's first. Others show their project. Done and archived tasks are not offered.
2. `Enter` or a click on a match pins it and clears the search. `Enter` or a click on a pinned task unpins it. `ctrl+x` unpins every task.
3. `shift+Enter` saves the pinned tasks. With none pinned, the task runs after nothing. A task that someone else added to T12's list meanwhile stays on it.

`Esc` closes with no change. A loop is refused and the picker stays open: `T202 already runs after T205`.

## Notices

Your first board open adds four starter tasks to the desk, numbered `N1`… instead of `T`. They teach the board by being ordinary tasks: open, peek, change status, archive, or delete them. Done, archive, and delete all dismiss a notice for good.

After an upgrade, one `What's new in tsk` notice can appear in NEEDS YOU, in review. The CLI never shows notices. See [Starter tasks](/docs/storage/#starter-tasks).

## Mouse

| Action | Result |
| --- | --- |
| Click a tab, selector, or the `group:` or `sort:` control | Change view, or open its choices |
| Click the Home or `all` in the header, with several Homes | [Switch Home](#switch-home) |
| Click a task number on the list of [all Homes](#all-homes) | Copy it with its Home, such as `work:T12` |
| Click the search field | Focus search |
| Click a task | Peek it in a narrow pane; open its details beside the board in a wide one |
| Click the same task again, in a narrow pane | Close its peek |
| Double-click a task | Open it full screen |
| Click a `T` or `N` number | Copy the id |
| Click a task or its number in multi-select | Toggle its mark |
| Click a header | Select it |
| Click the `DONE` section header | Close the done drawer |
| Double-click a sub-header | Open what it names |
| Double-click a header that opens nothing: `no thread`, `unassigned`, `desk` on the desk, the inbox, archived | Fold or unfold it |
| Click the narrow left rail in wide Task or Projects Rail view | Slide back to Split (or switch project in Projects Rail) |
| Click `[x]` or outside a popup (palette, pickers, Help) | Close it |
| Click `ctrl+u undo` in a delete notice | [Undo the delete](#delete-and-undo) |
| Click a footer action | Run it |
| Wheel, or drag a scrollbar | Scroll (including the command palette) |
| Drag across text | Select it; it is copied on release |

## Wide layout

At **110 usable columns** or wider, `→` and `←` move through a four-stage slider:

| View | What you see |
| --- | --- |
| Board | Full-width board |
| Split | Board beside task details; selecting another task updates them |
| Task | Task details beside a narrow board rail |
| Full screen | Task details only |

`Enter` on the board opens a task full screen, and `Esc` returns to the view you left. Clicking a task on the full-width board opens Split, with focus still on the board. Click inside the task column to focus it. While you edit, arrows move the text cursor instead.

On the Projects view the slider stops at Rail:

| View | What you see |
| --- | --- |
| Full board | The Projects view, full width |
| Split | The Projects view beside a dim preview of the selected project, keeping focus |
| Rail | A narrow Projects view beside that project's live board, which takes input |

Moving the selection opens Split. The right board has its own selection, drawer, filters, task page, and quick-add, and never opens a task full screen. `Esc` returns focus to the Projects view.

| Pane size | Layout |
| --- | --- |
| 110 columns or wider | Board and task side by side |
| At least 78×24, below 110 columns | One board or task page |
| Smaller | Compact layout, usable down to 40×10 |

Narrowing the pane shows one surface, and widening it restores the view. Each new session starts with the board alone.

## Done drawer and archive

`d` opens or closes the done drawer. Set a done task to ready or open to bring it back.

Archiving hides a task or project without changing its status. Archive the selected task with `ctrl+f`. It moves to the drawer's **archived** group, which starts folded; select it there and press `ctrl+f` or `ctrl+u` to restore it. Archiving or restoring tasks is one undo step, for one task or a marked set.

Archive a project from the project picker with `ctrl+f`. Its **archived** tab lists archived projects: `Enter` views one read-only, and `ctrl+f` or `ctrl+u` restores it. Restoring a project leaves tasks you archived one by one archived. Archived projects are not offered as destinations.

Archiving a project cannot be undone, nor can an archive made with `tsk archive`.

Launching the board inside an archived project asks whether to restore it. Keeping it archived sends new captures to your desk for that session. The cursor starts on keep, as on any [decision card](/docs/dispatch/#decision-cards).

## Delete and undo

`ctrl+x`, pressed twice, deletes the marked tasks, or the cursor task when nothing is marked. The status row then reads, for example, `Deleted T12 "Fix login timeout" · ctrl+u undo`.

`ctrl+u` undoes the last change, from the board or the task page. The status row names the tasks it put back, such as `done undone · T12 back to started`. Undo covers:

- delete, done, archive, and restore,
- block and review cards, and every other status change,
- a start that dispatched, leaving the agent running,
- step changes on the task page,
- assignee, environment, base, after, and waiting-on changes,
- project title changes, and removing a person name from the assignee picker.

Undo keeps the last 50 steps, and never stops an agent. A marked set is one step. Each task keeps only its latest step: a new change to T12 replaces the one before it.

If a task changed since the action, undo refuses and changes nothing: `T12 changed since it was completed (archived); nothing undone`. On an archived cursor, `ctrl+u` restores that task, unless the last action was an archive.

On a paired machine, clicking `ctrl+u undo` in a delete notice undoes that delete and nothing else. When another change came after it, the click refuses: `something else was done since; press ctrl+u to undo it`.

Deleted tasks wait in the [trash](/docs/storage/#deleted-tasks) for a while. They never appear on the board.

## Palette

Press `:` on the board or a task page and type to find an action. Matching takes letters in order: `rev` finds **set status: review**.

| Available actions | When |
| --- | --- |
| Add task, undo, show / hide done drawer, show all keys, quit | Always |
| Group by…, sort by…, fold / unfold group, hide agent messages | A task list has focus |
| Sort by… | The Projects view has focus |
| Set project title… | A project tab or a Projects view row has focus |
| Set open/ready/started/blocked/review, edit notes, move to project / desk, delete task | A task is selected |
| Set assignee, set base, set after (wait for)… | A task is selected |
| Set environment | A task is selected and other machines have joined |
| Approve launch | The selected task needs your approval to launch, and no task is marked |
| Switch Home… | This machine has several Homes |
| Settle sync conflict… | A change waits for you to settle it |
| Set waiting on… | A task with an open block or review is selected or marked |
| Dispatch again | A task with a dispatch record is selected |
| Chain marked tasks in order | Two or more tasks are marked |
| Move step up, move step down | A task-page step is selected |
| Retry save, cancel save | A save has failed |

While a save has failed, the palette shows only retry and cancel.

A task list has focus unless the Projects view or a task page does:

- **Set assignee**, **set environment**, **set waiting on…**, **set base**, and **set after** act on the marked set when there is one. **Set waiting on…** needs an open block or review on every targeted task.
- **Set status: started** dispatches an assigned task and also moves `review` and `done` tasks to `started` (reopening `done` without launching).
- **Set status: blocked** and **set status: review** always set that status rather than toggling back to `ready`.
- **Approve launch** signs the launch of a task on [another machine](/docs/dispatch/#approve-a-launch) at once, without a question. With several Homes it names the one it signs for: **approve launch for work**.
- **Settle sync conflict…** opens the [sync card](/docs/keys/#decision-cards) on a [change Home did not take](/docs/environments/#settle-a-conflict). On the list of all Homes there is one entry for each Home with a conflict: **settle sync conflict in work…**.
- **Dispatch again** clears the marks and [relaunches](/docs/dispatch/#relaunch) the cursor task. It is not offered for a task assigned to you or a person.

## Help

`?` opens a searchable list of every shortcut, on any surface that is not taking text. Type to filter by key, action, or group. `Esc` clears the search, then closes Help.

## Save failures

If a save fails, your change stays open and the status row says why. Press `r` or `Enter` to retry, or `c` or `Esc` to cancel the change. Resolve it before you make another change or quit. [Storage](/docs/storage/) covers the state directory and backups.

### When the store cannot be read

The board stays open and keeps your drafts, but saves nothing. The status row says why, such as `can't read the task store: Permission denied`, until the file reads again. Then the same key saves.

A board opened on a device works on its last copy [while Home is out of reach](/docs/environments/#while-home-is-out-of-reach). It says `read-only` and why when Home refuses the device, another Home answers there, or there is no copy.

`the task store was written by a newer tsk` means `tsk` was updated while this board was open. Copy any draft you need, then quit and open the board again.
