---
title: Environments
description: "Pair a laptop and your servers with one tsk board over your tailnet or ssh: share projects, keep working offline, and run agents on any machine."
head:
  - tag: title
    content: "tsk environments: one board for several machines"
  - tag: meta
    attrs:
      property: og:title
      content: "tsk environments: one board for several machines"
---

Pair your other machines with one board, so you and your agents share the same tasks on all of them. This page is for anyone who works on more than one computer.

The machine that has the board is its **Home**. A machine paired with it is a **device**. On a device, `tsk` works on Home's board, both the board itself and the commands. An **environment** is any machine that tasks can run on: Home, or a device that is not read-only.

## Pick a Home

| Home | Good for |
| --- | --- |
| A machine that is always on | Agents and devices that need the board day and night |
| Your laptop | One person. Devices work from a [copy](#while-home-is-out-of-reach) while it sleeps |

Two rules keep your board and your approvals yours:

- **Keep agents away from Home's files.** An agent that runs as your user on Home can read and change the whole board. Run agents on another machine, or as another user of the operating system, and pair that one as a `worker`.
- **Keep your key where no agent runs.** Agents on a device launch only with [your signature](/docs/dispatch/#approve-a-launch). Any program that runs as your user can read the key that makes it.

## Pair a device

You need tsk on both machines, at versions that fit together. For the tailnet way you also need [Tailscale](https://tailscale.com) on both, with HTTPS certificates turned on. For the other way, use [ssh](#over-ssh).

Those certificates are public. The machine's tailnet name, such as `studio.example.ts.net`, then stands in certificate logs that anyone can search. If that matters, give the machine a neutral name first, or use ssh.

1. On Home, offer the board to your devices. Leave this running, in a spare pane or as a service:

   ```sh
   tsk serve --tailscale-serve
   ```

   ```text
   serving https://studio.example.ts.net:18443
   ```

2. In another terminal on Home, make a code for the device, and choose its [role](#roles):

   ```sh
   tsk serve pair --name laptop --role owner
   ```

3. On the device, join with the address from step 1. `tsk join` asks for the code:

   ```sh
   tsk join https://studio.example.ts.net:18443
   ```

4. Run `tsk` there. It opens Home's board.

- A code works once, for 10 minutes, and stops after five wrong tries.
- The code is never an argument, where others on the machine could read it. A script pipes it in instead.
- Being on your tailnet lets nobody in. Only a paired device gets an answer.
- `tsk serve` leaves your other Tailscale routes alone, and takes its own away when it stops. It refuses to run while Tailscale Funnel is on.
- Run `tsk join` before opening `tsk` on the device. Even a board with only starter tasks makes `tsk join` refuse with `has-a-board`. [Move that board aside first](#a-machine-that-has-tasks).

Every flag: [`tsk serve`](/docs/cli/#serve) and [`tsk join`](/docs/cli/#join).

### Roles

You choose a device's role when you make its code. Each role may make every change the one before it may; a `worker` sees only its own tasks and the ones they wait on.

| Role | Sees | May |
| --- | --- | --- |
| `read-only` | The board | Change nothing |
| `worker` | Tasks that run on it, and the ones those wait on | Block its tasks or put them up for review, tick steps, mark checks, reply, and attach `https://` links |
| `editor` | The board | Add, edit, start, finish, and archive tasks, change steps, and add projects |
| `owner` | The board, with notices | Delete, undo, change or delete replies, title and archive projects, and approve what agents on other machines do |

- Give a machine that only runs agents the `worker` role, and your own laptop `owner`.
- A worker changes nothing on a task that is done.
- An editor cannot change what you wrote in a block or review, nor what you answered there. That refuses with `owners-words`.
- An editor cannot set up a ready task whose agent starts by itself on another machine. That refuses with `armed-task`.
- Anything else a device may not do refuses with `role-refused`. [Every code](/docs/cli/#codes-on-a-device).
- Changes carry the name of the device, or of the device and the agent, such as `laptop/claude`. Only an `owner` device writes as you.

To change a role, [revoke](#remove-a-device) the device and pair it again.

### Over ssh

A device can also reach Home over your own ssh login. Home then needs no `tsk serve` running and no Tailscale:

```sh
tsk join --ssh sam@studio
```

- The login must ask for nothing: use a key, and a host you connected to before.
- If ssh does not find `tsk` there, name it: `--tsk '~/.local/bin/tsk'`. The quotes keep your own shell from turning `~` into your home directory on this machine.
- The code and the role work the same way. `tsk` on Home answers only a paired device.

**Do not give a machine that runs agents an open ssh login to Home.** An agent there can use the same login to read `tsk.json` itself, past the `worker` role. Pair such a machine over Tailscale, or let its key run one command only. That is a line in `~/.ssh/authorized_keys` on Home:

```text
restrict,command="tsk serve --stdio" ssh-ed25519 AAAA… devbox
```

Write the full path of `tsk` there when the login does not find it.

### More than one way

Run `tsk join` again with another address, or with `--ssh`, to add a way to the same Home. It asks for no code. tsk tries the addresses in order, then ssh, so a dead address costs seconds at most.

### Several Homes

One machine can be a device of more than one Home, such as your own board and the one at work. Each Home has a name on this machine, and its own copy, waiting changes, and [approval key](/docs/dispatch/#approve-a-launch). Nothing of one Home reaches another.

1. Name the Home you have. Without this step, `tsk join` names it after its machine:

   ```sh
   tsk home name personal
   ```

2. Pair with the other one, with a code from there:

   ```sh
   tsk join https://office.example.ts.net:18443 --home work
   ```

3. Work as before. In a repository that one of them has, a command goes to that Home. Elsewhere, name it:

   ```sh
   tsk list work:T12
   tsk add -t "Buy milk" --home personal
   ```

4. Choose the Home for commands outside of repositories, if you want one:

   ```sh
   tsk home default personal
   ```

- A repository that no Home has goes to none of them, also not to the default. Add its first task with `--home work`, and `work` has it from then on.
- When tsk cannot tell, it refuses and changes nothing. [Which Home](/docs/cli/#which-home) has the order, and every code.
- A Home never hears of a repository that is another one's. `tsk add --home personal` in a repository of `work` adds to the personal desk.
- `tsk list --all-homes` lists them all, and `tsk sync --all-homes` sends what waits for each.
- [Quick capture](/docs/capture/#in-the-terminal) goes by the same order, and asks when it cannot tell.
- `tsk` opens the board of every Home in one window: in a repository of one Home its board, elsewhere the list of [all Homes](/docs/board/#all-homes). `shift+H` [switches between them](/docs/board/#switch-home).
- The board tells a Home of the directory you open it in only when that Home has it. In a repository that no Home has, open it with `--home work` to add the first task to `work`.
- An approval is for one Home: `tsk approve work:T12`.
- `TSK_HOME=work` holds for every command it is set for, and the board then opens for `work` alone. Naming another Home, or `--all-homes`, then refuses with `home-pinned`. A name that is not here refuses with `unknown-home`, also on a machine with a board of its own.
- `tsk join` goes by `TSK_HOME` too, for a Home that is here already. Only `--home` pairs a new one.
- `tsk join --home work --replace` with another Home starts afresh: it gets no copy and no approval key of the one before. It refuses while changes wait.
- Settings in `config.toml` belong to the machine, and hold for the boards of all its Homes.
- A machine that [runs agents](/docs/dispatch/#set-up-a-runner) keeps one Home without a name.
- `tsk home forget work` removes a Home from this machine. It refuses while changes wait. Then [remove the device](#remove-a-device) on that Home.
- When only `personal` remains, commands still work outside Git and in checkouts it knows. In a new checkout, [name the Home](/docs/cli/#which-home) with `--home personal`, even if the Git `origin` matches.

Every action: [`tsk home`](/docs/cli/#home).

### Remove a device

On Home, `tsk serve devices` lists the devices. This ends one:

```sh
tsk serve revoke laptop
```

- Home stops answering the device at once, open boards included.
- The device closes its own copy of the board the next time it reaches Home and is told `revoked`. With [several Homes](#several-homes), an open board closes then too. While it stays offline before that, the copy can still be read.
- Once told, it refuses with `revoked`, also while Home is out of reach. Pair it again with `tsk join <address> --replace` and a new code.
- Its tasks stay on the board. Tasks that ran there keep saying so.
- After [`tsk restore`](/docs/storage/#restore) on Home, every device refuses with `board-restored`. Revoke and pair each one again.

### A machine that has tasks

Opening `tsk` once creates a local board, even if you keep only the starter tasks. `tsk join` refuses with `has-a-board` until you move that board aside.

1. Quit any open board there.
2. Move `tsk.json`, and `tsk.json.1` when it is there, out of its [state directory](/docs/storage/#location) into a private directory outside any repository:

   ```sh
   mkdir -m 700 ~/tsk-before && mv ~/.tsk/tsk.json ~/tsk-before/ && if [ -e ~/.tsk/tsk.json.1 ]; then mv ~/.tsk/tsk.json.1 ~/tsk-before/; fi
   ```

   These files are the complete backup: every task that is not in the [trash](/docs/storage/#deleted-tasks), with its notes, steps, and history.

3. [Join](#pair-a-device).
4. Read the old board, and add the tasks you still want:

   ```sh
   tsk list --all --state-dir ~/tsk-before
   tsk list T12 T202 --json --state-dir ~/tsk-before
   ```

`--all` is a summary of the active tasks. `--done` and `--archived` show the others, and a task number shows one in full. If you save such output to a file, keep it in the private directory and delete it when you are done.

## Projects on several machines

A project is one project on the board, wherever its clones are. In a repository on a device, tsk looks for the project it belongs to:

| tsk finds | Your task goes to |
| --- | --- |
| A project that has this directory | That project |
| One project with the same `origin` remote | That project. tsk notes the directory as its place on this machine |
| Neither | A new project, named after the folder. When a project has that title, it is `api-2`, then `api-3` |

- A worktree counts as its main checkout, wherever it is.
- When several projects have the same `origin`, the command refuses with `ambiguous-project`.

Say it yourself when tsk cannot know. Run these in the repository, or give its path:

```sh
tsk project link app      # this directory is the project app
tsk project add Tools     # make a new project of it
```

`add` refuses with `checkout-taken` when the directory has a project already. On a device it also refuses a clone of a project the board has. More: [`tsk project`](/docs/cli/#on-this-machine).

## Work on a device

The commands and the board work as they do on Home. Every machine sees each change as it lands. These belong to Home and refuse with `home-only`:

| Command | Why |
| --- | --- |
| `tsk dispatch`, `tsk clean` | Home starts agents and cleans up after them |
| `tsk focus` | It goes to an agent on Home |
| `--again`, `--clean`, `--merge`, and `--send` on `tsk status`, and `--send` on `tsk reply` | They reach an agent or a pull request |
| `tsk backup`, `tsk restore`, `tsk trash`, `tsk list --deleted` | They work on Home's own files |

On the board:

- Starting a task that would launch an agent refuses and says why. `tsk status T12 started` sets the status, launches nothing, and prints `no launch: …`.
- A reply or a send-back is saved, and the status row says its agent is not told. Send it from Home.
- `ctrl+d` marks a task done without the cleanup card.
- `ctrl+g` goes to no agent. Use it on Home.
- A file artifact opens only on the machine it is on.
- A [base branch](/docs/dispatch/#base-branch) you type is checked by the [runner](/docs/dispatch/#on-another-machine) of the task's machine. When none is connected, it is checked at the launch.

An open board stays with the Home it was opened on. After `tsk join --replace`, open it again.

## While Home is out of reach

When Home sleeps or the network drops, a device keeps working on the last board it saw. Commands say how old that is:

```text
added L-a3f2 Fix login timeout
tsk: Home studio cannot be reached; this is the board from 2h ago, 1 change to be sent
```

- You can add and edit tasks, set a status, tick steps, mark checks, reply, attach, and archive. The changes wait on the device and go to Home by themselves with the next command or open board.
- A new task has a name such as `L-a3f2` until Home numbers it. Every command takes that name, also afterwards.
- A task that waits on one shows `after L-a3f2 (pending)`.
- A device keeps only what its role may see. A `worker` keeps its own tasks and the ones they wait on.
- The status row of an open board says `Home studio offline · 1 change to send`. The board goes live again by itself.

These need Home and refuse with `home-unreachable`: an undo, a delete, changing or adding a project, hiding a name from the assignee picker, an approval, and `tsk watch`.

### Settle a conflict

Home puts changes to different fields of a task together. When you and someone else changed the same field, nothing is written over: the change stops, and the ones behind it wait.

1. See what waits: `tsk sync`, or palette **settle sync conflict…** on the board.

   ```text
   1 change for studio:
   #5 conflict: T12 was changed on both sides: title
     T12 Fix the login timeout
       title
         mine: Fix the login timeout
         Home: Fix login on slow networks
     settle it: tsk sync resolve 5 --keep-mine or --keep-home
   ```

2. Keep one of the two:

   | Choice | Command | On the board |
   | --- | --- | --- |
   | Make your change on what Home has now | `tsk sync resolve 5 --keep-mine` | `m` |
   | Drop your change, and print its text once more | `tsk sync resolve 5 --keep-home` | `h` |
   | Decide later | Do nothing | `c` or `Esc` |

- Assignee, base, project, and environment count as one field, so an agent never starts with half of each.
- A task that was deleted at Home stays deleted. Copy what you need, then drop the change with `--drop`.
- Changes from before a machine was paired again are never sent. `tsk sync status` still shows them.

Codes and JSON: [`tsk sync`](/docs/cli/#sync).

## Choose where a task runs

| Where | How |
| --- | --- |
| Board | `e`, or **set environment** in the [palette](/docs/board/#palette) |
| Quick-add | [`!e devbox`](/docs/capture/#title-tokens) |
| Task page | [**runs on**](/docs/task-page/#what-the-page-shows) in the footer |
| CLI | `tsk add -t "Fix login timeout" --env devbox`, `tsk edit T12 --env devbox`, `tsk edit T12 --clear-env` |

- Without a choice, a task runs where its project is. A project on Home and on `devbox` runs on Home.
- The board knows a new device by name once it has joined. A `read-only` device runs nothing, so it has no name to choose.
- A task with a dispatch that is not cleaned up stays where its agent is. Clean it up before you move it.

Starting the task launches its agent on that machine, once you set up a runner there and approve the launch: [on another machine](/docs/dispatch/#on-another-machine).

## When a machine does not answer

| You see | Do |
| --- | --- |
| `tailscale-failed` | Check `tailscale status` on Home, and that HTTPS certificates are on for your tailnet |
| `funnel-on` | Turn Tailscale Funnel off on Home. It opens the machine to the internet |
| `port-in-use` | Choose another port: `tsk serve --tailscale-serve --https-port 18444` |
| `no-pairing`, `wrong-code` | Make a new code with `tsk serve pair` |
| `unreachable` | Check that `tsk serve` runs on Home. Over ssh, run the same `ssh` yourself: it must log in without asking |
| `not-secure`, `redirected` | Something else answers at that address. tsk sends it nothing |
| `wrong-home` | Another Home answers there. `--home <name>` pairs it [beside the first](#several-homes), and `--replace` leaves the first one for it |
| `home-required`, `unknown-home`, `ambiguous-home` | Name the [Home](/docs/cli/#which-home) with `--home <name>` |
| `revoked`, `board-restored` | Pair the device again with `--replace` |
| `protocol-mismatch` | Update the older tsk |
