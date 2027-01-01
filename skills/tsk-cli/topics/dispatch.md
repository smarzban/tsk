## Dispatch and cleanup

Only when asked. `tsk dispatch T12 --json` launches the assignee's agent in a worktree, or
on a branch in the project folder when the task or the user's `config.toml` says so (`checkout`).

- `already-dispatched`: an agent has the task, or its launch is still under way. No `dispatch` in
  `tsk list T12 --json` yet means a launch: wait, then read it again. `--again` launches a second
  agent, so only if asked.
- `agent-gone`: the agent ended. `--again` relaunches, only if asked.
- `other-host`, `no-host`, `host-failed`, or `no_launch` in a receipt: tell the user; no retry.
- A task can run on another machine: `tsk edit T12 --env <name>`, or `--clear-env` for where its
  project is. `ambiguous-environment`: ask the user which machine. `active-dispatch`: clean it
  up before moving it. `home-only`: only the board's own machine dispatches and cleans.
- `not-approved`, `approval-stale`, `approval-used`, `base-moved`: the user has to sign it with
  `tsk approve T12`, or `tsk approve work:T12` with several Homes. Never run that yourself.
  Changing what the agent launches with ends an approval.
- `unreachable`: its agent may run, so tell the user; dispatching again later finds it.
  `not-confirmed`: someone at that machine said no. `other-environment`, `runner-off`,
  `not-allowed`, `unknown-project`: the user sets up that machine.
- `host-failed` about the project folder (held by another task, uncommitted changes): tell the user.
  Never stash or switch it yourself.
- After merge: `tsk clean T12`, or `tsk status T12 done --clean`; never your own worktree.
  Merge only when asked: `tsk status T12 done --merge`.
