---
title: Dispatch
description: "Dispatch hands a tsk task to a coding agent in its own Git branch, worktree, and Herdr workspace or Rex tab, then tidies them up when you complete it."
head:
  - tag: title
    content: "tsk dispatch: hand a task to an agent in its own worktree"
  - tag: meta
    attrs:
      property: og:title
      content: "tsk dispatch: hand a task to an agent in its own worktree"
---

Dispatch hands a task to a coding agent. The agent gets its own Git branch, [worktree](#worktree-or-branch), and a Herdr workspace or Rex tab. When you complete the task, tsk tidies them up.

Dispatch needs [Herdr](/docs/install/#add-to-herdr) or [Rex](/docs/install/#add-to-rex), a task in a project that is a Git repository, and an agent assignee. The agent can also run [on another machine](#on-another-machine). Assigning works everywhere. On Windows, dispatch is a [preview](#windows-preview).

## Assign

An assignee says who does the task: an agent profile from [`config.toml`](/docs/storage/#configuration), you, or another person. Assigning only labels the task: it decides what a later start does.

| Where | How |
| --- | --- |
| Board, peek, or task page | `@` opens the assignee picker: every profile, `@you`, the people already assigned, **type a name…**, then **none** |
| Palette | **set assignee** |
| Quick-add | `!a name` ([capture](/docs/capture/)) |
| Task page | The **Assignee** field, or the footer's `@name` |
| CLI | `tsk add --assignee`, `tsk edit --assignee` ([CLI](/docs/cli/#edit)) |

With tasks marked, one choice assigns the whole set, and one `ctrl+u` undoes it. Rows never show the assignee. The peek and task page footers show it as `@claude`.

### Assignee names

Every place you type an assignee reads the name the same way:

| You type | The assignee |
| --- | --- |
| `you`, `me`, or your [configured name](/docs/storage/#board-defaults) | You, shown as `@you` |
| An agent profile's name, with or without `@` | That agent |
| Any other name | A person, such as `@dana` |

- In the picker, type the name and choose its row. A typed profile name picks the listed profile.
- The CLI says when a name is not a profile, so a typo shows: `assigned T12 to @dana (not an agent profile)`.
- A name follows the [thread name](/docs/capture/#thread-names) rules and is stored in lowercase.
- Starting a task assigned to you or a person only sets it started. It never dispatches and never asks to relaunch.
- A task keeps the name of a profile you later remove. It stays an agent, so its start refuses until the profile is back.

### Remove a name from the list

The picker lists every person ever assigned, so a typo stays. In the picker, select the person and press `ctrl+x`.

- The status row says `dana removed from the list`. `ctrl+u` puts it back, in the picker or after it closes.
- Tasks keep the name: nothing is unassigned.
- Profiles, `@you`, **type a name…**, and **none** cannot be removed. Profiles live in `config.toml`.
- Assign the name again, anywhere you assign, to put it back on the list. Undoing that assignment removes it again.

## Dispatch

Start an assigned task to dispatch it: `ctrl+s`, palette **set status: started**, or [`tsk status T12 started`](/docs/cli/#status). A dispatch:

1. creates a branch from the task's [base branch](#base-branch), in a worktree or in the [project folder](#worktree-or-branch),
2. opens a Herdr workspace there, or in Rex a tab, in the session you dispatch from,
3. runs the assignee's profile command there,
4. records the dispatch on the task and sets it to started, in one save.

On the board, the launch runs in the background and the status row reads `dispatching T12 to @claude…`. The board stays usable meanwhile. Quitting and other dispatches wait until the launch lands. A status you change meanwhile is kept.

If the launch fails, the task stays unstarted with no dispatch, and the status row says why. tsk removes the worktree, workspace, and new branch that launch created, and switches the project folder back. A worktree with changes stays, but its workspace or tab still closes. The message names anything left. A started task with a live dispatch shows `◉` instead of `●`.

If Rex answers without naming the tab it opened, the worktree and branch stay, since the agent may run there. The next dispatch looks for that tab first.

The agent's instructions come from the most specific `prompt` (profile, project, or `[dispatch]`), or the default prompt. Whether the default asks for a pull request is [a setting](/docs/storage/#pull-requests).

Any `prompt_append` lines from `[dispatch]`, the project, and the profile stack after it. Project settings can also name who reviews the work. See [prompt and placeholders](/docs/storage/#prompt-and-placeholders) and [project settings](/docs/storage/#project-settings). Run `tsk dispatch T12 --show-prompt` to preview the final prompt.

`ctrl+u` right after a dispatch undoes the start only. The agent keeps running in its worktree, and the status row says so:

```text
start undone · T12 back to ready · @claude kept running
```

### Interrupted launches

A task is launched once at a time. While one launch runs, another dispatch of the same task refuses, from any terminal. A task that starts by itself after a prerequisite waits for that launch instead. Finish, edit, move, or reassign it meanwhile and nothing launches.

When tsk stops in the middle of a launch, such as when its terminal closes, the task shows no dispatch. Dispatch it again:

| The stopped launch left | The next dispatch |
| --- | --- |
| Nothing | Starts over |
| A worktree, or one whose workspace or tab you closed | Launches the agent in it |
| A worktree and a started agent | Records both and launches nothing. If the agent is gone, [relaunch](#relaunch) it |

- For up to half a minute the stopped launch may still be finishing. The dispatch then refuses and asks you to try again.
- To drop what it left instead, run [`tsk clean T12`](/docs/cli/#clean). The task then has a cleaned dispatch, so [relaunch](#relaunch) it to start over.
- Pick it up from the same host, Herdr or Rex. The other one refuses.
- In Rex, tsk records the agent only when Rex shows it running in the task's worktree. Otherwise it names the tab: close it if it is the task's, then dispatch again.

### What a start does

| Task | Start |
| --- | --- |
| Unassigned | Sets started |
| Assigned to you or a person | Sets started; never launches |
| Assigned to an agent, never dispatched | Dispatches |
| Dispatched, agent still running | Sets started |
| Dispatched, agent gone | Asks first: [relaunch](#relaunch) |
| Assigned, outside Herdr or Rex, or on the desk | Sets started; the status row says why nothing launched |
| Assigned, sent to another machine | Dispatches [there](#on-another-machine), once you approved it |
| Done or archived | Sets started; never launches |

When the host cannot say whether the agent still runs, the start is plain and launches nothing. Outside Herdr or Rex the status row reads `started · no launch: outside Herdr or Rex`. Other refusals leave the task unstarted: an unknown agent, a base that cannot be resolved, or a Git, Herdr, or Rex failure.

### Worktree or branch

By default each agent works in a worktree of its own, so several work in one project at once. An agent can also work on a new branch in the project folder itself. That suits a project with a slow build, or one that only exists on your machine.

A task can choose for itself:

| Where | How |
| --- | --- |
| Palette | **set checkout**, for a marked set too |
| Task page | The **Checkout** field |
| [Quick-add](/docs/capture/#title-tokens) | `!c branch` or `!c worktree` |
| CLI | `tsk add --checkout`, `tsk edit --checkout`, and `--clear-checkout` |

For any other task, [`checkout`](/docs/storage/#checkout) in `config.toml` chooses, for all projects, one project, or one agent. `tsk dispatch T12 --show-prompt` says what decided. A change never moves an agent that was launched: it counts after a cleanup.

With `branch`, a launch refuses and changes nothing when:

| The project folder | To go on |
| --- | --- |
| Has another task that is not done, or whose agent still runs | Finish that task, or clean it up |
| Has uncommitted or untracked files | Commit or stash them |
| Is at a commit that no branch has | Make a branch of it |
| Has an ignored file that the base branch would replace | Move the file |

- In a marked set, the first task gets the folder. The others stay unstarted and say why.
- Projects in one repository share its folder, so they share this limit.
- Cleanup closes the agent's workspace or tab, and nothing else. Your files stay, and the task's branch stays checked out, merged or not.
- A [reviewer](/docs/task-page/#launch-a-reviewer) needs the task's branch to be checked out.
- [On another machine](#on-another-machine) an agent always gets a worktree, whatever the settings say. A task that asks for `branch` itself refuses to launch there: clear its checkout first.

### Names

Names come from the task number and title. For T12 `Fix login timeout`, assigned to `claude`:

| Name | Value |
| --- | --- |
| Branch | `tsk/t12-fix-login-timeout` |
| Worktree directory | `tsk-t12-fix-login-timeout` |
| Herdr workspace | `T12 Fix login timeout` |
| Herdr agent and its pane, Rex tab and its pane | `t12-claude` |

- The title part keeps whole words within 30 characters.
- The worktree directory keeps only ASCII letters and digits.
- When a name is taken, tsk appends `-2`, `-3`, and so on.
- The worktree goes under `<worktrees>/<repo>/`, such as `~/.tsk/worktrees/app/tsk-t12-fix-login-timeout`. `<worktrees>` comes from [`[project."<path>"]`](/docs/storage/#project-settings), then [`[dispatch]`](/docs/storage/#worktree-location), then the `worktrees` folder in the [state directory](/docs/storage/#location).
- tsk names the agent once Herdr detects it, so `herdr agent get t12-claude` finds it. If Herdr detects no agent within 30 seconds, it stays unnamed.
- Once the agent has its name, tsk gives its Herdr pane the same name. The pane name outlives a [Herdr restart](#after-a-herdr-restart); the agent name does not.
- In Rex, the tab opens in the session you dispatch from, without taking focus. The tab and its pane carry the agent name from the start. tsk finds the agent by its pane name, so renaming the tab is safe.
- A Rex tab you move to another session with `rex window move --to` stays the agent's tab. Checks, replies, relaunch, and cleanup find it there.
- In Rex, the pane stays open after the agent exits, so an error it printed stays readable. Cleanup closes the tab, never the session.
- A Rex dispatch made before tabs keeps its own session: tsk checks and relaunches into that whole session. Cleanup closes that session only while it holds one tab with the task's agent and no other task's pane. Otherwise it closes nothing: close the session yourself once its work is done, and cleanup finishes.

The task page shows the worktree, the branch, and where the dispatch started, such as `from origin/main @ 3333b79`.

### After a Herdr restart

With `resume_agents_on_restore = true`, Herdr brings a dispatched agent back after its server restarts, but without its name. tsk finds the agent again by its pane name.

Before it sends a reply or feedback to an unnamed agent, tsk checks:

- the pane carries this task's agent name, such as `t12-claude`;
- the pane works inside the task's worktree.

When both hold, tsk names the agent again and sends. Otherwise nothing is sent, and the status row says the agent is not in its pane.

tsk trusts the labelled pane: an unnamed agent you start there yourself also gets the message.

A task dispatched with an older tsk has no pane name until tsk next sends it something. If Herdr restarted before that, name the agent once yourself:

```sh
herdr agent rename <pane id> t12-claude
```

### Send back

When you send a review round back, tsk forwards every unsent entry from you and any reviewer to the running builder agent, in order.

- Reviewer replies carry their author prefix, such as `@pi: missing check on empty input`.
- Your entries are sent as written, followed by any failed checks.
- Deleted entries, entries already sent, and the builder's own replies are skipped.

## On another machine

A task that [runs on another machine](/docs/environments/#choose-where-a-task-runs) is dispatched there. That machine is a [paired device](/docs/environments/#pair-a-device) with a **runner**: a `tsk` that connects to Home and launches agents for it. It launches only what you signed. Your board can be in any terminal: only the runner needs Herdr or Rex.

### Set up a runner

Pair the machine first, as a `worker` or more. In these steps it is `devbox`.

1. On Home, make a code for the runner:

   ```sh
   tsk serve pair --name devbox --runner
   ```

2. On `devbox`, run `tsk runner enroll` and type the code.
3. On the machine where you approve launches, print your public key. This is Home, or a device with the `owner` role:

   ```sh
   tsk approve --key
   ```

4. On `devbox`, trust that key:

   ```sh
   tsk runner trust <owner-key>
   ```

5. Send `devbox` a task of each project that its agents may work in. A `worker` knows only the projects of its own tasks. Run `tsk list` on `devbox` once, so that the board knows its name, then on Home:

   ```sh
   tsk edit T12 --env devbox
   ```

6. On `devbox`, run this in the repository of each such project:

   ```sh
   tsk runner project app
   ```

7. On `devbox`, turn the runner on in [`config.toml`](/docs/storage/#runner-settings), and add the agent's profile:

   ```toml
   [runner]
   enabled = true

   [serve]
   allowed_roots = ["~/code"]

   [agent.claude]
   command = ["claude"]
   ```

8. Start it in Herdr or Rex, and leave it running:

   ```sh
   tsk runner start
   ```

`tsk runner status` shows what the machine goes by and what is still missing. To end the runner, run `tsk serve revoke devbox --runner` on Home: the machine stays a device. Every flag: [`tsk runner`](/docs/cli/#runner).

### Approve a launch

An approval is your signature on one thing, for one machine, once. An agent cannot give it.

| Your key is | To launch a task |
| --- | --- |
| On Home | Start it on Home. That signs it. For a task that starts by itself later, run `tsk approve T12` |
| On an `owner` device | Run `tsk approve T12` on that device, then start the task on Home |

The task page's footer says `needs approval` or `approved` after the machine's name. You can sign from the board or from the command line. With [several Homes](/docs/environments/#several-homes), the palette says **approve launch for work**: it signs for the Home that shows.

| | Palette **approve launch** | `tsk approve T12` |
| --- | --- | --- |
| Signs | The selected task, as your board shows it | The task, as it is now |
| Shows what you sign | No: read the task page first | On a device, all of it, with its digest |
| Asks first | No | On a device: `Sign it? [y/N]`, or `--confirm <digest>` |
| The task changed meanwhile | Shows the task as it is now, and signs nothing | Refuses with `task-changed` |
| Pins the commit of the base | No | On Home, when the runner can tell it and the task waits on nothing |

With a pinned commit, a base that moved on refuses the launch with `base-moved`. Approve it again.

- An approval is for the task as it is. Changing what the agent goes by, such as the notes, the base, or the checkout, ends it. So does undoing that change.
- A failed launch uses the approval up. The task then needs another one.
- A ready task whose last [prerequisite](/docs/board/#after) is done starts only when it is approved. Otherwise it waits: `T205 left ready: it runs on devbox and needs your approval, tsk approve T205`. It starts as soon as you approve it.
- `tsk approve T12 --withdraw` takes an approval back, and needs no key.

You sign the machine, the project, the agent's name, the base, and the task's title, notes, steps, artifacts, and prerequisites. Without a terminal, [confirm the digest](/docs/cli/#approve) of what you read.

Your signature does not cover what that machine adds. The profile's command and prompt come from [its own `config.toml`](#after-the-launch), and the agent also reads the instructions in the repository there.

### The runner asks too

Before each launch, message, cleanup, and merge, the runner shows what you signed in its own terminal and waits for `y`. No answer counts as no.

For a machine nobody sits at, set `confirm = false` under [`[runner]`](/docs/storage/#runner-settings). It then acts on your signature alone. Keep the question on where you sit. Whoever controls Home can hide that you withdrew an approval, and only this question stops that launch.

### After the launch

| What | Comes from |
| --- | --- |
| Command, `env`, prompts, [`pull_request`](/docs/storage/#pull-requests), and worktree location | That machine's own `config.toml`. Its [`checkout`](/docs/storage/#checkout) does not count: you approve one commit, so the agent gets a worktree |
| Herdr or Rex | The one the runner runs in, or `tsk runner start --host` |
| Base branch and Git remotes | The repository on that machine |
| The task's title, notes, steps, artifacts, and prerequisites | What you approved, at the end of the prompt |

- The agent's profile must be in `config.toml` on both machines, under the same name. Nothing from Home's profile is sent.
- The agent hands back with `tsk` on its machine, also [while Home is out of reach](/docs/environments/#while-home-is-out-of-reach).
- Replies and send-backs go to that agent when your key is on Home. Otherwise they stay on the task: `started · reply kept on the task, not sent: …`.
- With your key on another device, approve each later step there, then run it on Home:

| Step | Approve | Then on Home |
| --- | --- | --- |
| Relaunch | `tsk approve T12 --again` | `tsk dispatch T12 --again` |
| Merge | `tsk approve T12 --merge --pr 42 --head <commit>` | `tsk clean T12 --merge` |
| Clean up | `tsk approve T12 --clean` | `tsk clean T12` |

- `tsk approve T12 --merge` signs a merge commit and does not read [`[merge]`](/docs/storage/#configuration) on Home. When that says `squash` or `rebase`, add the same `--method`. Otherwise `tsk clean T12 --merge` refuses with `merge-failed` and asks for your signature.
- A merge and the cleanup after it take one approval each. When `--merge` stops after the merge, approve the cleanup and run `tsk clean T12`.
- `--merge` needs `gh` logged in on that machine.
- tsk launches no [reviewer](/docs/task-page/#launch-a-reviewer) for such a task. Start one by hand on that machine, in the task's worktree.
- `--show-prompt` refuses for such a task.

### Which machine

A dispatch goes to the machine the task names, else to where its project is. When the project is only on several other machines and nothing says which one, tsk launches nothing by itself:

- **On the board,** a start asks `run on`, saves your answer on the task, and goes on.
- **From the CLI,** it refuses with `ambiguous-environment` and names the machines.
- **In a marked set,** the task is listed under **not started**: `on several machines (e chooses one)`.

You cannot move a task while its dispatch is live. Clean it up first.

### When the machine is out of reach

| The task | What happens |
| --- | --- |
| Was never dispatched | A start or dispatch refuses with `unreachable`, and the task stays as it was |
| Has a dispatch there that is not cleaned up | A start only sets the status. Your replies stay on the task, and the status row says why they were not sent. It is never relaunched or cleaned up on a guess |

If the connection broke during a launch, the agent may run. Dispatch again: tsk asks that machine first and never starts a second agent.

## Base branch

A dispatch starts from the task's base branch, or from the repository's default branch (`origin/HEAD`) when none is set. It never starts from whatever your board or terminal has checked out.

- A local branch that tracks a remote starts from the remote branch.
- tsk fetches the remote first, unless it fetched it in the last 60 seconds.
- Offline, it starts from the local copy and says so.
- A repository without a remote has no default branch. Set a base there, or the dispatch refuses with `no-default-base`.

Set a base with palette **set base**, the task page's `⎇` footer or **Base** field, or `!b branch` in [quick-add](/docs/capture/). From the CLI, use `tsk add --base` or `tsk edit --base`. With tasks marked, one choice sets the whole set as one undo step.

A base must be an existing branch, not a tag or commit. Starting never asks for one.

The branch picker lists the repository default first, such as **default (main)**, then local and `origin/*` branches. It opens on the branches already on disk and refreshes in place after a background fetch. **default** clears the base.

## Start a marked set

`ctrl+s` on a marked set starts it as usual when no task in it would launch. When any would, one card opens first, titled with the number it launches, such as `Dispatch 2 tasks?`:

| Group | Tasks |
| --- | --- |
| Top | Each task it will launch, with its assignee and base |
| **start only** | Tasks it only starts: unassigned, already dispatched, or assigned desk tasks |
| **not started** | Assigned tasks it cannot launch, with the reason: an unknown agent, or no Git repository |

A launch row reads like `@claude  from default (main)`, with `checking…` while its repository is checked. A line under the rows says what `y` does, for example `▸ y  dispatch T12 · start T205 without launching · T202 not started`. When the checks find nothing to launch, the card is titled `Start 3 tasks?` and `y` only starts.

`y` starts the start-only tasks in one save, then launches each listed task in the background, exactly as a single dispatch:

- The board stays usable, and the status row counts `dispatching 2/3…`.
- Each task saves as its launch lands. One failed launch does not stop the others.
- A status you change meanwhile is kept.
- Quitting and further dispatches are refused until every launch lands.

`Esc` closes the card and keeps the marks. One `ctrl+u` undoes the start-only tasks; launches from a marked set cannot be undone. Relaunching stays one task at a time.

## Relaunch

Starting a dispatched task whose agent is gone opens a card. The agent is gone when its workspace or Rex tab was closed, its pane has no agent, or its worktree was cleaned up. In Rex, it is also gone when its pane was closed and nothing else in its tab runs a program.

```text
@claude is no longer running.

▸ y  relaunch @claude in the same worktree · start T12
  n  start T12 · don't relaunch @claude

worktree  ~/.tsk/worktrees/app/tsk-t12-fix-login-timeout

                                        esc cancel
```

`y` relaunches and starts, `n` only starts, and `Esc` changes nothing. Palette **dispatch again** relaunches the cursor task without asking.

A relaunch keeps the recorded base and names, even if the task's base changed since. In Herdr, it opens a new workspace on the kept worktree when the old one is closed. After a cleanup, it recreates the worktree from the kept branch, or from the original starting commit when the branch was deleted.

After a cleanup, the task and the [`checkout`](/docs/storage/#checkout) setting decide again between a worktree and the project folder. Git takes a branch in one place only. So while the task's branch is still checked out in the project folder, a relaunch into a worktree refuses: switch that folder to another branch first.

In Rex, a relaunch picks where the agent runs from what is left in its tab. Panes in your other tabs never count:

| Tab | Relaunch |
| --- | --- |
| Holds a bare shell in the worktree, as after a Rex restart | Runs the agent in that shell |
| The agent exited and its pane stayed open | Opens a new agent pane in the same tab, then closes the old one. Your other panes stay |
| The agent's pane was closed, and every other pane in the tab holds a bare shell or a finished program | Opens a new agent pane in the same tab. Your other panes stay |
| Closed, or no pane left in it, while its session is open | Opens a new tab in that session |
| Its session is closed | Opens a new tab in the session you relaunch from |
| Something else runs in the agent's pane, or its shell left the worktree | Refuses and launches nothing |
| No pane carries the task's agent name, and another pane in the tab runs a program | Refuses, naming that pane and its program: it may be the agent renamed. Quit it or close that pane to relaunch |

## Decision cards

The relaunch, start-anyway, and marked-set start cards, the [cleanup card](#complete-and-clean-up), and the [archived-project prompt](/docs/board/#done-drawer-and-archive) work the same way:

- Each option is one line: its key, then what it does. The likely or safe option is bold.
- `↑`/`↓` move the `▸` cursor and `Enter` runs it. The cursor starts on the bold option.
- An `Enter` in the first moment after a card opens is ignored, so a double tap cannot run anything.
- Letter keys run their option directly.
- Click an option to select it, double-click to run it. Click the dim way out, such as `esc cancel`, to cancel.

Every card key is listed under [Keys](/docs/keys/#cards).

## Complete and clean up

`ctrl+d` on a task with a live dispatch opens the cleanup card, titled `Done T12`. It says where the branch stands, then offers what to do with the pull request, the branch, and the local checkout. With an open pull request:

```text
PR #42 is still open:

▸ m  merge PR #42 to main · mark done · remove worktree, branch and agent pane
  y  don't merge · mark done · remove worktree and agent pane · keep the branch and the PR open
  n  don't merge · mark done · keep everything

worktree  ~/.tsk/worktrees/app/tsk-t12-fix-login-timeout
branch    tsk/t12-fix-login-timeout

                                                     esc cancel
```

On the card, **agent pane** means the dispatch's Herdr workspace. For a Rex dispatch the card says **agent tab**.

The card opens once tsk has checked the worktree, which runs in the background. Meanwhile the status row says `checking T12's worktree…` and the board stays usable. `Esc` cancels the check. If the task, the cursor, or the marked set changes first, nothing opens and the status row says `cleanup check dropped · ctrl+d again`.

| Where the branch stands | Options |
| --- | --- |
| Open pull request | `m` merges it ([below](#merge-the-pull-request)). `y` keeps the branch and pull request. `n` keeps everything |
| Merged, such as `Merged into main ✓` | `y` removes the worktree, branch, and workspace or tab; `n` keeps everything |
| Not merged, or the merge cannot be confirmed | `y` removes the worktree and workspace or tab, and keeps the branch; `n` keeps everything |
| Uncommitted files in the worktree | Only `n`: commit or discard them first to tidy up |
| In the [project folder](#worktree-or-branch), whatever the branch | `y` closes the workspace or tab and keeps the rest; `n` keeps everything. `m` still merges an open pull request |

Every option marks the task done, and options that do not apply are left out. Without the GitHub CLI (`gh`) logged in, the card never mentions a pull request.

### After you choose

The task is marked done at once. Cleanup runs in the background while the board stays usable. The card shows progress, then the outcome, such as `Done T12 · cleaned · branch kept (not merged)`. `Esc` hides the card, and the status row carries on (`cleaning 1 of 1…`).

- `ctrl+d` refuses while a cleanup runs.
- Quitting waits for a running cleanup, up to 30 seconds.
- A worktree that is already gone is marked cleaned without a card, and its branch is kept. Inside Herdr or Rex, its workspace or tab closes.
- Done tasks, archived tasks, and archived project views complete without a card.

Completion is one save and one undo step, saved before any worktree is touched. `ctrl+u` reverts the status. It cannot un-merge a pull request or restore a removed worktree.

### What cleanup removes

Cleanup closes the dispatch's Herdr workspace or Rex tab and removes its worktree. A dispatch [in the project folder](#worktree-or-branch) only loses its workspace or tab. It never closes your other tabs, or your Rex session unless it is a [dispatch made before tabs](#names) holding only that task's agent.

In Rex, cleanup removes only a worktree Git lists at the recorded path, inside the folder dispatch names for the branch. It deletes the branch only when merged into the recorded base:

- It fetches the base first, so a merge on GitHub counts without a local pull. Right after `m` or `--merge`, it reuses the merge's pull request check and skips the fetch.
- A squash or rebase merge leaves no Git ancestry, so with `gh` logged in, cleanup asks GitHub. It deletes the branch only when the pull request merged into the recorded base and its head is exactly the local branch tip.
- Otherwise it keeps the branch and says why: not merged, fetch failed, base gone, or branch checked out elsewhere.

Cleanup never touches uncommitted changes, the project root, or any path other than the recorded worktree. tsk never deletes remote branches. The task keeps its dispatch record, marked cleaned. From a script, use [`tsk clean`](/docs/cli/#clean).

Removing a worktree also deletes its build output, so it can take minutes. When cleanup stops with one of these, the task keeps its dispatch until a later cleanup succeeds:

| Message | What to do |
| --- | --- |
| uncommitted changes | Commit or discard the changes, then clean again |
| removal timed out | Clean again |
| git is still removing the worktree | Wait until it has finished, then clean again |
| partly removed | Follow the message. Every commit is on the task's branch |

[Windows](#windows-preview) adds two more.

### A marked set

`ctrl+d` on a marked set holding live dispatches opens one card, titled for example `Done 3 tasks`. Each task gets one row saying where it stands:

```text
T12   PR #42 is still open
T202  not merged · no pull request
T205  2 uncommitted files · app.py, README.md
```

Each option line names the tasks it touches. What each key does to each task:

| Key | Open pull request | Merged | Not merged | Uncommitted |
| --- | --- | --- | --- | --- |
| `m` | Merge, done, full tidy | Done, full tidy | Done, tidy | Unchanged |
| `y` | Done, tidy | Done, full tidy | Done, tidy | Unchanged |
| `n` | Done | Done | Done | Done |

A full tidy removes the worktree, branch, and workspace or tab; a tidy keeps the branch. Tasks without a dispatch are marked done under every key. One failure never stops the others, and the status row ends with a count that names the tasks that kept something. `Esc` keeps the marks.

## Merge the pull request

With `gh` installed and logged in, the cleanup card looks up each task's pull request by its branch. When a task with a clean worktree has an open pull request into its recorded base, the card offers `m`. The option is worded after the merge method: `merge`, `squash-merge`, or `rebase-merge PR #42 to main`.

The method comes from [`[merge]` in `config.toml`](/docs/storage/#configuration). The default is a merge commit.

`m` merges with `gh` in the background:

- It merges only when the pull request's head is exactly the local branch tip.
- Branch protection, required checks, and reviews apply as on GitHub.
- tsk then asks GitHub again and goes on only when the pull request shows merged. A merge queue that only accepted it changes nothing: `PR #42 is queued, not merged yet · nothing changed`.
- On success the task is marked done and cleaned as with `y`. The outcome says whether GitHub deleted the remote branch.
- When the merge fails, nothing changes, and the card shows gh's reason.

Quitting waits for a running merge. On a marked set, `m` merges each open pull request in turn, and one failure never stops the others. From a script, use [`tsk status T12 done --merge`](/docs/cli/#status).

## Windows (preview)

Herdr and Rex on Windows are previews, and so is dispatch there.

- A profile's `command` must find an `.exe` or a PowerShell script. A batch file (`.cmd`, `.bat`) is refused, because cmd.exe could run task text as commands. Dispatch refuses it with `agent-config` before it creates anything. When tsk cannot see where the command leads, the workspace opens and its pane refuses instead.
- A PowerShell script works as a shim that hands its arguments to a program, like the `.ps1` files npm installs. A script that reads `$args` itself sees the arguments escaped.
- The [state directory](/docs/storage/#location) must not contain `$`, `` ` ``, `%`, `"`, or `!`. Dispatch refuses one that does.
- If Git's `core.longpaths` is off, each dispatch says so. Turn it on with `git config --global core.longpaths true`.

Cleanup on Windows can also stop with one of these:

| Message | What to do |
| --- | --- |
| files in use | Close what runs in the worktree, then clean again |
| path too long | Turn on `core.longpaths`, then clean again |
