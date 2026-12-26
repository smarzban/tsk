---
title: Environments
description: "Link a laptop and your servers to one tsk board over ssh: share projects, run agents on any machine, and keep working while the board is out of reach."
head:
  - tag: title
    content: "tsk environments: one board for several machines"
  - tag: meta
    attrs:
      property: og:title
      content: "tsk environments: one board for several machines"
---

Link your other machines to one board, so you and your agents share the same tasks on all of them. This page is for anyone who works on more than one computer.

An **environment** is another machine with its own tsk, linked to your board over ssh. The board's tasks live on one machine, the **master**. On a linked machine, `tsk` works on the master's board. A machine that shows the board keeps a copy on its own disk, to read while the master is away.

## Pick a setup

| Your board is on | Keep running on it | Good for |
| --- | --- | --- |
| A laptop | [`tsk env bridge`](#keep-the-links-open) | Agents on servers, with the board where you are |
| A machine that is always on | [`tsk env hub`](#keep-the-links-open) | Agents that need the board day and night |

The master opens every link, so a linked machine never has to reach it. To see an always-on machine's board from a laptop that is not linked, use [`[master]`](#from-any-machine-over-ssh).

## Link a machine

You need:

- tsk on both machines, at the same version.
- An ssh login from the master that asks for nothing: a key, and a host you connected to before.
- To run agents there: Herdr or Rex on that machine, and the agent's profile in `config.toml` on both.

Then:

1. On the other machine, list the folders your board may work in, in [`config.toml`](/docs/storage/#environments):

   ```toml
   [serve]
   allowed_roots = ["~/code"]
   ```

2. On the master, link it under a name you choose:

   ```sh
   tsk env link devbox --ssh sam@devbox
   ```

   ```text
   linked devbox (devbox-664a1c4a), tsk <version>
   same repository (github.com/me/app): tsk project link /Users/sam/code/app --env devbox --path /home/sam/code/app
   ```

3. Run each `tsk project link` line it prints for a repository that is on both machines.
4. If that machine has tasks of its own, copy them over with `tsk env import devbox`. The copies get new numbers, and the originals stay where they are.
5. [Keep the links open](#keep-the-links-open).

`tsk env list` shows every environment without connecting. `tsk env inspect devbox` asks the machine for its version, hosts, and projects. Every action: [`tsk env`](/docs/cli/#env).

### Unlink

`tsk env unlink devbox` takes in the changes that wait there, then forgets the machine. Its tasks stay on the board and belong to it again once you link it again. A worktree that is not cleaned up refuses with `live-dispatch`.

If the machine is out of reach, or its changes cannot be brought in, tsk still unlinks it and prints a warning. Two things then stay in the [state directory](/docs/storage/) there:

- **`primary.json`:** `tsk` on that machine keeps looking for the board. Delete the file to use the machine alone, or link it again.
- **`outbox.jsonl`:** the changes that waited. The board does not take them any more, and linking again drops them. Before that, compare them with the board, and repeat on the master only the ones it is missing. The file can still hold a change the board took, until a fresh copy arrives.

To lose nothing, run `tsk env sync devbox` before you unlink, and unlink once it succeeds.

## Projects on several machines

| The project is | Tell the board with | Its tasks run on |
| --- | --- | --- |
| On the master and on `devbox` | `tsk project link app --env devbox --path /home/sam/code/app` | The master, unless a task says otherwise |
| Only on `devbox` | `tsk project add Tools --env devbox --path /home/sam/code/tools` | `devbox` |

- A shared project is one project on the board, with one list of tasks.
- The path is the one on that machine. tsk takes it as you type it.

## Choose where a task runs

| Where | How |
| --- | --- |
| Board | `e`, or **set environment** in the [palette](/docs/board/#palette) |
| Quick-add | [`!e devbox`](/docs/capture/#title-tokens) |
| Task page | [**runs on**](/docs/task-page/#what-the-page-shows) in the footer |
| CLI | `tsk add -t "Fix login timeout" --env devbox`, `tsk edit T12 --env devbox`, `tsk edit T12 --clear-env` |

A task with a dispatch that is not cleaned up stays where its agent is. Clean it up before you move it.

Starting the task launches its agent on that machine: [dispatch on another machine](/docs/dispatch/#on-another-machine).

## Work on a linked machine

While the link is open, these commands run on the board and print the same receipts:

| Command | On a linked machine |
| --- | --- |
| `tsk list` | Every filter |
| `tsk status` | `blocked` and `review`, one task at a time |
| `tsk steps` | `check`, `uncheck`, and `toggle` |
| `tsk checks` | `set` |
| `tsk artifacts` | `add` |
| `tsk reply` | Without `--send` |

- Any other board command refuses with `relay-refused` and changes nothing. Starting, finishing, dispatching, cleaning up, adding, and editing belong to the board.
- Commands also refuse with `relay-refused` on a ready task that waits to launch an agent automatically on another machine.
- Commands that need no board, such as `tsk guide` and `tsk help`, run on the machine itself.
- A change carries the agent's name, or the machine's name when no agent made it. It never carries yours.
- Tasks the machine had before the link stay in its own task file. You see them there again after you [unlink](#unlink) it.

## While the board is out of reach

When the laptop sleeps or the network drops, agents keep working from a copy of the board on their own machine. `tsk env link` does not send one. These do:

- `tsk env hub` or `tsk env bridge`, on every change while it runs
- `tsk env sync`, once each time you run it

Without a copy, every board command there refuses, and `tsk status T12 review` says `primary-unreachable`. With one:

- **Reading:** `tsk list` shows the last copy, says how old it is, and includes the changes that wait. The copy holds the tasks that run on this machine and the ones they wait on.
- **Handing back:** the changes in the table above are checked against the copy and kept. With `--json` the receipt says `"queued":true`.
- **Anything else:** refuses with `primary-unreachable` or `relay-refused`, and nothing is kept.

The board takes the changes that wait in order, each one once, when the link is back. To bring them in without a hub or bridge, run `tsk env sync` on the master:

```text
devbox: 1 change applied
```

If someone changed the task's status meanwhile, theirs stays. The hand-back is kept in the task's [paper trail](/docs/task-page/#paper-trail). `tsk env sync` names every change the board did not take.

## Open the board on another machine

### On a linked machine

Run `tsk` there while the master runs a hub or bridge. The board and [quick capture](/docs/capture/) open live: every machine sees each change.

### From any machine, over ssh

Name the machine that has the board in `config.toml`, then run `tsk`:

```toml
[master]
ssh = "sam@studio"
```

`[master]` is for the board and quick capture. Commands such as `tsk list` still use this machine's own tasks. To run commands for that board, link this machine instead.

### What it leaves out

You can add, edit, assign, block, review, and finish tasks. These happen only on the master:

- launching, relaunching, or cleaning up an agent, launching a [reviewer](/docs/task-page/#launch-a-reviewer), and merging
- sending a reply to an agent: the reply is saved, and the status row says its agent is not told
- choosing a task's environment or base
- opening an artifact that is a file on the master

A task that waits on others and has an agent stays ready when you finish them here. Start it on the master.

A linked machine's board also refuses to set up or edit a ready task whose agent would start by itself on another machine. That is a task that waits on others, has an agent, and was never dispatched. Do it on the master. A board opened with `[master]` has no such limit.

### While the master is away

The board shows its last copy and takes no change: `read-only · master studio offline`. Your drafts stay open, and the board goes live again by itself. Open it on a linked machine meanwhile, and it holds only the tasks that run there and the ones they wait on.

## Keep the links open

```sh
tsk env bridge   # a board on a laptop
tsk env hub      # a board on a machine that is always on
```

Both do the same: they hold a link to every environment until you stop them with `ctrl+c`. A link that ends opens again by itself, and machines you link or unlink meanwhile come and go.

- Run one per board, in a spare pane or as a service. A second one refuses with `already-running`.
- With one running, the board shows [which machines are connected](/docs/board/#environments).
- Dispatch, replies, and cleanup work without it: the board connects when it needs to. For the agent to hand back, that machine needs a [copy of the task](#while-the-board-is-out-of-reach): run `tsk env sync` after the dispatch.

## When a link fails

| You see | Do |
| --- | --- |
| `unreachable` | Run the same `ssh` yourself: it must log in without asking. If tsk is not on the `PATH` ssh gets there, link again with `--tsk <path>` |
| `protocol-mismatch`, or `different versions of tsk` | Update the older tsk |
| `machine-mismatch` | Another machine answers at that address. Unlink the name first, or pick another |
| `already-linked` | The machine has another name on this board. Unlink that one first |
| `unlink it there first` | The machine belongs to another board. Unlink it on that board's machine |
| `primary-unreachable` on the linked machine | Start `tsk env hub` or `tsk env bridge` on the master |
| `not-allowed` | Add the project's folder to `allowed_roots` on that machine |
