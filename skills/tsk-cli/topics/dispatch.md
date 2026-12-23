## Dispatch and cleanup

Only when asked. `tsk dispatch T12 --json` launches the assignee's agent in a worktree.

- `already-dispatched`: an agent has the task, or its launch is still under way. No `dispatch` in
  `tsk list T12 --json` yet means a launch: wait, then read it again. `--again` launches a second
  agent, so only if asked.
- `agent-gone`: the agent ended. `--again` relaunches, only if asked.
- `other-host`, `no-host`, `host-failed`, or `no_launch` in a receipt: tell the user; no retry.
- After merge: `tsk clean T12`, or `tsk status T12 done --clean`; never your own worktree.
  Merge only when asked: `tsk status T12 done --merge`.
