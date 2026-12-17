import { TaskSteps } from "./task-steps.js";
import { wrapText } from "./board-wrap.js";
import { parseCapture } from "./capture.js";

(() => {
  const root = document.getElementById("tsk-demo");
  const frame = document.getElementById("board-demo");
  if (!root || !frame) return;

  const WIDE_SPLIT_MIN_COLUMNS = 110;

  const GLYPH = {
    open: "◌",
    ready: "○",
    started: "●",
    blocked: "■",
    review: "▲",
    done: "✓",
  };
  // A block or review waiting on someone else paints `□` / `△`; one on a task that is done or
  // gone waits on you again. A started task with a live dispatch paints `◉`.
  const taskGlyph = (task) => {
    const elsewhere = blockWait(task)?.kind === "elsewhere";
    if (task.status === "blocked" && elsewhere) return "□";
    if (task.status === "review" && elsewhere && isReview(task.block))
      return "△";
    if (task.status === "started" && task.dispatch && !task.dispatch.cleaned)
      return "◉";
    return GLYPH[task.status] || "○";
  };

  const TABS = [
    ["desk", "desk"],
    ["project", "selected project"],
    ["projects", "projects"],
  ];
  // Optional fixture data is supplied only by the local parity harness.
  const fixture = JSON.parse(
    document.getElementById("tsk-demo-fixture")?.textContent || "null",
  );
  const clock = () => fixture?.now ?? Date.now();
  const launchProject = () => fixture?.selectedProject || "launchpad";
  const isProjectsThreadView = () =>
    state.tab === "projects" && state.projectView !== null;
  const NOW = clock();
  const MIN = 60 * 1000;
  const HOUR = 60 * MIN;
  const DAY = 24 * HOUR;

  const seed = () => {
    let n = 12;
    const task = (partial) => ({
      id: `t${n}`,
      number: n++,
      notes: "",
      steps: [],
      thread: null,
      project: null,
      archived: false,
      createdAt: NOW - 3 * MIN,
      updatedAt: NOW - 3 * MIN,
      ...partial,
    });
    return [
      task({
        title: "Rotate refresh tokens on every use",
        status: "started",
        project: "launchpad",
        thread: "auth",
        assignee: "claude",
        dispatch: {
          worktree: "~/.tsk/worktrees/launchpad/tsk-t12-rotate-refresh-tokens",
          branch: "tsk/t12-rotate-refresh-tokens",
          base: "origin/main",
          baseCommit: "4f9c2e1",
          at: NOW - 2 * MIN,
        },
        notes:
          "Store a hash of each refresh token and revoke its token family if an old token is reused.",
        steps: [
          {
            id: "sample-0-0",
            text: "Add token-family storage",
            done: true,
          },
          {
            id: "sample-0-1",
            text: "Rotate tokens in the refresh endpoint",
            done: false,
          },
          {
            id: "sample-0-2",
            text: "Test replay and expiry",
            done: false,
          },
        ],
      }),
      task({
        title: "Make webhook delivery idempotent",
        status: "ready",
        project: "launchpad",
        thread: "api",
        notes:
          "Retries can deliver the same event twice. Deduplicate by event ID before applying side effects.",
        steps: [
          {
            id: "sample-1-0",
            text: "Reproduce duplicate delivery",
            done: false,
          },
          {
            id: "sample-1-1",
            text: "Persist processed event IDs",
            done: false,
          },
          {
            id: "sample-1-2",
            text: "Test concurrent retries",
            done: false,
          },
        ],
      }),
      task({
        title: "Investigate slow integration tests",
        status: "open",
        project: null,
        thread: null,
        notes:
          "The API suite takes twelve minutes in CI. Measure where the time goes before changing the runner.",
        steps: [
          {
            id: "sample-2-0",
            text: "Capture per-test timings",
            done: false,
          },
          {
            id: "sample-2-1",
            text: "Find repeated database setup",
            done: false,
          },
          {
            id: "sample-2-2",
            text: "Compare the next CI run",
            done: false,
          },
        ],
      }),
      task({
        title: "Unblock OIDC login in staging",
        status: "blocked",
        project: "launchpad",
        thread: "auth",
        block: {
          why: "Which staging client should the callback use?",
          needs: "The client id from the identity provider",
          options: ["Shared staging client", "New client per environment"],
          by: "claude",
          answered: false,
        },
        notes:
          "Waiting for the identity provider's staging client registration. The callback handler is ready.",
        steps: [
          {
            id: "sample-3-0",
            text: "Verify the redirect URI",
            done: true,
          },
          {
            id: "sample-3-1",
            text: "Register the staging client",
            done: false,
          },
          {
            id: "sample-3-2",
            text: "Run the end-to-end login test",
            done: false,
          },
        ],
      }),
      task({
        title: "Review API key scope checks",
        status: "review",
        project: "launchpad",
        thread: "auth",
        notes:
          "The middleware now checks scopes before routing. Review the denial paths and ensure logs never include credentials.",
        steps: [
          {
            id: "sample-4-0",
            text: "Add scope middleware",
            done: true,
          },
          {
            id: "sample-4-1",
            text: "Test missing and insufficient scopes",
            done: false,
          },
          {
            id: "sample-4-2",
            text: "Review the audit log fields",
            done: false,
          },
        ],
      }),
      task({
        title: "Generate the TypeScript API client",
        status: "blocked",
        project: "website",
        thread: "api",
        block: {
          why: "Needs the final pagination schema",
          needs: "The schema @pi is writing for the events endpoint",
          on: "agent:pi",
          by: "claude",
          at: NOW - 2 * MIN,
        },
        notes:
          "Waiting for the pagination schema to be finalized before generating the client used by the console.",
        steps: [
          {
            id: "sample-5-0",
            text: "Validate the OpenAPI schema",
            done: true,
          },
          {
            id: "sample-5-1",
            text: "Generate typed request methods",
            done: false,
          },
          {
            id: "sample-5-2",
            text: "Run the client against staging",
            done: false,
          },
        ],
      }),
      task({
        title: "Review error states in the API console",
        status: "review",
        project: "website",
        thread: "api",
        block: {
          kind: "review",
          done: "The console keeps the request body on 401 and 429",
          checks: [
            { text: "A 429 shows when to retry" },
            { text: "An expired session keeps the draft" },
          ],
          round: 1,
          by: "claude",
          at: NOW - 2 * MIN,
        },
        notes:
          "Check how the console handles expired sessions, rate limits, and server errors without losing request input.",
        steps: [
          {
            id: "sample-6-0",
            text: "Handle 401 and 429 responses",
            done: true,
          },
          {
            id: "sample-6-1",
            text: "Preserve the request body on failure",
            done: false,
          },
          {
            id: "sample-6-2",
            text: "Check retry and loading states",
            done: false,
          },
        ],
      }),
      task({
        title: "Add cursor pagination to the events endpoint",
        status: "open",
        project: "launchpad",
        thread: "api",
        notes:
          "Use a stable cursor for events with matching timestamps. Keep the response contract backwards compatible.",
        steps: [
          {
            id: "sample-7-0",
            text: "Add the cursor query",
            done: false,
          },
          {
            id: "sample-7-1",
            text: "Cover equal-timestamp boundaries",
            done: false,
          },
          {
            id: "sample-7-2",
            text: "Document next-page tokens",
            done: false,
          },
        ],
      }),
      task({
        title: "Add a health check for the worker pool",
        status: "done",
        project: "launchpad",
        thread: "reliability",
        notes:
          "Readiness now fails when workers stop consuming jobs; liveness stays independent.",
        steps: [
          {
            id: "sample-8-0",
            text: "Expose readiness and liveness",
            done: true,
          },
          {
            id: "sample-8-1",
            text: "Test a stalled worker",
            done: true,
          },
        ],
      }),
      task({
        title: "Fix the console build cache",
        status: "done",
        project: "website",
        thread: "tooling",
        notes:
          "Cache dependencies by lockfile and runtime version so CI does not reuse incompatible artifacts.",
        steps: [
          {
            id: "sample-9-0",
            text: "Update the cache key",
            done: true,
          },
          {
            id: "sample-9-1",
            text: "Verify a clean CI build",
            done: true,
          },
        ],
      }),
      task({
        title: "Prototype a GraphQL gateway",
        status: "ready",
        project: "launchpad",
        thread: "api",
        notes:
          "Keep the prototype for reference while the REST API stabilizes.",
        steps: [
          {
            id: "sample-10-0",
            text: "Map the existing endpoints",
            done: false,
          },
          {
            id: "sample-10-1",
            text: "Measure query overhead",
            done: false,
          },
        ],
        archived: true,
      }),
      task({
        title: "Plan the support handoff",
        status: "ready",
        thread: "triage",
        after: [25],
        notes:
          "Pick the owner, escalation path, and first response expectations before the pilot opens.",
      }),
      task({
        title: "Clean up stale local branches",
        status: "ready",
        notes:
          "Keep only the branches needed for the release train and document anything retained.",
      }),
      task({
        title: "Sort feedback from the pilot",
        status: "open",
        thread: "triage",
        notes:
          "Group feedback by workflow before deciding which issues to pick next.",
      }),
      task({
        title: "Record the retry runbook",
        status: "open",
        notes:
          "Capture the safe retry steps while the incident details are still fresh.",
      }),
      task({
        title: "Add audit events for admin changes",
        status: "ready",
        project: "launchpad",
        thread: "ops",
        notes: "Record actor, target, and result for each privileged change.",
      }),
      task({
        title: "Trace worker queue saturation",
        status: "open",
        project: "launchpad",
        thread: "ops",
        notes:
          "Measure queue depth and worker lag before choosing a scaling threshold.",
      }),
      task({
        title: "Document regional failover checks",
        status: "open",
        project: "launchpad",
        thread: "ops",
        notes:
          "Write the operator checks that confirm a region can take traffic safely.",
      }),
    ];
  };

  // Group, sort and fold are session-only and kept per surface (desk · project · thread
  // View), as the TUI keeps one layout per slot. A fresh board is ungrouped.
  const freshLayout = () => ({
    group: "none",
    sort: "recent",
    folded: new Set(),
  });

  const freshTasks = () => (fixture ? structuredClone(fixture.tasks) : seed());
  // New tasks take the number after the highest on the board, as the store does.
  const nextNumberFor = (tasks) =>
    Math.max(0, ...tasks.map((task) => task.number || 0)) + 1;

  const state = {
    tasks: freshTasks(),
    tab: "desk",
    // The focused scope is transient, while this is the project selected by tab 2.
    selectedProject: launchProject(),
    focusProject: null,
    searchQuery: "",
    searchPinned: false,
    threadFilter: null,
    // The project board's assignee choice: null all, "" unassigned, or a name.
    assigneeFilter: null,
    // The Filter / View picker's open tab: "threads" or "assignees".
    filterTab: "threads",
    // null Overview, a thread name, or "@name" for an assignee view.
    // Desk filter: thread null (all) · "" (without) · name; project null · "desk" · name;
    // assignee null (all) · "" (unassigned) · name.
    deskFilter: { thread: null, project: null, assignee: null },
    deskFilterTab: "threads",
    layouts: {
      desk: freshLayout(),
      project: freshLayout(),
      thread: freshLayout(),
      assignee: freshLayout(),
    },
    // Which board the open group / sort picker edits: the outer board or the preview seat.
    layoutOwner: "outer",
    projectView: null,
    filterI: 0,
    // The first painted row takes the cursor (`ensureSelection`).
    selectedId: null,
    markMode: false,
    markedIds: new Set(),
    pendingDelete: null,
    pendingDeleteBulk: false,
    message: "",
    peekId: null,
    flashId: null,
    copyNotice: "",
    drawer: false,
    messagesHidden: false,
    archivedOpen: false,
    inboxOpen: true,
    overlay: null,
    draft: "",
    paletteQ: "",
    paletteI: 0,
    helpQ: "",
    pickerI: 0,
    // The project picker's and the Projects view's shared order (session-only).
    projectSort: "name A–Z",
    editField: null,
    editDraft: "",
    quickExpanded: false,
    capture: null,
    quickStage: null,
    undo: null,
    refuse: "",
    quickOwner: "outer",
    nextId: 20,
    nextNumber: 0,
    // Wide stage slider: board · split · rail · page. Focus is the stage.
    stage: "board",
    stageOrigin: null,
  };

  state.nextNumber = nextNumberFor(state.tasks);

  const steps = new TaskSteps();
  const previewSteps = new TaskSteps();
  const preview = {
    project: null,
    selectedId: null,
    markMode: false,
    markedIds: new Set(),
    pendingDelete: null,
    pendingDeleteBulk: false,
    threadFilter: null,
    assigneeFilter: null,
    peekId: null,
    drawer: false,
    archivedOpen: false,
    inboxOpen: true,
    page: false,
    editField: null,
    editDraft: "",
    undo: null,
    lastClick: 0,
    message: "",
    searchQuery: "",
    searchPinned: false,
    layout: freshLayout(),
  };

  function projectsOverview() {
    return (
      state.tab === "projects" &&
      state.projectView === null &&
      !state.focusProject
    );
  }
  function projectsPreviewActive() {
    return (
      projectsOverview() &&
      isWideSplit() &&
      ["split", "rail"].includes(state.stage)
    );
  }
  function projectsPreviewFocused() {
    return projectsPreviewActive() && state.stage === "rail";
  }
  function projectsPreviewPage() {
    return projectsPreviewFocused() && preview.page;
  }
  const TASK_STAGES = ["rail", "page"];
  function taskFocus() {
    return !projectsOverview() && TASK_STAGES.includes(state.stage);
  }
  function stageRight() {
    if (projectsOverview()) {
      if (state.stage === "board") openProjectPreview();
      else if (state.stage === "split") state.stage = "rail";
      return;
    }
    if (!state.selectedId) return;
    if (state.stage === "board") state.stage = "split";
    else if (state.stage === "split") state.stage = "rail";
    else if (state.stage === "rail") {
      state.stageOrigin = "rail";
      state.stage = "page";
    }
  }
  function stageLeft() {
    if (projectsOverview()) {
      if (state.stage === "rail") state.stage = "split";
      else if (state.stage === "split") {
        if (!previewHasUnsavedWork()) dropProjectPreview();
        state.stage = "board";
      }
      return;
    }
    if (state.stage === "split") state.stage = "board";
    else if (state.stage === "rail") state.stage = "split";
    else if (state.stage === "page") {
      state.stageOrigin = null;
      state.stage = "rail";
    }
  }
  function openFullPage(editField = null) {
    if (!state.selectedId) return;
    if (state.stage !== "page") {
      state.stageOrigin = state.stage;
      steps.trailOpen = false;
    }
    state.stage = "page";
    if (editField) {
      const task = selectedTask();
      if (!task) return;
      state.editField = editField;
      state.editDraft =
        editField === "title"
          ? task.title
          : editField === "notes"
            ? task.notes || ""
            : "";
    }
  }
  function leaveTaskPage() {
    steps.reset();
    if (state.stage === "page") {
      state.stage = state.stageOrigin || "board";
      state.stageOrigin = null;
    } else if (state.stage === "rail") state.stage = "split";
  }
  function enterTaskStage() {
    if (state.stage === "board") {
      state.stageOrigin = "board";
      state.stage = "page";
    } else if (state.stage === "split") state.stage = "rail";
  }

  const esc = (s) =>
    String(s).replace(
      /[&<>"']/g,
      (c) =>
        ({
          "&": "&amp;",
          "<": "&lt;",
          ">": "&gt;",
          '"': "&quot;",
          "'": "&#39;",
        })[c],
    );

  // A status change, recorded on the task's paper trail as the TUI does (`open → started`).
  function logStatus(task, status) {
    const at = clock();
    task.trail = [
      ...(task.trail || []),
      { text: `${task.status} → ${status}`, at },
    ];
    task.status = status;
    task.updatedAt = at;
    task.statusAt = at;
  }

  // The task page's PAPER TRAIL: collapsed and dim on every page open (`PAPER TRAIL · N ▸`);
  // `g`, `Enter` on the heading (a Tab stop after `+ step`), or a click shows every entry,
  // newest first, still dim (`▾`). The state lives on the page's step binding, so it resets
  // whenever a page opens, closes, or binds another task.
  function paperTrail(task, pageSteps, owner) {
    const entries = [
      ...(task.trail || []),
      { text: "created", at: task.createdAt },
    ]
      .slice()
      .sort((a, b) => b.at - a.at);
    const open = pageSteps.trailOpen;
    const selected = pageSteps.selected === "trail";
    const rows = open
      ? entries.map(
          (entry) =>
            `<div class="tsk-trail-entry dim">${esc(`${entry.text} · you ${age(entry.at)}`)}</div>`,
        )
      : [];
    return `<div class="tsk-trail"><button type="button" class="tsk-trail-heading dim" data-trail-toggle="${owner}" aria-expanded="${open}" aria-selected="${selected}">${selected ? "▸ " : ""}PAPER TRAIL · ${entries.length} ${open ? "▾" : "▸"}</button>${rows.join("")}</div>`;
  }

  // Whether a page's selection is a stored step (not `+ step` or the trail heading).
  const stepSelected = (pageSteps) =>
    pageSteps.selected &&
    pageSteps.selected !== "add" &&
    pageSteps.selected !== "trail";

  // A blocked or review task's section above the notes: the status line, then why and needs
  // (a block) or what was done and what comes next (a review) as plain text, the numbered
  // options or the checks, then the dim action line and the rule. The demo answers nothing
  // and cycles no checks, so the action line offers only what works here.
  function blockSection(task, width) {
    const block = openBlock(task);
    if (!block) return "";
    const review = isReview(block);
    const line = (text, cls = "") =>
      `<span class="${cls}">${esc(text) || " "}</span>`;
    // `lead` on the first wrapped row; continuations align under the text.
    const beside = (lead, text) =>
      wrapText(text, width - lead.length).map((part, at) =>
        line(`${at ? " ".repeat(lead.length) : lead}${part}`),
      );
    const rows = [
      line(
        statusLine(task) || (review ? "needs review" : "blocked"),
        "is-bold",
      ),
    ];
    const body = (
      review ? [block.done, block.next] : [block.why, block.needs]
    ).filter(Boolean);
    if (body.length) {
      rows.push(line(""));
      for (const text of body)
        rows.push(...wrapText(text, width).map((part) => line(part)));
    }
    if (review) {
      // Passed checks fold under `N passed`; the rest show in order.
      const checks = block.checks || [];
      const passed = checks.filter((check) => check.state === "passed").length;
      if (checks.length) rows.push(line(""), line("Check", "dim"));
      for (const check of checks.filter((check) => check.state !== "passed"))
        rows.push(
          ...beside(` ${CHECK_GLYPH[check.state || "open"]} `, check.text),
        );
      if (passed) rows.push(line(` ${passed} passed ▸`, "dim"));
    } else if (block.options?.length) {
      rows.push(line(""));
      block.options.forEach((option, index) =>
        rows.push(...beside(`${String(index + 1).padStart(2)}  `, option)),
      );
    }
    rows.push(
      line(""),
      line(review ? "d done · r back to ready" : "b unblock", "dim"),
    );
    return `<div class="tsk-page-block" aria-label="${review ? "review" : "blocked"}">${rows.join("")}</div><div class="tsk-page-block-rule" aria-hidden="true"></div>`;
  }

  // A dispatched task's lines under its notes: the worktree, branch, base, and when.
  function dispatchLines(task) {
    const dispatch = task.dispatch;
    if (!dispatch) return [];
    const base = dispatch.base
      ? `from ${dispatch.base}${dispatch.baseCommit ? ` @ ${dispatch.baseCommit.slice(0, 7)}` : ""}`
      : null;
    return [
      dispatch.cleaned ? "dispatch · cleaned" : "dispatch",
      `${dispatch.cleaned ? "worktree removed · " : "worktree "}${dispatch.worktree}`,
      `branch ${dispatch.branch}`,
      base,
      `when ${age(dispatch.at)} ago`,
    ].filter(Boolean);
  }

  const age = (ts) => {
    const secs = Math.max(0, Math.floor((clock() - ts) / 1000));
    if (secs < 60) return `${secs}s`;
    if (secs < 3600) return `${Math.floor(secs / 60)}m`;
    if (secs < 86400) return `${Math.floor(secs / 3600)}h`;
    return `${Math.floor(secs / 86400)}d`;
  };

  const projectName = (task) => task.project || "desk";
  // Same rule as the TUI: status sections show the newest status change first (statusAt
  // moves only in setStatus, never on an edit or a step), ready and inbox backlogs are FIFO
  // by pick or capture time. Ties break by createdAt then id so the order is stable.
  const statusAt = (t) => t.statusAt ?? t.createdAt;
  const byStatusChange = (a, b) =>
    statusAt(b) - statusAt(a) ||
    a.createdAt - b.createdAt ||
    String(a.id).localeCompare(String(b.id));
  const byCreated = (a, b) =>
    a.createdAt - b.createdAt || String(a.id).localeCompare(String(b.id));
  const taskById = (id) => state.tasks.find((t) => t.id === id);

  // ── Group · sort · fold (session-only, one layout per surface) ──
  const isDeskLens = () => state.tab === "desk" && !state.focusProject;
  function layoutSlot(owner = "outer") {
    if (owner === "preview") return "project";
    if (state.focusProject) return "project";
    if (!isProjectsThreadView()) return "desk";
    return state.projectView.startsWith("@") ? "assignee" : "thread";
  }
  function boardLayout(owner = "outer") {
    return owner === "preview" ? preview.layout : state.layouts[layoutSlot()];
  }
  // A project board never groups by project, the thread View never by thread, and an
  // `@name` View never by assignee: every row shares it. The slot names its dimension.
  function groupChoices(owner = "outer") {
    const slot = layoutSlot(owner);
    return ["none", "project", "thread", "assignee"].filter((g) => g !== slot);
  }
  function sortChoices(owner = "outer") {
    if (owner === "projects") return PROJECT_SORTS;
    const slot = layoutSlot(owner);
    return ["recent", "project", "thread", "title", "assignee", "due"].filter(
      (sort) => sort !== slot,
    );
  }
  // The header's group and sort controls: full words, or keyed (`g:thread`) when narrow.
  // The header's group and sort controls: full words, or keyed (`g:thread`) when narrow.
  // `idle` keeps a control sitting at its own default.
  // The projects index passes no group and its own default sort.
  function layoutControls(layout, compact, idle = true) {
    const controls = [];
    if (layout.group !== undefined && (idle || layout.group !== "none"))
      controls.push({
        kind: "group",
        label: `${compact ? "g:" : "group: "}${layout.group} ▾`,
      });
    if (idle || layout.sort !== (layout.defaultSort ?? "recent"))
      controls.push({
        kind: "sort",
        label: `${compact ? "s:" : "sort: "}${layout.sort} ▾`,
      });
    return controls;
  }
  // Cells a run of controls takes with the TUI's one-cell padding and gaps.
  const controlsWidth = (labels) =>
    labels.reduce((sum, label) => sum + label.length + 2, 0) +
    Math.max(0, labels.length - 1);
  // Mirror the TUI: every control in full words, then keyed, then only the non-default
  // ones; a default always drops before a control that says something.
  function fittedLayout(layout, chip, chipIdle, room) {
    const tiers = [
      [true, false],
      [true, true],
      [false, false],
      [false, true],
    ];
    for (const [index, [idle, compact]] of tiers.entries()) {
      const controls = layoutControls(layout, compact, idle);
      const showChip = chip !== null && (idle || !chipIdle);
      const labels = [
        ...controls.map((control) => control.label),
        ...(showChip ? [`${chip} ▾`] : []),
      ];
      if (controlsWidth(labels) <= room || index === tiers.length - 1)
        return { layout: controls, chip: showChip };
    }
  }
  function layoutButtons(controls, prefix = "") {
    return controls
      .map(
        (control, index) =>
          `<button type="button" class="tsk-view-control dim" data-${prefix}${control.kind}-control="1"${index ? ' style="margin-left:1ch"' : ""}>${esc(control.label)}</button>`,
      )
      .join("");
  }
  const byteOrder = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
  // Stable sort by the chosen key; desk tasks sort after projects, unthreaded after
  // threaded, and unassigned after assigned. Ties keep the section's own order.
  const SORT_KEYS = {
    project: (t) => (t.project ? [0, t.project.toLowerCase()] : [1, ""]),
    thread: (t) => (t.thread ? [0, t.thread.toLowerCase()] : [1, ""]),
    title: (t) => [0, t.title.toLowerCase()],
    assignee: (t) => (t.assignee ? [0, t.assignee.toLowerCase()] : [1, ""]),
    due: (t) => (t.due ? [0, t.due] : [1, ""]),
  };
  function sortRows(tasks, sort) {
    const key = SORT_KEYS[sort];
    if (!key) return tasks;
    return tasks
      .map((task, index) => ({ task, index, key: key(task) }))
      .sort(
        (a, b) =>
          a.key[0] - b.key[0] ||
          byteOrder(a.key[1], b.key[1]) ||
          a.index - b.index,
      )
      .map((item) => item.task);
  }
  function groupKey(task, group) {
    if (group === "project")
      return task.project
        ? [`p:${task.project}`, task.project]
        : ["desk", "desk"];
    if (group === "assignee") {
      if (!task.assignee) return ["unassigned", "unassigned"];
      const name = task.assignee.toLowerCase();
      return [`a:${name}`, `@${name}`];
    }
    if (task.thread) {
      const thread = task.thread.toLowerCase();
      return [`t:${thread}`, `#${thread}`];
    }
    return ["none", "no thread"];
  }
  // What Enter or a double-click on a sub-header opens: its project's board, the desk, or
  // its thread's or assignee's cross-project view. `no thread` and `unassigned` open
  // nothing.
  function groupTarget(task, group) {
    if (group === "project") return { project: task.project || "desk" };
    if (group === "assignee")
      return task.assignee ? { thread: `@${task.assignee}` } : null;
    return task.thread ? { thread: task.thread } : null;
  }
  // One section's rows, sorted and (when groupable) bucketed hottest group first: the
  // group whose newest row changed status most recently leads, ties by label.
  function arrangeSection(tasks, section, layout, { groupable = true } = {}) {
    const sorted = sortRows(tasks, layout.sort);
    const group = groupable ? layout.group : "none";
    if (group === "none") return { groups: null, tasks: sorted };
    const buckets = [];
    for (const task of sorted) {
      const [key, label] = groupKey(task, group);
      const bucket = buckets.find((item) => item.key === key);
      if (bucket) bucket.tasks.push(task);
      else
        buckets.push({
          key,
          label,
          target: groupTarget(task, group),
          tasks: [task],
        });
    }
    const hottest = (bucket) => Math.max(...bucket.tasks.map(statusAt));
    buckets.sort(
      (a, b) => hottest(b) - hottest(a) || byteOrder(a.label, b.label),
    );
    return {
      groups: buckets.map((bucket) => ({
        key: `${section}:${bucket.key}`,
        label: bucket.label,
        target: bucket.target,
        tasks: bucket.tasks,
      })),
      tasks: buckets.flatMap((bucket) => bucket.tasks),
    };
  }
  // Push an arranged section: every sub-header is a cursor stop; a folded group paints
  // only its sub-header.
  function pushArranged(rows, arranged, layout, pushTask) {
    if (!arranged.groups) {
      arranged.tasks.forEach((task) =>
        pushTask(task, Boolean(arranged.groups)),
      );
      return;
    }
    for (const group of arranged.groups) {
      const collapsed = layout.folded.has(group.key);
      rows.push({
        kind: "group",
        label: group.label,
        count: group.tasks.length,
        collapseKey: group.key,
        collapsed,
        selectable: true,
        target: group.target,
        id: `group:${group.key}`,
        taskIds: group.tasks.map((task) => task.id),
      });
      if (!collapsed)
        group.tasks.forEach((task) => pushTask(task, Boolean(arranged.groups)));
    }
  }
  // Which parts a wide row label carries on this surface: a dimension is dropped where
  // the surface, its filter or its grouping already says it.
  // Dimensions the surface or its filter leaves to the row label. Grouping drops its
  // dimension only in sections that actually group (see omitGrouped).
  function rowLabelDims() {
    // `assignee` is the peek footer's `@name`, never a row label: dropped where an
    // assignee filter or the `@name` View already says it.
    if (isDeskLens())
      return {
        thread: !state.deskFilter.thread,
        project: state.deskFilter.project === null,
        assignee: !state.deskFilter.assignee,
      };
    if (state.focusProject)
      return {
        thread: !state.threadFilter,
        project: false,
        assignee: !state.assigneeFilter,
      };
    if (isProjectsThreadView())
      return {
        thread: false,
        project: true,
        assignee: !state.projectView.startsWith("@"),
      };
    return { thread: false, project: false, assignee: true };
  }
  function omitGrouped(dims, layout, grouped) {
    if (!grouped) return dims;
    return {
      thread: dims.thread && layout.group !== "thread",
      project: dims.project && layout.group !== "project",
      assignee: dims.assignee && layout.group !== "assignee",
    };
  }
  // `steps 3/5` on a started, blocked or review task with steps, as on the board.
  function stepProgress(task) {
    const steps = task.steps || [];
    if (task.archived || !steps.length) return "";
    if (!["started", "blocked", "review"].includes(task.status)) return "";
    return `steps ${steps.filter((step) => step.done).length}/${steps.length}`;
  }
  function rowLabel(task, dims) {
    if (!dims) return "";
    return [
      dims.thread && task.thread ? `#${task.thread}` : "",
      dims.project ? projectName(task) : "",
    ]
      .filter(Boolean)
      .join(" · ");
  }
  // Title lines plus the dim row label, at every width: it follows the title two cells
  // after its last word, or starts the next line at the title's indent and wraps like the
  // title when it does not fit there. Nothing is truncated.
  // The label's own lines when it does not fit after the title's last line, else none.
  function labelOverflow(titleLines, label, room) {
    if (!label) return [];
    const last = titleLines[titleLines.length - 1] || "";
    return last.length + 2 + label.length <= room ? [] : wrapText(label, room);
  }
  function titleLinesHtml(titleLines, label, room) {
    const lines = titleLines.map(
      (line) => `<span class="tsk-title-line">${esc(line)}</span>`,
    );
    if (!label) return lines.join("");
    const last = titleLines[titleLines.length - 1] || "";
    if (last.length + 2 + label.length <= room) {
      lines[lines.length - 1] =
        `<span class="tsk-title-line">${esc(last)}<span class="tsk-row-label dim">  ${esc(label)}</span></span>`;
      return lines.join("");
    }
    return (
      lines.join("") +
      wrapText(label, room)
        .map(
          (line) =>
            `<span class="tsk-row-label dim" style="display:block;white-space:pre">${esc(line)}</span>`,
        )
        .join("")
    );
  }

  // ── Desk filter: one thread, one project, and one assignee choice, combined ──
  const DESK_FILTER_TABS = ["threads", "projects", "assignees"];
  const deskFilterKey = (tab) =>
    ({ threads: "thread", projects: "project", assignees: "assignee" })[tab];
  function deskFilterAdmits(task) {
    const { thread, project, assignee } = state.deskFilter;
    const inProject =
      project === null ||
      (project === "desk" ? !task.project : task.project === project);
    return (
      inProject &&
      (thread === null || (task.thread || "") === thread) &&
      matchesAssignee(task, assignee)
    );
  }
  function deskFilterLabel() {
    const { thread, project, assignee } = state.deskFilter;
    const parts = [];
    if (project !== null) parts.push(project);
    if (thread !== null)
      parts.push(thread === "" ? "without a thread" : `#${thread}`);
    if (assignee !== null)
      parts.push(assignee === "" ? "unassigned" : `@${assignee}`);
    return parts.length ? parts.join(" ") : "all";
  }
  function deskFilterOptions(tab = state.deskFilterTab) {
    const live = state.tasks.filter((t) => !t.archived && t.status !== "done");
    const counts = (key) => {
      const map = new Map();
      for (const task of live) {
        const value = key(task);
        if (value) map.set(value, (map.get(value) || 0) + 1);
      }
      return [...map];
    };
    if (tab === "assignees") {
      const [, ...named] = assigneeOptions(live, true);
      return [
        { value: null, label: `All assignees  ${live.length}` },
        ...named,
      ];
    }
    if (tab === "threads") {
      const named = counts((t) => t.thread).sort(
        (a, b) => b[1] - a[1] || byteOrder(a[0], b[0]),
      );
      return [
        { value: null, label: `All threads  ${live.length}` },
        ...named.map(([name, n]) => ({ value: name, label: `#${name}  ${n}` })),
        {
          value: "",
          label: `Without a thread  ${live.filter((t) => !t.thread).length}`,
        },
      ];
    }
    const named = counts((t) => t.project).sort((a, b) =>
      byteOrder(a[0], b[0]),
    );
    return [
      { value: null, label: `All projects  ${live.length}` },
      {
        value: "desk",
        label: `desk  ${live.filter((t) => !t.project).length}`,
      },
      ...named.map(([name, n]) => ({ value: name, label: `${name}  ${n}` })),
    ];
  }
  function deskFilterIndex(tab = state.deskFilterTab) {
    const current = state.deskFilter[deskFilterKey(tab)];
    return Math.max(
      0,
      deskFilterOptions(tab).findIndex((option) => option.value === current),
    );
  }
  function openDeskFilter(tab = "threads") {
    if (!isDeskLens() || steps.dirty || steps.editor) return;
    state.overlay = "desk-filter";
    state.deskFilterTab = tab;
    state.filterI = deskFilterIndex(tab);
  }
  function chooseDeskFilter(index) {
    const option = deskFilterOptions()[index];
    if (!option) return;
    clearMarks();
    state.deskFilter[deskFilterKey(state.deskFilterTab)] = option.value;
    state.overlay = null;
    state.peekId = null;
  }
  function renderDeskFilter() {
    const tabs = DESK_FILTER_TABS.map(
      (tab) =>
        `<button type="button" class="tsk-view-control ${tab === state.deskFilterTab ? "sel-text" : "dim"}" style="margin:0" data-desk-filter-tab="${tab}">${tab === "assignees" ? "@assignees" : tab}</button>`,
    ).join('<span class="dim"> · </span>');
    return `<div class="tsk-box" role="dialog" aria-label="filter"><div class="tsk-box-top"><span class="tsk-box-title">filter</span><button type="button" class="tsk-box-close" data-close="1">[x]</button></div><div class="tsk-box-body"><div class="tsk-pal-row"> ${tabs}</div><div class="tsk-pal-row dim" aria-hidden="true"> </div>${deskFilterOptions()
      .map(
        (option, index) =>
          `<div class="tsk-pal-row" data-desk-filter-option="${index}"><span class="${index === state.filterI ? "sel-text" : ""}">${index === state.filterI ? "▸" : " "} ${esc(option.label)}</span></div>`,
      )
      .join(
        "",
      )}</div><div class="tsk-box-foot">tab switch · ↑↓ move · enter choose · esc close</div></div>`;
  }

  // ── Group and sort pickers ──
  function layoutOwnerForm() {
    return state.layoutOwner === "preview" ? preview : state;
  }
  function openLayoutPicker(kind) {
    const owner =
      projectsPreviewFocused() && !preview.page ? "preview" : "outer";
    if (steps.dirty || steps.editor || previewHasUnsavedWork()) return;
    // The Projects view sorts its projects.
    if (owner === "outer" && kind === "sort" && projectsOverview()) {
      state.layoutOwner = "projects";
      state.overlay = kind;
      state.filterI = Math.max(0, PROJECT_SORTS.indexOf(state.projectSort));
      return;
    }
    if (owner === "outer" && (projectsOverview() || taskFocus())) return;
    state.layoutOwner = owner;
    state.overlay = kind;
    const layout = boardLayout(owner);
    const choices = kind === "group" ? groupChoices(owner) : sortChoices(owner);
    state.filterI = Math.max(
      0,
      choices.indexOf(kind === "group" ? layout.group : layout.sort),
    );
  }
  function chooseLayout(kind, index) {
    const owner = state.layoutOwner;
    const choices = kind === "group" ? groupChoices(owner) : sortChoices(owner);
    const value = choices[index];
    if (value === undefined) return;
    if (owner === "projects") {
      state.projectSort = value;
      state.overlay = null;
      state.layoutOwner = "outer";
      return;
    }
    boardLayout(owner)[kind] = value;
    const form = layoutOwnerForm();
    clearMarks(form);
    form.peekId = null;
    state.overlay = null;
    state.layoutOwner = "outer";
  }
  function renderLayoutPicker(kind) {
    const owner = state.layoutOwner;
    const choices = kind === "group" ? groupChoices(owner) : sortChoices(owner);
    const title = kind === "group" ? "group by" : "sort by";
    return `<div class="tsk-box" role="dialog" aria-label="${title}"><div class="tsk-box-top"><span class="tsk-box-title">${title}</span><button type="button" class="tsk-box-close" data-close="1">[x]</button></div><div class="tsk-box-body">${choices
      .map(
        (choice, index) =>
          `<div class="tsk-pal-row" data-${kind}-option="${index}"><span class="${index === state.filterI ? "sel-text" : ""}">${index === state.filterI ? "▸" : " "} ${esc(choice)}</span></div>`,
      )
      .join(
        "",
      )}</div><div class="tsk-box-foot">↑↓ move · enter choose · esc close</div></div>`;
  }

  // ── Folding ──
  function foldContext(form) {
    return form === preview
      ? {
          rows: previewRows(),
          layout: preview.layout,
          archivedId: "nav:preview-archived",
          drawer: preview.drawer,
        }
      : {
          rows: buildRows(),
          layout: boardLayout(),
          archivedId: "nav:archived",
          drawer: state.drawer,
        };
  }
  // `f` on a sub-header: folding selects the header, unfolding selects the group's first
  // task. Folding clears multi-select marks.
  function toggleGroupFold(key, form = state) {
    const { rows, layout } = foldContext(form);
    const row = rows.find(
      (item) => item.kind === "group" && item.collapseKey === key,
    );
    if (!row) return;
    clearMarks(form);
    form.peekId = null;
    if (layout.folded.has(key)) {
      layout.folded.delete(key);
      form.selectedId = row.taskIds[0] ?? form.selectedId;
    } else {
      layout.folded.add(key);
      form.selectedId = row.id;
    }
  }
  function cursorGroupKey(form = state) {
    const { rows } = foldContext(form);
    const id = form.selectedId;
    const row = rows.find(
      (item) =>
        item.kind === "group" && (item.id === id || item.taskIds.includes(id)),
    );
    return row?.collapseKey || null;
  }
  function foldCursorGroup(form = state) {
    const key = cursorGroupKey(form);
    if (key) toggleGroupFold(key, form);
  }
  // Fold every group in view (sub-groups, inbox, archived while the drawer is open) when
  // any is open, else unfold them all.
  function foldAllGroups(form = state) {
    const { rows, layout, archivedId, drawer } = foldContext(form);
    const groups = rows.filter((row) => row.kind === "group");
    const hasInbox = rows.some((row) => row.kind === "inbox");
    const hasArchived = drawer && rows.some((row) => row.kind === "archived");
    const inboxId = form === preview ? "nav:preview-inbox" : "nav:inbox";
    const fold =
      groups.some((row) => !row.collapsed) ||
      (hasInbox && form.inboxOpen) ||
      (hasArchived && form.archivedOpen);
    clearMarks(form);
    form.peekId = null;
    const id = form.selectedId;
    for (const row of groups) {
      if (fold) layout.folded.add(row.collapseKey);
      else layout.folded.delete(row.collapseKey);
      if (fold && row.taskIds.includes(id)) form.selectedId = row.id;
    }
    // Inbox sub-groups hidden under a folded inbox unfold with everything else.
    if (!fold)
      for (const key of [...layout.folded])
        if (key.startsWith("inbox:")) layout.folded.delete(key);
    if (hasInbox) {
      if (fold && form.inboxOpen && taskById(id)?.status === "open")
        form.selectedId = inboxId;
      form.inboxOpen = !fold;
    }
    if (hasArchived) {
      if (fold && form.archivedOpen && taskById(id)?.archived)
        form.selectedId = archivedId;
      form.archivedOpen = !fold;
    }
  }
  // ← / → on a fold header (a sub-group, the inbox, or archived): whether it is folded,
  // or null off a header.
  function headerFolded(row, form = state) {
    if (row?.kind === "group") return row.collapsed;
    if (row?.kind === "inbox") return !form.inboxOpen;
    if (row?.kind === "archived") return !form.archivedOpen;
    return null;
  }
  // Fold (←) or unfold (→) the header under the cursor, leaving the cursor on it. Returns
  // false when there is nothing to do, so the key keeps its usual meaning.
  function foldHeader(row, fold, form = state) {
    if (headerFolded(row, form) !== !fold) return false;
    clearMarks(form);
    form.peekId = null;
    if (row.kind === "group") {
      const { layout } = foldContext(form);
      if (fold) layout.folded.add(row.collapseKey);
      else layout.folded.delete(row.collapseKey);
    } else if (row.kind === "inbox") form.inboxOpen = !fold;
    else form.archivedOpen = !fold;
    return true;
  }
  // Whether a sub-header's target would change the board: `no thread` opens nothing, and
  // the desk's own `desk` sub-header is already open on the desk.
  function groupTargetOpens(target) {
    if (!target) return false;
    return !(target.project === "desk" && state.tab === "desk");
  }
  // Enter or a double-click on a sub-header opens what it names: its project's board, the
  // desk, or its thread's cross-project view. `no thread` opens nothing.
  function openGroupTarget(target) {
    if (!groupTargetOpens(target)) return;
    if (target.project) {
      openProject(target.project);
      return;
    }
    if (steps.dirty || steps.editor || previewHasUnsavedWork()) return;
    goTab("projects");
    state.projectView = target.thread;
    state.selectedId = null;
  }
  // Shift+M on a sub-header unfolds it, enters multi-select and marks the group.
  function markFoldedGroup(form = state) {
    const { rows, layout } = foldContext(form);
    const row = rows.find(
      (item) => item.kind === "group" && item.id === form.selectedId,
    );
    if (!row) return false;
    layout.folded.delete(row.collapseKey);
    form.markMode = true;
    form.markedIds = new Set(row.taskIds);
    form.selectedId = row.taskIds[0] ?? form.selectedId;
    return true;
  }

  // The project orders, as the picker lists them, and the Projects view header's words.
  const PROJECT_SORTS = [
    "name A–Z",
    "name Z–A",
    "newest first",
    "oldest first",
  ];
  const PROJECT_SORT_WORDS = {
    "name A–Z": "name",
    "name Z–A": "name Z–A",
    "newest first": "newest",
    "oldest first": "oldest",
  };
  // `names` in the project order, the launch project first. A project's age is its first
  // task's; names compare ignoring case.
  function sortProjects(names) {
    const first = (name) =>
      Math.min(
        ...state.tasks
          .filter((t) => t.project === name)
          .map((t) => t.createdAt),
      );
    const byName = (a, b) =>
      byteOrder(a.toLowerCase(), b.toLowerCase()) || byteOrder(a, b);
    const order = {
      "name A–Z": byName,
      "name Z–A": (a, b) => byName(b, a),
      "newest first": (a, b) => first(b) - first(a) || byName(a, b),
      "oldest first": (a, b) => first(a) - first(b) || byName(a, b),
    }[state.projectSort];
    return [...names].sort((a, b) => {
      if (a === launchProject()) return -1;
      if (b === launchProject()) return 1;
      return order(a, b);
    });
  }

  function pickerOptions() {
    const set = new Set();
    for (const t of state.tasks) if (t.project) set.add(t.project);
    return ["desk", ...sortProjects(set)];
  }

  function projectNames() {
    const live = state.tasks.filter((t) => t.project && !t.archived);
    return sortProjects(new Set(live.map((t) => t.project)));
  }

  function projectPath(name) {
    return (
      state.tasks.find((t) => t.project === name)?.scope?.project?.path ||
      `/projects/${name}`
    );
  }
  function matchingProjectNames() {
    const query = state.searchQuery.trim().toLowerCase();
    return projectNames().filter(
      (name) =>
        !query ||
        name.toLowerCase().includes(query) ||
        projectPath(name).toLowerCase().includes(query),
    );
  }

  function taskMatchesSearch(task, query) {
    const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    if (!words.length) return true;
    const content = [
      task.title,
      task.notes,
      ...(task.steps || []).map((step) => step.text),
      task.thread,
      task.assignee && `@${task.assignee}`,
      `T${task.number}`,
    ]
      .filter(Boolean)
      .join("\n")
      .toLowerCase();
    return words.every((word) => content.includes(word));
  }

  function searchOwner() {
    return projectsPreviewFocused() ? preview : state;
  }

  function updateSearchQuery(owner, value) {
    const previousRows = owner === preview ? previewRows() : buildRows();
    owner.searchQuery = value;
    if (owner === preview) ensurePreviewSelection(previewRows(), previousRows);
    else ensureSelection(buildRows(), previousRows);
  }

  function pinSearch(owner) {
    if (!owner.searchQuery.trim()) updateSearchQuery(owner, "");
    owner.searchPinned = Boolean(owner.searchQuery);
  }

  function selectedTask() {
    if (state.quickExpanded && state.quickOwner === "outer")
      return state.capture;
    return taskById(state.selectedId) || null;
  }

  function targetTasks(form = state) {
    const marked = form.markMode
      ? [...form.markedIds].map(taskById).filter(Boolean)
      : [];
    if (marked.length) return marked;
    const selected = form === preview ? previewTask() : selectedTask();
    return selected ? [selected] : [];
  }

  function clearMarks(form = state) {
    form.markMode = false;
    form.markedIds.clear();
  }

  function toggleMarkMode(form = state) {
    if (form.markMode) clearMarks(form);
    else form.markMode = true;
  }

  function markCurrent(form = state) {
    const id = form.selectedId;
    if (id && taskById(id)) form.markedIds.add(id);
  }

  function toggleMark(form = state) {
    const id = form.selectedId;
    if (!id || !taskById(id)) return;
    if (form.markedIds.has(id)) form.markedIds.delete(id);
    else form.markedIds.add(id);
  }

  function previewTask() {
    if (state.quickExpanded && state.quickOwner === "preview")
      return state.capture;
    return taskById(preview.selectedId) || null;
  }

  function previewProjectTasks() {
    if (!preview.project) return [];
    return state.tasks.filter(
      (task) => task.project === preview.project && !task.archived,
    );
  }

  function previewMatchesThread(task) {
    return (
      (preview.threadFilter === null ||
        (task.thread || "") === preview.threadFilter) &&
      matchesAssignee(task, preview.assigneeFilter)
    );
  }

  function previewVisibleTasks() {
    const scoped = previewProjectTasks().filter(previewMatchesThread);
    const live = scoped.filter((task) =>
      taskMatchesSearch(task, preview.searchQuery),
    );
    const done = preview.drawer
      ? scoped.filter((task) => taskMatchesSearch(task, preview.searchQuery))
      : scoped;
    return {
      motion: live.filter(inMotion).sort(byStatusChange),
      need: live.filter(needsYou).sort(byStatusChange),
      ready: live.filter((task) => task.status === "ready").sort(byCreated),
      inbox: live.filter((task) => task.status === "open").sort(byCreated),
      done: done.filter((task) => task.status === "done").sort(byStatusChange),
    };
  }

  function previewRows() {
    const rows = [];
    const v = previewVisibleTasks();
    const pushHeader = (label, count) =>
      rows.push({ kind: "section", label, count, selectable: false });
    const layout = preview.layout;
    const dims = {
      thread: !preview.threadFilter,
      project: false,
      assignee: !preview.assigneeFilter,
    };
    const pushTask = (task, dim = false, grouped = false) =>
      rows.push({
        kind: "task",
        task,
        selectable: true,
        id: task.id,
        dim,
        label: rowLabel(task, omitGrouped(dims, layout, grouped)),
        assignee: omitGrouped(dims, layout, grouped).assignee,
      });
    const arranged = (tasks, section) =>
      pushArranged(
        rows,
        arrangeSection(tasks, section, layout),
        layout,
        (task, grouped) => pushTask(task, false, grouped),
      );
    if (v.need.length) {
      pushHeader("NEEDS YOU", v.need.length);
      arranged(v.need, "need");
    }
    if (v.motion.length) {
      pushHeader("IN MOTION", v.motion.length);
      arranged(v.motion, "motion");
    }
    if (v.ready.length || v.inbox.length || !preview.searchQuery.trim())
      pushHeader("ON DECK", v.ready.length + v.inbox.length);
    arranged(v.ready, "deck");
    if (v.inbox.length) {
      rows.push({
        kind: "inbox",
        label: "inbox",
        count: v.inbox.length,
        selectable: true,
        id: "nav:preview-inbox",
      });
      if (preview.inboxOpen) arranged(v.inbox, "inbox");
    }
    if (preview.drawer) {
      if (v.done.length) pushHeader("DONE", v.done.length);
      v.done.forEach((task) => pushTask(task));
      const archived = state.tasks
        .filter(
          (task) =>
            task.project === preview.project &&
            task.archived &&
            previewMatchesThread(task) &&
            taskMatchesSearch(task, preview.searchQuery),
        )
        .sort(byStatusChange);
      if (archived.length) {
        rows.push({
          kind: "archived",
          label: "archived",
          count: archived.length,
          selectable: true,
          id: "nav:preview-archived",
        });
        if (preview.archivedOpen)
          archived.forEach((task) => pushTask(task, true));
      }
    }
    return rows;
  }

  function previewFilterOptions() {
    const tasks = state.tasks.filter(
      (task) =>
        task.project === preview.project &&
        !task.archived &&
        task.status !== "done",
    );
    return state.filterTab === "assignees"
      ? markActive(assigneeOptions(tasks, true), preview.assigneeFilter)
      : markActive(previewThreadOptions(), preview.threadFilter);
  }

  function previewThreadOptions() {
    const tasks = state.tasks.filter(
      (task) =>
        task.project === preview.project &&
        !task.archived &&
        task.status !== "done",
    );
    const names = [
      ...new Set(tasks.map((task) => task.thread).filter(Boolean)),
    ].sort(
      (a, b) =>
        tasks.filter((task) => task.thread === b).length -
          tasks.filter((task) => task.thread === a).length ||
        a.localeCompare(b),
    );
    return [
      { value: null, label: `all  ${tasks.length}` },
      ...names.map((name) => ({
        value: name,
        label: `#${name}  ${tasks.filter((task) => task.thread === name).length}`,
      })),
      {
        value: "",
        label: `Without a thread  ${tasks.filter((task) => !task.thread).length}`,
      },
    ];
  }

  function previewFilterLabel() {
    return filterLabel(preview.threadFilter, preview.assigneeFilter);
  }

  // The Filter / View picker's `threads · @assignees` tabs, shared by both seats.
  function filterLabel(thread, assignee) {
    const parts = [
      thread === null
        ? null
        : thread === ""
          ? "without a thread"
          : `#${thread}`,
      assignee === null
        ? null
        : assignee === ""
          ? "unassigned"
          : `@${assignee}`,
    ].filter(Boolean);
    return parts.length ? parts.join(" ") : "all";
  }

  function matchesAssignee(task, assignee) {
    return assignee === null || (task.assignee || "") === assignee;
  }

  // `all`, every assignee on the tasks, then `unassigned`; the overview lists names only.
  function assigneeOptions(tasks, board) {
    const names = [
      ...new Set(tasks.map((task) => task.assignee).filter(Boolean)),
    ].sort((a, b) => a.localeCompare(b));
    const count = (name) =>
      tasks.filter((task) => (task.assignee || "") === name).length;
    return [
      ...(board ? [{ value: null, label: `all  ${tasks.length}` }] : []),
      ...names.map((name) => ({
        value: board ? name : `@${name}`,
        label: `@${name}  ${count(name)}`,
      })),
      ...(board ? [{ value: "", label: `unassigned  ${count("")}` }] : []),
    ];
  }

  function markActive(options, value) {
    return options.map((option) =>
      option.value === value
        ? { ...option, label: `${option.label}  ✓`, active: true }
        : option,
    );
  }

  function activeFilterIndex(options) {
    return Math.max(
      0,
      options.findIndex((option) => option.active),
    );
  }

  function switchFilterTab(tab) {
    state.filterTab =
      tab || (state.filterTab === "threads" ? "assignees" : "threads");
    state.filterI = activeFilterIndex(
      state.overlay === "preview-filter"
        ? previewFilterOptions()
        : filterOptions(),
    );
  }

  function renderFilterTabs() {
    const tab = (name, label) =>
      `<button type="button" class="tsk-filter-tab ${state.filterTab === name ? "is-on" : "dim"}" data-filter-tab="${name}">${label}</button>`;
    return `<div class="tsk-filter-tabs">${tab("threads", "threads")}<span class="dim">·</span>${tab("assignees", "@assignees")}</div>`;
  }

  function openPreviewFilter() {
    if (!projectsPreviewFocused() || previewHasUnsavedWork()) return;
    state.overlay = "preview-filter";
    state.filterTab = "threads";
    state.filterI = activeFilterIndex(previewFilterOptions());
  }

  function choosePreviewFilter(index) {
    const option = previewFilterOptions()[index];
    if (!option) return;
    clearMarks(preview);
    if (state.filterTab === "assignees") preview.assigneeFilter = option.value;
    else preview.threadFilter = option.value;
    preview.peekId = null;
    ensurePreviewSelection();
    state.overlay = null;
  }

  function renderPreviewFilter() {
    return `<div class="tsk-box" role="dialog" aria-label="project filter"><div class="tsk-box-top"><span class="tsk-box-title">project Filter</span><button type="button" class="tsk-box-close" data-close="1">[x]</button></div>${renderFilterTabs()}<div class="tsk-box-body">${previewFilterOptions()
      .map(
        (option, index) =>
          `<div class="tsk-pal-row" data-preview-filter-option="${index}"><span class="${index === state.filterI ? "sel-text" : ""}">${index === state.filterI ? "▸" : " "} ${esc(option.label)}</span></div>`,
      )
      .join(
        "",
      )}</div><div class="tsk-box-foot">tab switch · ↑↓ move · enter choose · esc close</div></div>`;
  }

  function previewSelectableIds(rows = previewRows()) {
    return rows.filter((row) => row.selectable).map((row) => row.id);
  }

  function ensurePreviewSelection(rows = previewRows(), previousRows = null) {
    const ids = previewSelectableIds(rows);
    if (!ids.length) {
      preview.selectedId = null;
      return;
    }
    if (!ids.includes(preview.selectedId)) {
      preview.selectedId = nearestVisibleId(
        preview.selectedId,
        previousRows ? previewSelectableIds(previousRows) : [],
        ids,
      );
    }
  }

  function previewHasUnsavedWork() {
    return Boolean(
      preview.editField ||
      previewSteps.dirty ||
      previewSteps.editor ||
      (state.overlay === "quick" && state.quickOwner === "preview"),
    );
  }

  let renderColumns = null;
  const measureCtx = document.createElement("canvas").getContext("2d");

  function terminalColumns() {
    if (renderColumns !== null) return renderColumns;
    const style = getComputedStyle(root);
    measureCtx.font = `${style.fontSize} ${style.fontFamily}`;
    const cell = measureCtx.measureText("0").width;
    const padding =
      parseFloat(style.paddingLeft) + parseFloat(style.paddingRight);
    return Math.round((root.clientWidth - padding) / cell);
  }

  function isWideSplit() {
    return terminalColumns() >= WIDE_SPLIT_MIN_COLUMNS;
  }

  function fallbackProject() {
    if (state.quickOwner === "preview") return preview.project;
    if (state.focusProject) return state.focusProject;
    return null;
  }

  function archivedInScope() {
    const archived = state.tasks
      .filter(
        (t) =>
          t.archived &&
          matchesThread(t) &&
          (!state.drawer || taskMatchesSearch(t, state.searchQuery)),
      )
      .sort(byStatusChange);
    if (state.focusProject || isProjectsThreadView()) {
      const inP = (t) =>
        !state.focusProject ||
        (state.focusProject === "desk"
          ? !t.project
          : t.project === state.focusProject);
      return archived.filter(inP);
    }
    return archived;
  }

  function filterOptions() {
    const project = state.focusProject;
    const tasks = state.tasks.filter(
      (t) =>
        !t.archived &&
        t.status !== "done" &&
        (!project || t.project === project),
    );
    if (state.filterTab === "assignees")
      return markActive(
        assigneeOptions(tasks, Boolean(project)),
        project ? state.assigneeFilter : state.projectView,
      );
    return markActive(
      threadOptions(tasks, project),
      project ? state.threadFilter : state.projectView,
    );
  }

  function threadOptions(tasks, project) {
    const names = [...new Set(tasks.map((t) => t.thread).filter(Boolean))].sort(
      (a, b) =>
        tasks.filter((t) => t.thread === b).length -
          tasks.filter((t) => t.thread === a).length || a.localeCompare(b),
    );
    return [
      {
        value: null,
        label: project ? `all  ${tasks.length}` : "Overview",
      },
      ...names.map((name) => ({
        value: name,
        label: `#${name}  ${tasks.filter((t) => t.thread === name).length}`,
      })),
      ...(project
        ? [
            {
              value: "",
              label: `Without a thread  ${tasks.filter((t) => !t.thread).length}`,
            },
          ]
        : []),
    ];
  }
  function openFilter() {
    if (steps.dirty || steps.editor || previewHasUnsavedWork()) return;
    state.overlay = "filter";
    // An `@name` view reopens on its own tab.
    state.filterTab =
      !state.focusProject && state.projectView?.startsWith("@")
        ? "assignees"
        : "threads";
    state.filterI = activeFilterIndex(filterOptions());
  }
  function chooseFilter(index) {
    const option = filterOptions()[index];
    if (!option) return;
    clearMarks();
    if (state.focusProject && state.filterTab === "assignees")
      state.assigneeFilter = option.value;
    else if (state.focusProject) state.threadFilter = option.value;
    else {
      state.projectView = option.value;
      state.searchQuery = "";
      state.searchPinned = false;
    }
    state.overlay = null;
    state.peekId = null;
    state.stage = "board";
    if (state.tab === "projects") dropProjectPreview();
  }
  function renderFilter() {
    const title = state.focusProject ? "filter" : "view";
    return `<div class="tsk-box" role="dialog" aria-label="${title}"><div class="tsk-box-top"><span class="tsk-box-title">${title}</span><button type="button" class="tsk-box-close" data-close="1">[x]</button></div>${renderFilterTabs()}<div class="tsk-box-body">${filterOptions()
      .map(
        (o, i) =>
          `<div class="tsk-pal-row" data-filter-option="${i}"><span class="${i === state.filterI ? "sel-text" : ""}">${i === state.filterI ? "▸" : " "} ${esc(o.label)}</span></div>`,
      )
      .join(
        "",
      )}</div><div class="tsk-box-foot">tab switch · ↑↓ move · enter choose · esc close</div></div>`;
  }
  const matchesThread = (t) =>
    state.focusProject
      ? (state.threadFilter === null ||
          (t.thread || "") === state.threadFilter) &&
        matchesAssignee(t, state.assigneeFilter)
      : state.tab === "desk"
        ? deskFilterAdmits(t)
        : state.tab !== "projects" ||
          state.projectView === null ||
          (state.projectView.startsWith("@")
            ? t.assignee === state.projectView.slice(1)
            : t.thread === state.projectView);
  function visibleTasks() {
    // Hidden (archived) tasks leave every working view. The closed drawer keeps
    // its unfiltered count; opening it brings done tasks into content search.
    const open = state.tasks.filter(
      (t) =>
        t.status !== "done" &&
        !t.archived &&
        matchesThread(t) &&
        taskMatchesSearch(t, state.searchQuery),
    );
    const done = state.tasks
      .filter(
        (t) =>
          t.status === "done" &&
          !t.archived &&
          matchesThread(t) &&
          (!state.drawer || taskMatchesSearch(t, state.searchQuery)),
      )
      .sort(byStatusChange);
    if (state.focusProject || isProjectsThreadView()) {
      const inP = (t) =>
        !state.focusProject ||
        (state.focusProject === "desk"
          ? !t.project
          : t.project === state.focusProject);
      return {
        motion: open.filter((t) => inP(t) && inMotion(t)).sort(byStatusChange),
        need: open.filter((t) => inP(t) && needsYou(t)).sort(byStatusChange),
        ready: open
          .filter((t) => inP(t) && t.status === "ready")
          .sort(byCreated),
        inbox: open
          .filter((t) => inP(t) && t.status === "open")
          .sort(byCreated),
        done: done.filter(inP),
      };
    }
    if (state.tab === "desk") {
      return {
        motion: open.filter(inMotion).sort(byStatusChange),
        need: open.filter(needsYou).sort(byStatusChange),
        desk: open
          .filter((t) => !t.project && t.status === "ready")
          .sort(byCreated),
        inbox: open
          .filter((t) => !t.project && t.status === "open")
          .sort(byCreated),
        done,
      };
    }
    return { open, done };
  }

  function buildRows() {
    const rows = [];
    const pushHeader = (kind, label, count, extra = {}) => {
      rows.push({ kind, label, count, selectable: false, ...extra });
    };
    const dims = rowLabelDims();
    const layout = boardLayout();
    const pushTask = (task, labelDims = dims) => {
      rows.push({
        kind: "task",
        task,
        indent: 0,
        selectable: true,
        id: task.id,
        label: rowLabel(task, labelDims),
        assignee: labelDims.assignee,
      });
    };
    // Rows in ON DECK · desk and the desk inbox never repeat the project (desk).
    const deckDims = { ...dims, project: false };
    const arranged = (tasks, section, options = {}, labelDims = dims) =>
      pushArranged(
        rows,
        arrangeSection(tasks, section, layout, options),
        layout,
        (task, grouped) =>
          pushTask(task, omitGrouped(labelDims, layout, grouped)),
      );

    if (state.tab === "desk" && !state.focusProject) {
      const v = visibleTasks();
      if (v.need.length) {
        pushHeader("section", "NEEDS YOU", v.need.length);
        arranged(v.need, "need");
      }
      if (v.motion.length) pushHeader("section", "IN MOTION", v.motion.length);
      arranged(v.motion, "motion");
      if (
        v.desk.length ||
        v.inbox.length ||
        (!v.need.length && !state.searchQuery.trim())
      )
        pushHeader("section", "ON DECK · desk", v.desk.length + v.inbox.length);
      // Grouping the desk's ON DECK by project is a no-op: every row is a desk task.
      arranged(
        v.desk,
        "deck",
        { groupable: layout.group !== "project" },
        deckDims,
      );
      if (v.inbox.length) {
        rows.push({
          kind: "inbox",
          label: "inbox",
          count: v.inbox.length,
          selectable: true,
          id: "nav:inbox",
        });
        // The inbox groups under its own fold; by project it stays flat (desk tasks only).
        if (state.inboxOpen)
          arranged(
            v.inbox,
            "inbox",
            { groupable: layout.group !== "project" },
            deckDims,
          );
      }
      if (state.drawer) {
        if (v.done.length) pushHeader("section", "DONE", v.done.length);
        v.done.forEach((t) => pushTask(t));
        const archived = archivedInScope();
        if (archived.length) {
          rows.push({
            kind: "archived",
            label: "archived",
            count: archived.length,
            selectable: true,
            id: "nav:archived",
          });
          if (state.archivedOpen)
            archived.forEach((t) =>
              rows.push({
                kind: "task",
                task: t,
                indent: 0,
                selectable: true,
                id: t.id,
                dim: true,
                label: rowLabel(t, dims),
                assignee: dims.assignee,
              }),
            );
        }
      }
      return rows;
    }

    if (state.focusProject || isProjectsThreadView()) {
      const v = visibleTasks();
      if (v.need.length) {
        pushHeader("section", "NEEDS YOU", v.need.length);
        arranged(v.need, "need");
      }
      if (v.motion.length) pushHeader("section", "IN MOTION", v.motion.length);
      arranged(v.motion, "motion");
      if (v.ready.length || v.inbox.length || !state.searchQuery.trim())
        pushHeader("section", "ON DECK", v.ready.length + v.inbox.length);
      arranged(v.ready, "deck");
      if (v.inbox.length) {
        rows.push({
          kind: "inbox",
          label: "inbox",
          count: v.inbox.length,
          selectable: true,
          id: "nav:inbox",
        });
        // The inbox groups under its own fold, like ON DECK.
        if (state.inboxOpen) arranged(v.inbox, "inbox");
      }
      if (state.drawer) {
        if (v.done.length) pushHeader("section", "DONE", v.done.length);
        v.done.forEach((t) => pushTask(t));
        const archived = archivedInScope();
        if (archived.length) {
          rows.push({
            kind: "archived",
            label: "archived",
            count: archived.length,
            selectable: true,
            id: "nav:archived",
          });
          if (state.archivedOpen)
            archived.forEach((t) =>
              rows.push({
                kind: "task",
                task: t,
                indent: 0,
                selectable: true,
                id: t.id,
                dim: true,
                label: rowLabel(t, dims),
                assignee: dims.assignee,
              }),
            );
        }
      }
      return rows;
    }

    if (state.tab === "projects") {
      for (const name of matchingProjectNames()) {
        const group = state.tasks.filter(
          (t) => (t.project || "desk") === name && !t.archived,
        );
        const open = group.filter((t) => t.status !== "done");
        const onDeck = open.filter(
          (t) => t.status === "ready" || t.status === "open",
        );
        const done = group.filter((t) => t.status === "done");
        rows.push({
          kind: "project",
          label: name,
          project: name,
          needs: open.filter(needsYou).length,
          motion: open.filter(inMotion).length,
          onDeck: onDeck.length,
          done: done.length,
          selectable: true,
          id: `project:${name}`,
        });
        // Project index rows are navigation, not collapsible task groups.
      }
      if (state.drawer) {
        const done = state.tasks
          .filter((t) => t.status === "done" && !t.archived && matchesThread(t))
          .sort(byStatusChange);
        pushHeader("section", "DONE", done.length);
        done.forEach((t) => pushTask(t));
        const archived = archivedInScope();
        if (archived.length) {
          rows.push({
            kind: "archived",
            label: "archived",
            count: archived.length,
            selectable: true,
            id: "nav:archived",
          });
          if (state.archivedOpen)
            archived.forEach((t) =>
              rows.push({
                kind: "task",
                task: t,
                indent: 0,
                selectable: true,
                id: t.id,
                dim: true,
                label: rowLabel(t, dims),
                assignee: dims.assignee,
              }),
            );
        }
      }
      return rows;
    }

    if (state.drawer) {
      const done = state.tasks
        .filter((t) => t.status === "done" && !t.archived && matchesThread(t))
        .sort(byStatusChange);
      pushHeader("section", "DONE", done.length);
      done.forEach((t) => pushTask(t));
      const archived = archivedInScope();
      if (archived.length) {
        rows.push({
          kind: "archived",
          label: "archived",
          count: archived.length,
          selectable: true,
          id: "nav:archived",
        });
        if (state.archivedOpen)
          archived.forEach((t) =>
            rows.push({
              kind: "task",
              task: t,
              indent: 0,
              selectable: true,
              id: t.id,
              dim: true,
              label: rowLabel(t, dims),
              assignee: dims.assignee,
            }),
          );
      }
    }
    return rows;
  }

  function selectableIds(rows) {
    return rows.filter((r) => r.selectable).map((r) => r.id);
  }

  function nearestVisibleId(previous, previousIds, nextIds) {
    if (!nextIds.length) return null;
    if (nextIds.includes(previous)) return previous;
    const index = previousIds.indexOf(previous);
    if (index < 0) return nextIds[0];
    const horizon = Math.max(index, previousIds.length - index - 1);
    for (let distance = 1; distance <= horizon; distance += 1) {
      const before = previousIds[index - distance];
      if (before && nextIds.includes(before)) return before;
      const after = previousIds[index + distance];
      if (after && nextIds.includes(after)) return after;
    }
    return nextIds[Math.min(index, nextIds.length - 1)];
  }

  function ensureSelection(rows, previousRows = null) {
    const ids = selectableIds(rows);
    if (!ids.length) {
      state.selectedId = null;
      return;
    }
    if (!ids.includes(state.selectedId)) {
      state.selectedId = nearestVisibleId(
        state.selectedId,
        previousRows ? selectableIds(previousRows) : [],
        ids,
      );
    }
  }

  // A delete notice leaves its row after a few seconds, like the board's (T240). The token
  // keeps an older timer from clearing a newer notice that happens to read the same.
  const DELETE_NOTICE_MS = 4000;
  function expireDeleteNotice(owner) {
    const token = {};
    owner.deleteNoticeToken = token;
    const message = owner.message;
    setTimeout(() => {
      if (owner.deleteNoticeToken === token && owner.message === message) {
        owner.message = "";
        render();
      }
    }, DELETE_NOTICE_MS);
  }

  function showCopyNotice(message) {
    state.copyNotice = message;
    setTimeout(() => {
      if (state.copyNotice === message) {
        state.copyNotice = "";
        render();
      }
    }, 2000);
    render();
  }

  function copyTaskIdentifier(task) {
    const identifier = `T${task.number}`;
    if (!navigator.clipboard?.writeText) {
      showCopyNotice("copy unavailable");
      return;
    }
    navigator.clipboard
      .writeText(identifier)
      .then(() => showCopyNotice(`copied ${identifier}`))
      .catch(() => showCopyNotice("copy failed"));
  }

  // ── Footers: one row of whole hints, fitted as the app fits them ──
  // An entry: its key, label, and `shed`, how readily it leaves a row too narrow for it (0
  // stays; otherwise the highest goes first, the rightmost among equals). `id` names what a
  // click runs; an entry without one only informs.
  const verb = (key, label, shed, id = null) => ({ key, label, shed, id });
  const HELP = verb("?", "help", 0, "help");
  // Essential like `? help`, but the first to go when even the essentials overflow.
  const COMMANDS = verb(":", "commands", 0, "palette");
  const ADD = verb("+", "add", 1, "capture");
  const OPEN = verb("enter", "open", 0, "open");
  const UNDO = verb("u", "undo", 0, "undo");

  // The status verbs a task's status makes meaningful, in the app's order. `n` picks a task
  // for ON DECK, `o` sends it to the inbox. The demo keeps bare keys (browsers own ctrl).
  function statusVerbs(status) {
    const start = verb("s", "start", 1, "start");
    const next = verb("n", "next", 1, "next");
    const inbox = verb("o", "inbox", 1, "inbox");
    const done = verb("d", "done", 1, "done");
    const block = (label) => verb("b", label, 1, "block");
    return (
      {
        open: [start, next, done],
        ready: [start, inbox, done],
        started: [done, next, inbox, block("block")],
        blocked: [done, block("unblock"), inbox],
        review: [done, block("block"), inbox],
        done: [next, inbox, verb("u", "undo", 1, "undo")],
      }[status] || []
    );
  }

  // The board's verb bar for a seat (the outer board or the project preview): what you are
  // most likely to do next from the cursor, then the way out, then `: commands · ? help`.
  function boardVerbs(form = state) {
    const rows = form === preview ? previewRows() : buildRows();
    const row = rows.find(
      (item) => item.selectable && item.id === form.selectedId,
    );
    // After a delete the bar leads with its undo, while that undo is still the one `u` runs.
    const undo = form.undo?.kind === "delete" ? [UNDO] : [];
    if (form === state && projectsOverview())
      return [...undo, OPEN, verb("/", "search", 1, "search"), COMMANDS, HELP];
    // A header holds the cursor: it folds with ←, unfolds with →, and a sub-header that
    // names a board opens it.
    const folded = headerFolded(row, form);
    if (folded !== null) {
      const opens = row.kind === "group" && groupTargetOpens(row.target);
      return [
        ...undo,
        ...(opens ? [OPEN] : []),
        folded
          ? verb("→", "unfold", 1, "unfold")
          : verb("←", "fold", 1, "fold"),
        ADD,
        COMMANDS,
        HELP,
      ];
    }
    const task = row?.kind === "task" ? row.task : null;
    // The undo seat keeps only the row's first status verb; on an archived row `u`
    // restores that row instead, so the seat stands down there.
    if (undo.length && !task?.archived)
      return [
        UNDO,
        ...(task ? [OPEN, ...statusVerbs(task.status).slice(0, 1)] : []),
        ADD,
        COMMANDS,
        HELP,
      ];
    if (!task) return [COMMANDS, HELP];
    return [
      OPEN,
      ...statusVerbs(task.status),
      // The in-motion and done bars spend that seat on their lifecycle verbs.
      ...(["started", "done"].includes(task.status) ? [] : [ADD]),
      COMMANDS,
      HELP,
    ];
  }

  // The task page's verb bar: edit, the task's own status verbs, the way out, `: commands`.
  // An open editor or an unsaved step session shows its save and cancel keys instead.
  function pageVerbs(task, pageSteps, editing) {
    if (pageSteps.editor)
      return [
        verb("enter", "save step", 0),
        verb("shift+enter", "save all", 1),
        verb("esc", "cancel", 0),
      ];
    if (editing)
      return [
        verb("shift+enter", "save", 0),
        verb("esc", "cancel", 0),
        ...(editing === "notes" ? [verb("enter", "new line", 1)] : []),
      ];
    if (pageSteps.dirty)
      return [
        verb("shift+enter", "save", 0),
        verb("a", "add step", 1),
        verb("esc", "cancel", 0),
        COMMANDS,
      ];
    if (!task) return [verb("esc", "close", 0, "close"), COMMANDS];
    return [
      verb("e", "edit", 0, "edit"),
      ...statusVerbs(task.status),
      verb("esc", "close", 0, "close"),
      COMMANDS,
    ];
  }

  // The short label a hint falls back to when the full row does not fit.
  const compactVerbLabel = (label) =>
    ({ "save step": "step", "add step": "step", "save all": "save" })[label] ||
    label;

  // Which entries a footer row keeps, as the app's fit_verbs decides: at most 7 entries (5
  // below 78 columns), then full labels, then short ones, then one whole entry dropped by
  // `shed` and both measured again. Essentials that still do not fit lose `: commands`, then
  // the padding and the ` · ` separators, then drop from the right. Entries are whole or
  // absent, never cut.
  function fitVerbs(entries, width) {
    const budget = width >= 78 ? 7 : 5;
    const cells = (text) => [...text].length;
    // The app paints a mutating key as `ctrl+<key>`: measure it so, and the demo's bare-key
    // bar sheds exactly what the app's does.
    const keyCells = (key) =>
      cells(key) + (/^[sdobrxaeunfgq]$/.test(key) ? 5 : 0);
    const painted = (kept, compact, tight) =>
      (tight ? 0 : 1) +
      kept.reduce((sum, index) => {
        const { key, label } = entries[index];
        return (
          sum +
          keyCells(key) +
          1 +
          cells(compact ? compactVerbLabel(label) : label)
        );
      }, 0) +
      (tight ? 1 : 3) * Math.max(0, kept.length - 1);
    const shedOne = (kept) => {
      let at = -1;
      kept.forEach((index, position) => {
        const shed = entries[index].shed;
        if (shed > 0 && (at < 0 || shed >= entries[kept[at]].shed))
          at = position;
      });
      if (at >= 0) kept.splice(at, 1);
      return at >= 0;
    };
    // Budget, then full labels, then short ones, then one shed at a time; `kept` is left
    // holding the essentials that still overflow.
    const shedToFit = (kept) => {
      while (kept.length > budget && shedOne(kept));
      for (;;) {
        for (const compact of [false, true])
          if (painted(kept, compact, false) <= width)
            return { kept, compact, tight: false };
        if (!shedOne(kept)) return null;
      }
    };
    const all = entries.map((_, index) => index);
    let kept = [...all];
    let fit = shedToFit(kept);
    if (fit) return fit;
    // Overflowing essentials give up `: commands`, and the fit runs again from the whole
    // row, so a seat shed only to make room for it comes back.
    if (kept.some((index) => entries[index] === COMMANDS)) {
      kept = all.filter((index) => entries[index] !== COMMANDS);
      fit = shedToFit(kept);
      if (fit) return fit;
    }
    while (kept.length && painted(kept, true, true) > width) kept.pop();
    return { kept, compact: true, tight: true };
  }

  // One footer row, fitted to the frame. Entries with an `id` are buttons on `data-{attr}`.
  function verbBar(entries, attr = null) {
    const fit = fitVerbs(entries, terminalColumns());
    return fit.kept
      .map((index) => {
        const entry = entries[index];
        const text = esc(
          `${entry.key} ${fit.compact ? compactVerbLabel(entry.label) : entry.label}`,
        );
        return attr && entry.id
          ? `<button type="button" class="tsk-verb" data-${attr}="${esc(entry.id)}">${text}</button>`
          : `<span>${text}</span>`;
      })
      .join(`<span>${fit.tight ? " " : " · "}</span>`);
  }

  function runVerb(id) {
    if (id === "search") {
      searchOwner().searchPinned = false;
      state.overlay = "search";
    }
    if (id === "open" && state.selectedId) {
      const row = selectedRow();
      if (row?.kind === "project") openProject(row.project);
      else if (row?.kind === "group") openGroupTarget(row.target);
      else openFullPage();
    }
    if (id === "fold" || id === "unfold")
      foldHeader(selectedRow(), id === "fold");
    if (id === "capture") openQuickAdd();
    if (id === "help") {
      state.overlay = "help";
      state.helpQ = "";
    }
    if (id === "palette") {
      state.overlay = "palette";
      state.paletteQ = "";
      state.paletteI = 0;
    }
    if (id === "start") primaryVerb();
    if (id === "next") setStatus("ready");
    if (id === "inbox") setStatus("open");
    if (id === "done") setStatus("done");
    if (id === "block") toggleBlock();
    if (id === "undo") undoDelete();
    if (id === "file") fileSelected();
  }

  // A status command acts on the task the keys belong to: the project preview's when it
  // owns them, as the app's palette acts on its focused column.
  const paletteStatus = (status) =>
    projectsPreviewFocused() || projectsPreviewPage()
      ? previewSetStatus(status)
      : setStatus(status);

  function matchesSubsequence(text, query) {
    if (!query) return true;
    const hay = text.toLowerCase();
    let i = 0;
    for (const ch of query) {
      i = hay.indexOf(ch, i);
      if (i < 0) return false;
      i += 1;
    }
    return true;
  }

  function paletteCommands() {
    const q = state.paletteQ.trim().toLowerCase();
    const previewActive = projectsPreviewFocused() || projectsPreviewPage();
    const activeTask = previewActive ? previewTask() : selectedTask();
    const activeSteps = previewActive ? previewSteps : steps;
    const activeDrawer = previewActive ? preview.drawer : state.drawer;
    const all = [
      { id: "capture", label: "add task", run: () => openQuickAdd() },
      {
        id: "undo",
        label: "undo",
        run: () => (previewActive ? previewUndoDelete() : undoDelete()),
      },
      {
        id: "drawer",
        label: activeDrawer ? "hide done drawer" : "show done drawer",
        run: () => {
          if (previewActive) {
            clearMarks(preview);
            preview.drawer = !preview.drawer;
            ensurePreviewSelection();
          } else {
            clearMarks();
            state.drawer = !state.drawer;
          }
        },
      },
      {
        id: "help",
        label: "show all keys",
        run: () => {
          state.overlay = "help";
          state.helpQ = "";
        },
      },
      { id: "reset", label: "reset demo", run: resetDemo },
    ];
    if (activeTask && (!projectsOverview() || previewActive)) {
      all.push(
        {
          id: "open",
          label: "set status: open",
          run: () => paletteStatus("open"),
        },
        {
          id: "ready",
          label: "set status: ready",
          run: () => paletteStatus("ready"),
        },
        {
          id: "started",
          label: "set status: started",
          run: () => paletteStatus("started"),
        },
        {
          id: "blocked",
          label: "set status: blocked",
          run: () => paletteStatus("blocked"),
        },
        {
          id: "review",
          label: "set status: review",
          run: () => paletteStatus("review"),
        },
        {
          id: "done",
          label: "set status: done",
          run: () => paletteStatus("done"),
        },
        {
          id: "notes",
          label: "edit notes",
          run: () => {
            if (previewActive) openPreviewTaskPage("notes");
            else openFullPage("notes");
          },
        },
        {
          id: "delete",
          label: "delete task",
          run: () =>
            previewActive ? previewDeleteSelected() : deleteSelected(),
        },
      );
    }
    if (
      (taskFocus() || projectsPreviewPage()) &&
      activeTask &&
      activeSteps.selected &&
      !activeSteps.editor
    ) {
      all.push(
        {
          id: "step-up",
          label: "move step up",
          run: () => {
            activeSteps.shift(activeTask, -1);
          },
        },
        {
          id: "step-down",
          label: "move step down",
          run: () => {
            activeSteps.shift(activeTask, 1);
          },
        },
      );
    }
    all.push(
      { id: "desk", label: "go desk", run: () => goTab("desk") },
      { id: "projects", label: "go projects", run: () => goTab("projects") },
      {
        id: "project",
        label: "go last project",
        run: () => goTab("project"),
      },
    );
    if (!projectsOverview() || projectsPreviewFocused()) {
      all.push(
        {
          id: "group-by",
          label: "group by…",
          run: () => openLayoutPicker("group"),
        },
        {
          id: "sort-by",
          label: "sort by…",
          run: () => openLayoutPicker("sort"),
        },
        {
          id: "fold",
          label: "fold / unfold group",
          run: () =>
            foldCursorGroup(projectsPreviewFocused() ? preview : state),
        },
        {
          id: "messages",
          label: state.messagesHidden
            ? "show agent messages"
            : "hide agent messages",
          run: toggleMessages,
        },
      );
    } else if (projectsOverview()) {
      all.push({
        id: "sort-by",
        label: "sort by…",
        run: () => openLayoutPicker("sort"),
      });
    }
    if (!state.focusProject && state.tab === "projects") {
      all.push({ id: "groups", label: "toggle groups", run: toggleAllGroups });
    }
    return all.filter(
      (c) =>
        !q || matchesSubsequence(c.label, q) || matchesSubsequence(c.id, q),
    );
  }

  // Put a task back exactly as `saved` was: fields added since (a status time, a trail
  // entry) go too, or an undone task keeps its new place in the list.
  function restoreTask(live, saved) {
    for (const key of Object.keys(live)) if (!(key in saved)) delete live[key];
    Object.assign(live, saved);
  }

  // `kind` is "delete" for a delete, whose undo the verb bar then offers first.
  function rememberUndo(form, tasks, kind = "change") {
    form.undo = {
      kind,
      items: tasks.map((task) => ({
        task: { ...task },
        index: state.tasks.indexOf(task),
      })),
    };
  }

  function flashTasks(tasks) {
    const last = tasks.at(-1);
    if (!last) return;
    state.flashId = last.id;
    setTimeout(() => {
      if (state.flashId === last.id) {
        state.flashId = null;
        render();
      }
    }, 420);
  }

  // What a block or review waits on, from its stored spelling: you (no `on`), `task:N`,
  // `agent:name`, or `other:text`. `label` is what a row paints: `T14`, `@pi`, or the text.
  function blockOn(block) {
    const on = block?.on || "you";
    if (on === "you") return { kind: "you", label: "you" };
    const split = on.indexOf(":");
    const kind = split < 0 ? "other" : on.slice(0, split);
    const value = on.slice(split + 1);
    if (kind === "task")
      return { kind, number: Number(value), label: `T${value}` };
    if (kind === "agent") return { kind, label: `@${value}` };
    return { kind: "other", label: value };
  }
  const isReview = (block) => block?.kind === "review";
  // The task's open block or review record, when it matches the status.
  function openBlock(task) {
    if (task.status !== "blocked" && task.status !== "review") return null;
    const block = task.block;
    return block && isReview(block) === (task.status === "review")
      ? block
      : null;
  }
  const liveTask = (number) =>
    state.tasks.find((task) => task.number === number);
  // Where a blocked or review task waits: on you, elsewhere (an agent, other text, or an
  // unfinished task), or on a task that is now done or gone. Null for any other status.
  function blockWait(task) {
    if (task.status !== "blocked" && task.status !== "review") return null;
    const on = blockOn(task.block);
    if (on.kind === "you") return { kind: "you" };
    if (on.kind !== "task") return { kind: "elsewhere" };
    const blocker = liveTask(on.number);
    if (!blocker) return { kind: "gone", number: on.number };
    if (blocker.status === "done") return { kind: "done", number: on.number };
    return { kind: "elsewhere" };
  }
  // NEEDS YOU holds blocks and reviews on you; one waiting elsewhere rides in IN MOTION.
  const needsYou = (task) =>
    ["you", "done", "gone"].includes(blockWait(task)?.kind);
  const inMotion = (task) =>
    task.status === "started" || blockWait(task)?.kind === "elsewhere";
  // The prerequisites a task still waits on: live tasks not yet done.
  const waitingAfter = (task) =>
    (task.after || []).filter((number) => {
      const prerequisite = liveTask(number);
      return prerequisite && prerequisite.status !== "done";
    });
  // The tasks that run after this one, by number.
  const beforeNumbers = (task) =>
    state.tasks
      .filter((other) => (other.after || []).includes(task.number))
      .map((other) => other.number)
      .sort((a, b) => a - b);
  const taskList = (numbers) =>
    numbers.map((number) => `T${number}`).join(", ");
  // A multi-line field on one line, as the peek shows it.
  const oneLine = (text) => String(text).replace(/[\n\r]/g, " ");
  const CHECK_GLYPH = { open: "○", passed: "✓", failed: "✗" };

  // The status words a peek and a task page lead with: who a block or review waits on and
  // since when, a finished or deleted blocker to unblock, or what a backlog task runs after.
  function statusLine(task) {
    if (task.status === "done") return "";
    const wait = blockWait(task);
    if (!wait) {
      const waiting = waitingAfter(task);
      if (!waiting.length || !["ready", "open"].includes(task.status))
        return "";
      const list = waiting.map(
        (number) => `T${number} (${liveTask(number).status})`,
      );
      return `after ${list.join(", ")}`;
    }
    const block = openBlock(task);
    const review = task.status === "review";
    // Who raised it and since when stay, whoever it waits on.
    const asker = block?.by && block.by !== "you" ? `@${block.by} ` : "";
    const since = age(block?.at ?? statusAt(task));
    if (wait.kind === "you") {
      const what = review ? "needs your review" : "blocked on you";
      return `${asker}${what} · ${since}`;
    }
    if (wait.kind === "done")
      return `T${wait.number} is done · unblock it · ${age(statusAt(liveTask(wait.number)))}`;
    // A deleted task leaves the demo's board entirely, so there is no age to show.
    if (wait.kind === "gone") return `T${wait.number} was deleted · unblock it`;
    const on = block ? blockOn(block).label : "";
    const what = review ? `needs a review from ${on}` : `blocked on ${on}`;
    return `${asker}${what} · ${since}`;
  }

  // The dim line a peek opens with. An archived task says nothing.
  const liveLine = (task) => (task.archived ? "" : statusLine(task));

  // The dim line under a board row, only for what is addressed to you: the asker's own words
  // on a block or review on you (`@claude: <needs> · 1m`, the why when there are no needs,
  // what was done for a review), or a finished or deleted blocker to unblock. A row waiting
  // elsewhere says so in its label instead.
  function rowLiveLine(task) {
    if (task.archived || task.status === "done") return "";
    const wait = blockWait(task);
    if (!wait || wait.kind === "elsewhere") return "";
    if (wait.kind !== "you") return statusLine(task);
    const block = openBlock(task);
    if (!block) return "";
    const message = oneLine(
      (isReview(block) ? block.done : block.needs || block.why) || "",
    ).trim();
    if (!message) return "";
    const asker = block.by && block.by !== "you" ? `@${block.by}: ` : "";
    return `${asker}${message} · ${age(block.at ?? statusAt(task))}`;
  }

  // Where a row stands in a chain, leading its label: what a block or review waiting elsewhere
  // waits on (`waiting on @pi`, `@pi reviewing`), `after T13` for a backlog task with
  // unfinished prerequisites, then `before T14` for unfinished tasks that run after it.
  function rowWaitLabel(task) {
    if (task.archived || task.status === "done") return "";
    const parts = [];
    const block =
      blockWait(task)?.kind === "elsewhere" ? openBlock(task) : null;
    if (block) {
      const on = blockOn(block).label;
      parts.push(isReview(block) ? `${on} reviewing` : `waiting on ${on}`);
    }
    const waiting = waitingAfter(task);
    if (waiting.length && ["ready", "open"].includes(task.status))
      parts.push(`after ${taskList(waiting)}`);
    const before = beforeNumbers(task).filter(
      (number) => liveTask(number)?.status !== "done",
    );
    if (before.length) parts.push(`before ${taskList(before)}`);
    return parts.join(" · ");
  }
  // A row's label: its chain lead, then its `#thread · project`, then `✉` when the
  // message line under it is hidden.
  const fullRowLabel = (task, label) =>
    [
      rowWaitLabel(task),
      stepProgress(task),
      label,
      state.messagesHidden && rowLiveLine(task) ? "✉" : "",
    ]
      .filter(Boolean)
      .join(" · ");

  // Hide or show every board row's message line.
  function toggleMessages() {
    state.messagesHidden = !state.messagesHidden;
    state.message = state.messagesHidden
      ? "agent messages hidden"
      : "agent messages shown";
  }

  // A block's or review's peek lines: the live line, then why and `Decide:` the options (or
  // the needs), or what was done and the checks. Empty for any other task.
  function peekBlockLines(task) {
    const block = openBlock(task);
    if (!block) return [];
    const lines = [];
    const live = liveLine(task);
    if (live) lines.push(live);
    if (isReview(block)) {
      if (block.done) lines.push(oneLine(block.done));
      if (block.checks?.length)
        lines.push(
          block.checks
            .map(
              (check) =>
                `${CHECK_GLYPH[check.state || "open"]} ${oneLine(check.text)}`,
            )
            .join("   "),
        );
      return lines;
    }
    if (block.why) lines.push(oneLine(block.why));
    if (block.options?.length)
      lines.push(`Decide: ${block.options.map(oneLine).join(" · ")}`);
    else if (block.needs) lines.push(oneLine(block.needs));
    return lines;
  }

  // The peek's links: `after T13 · started, T14 · done`, then `before T15`.
  function afterPeekLines(task) {
    const lines = [];
    const after = (task.after || [])
      .map(liveTask)
      .filter(Boolean)
      .map(
        (prerequisite) => `T${prerequisite.number} · ${prerequisite.status}`,
      );
    if (after.length) lines.push(`after ${after.join(", ")}`);
    const before = beforeNumbers(task);
    if (before.length) lines.push(`before ${taskList(before)}`);
    return lines;
  }

  // The open peek under a row, `columns` wide: a block's or review's lines and the task's
  // links, then up to five note lines (none under a block or review), then the metadata
  // footer. Shared by the board and the project preview.
  function peekHtml(task, columns, rowLabelText, showAssignee = true) {
    const blockLines = peekBlockLines(task);
    const linkLines = [...blockLines, ...afterPeekLines(task)].flatMap((line) =>
      wrapText(line, columns - 7),
    );
    const noteLines = blockLines.length
      ? []
      : wrapText((task.notes || "").trim() || "no notes yet", columns - 7);
    // The footer: `@assignee` (unless the filter, `@name` View, or an assignee sub-header
    // already says it), the base, then the row's own `#thread · project` label.
    const label = [
      task.assignee && showAssignee ? `@${task.assignee}` : "",
      task.base ? `⎇ ${task.base}` : "",
      rowLabelText || "",
    ]
      .filter(Boolean)
      .join(" · ");
    return [
      ...[...linkLines, ...noteLines.slice(0, 5)].map(
        (line) => `<div class="tsk-peek dim">    │ ${esc(line)}</div>`,
      ),
      ...(noteLines.length > 5
        ? [
            `<div class="tsk-peek dim">    │ … ${noteLines.length - 5} more lines</div>`,
          ]
        : []),
      ...(label
        ? wrapText(label, columns - 9).map(
            (line, i) =>
              `<div class="tsk-attribution dim">${i ? "       " : "    └─ "}${esc(line)}</div>`,
          )
        : [`<div class="tsk-peek dim">    └</div>`]),
    ].join("");
  }

  // A row with a live line or an open peek under it carries a dim `│` in the `└` column
  // beside each wrapped title line, padded to the prefix so the title keeps its column.
  function liveGutter(hanging, titleLines, prefixCells) {
    if (!hanging) return "";
    return titleLines
      .slice(1)
      .map(
        () =>
          `\n    <span class="dim">│</span>${" ".repeat(Math.max(0, prefixCells - 5))}`,
      )
      .join("");
  }

  // The live line inside its row's button (a click on it acts on the task), `columns` wide.
  function liveHtml(task, columns) {
    const live = state.messagesHidden ? "" : rowLiveLine(task);
    if (!live) return "";
    return `<span class="tsk-live dim">${wrapText(live, columns - 9)
      .map(
        (line, i) =>
          `<span class="tsk-live-line">${i ? "       " : "    └─ "}${esc(line)}</span>`,
      )
      .join("")}</span>`;
  }

  // Set `status` on `tasks` for a seat. A status change closes the open block or review. A
  // done starts each ready, unarchived task whose last unfinished prerequisite it was, as the
  // app does, and the done's undo brings both back. Returns the tasks set.
  function changeStatus(form, tasks, status) {
    const changed = tasks.filter((task) => task.status !== status);
    const finishing = new Set(
      status === "done" ? changed.map((task) => task.number) : [],
    );
    const released = state.tasks.filter(
      (task) =>
        task.status === "ready" &&
        !task.archived &&
        !changed.includes(task) &&
        (task.after || []).some((number) => finishing.has(number)) &&
        waitingAfter(task).every((number) => finishing.has(number)),
    );
    if (status === "done" && changed.length)
      rememberUndo(form, [...changed, ...released]);
    for (const task of changed) {
      logStatus(task, status);
      delete task.block;
    }
    for (const task of released) logStatus(task, "started");
    return changed;
  }

  function setStatus(status) {
    const changed = changeStatus(state, targetTasks(), status);
    clearMarks();
    state.pendingDelete = null;
    state.message = "";
    flashTasks(changed);
  }

  function goTab(tab) {
    if (steps.dirty || steps.editor || previewHasUnsavedWork()) return;
    clearMarks();
    clearMarks(preview);
    state.threadFilter = null;
    state.assigneeFilter = null;
    state.tab = tab;
    state.focusProject = tab === "project" ? state.selectedProject : null;
    state.searchQuery = "";
    state.searchPinned = false;
    state.peekId = null;
    state.overlay = null;
    state.quickOwner = "outer";
    state.stage = "board";
    state.stageOrigin = null;
    dropProjectPreview();
  }

  function openProject(name) {
    if (steps.dirty || steps.editor || previewHasUnsavedWork()) return;
    clearMarks();
    clearMarks(preview);
    if (!name || name === "desk") {
      goTab("desk");
      return;
    }
    state.threadFilter = null;
    state.assigneeFilter = null;
    state.selectedProject = name;
    state.focusProject = name;
    state.tab = "project";
    state.searchQuery = "";
    state.searchPinned = false;
    state.peekId = null;
    state.overlay = null;
    state.quickOwner = "outer";
    state.stage = "board";
    state.stageOrigin = null;
    dropProjectPreview();
  }

  function selectedRow() {
    return (
      buildRows().find(
        (row) => row.selectable && row.id === state.selectedId,
      ) || null
    );
  }

  function dropProjectPreview() {
    preview.project = null;
    preview.selectedId = null;
    preview.markMode = false;
    preview.markedIds.clear();
    preview.pendingDelete = null;
    preview.pendingDeleteBulk = false;
    preview.threadFilter = null;
    preview.assigneeFilter = null;
    preview.peekId = null;
    preview.drawer = false;
    preview.archivedOpen = false;
    preview.inboxOpen = true;
    preview.page = false;
    preview.editField = null;
    preview.editDraft = "";
    preview.undo = null;
    preview.lastClick = 0;
    preview.message = "";
    preview.searchQuery = "";
    preview.searchPinned = false;
    previewSteps.reset();
  }

  function bindProjectPreview() {
    if (!projectsOverview()) return false;
    const row = selectedRow();
    const project = row?.kind === "project" ? row.project : null;
    if (!project) {
      dropProjectPreview();
      return false;
    }
    if (preview.project === project) {
      ensurePreviewSelection();
      return true;
    }
    if (previewHasUnsavedWork()) {
      preview.message = "save or cancel edits before switching tasks";
      return false;
    }
    dropProjectPreview();
    preview.project = project;
    ensurePreviewSelection();
    return true;
  }

  function openProjectPreview() {
    if (!projectsOverview() || !isWideSplit() || state.stage !== "board")
      return false;
    if (!bindProjectPreview()) return false;
    state.stage = "split";
    return true;
  }

  function moveProjectCursor(delta) {
    const ids = selectableIds(buildRows());
    if (!ids.length) return;
    let i = ids.indexOf(state.selectedId);
    if (i < 0) i = 0;
    const next = ids[(i + delta + ids.length) % ids.length];
    const row = buildRows().find((item) => item.id === next);
    if (row?.kind !== "project") return;
    if (
      projectsPreviewActive() &&
      preview.project !== row.project &&
      !bindProjectPreviewFor(row.project)
    )
      return;
    state.selectedId = next;
    if (isWideSplit()) {
      if (state.stage === "board") openProjectPreview();
      else if (projectsPreviewActive()) bindProjectPreview();
    }
  }

  function bindProjectPreviewFor(project) {
    if (preview.project === project) return true;
    if (previewHasUnsavedWork()) {
      preview.message = "save or cancel edits before switching tasks";
      return false;
    }
    const row = buildRows().find(
      (item) => item.kind === "project" && item.project === project,
    );
    if (!row) return false;
    dropProjectPreview();
    preview.project = project;
    ensurePreviewSelection();
    return true;
  }

  // Shift+F: fold every group in view when any is open, else unfold them all.
  function toggleAllGroups() {
    foldAllGroups(projectsPreviewFocused() ? preview : state);
  }

  function resetDemo() {
    state.tasks = freshTasks();
    state.nextNumber = nextNumberFor(state.tasks);
    state.threadFilter = null;
    state.assigneeFilter = null;
    state.filterTab = "threads";
    state.deskFilter = { thread: null, project: null, assignee: null };
    state.deskFilterTab = "threads";
    state.layouts = {
      desk: freshLayout(),
      project: freshLayout(),
      thread: freshLayout(),
      assignee: freshLayout(),
    };
    state.layoutOwner = "outer";
    preview.layout = freshLayout();
    state.projectView = null;
    state.filterI = 0;
    state.tab = "desk";
    state.selectedProject = launchProject();
    state.focusProject = null;
    state.searchQuery = "";
    state.searchPinned = false;
    state.selectedId = null;
    state.markMode = false;
    state.markedIds = new Set();
    state.pendingDelete = null;
    state.pendingDeleteBulk = false;
    state.message = "";
    state.peekId = null;
    state.drawer = false;
    state.archivedOpen = false;
    state.inboxOpen = true;
    state.overlay = null;
    state.draft = "";
    state.refuse = "";
    state.quickExpanded = false;
    state.capture = null;
    state.quickStage = null;
    state.quickOwner = "outer";
    state.copyNotice = "";
    state.undo = null;
    state.stage = "board";
    state.stageOrigin = null;
    dropProjectPreview();
  }

  function openQuickAdd(owner = "outer") {
    state.overlay = "quick";
    state.quickOwner = owner;
    state.draft = "";
    state.refuse = "";
    state.quickExpanded = false;
    state.capture = null;
    state.quickStage = null;
  }

  function captureDirectives(raw) {
    const parts = String(raw).trim().split(/\s+/).filter(Boolean);
    const tokens = new Set(["!p", "!t", "!a", "!b", "!d", "!w"]);
    const directives = [];
    for (let i = 0; i < parts.length; i += 1) {
      if (!tokens.has(parts[i])) continue;
      directives.push(parts[i]);
      const next = parts[i + 1];
      if (next && !tokens.has(next) && !next.startsWith("#")) {
        directives.push(next);
        i += 1;
      }
    }
    return directives;
  }

  function refuseAfter(after) {
    for (const number of after || []) {
      const task = state.tasks.find((entry) => entry.number === number);
      if (!task) return `T${number} is not on the board`;
      if (task.status === "done") return `T${number} is already done`;
    }
    return "";
  }

  function expandQuickAdd() {
    const parsed = parseCapture(state.draft, fallbackProject());
    if (parsed.refuse) {
      state.refuse = parsed.refuse;
      return false;
    }
    const afterRefuse = refuseAfter(parsed.after);
    if (afterRefuse) {
      state.refuse = afterRefuse;
      return false;
    }
    const now = clock();
    state.capture = {
      id: "capture-draft",
      number: state.nextNumber,
      title: parsed.title,
      notes: "",
      steps: [],
      thread: parsed.thread === undefined ? null : parsed.thread,
      project: parsed.project,
      assignee: parsed.assignee === undefined ? null : parsed.assignee,
      base: parsed.base === undefined ? null : parsed.base,
      due: parsed.due ?? null,
      after: [...(parsed.after || [])],
      status: "open",
      createdAt: now,
      updatedAt: now,
      rawDraft: state.draft,
    };
    state.quickExpanded = true;
    state.refuse = "";
    if (state.quickOwner === "preview") {
      preview.page = true;
      preview.editField = "notes";
      preview.editDraft = "";
      previewSteps.bind(state.capture);
    } else {
      state.quickStage = state.stage;
      state.stage = "page";
      state.editField = "notes";
      state.editDraft = "";
      steps.bind(state.capture);
    }
    return true;
  }

  function collapseQuickAdd() {
    const capture = state.capture;
    if (capture) {
      persistPageText(
        state.quickOwner === "preview" ? preview : state,
        capture,
      );
      state.draft = [capture.title, ...captureDirectives(capture.rawDraft)]
        .filter(Boolean)
        .join(" ");
    }
    state.quickExpanded = false;
    state.capture = null;
    state.refuse = "";
    if (state.quickOwner === "preview") {
      preview.page = false;
      preview.editField = null;
      preview.editDraft = "";
      previewSteps.reset();
    } else {
      state.stage = state.quickStage || "board";
      state.editField = null;
      state.editDraft = "";
      steps.reset();
    }
    state.quickStage = null;
  }

  function saveExpandedDraft() {
    const capture = state.capture;
    if (!capture) return false;
    persistPageText(state.quickOwner === "preview" ? preview : state, capture);
    const title = capture.title.trim();
    if (!title) {
      state.refuse = "title needed";
      return false;
    }
    const afterRefuse = refuseAfter(capture.after);
    if (afterRefuse) {
      state.refuse = afterRefuse;
      return false;
    }
    const owner = state.quickOwner;
    const id = `n${state.nextId++}`;
    const now = clock();
    const task = {
      ...capture,
      id,
      number: state.nextNumber++,
      title,
      assignee: capture.assignee ?? null,
      base: capture.base ?? null,
      after: [...(capture.after || [])],
      steps: structuredClone(capture.steps),
      createdAt: now,
      updatedAt: now,
    };
    delete task.rawDraft;
    state.tasks.unshift(task);
    state.quickExpanded = false;
    state.capture = null;
    state.overlay = null;
    state.quickOwner = "outer";
    state.quickStage = null;
    state.refuse = "";
    if (owner === "preview") {
      preview.selectedId = id;
      preview.editField = null;
      preview.editDraft = "";
      previewSteps.reset();
      preview.page = false;
    } else {
      state.selectedId = id;
      state.editField = null;
      state.editDraft = "";
      steps.reset();
      state.stage = "page";
    }
    return true;
  }

  function runHint(id) {
    const add = document.getElementById("tsk-add");
    if (add) state.draft = add.value;
    if (state.overlay === "quick" && !state.quickExpanded) {
      if (id === "save") saveDraft(false);
      else if (id === "details") expandQuickAdd();
      else if (id === "close") {
        state.overlay = null;
        state.quickOwner = "outer";
        state.refuse = "";
        frame.focus();
      } else return false;
      return true;
    }
    if (state.overlay === "quick" && state.quickExpanded) {
      if (id === "save-expanded") saveExpandedDraft();
      else if (id === "next-field")
        movePageFocus(false, state.quickOwner === "preview");
      else if (id === "collapse") collapseQuickAdd();
      else return false;
      return true;
    }
    if (state.overlay === "search") {
      const owner = searchOwner();
      if (id === "pin") {
        pinSearch(owner);
        state.overlay = null;
      } else if (id === "close") {
        updateSearchQuery(owner, "");
        owner.searchPinned = false;
        state.overlay = null;
      } else return false;
      return true;
    }
    return false;
  }

  function saveDraft(stay) {
    const owner = state.quickOwner === "preview" ? "preview" : "outer";
    const parsed = parseCapture(state.draft, fallbackProject());
    if (parsed.refuse) {
      state.refuse = parsed.refuse;
      return false;
    }
    const afterRefuse = refuseAfter(parsed.after);
    if (afterRefuse) {
      state.refuse = afterRefuse;
      return false;
    }
    if (!parsed.title) {
      state.refuse = "title needed";
      return false;
    }
    const id = `n${state.nextId++}`;
    const now = clock();
    const task = {
      id,
      number: state.nextNumber++,
      title: parsed.title,
      notes: "",
      status: "open",
      project: parsed.project,
      thread: parsed.thread === undefined ? null : parsed.thread,
      assignee: parsed.assignee === undefined ? null : parsed.assignee,
      base: parsed.base === undefined ? null : parsed.base,
      due: parsed.due ?? null,
      after: [...(parsed.after || [])],
      createdAt: now,
      updatedAt: now,
    };
    state.tasks.unshift(task);
    if (owner === "preview") {
      preview.selectedId = id;
      preview.peekId = null;
      preview.message = "";
    } else {
      state.selectedId = id;
    }
    state.flashId = id;
    state.refuse = "";
    state.draft = "";
    if (!stay) {
      state.overlay = null;
      state.quickOwner = "outer";
    }
    setTimeout(() => {
      if (state.flashId === id) {
        state.flashId = null;
        render();
      }
    }, 420);
    return true;
  }

  function fileSelected() {
    const tasks = targetTasks();
    if (!tasks.length) return;
    // One undo step for the whole set: u right after brings it back.
    rememberUndo(state, tasks);
    for (const task of tasks) task.archived = !task.archived;
    clearMarks();
    state.pendingDelete = null;
    state.message = "";
    state.peekId = null;
  }

  function deleteSelected() {
    const tasks = state.pendingDelete
      ? state.pendingDelete.map(taskById).filter(Boolean)
      : targetTasks();
    if (!tasks.length) return;
    const bulk = state.pendingDelete
      ? state.pendingDeleteBulk
      : state.markedIds.size > 0;
    const ids = tasks.map((task) => task.id).sort();
    const signature = ids.join("\n");
    if (
      !state.pendingDelete ||
      state.pendingDelete.slice().sort().join("\n") !== signature
    ) {
      state.pendingDelete = ids;
      state.pendingDeleteBulk = bulk;
      clearMarks();
      state.message = bulk
        ? `press x again to delete ${tasks.length} ${tasks.length === 1 ? "task" : "tasks"}`
        : "press x again to delete";
      return;
    }
    rememberUndo(state, tasks, "delete");
    const idSet = new Set(ids);
    state.tasks = state.tasks.filter((task) => !idSet.has(task.id));
    state.pendingDelete = null;
    state.pendingDeleteBulk = false;
    clearMarks();
    state.message = bulk
      ? `deleted ${tasks.length} ${tasks.length === 1 ? "task" : "tasks"} · u undo`
      : `Deleted T${tasks[0].number} "${tasks[0].title}" · u undo`;
    expireDeleteNotice(state);
    state.peekId = null;
  }

  function undoDelete() {
    clearMarks();
    state.pendingDelete = null;
    if (!state.undo) return;
    for (const { task, index } of state.undo.items
      .slice()
      .sort((a, b) => a.index - b.index)) {
      const live = taskById(task.id);
      if (live) restoreTask(live, task);
      else state.tasks.splice(Math.min(index, state.tasks.length), 0, task);
    }
    state.selectedId = state.undo.items[0]?.task.id || state.selectedId;
    state.undo = null;
    state.message = "";
  }

  function toggleBlock() {
    const tasks = targetTasks();
    if (!state.markedIds.size && tasks[0]?.status === "done") return;
    const status =
      tasks.length && tasks.every((task) => task.status === "blocked")
        ? "ready"
        : "blocked";
    setStatus(status);
  }

  function toggleReview() {
    const tasks = targetTasks();
    if (!state.markedIds.size && tasks[0]?.status === "done") return;
    const status =
      tasks.length && tasks.every((task) => task.status === "review")
        ? "ready"
        : "review";
    setStatus(status);
  }

  // Start the open, ready, and blocked tasks among `tasks`; a blocked task's block closes.
  // Returns the started tasks and the status row's line: a marked set's skipped done tasks,
  // or why the one cursor task cannot start.
  function startTasks(tasks, bulk) {
    const changed = tasks.filter((task) =>
      ["open", "ready", "blocked"].includes(task.status),
    );
    const skippedDone = tasks.filter((task) => task.status === "done").length;
    for (const task of changed) {
      logStatus(task, "started");
      delete task.block;
    }
    const refused = !bulk && !changed.length ? tasks[0] : null;
    const message = refused
      ? refused.status === "review"
        ? `T${refused.number} is in review: r or the task page`
        : refused.status === "done"
          ? `T${refused.number} is done: n or o reopens it`
          : `T${refused.number} is already started`
      : bulk && skippedDone
        ? `started ${changed.length} · skipped ${skippedDone} done (n or o reopens them)`
        : "";
    return { changed, message };
  }

  function primaryVerb() {
    const bulk = state.markMode && state.markedIds.size > 0;
    const { changed, message } = startTasks(targetTasks(), bulk);
    clearMarks();
    state.pendingDelete = null;
    state.message = message;
    flashTasks(changed);
  }

  function previewSetStatus(status) {
    const changed = changeStatus(preview, targetTasks(preview), status);
    clearMarks(preview);
    preview.pendingDelete = null;
    preview.message = "";
    flashTasks(changed);
  }

  function previewToggleBlock() {
    const tasks = targetTasks(preview);
    if (!preview.markedIds.size && tasks[0]?.status === "done") return;
    previewSetStatus(
      tasks.length && tasks.every((task) => task.status === "blocked")
        ? "ready"
        : "blocked",
    );
  }

  function previewToggleReview() {
    const tasks = targetTasks(preview);
    if (!preview.markedIds.size && tasks[0]?.status === "done") return;
    previewSetStatus(
      tasks.length && tasks.every((task) => task.status === "review")
        ? "ready"
        : "review",
    );
  }

  function previewPrimaryVerb() {
    const bulk = preview.markMode && preview.markedIds.size > 0;
    const { changed, message } = startTasks(targetTasks(preview), bulk);
    clearMarks(preview);
    preview.pendingDelete = null;
    preview.message = message;
    flashTasks(changed);
  }

  function previewFileSelected() {
    const tasks = targetTasks(preview);
    if (!tasks.length) return;
    rememberUndo(preview, tasks);
    for (const task of tasks) task.archived = !task.archived;
    clearMarks(preview);
    preview.pendingDelete = null;
    preview.message = "";
    preview.peekId = null;
  }

  function previewDeleteSelected() {
    const tasks = preview.pendingDelete
      ? preview.pendingDelete.map(taskById).filter(Boolean)
      : targetTasks(preview);
    if (!tasks.length) return;
    const bulk = preview.pendingDelete
      ? preview.pendingDeleteBulk
      : preview.markedIds.size > 0;
    const ids = tasks.map((task) => task.id).sort();
    if (!preview.pendingDelete) {
      preview.pendingDelete = ids;
      preview.pendingDeleteBulk = bulk;
      clearMarks(preview);
      preview.message = bulk
        ? `press x again to delete ${tasks.length} ${tasks.length === 1 ? "task" : "tasks"}`
        : "press x again to delete";
      return;
    }
    rememberUndo(preview, tasks, "delete");
    const idSet = new Set(ids);
    state.tasks = state.tasks.filter((task) => !idSet.has(task.id));
    preview.pendingDelete = null;
    preview.pendingDeleteBulk = false;
    clearMarks(preview);
    preview.message = bulk
      ? `deleted ${tasks.length} ${tasks.length === 1 ? "task" : "tasks"} · u undo`
      : `Deleted T${tasks[0].number} "${tasks[0].title}" · u undo`;
    expireDeleteNotice(preview);
    preview.peekId = null;
  }

  function previewUndoDelete() {
    clearMarks(preview);
    preview.pendingDelete = null;
    if (!preview.undo) return;
    for (const { task, index } of preview.undo.items
      .slice()
      .sort((a, b) => a.index - b.index)) {
      const live = taskById(task.id);
      if (live) restoreTask(live, task);
      else state.tasks.splice(Math.min(index, state.tasks.length), 0, task);
    }
    preview.selectedId = preview.undo.items[0]?.task.id || preview.selectedId;
    preview.undo = null;
    preview.message = "";
  }

  function movePreview(delta) {
    if (previewHasUnsavedWork()) return;
    preview.pendingDelete = null;
    preview.message = "";
    const ids = previewSelectableIds();
    if (!ids.length) return;
    let i = ids.indexOf(preview.selectedId);
    if (i < 0) i = 0;
    preview.selectedId = ids[(i + delta + ids.length) % ids.length];
    preview.peekId = null;
  }

  function openPreviewTaskPage(editField = null) {
    const task = previewTask();
    if (!task) return;
    // A page opening fresh collapses its trail; an edit on the open page keeps it.
    if (!preview.page) previewSteps.trailOpen = false;
    preview.page = true;
    preview.editField = editField;
    preview.editDraft =
      editField === "title"
        ? task.title
        : editField === "notes"
          ? task.notes || ""
          : "";
    previewSteps.bind(task);
  }

  function leavePreviewTaskPage() {
    previewSteps.reset();
    preview.page = false;
    preview.editField = null;
    preview.editDraft = "";
  }

  function commitPreviewEdit() {
    const task = previewTask();
    if (!task || !preview.editField) return;
    if (preview.editField === "title") {
      const title = preview.editDraft.trim();
      if (title) task.title = title;
    } else {
      task.notes = preview.editDraft;
    }
    task.updatedAt = clock();
    preview.editField = null;
    preview.editDraft = "";
  }

  function renderHelp() {
    // The app's help catalogue, in its groups and words, for the keys this demo handles.
    // Verbs stay bare here; the app spells them ctrl+s, ctrl+d and so on.
    const rows = [
      ["navigation", "↑↓ / jk", "move up / down", "board"],
      ["navigation", "shift+M", "start / stop multi-select", "board"],
      ["navigation", "shift+↑↓", "mark and move (multi-select)", "board"],
      ["navigation", "space", "mark / unmark (multi-select)", "board"],
      ["navigation", "enter", "open task or group's board", "board"],
      [
        "navigation",
        "←/h · →/l",
        "close / peek · fold / unfold header",
        "board",
      ],
      ["navigation", "click", "select row or header", "mouse"],
      ["navigation", "double-click", "open task", "mouse"],
      [
        "navigation",
        "double-click (header)",
        "open its board, or fold / unfold",
        "mouse header group",
      ],
      ["navigation", "tab / ↓", "go to steps (task page)", "move checklist"],
      [
        "navigation",
        "shift+tab",
        "select previous step (task page)",
        "move checklist",
      ],
      [
        "navigation",
        "g",
        "show / hide paper trail (task page)",
        "activity history who what",
      ],
      [
        "navigation",
        "enter (paper trail)",
        "expand trail (task page)",
        "activity history",
      ],
      [
        "navigation",
        "←/h · →/l",
        "slide board / task panes (wide)",
        "move view slider",
      ],
      ["task actions", "s", "start", "task status lifecycle"],
      [
        "task actions",
        "d",
        "mark done",
        "task status lifecycle complete finish",
      ],
      ["task actions", "n", "mark ready (next)", "task status lifecycle"],
      ["task actions", "o", "send to inbox", "task status lifecycle"],
      ["task actions", "b", "block / unblock", "task status lifecycle"],
      [
        "task actions",
        "r",
        "send to review / back to ready",
        "task status lifecycle",
      ],
      ["task actions", "x", "delete task (press twice)", "task remove"],
      ["task actions", "u", "undo last change", "task restore"],
      ["task actions", "f", "archive / restore task", "task file hide"],
      [
        "task actions",
        "alt+↑ / alt+↓",
        "move step up / down (task page)",
        "reorder checklist up down",
      ],
      [
        "task actions",
        "enter",
        "check / uncheck step (task page)",
        "check complete checklist",
      ],
      [
        "task actions",
        "x",
        "delete step, press twice (task page)",
        "remove checklist",
      ],
      [
        "create & edit",
        "+",
        "add task (!p !t !a !b !d !w)",
        "task capture create quick-add due after",
      ],
      [
        "create & edit",
        "enter / shift+enter",
        "add task / add another (quick-add)",
        "quick-add capture",
      ],
      [
        "create & edit",
        "tab (quick-add)",
        "expand to full draft with notes",
        "quick-add details",
      ],
      ["create & edit", "e", "edit title", "task editing rename"],
      [
        "create & edit",
        "e",
        "edit title / selected step (task page)",
        "rename checklist",
      ],
      [
        "create & edit",
        "a",
        "add step below selected (task page)",
        "create insert checklist",
      ],
      ["views & find", "z / D", "show / hide done drawer", "board open done"],
      ["views & find", "g", "group by", "board layout project thread"],
      [
        "views & find",
        "shift+Z",
        "hide / show agent messages",
        "board message line agent note",
      ],
      [
        "views & find",
        "shift+S",
        "sort by",
        "board layout order recent project thread title",
      ],
      [
        "views & find",
        "shift+F",
        "fold / unfold all groups",
        "board collapse expand inbox archived",
      ],
      ["views & find", "p", "choose project", "board switch"],
      ["views & find", "t", "filter board", "board thread project narrow"],
      ["views & find", "v", "choose view (projects)", "board thread"],
      ["views & find", "/", "search board", "board find filter"],
      ["views & find", ":", "open command palette", "board find actions"],
      ["views & find", "1", "open desk", "switch view navigate board"],
      ["views & find", "2", "open last project", "switch view navigate board"],
      ["views & find", "3", "open projects", "switch view navigate board"],
      [
        "pickers & editing",
        "s (project picker)",
        "cycle project sort order",
        "picker sort name newest oldest",
      ],
      [
        "pickers & editing",
        "tab / ← / →",
        "switch filter / view tabs",
        "picker threads projects assignees",
      ],
      ["pickers & editing", "tab", "go to next field (editing)", "form move"],
      [
        "pickers & editing",
        "shift+tab",
        "go to previous field (editing)",
        "form move",
      ],
      [
        "pickers & editing",
        "enter (notes)",
        "insert line break",
        "editing form",
      ],
      [
        "pickers & editing",
        "enter (step)",
        "save step, add next",
        "editing form checklist",
      ],
      [
        "pickers & editing",
        "shift+enter",
        "save changes",
        "editing form commit",
      ],
      ["app controls", "?", "show all keys", "shortcuts keys help"],
      ["app controls", "esc", "close, or quit from the board", "cancel clear"],
      ["app controls", "ctrl+q", "quit", "exit close"],
    ];
    const query = state.helpQ.trim().toLowerCase();
    const visible = rows.filter(
      (row) => !query || row.join(" ").toLowerCase().includes(query),
    );
    let previous = "";
    const list = visible
      .map((row) => {
        const heading =
          row[0] === previous
            ? ""
            : `<div class="tsk-help-group">${esc(row[0].toUpperCase())}</div>`;
        previous = row[0];
        return `${heading}<div class="tsk-help-row"><span>${esc(row[1])}</span><span>${esc(row[2])}</span></div>`;
      })
      .join("");
    return `
      <div class="tsk-box tsk-help" role="dialog" aria-label="help">
        <div class="tsk-box-top"><span class="tsk-box-title">help</span><button type="button" class="tsk-box-close" data-close="1" aria-label="close">[x]</button></div>
        <div class="tsk-help-search"><span>/ </span><span>${state.helpQ ? esc(state.helpQ) : '<span class="dim">search keys or actions…</span>'}</span><span class="cursor">█</span></div>
        <div class="tsk-help-divider" aria-hidden="true"></div>
        <div class="tsk-box-body tsk-help-body">${list || '<div class="dim">no shortcuts match</div>'}</div>
        <div class="tsk-box-foot">type search · ↑/↓ scroll · esc clear / close</div>
      </div>`;
  }

  function renderPalette() {
    const cmds = paletteCommands();
    if (state.paletteI >= cmds.length)
      state.paletteI = Math.max(0, cmds.length - 1);
    const list = cmds
      .map((c, i) => {
        const mark = i === state.paletteI ? "▸" : " ";
        const cls = i === state.paletteI ? "sel-text" : "";
        return `<div class="tsk-pal-row ${cls}" data-cmd="${esc(c.id)}">${mark} ${esc(c.label)}</div>`;
      })
      .join("");
    return `
      <div class="tsk-box tsk-palette" role="dialog" aria-label="command">
        <div class="tsk-box-top"><span class="tsk-box-title">command</span><button type="button" class="tsk-box-close" data-close="1" aria-label="close">[x]</button></div>
        <div class="tsk-box-body">${list || `<div class="dim">  no matches</div>`}</div>
        <div class="tsk-box-foot">↑/↓ move · enter run · esc close · type to filter</div>
      </div>
      <div class="tsk-input-row"><span class="tsk-prompt">:</span><span class="tsk-draft">${esc(state.paletteQ)}</span><span class="cursor">█</span></div>`;
  }

  function renderPicker() {
    const opts = pickerOptions();
    if (state.pickerI >= opts.length)
      state.pickerI = Math.max(0, opts.length - 1);
    const list = opts
      .map((name, i) => {
        const mark = i === state.pickerI ? "▸" : " ";
        const cls = i === state.pickerI ? "sel-text" : "";
        return `<div class="tsk-pal-row" data-pick="${esc(name)}"><span class="${cls}">${mark} ${esc(name)}</span></div>`;
      })
      .join("");
    return `
      <div class="tsk-box tsk-palette" role="dialog" aria-label="project">
        <div class="tsk-box-top"><span class="tsk-box-title">project</span><button type="button" class="tsk-box-close" data-close="1" aria-label="close">[x]</button></div>
        <div class="tsk-box-body">${list}</div>
        <div class="tsk-box-foot">↑/↓ move · enter choose · s sort: ${esc(state.projectSort)} · esc close</div>
      </div>`;
  }

  function runPageVerb(id) {
    if (id === "close") {
      state.overlay = null;
      state.editField = null;
      state.editDraft = "";
      leaveTaskPage();
      return;
    }
    if (id === "palette") {
      state.overlay = "palette";
      state.paletteQ = "";
      state.paletteI = 0;
      return;
    }
    clearMarks();
    enterTaskStage();
    const task = selectedTask();
    if (!task) return;
    if (id === "edit" && stepSelected(steps)) {
      steps.begin(task, steps.selected);
      return;
    }
    if (id === "edit") {
      state.editField = "title";
      state.editDraft = task.title;
    }
    if (id === "notes") {
      state.editField = "notes";
      state.editDraft = task.notes || "";
    }
    if (id === "start") primaryVerb();
    if (id === "next") setStatus("ready");
    if (id === "inbox") setStatus("open");
    if (id === "done") setStatus("done");
    if (id === "block") toggleBlock();
    if (id === "undo") undoDelete();
    if (id === "file") fileSelected();
  }

  function runPreviewPageVerb(id) {
    if (id === "close") {
      leavePreviewTaskPage();
      return;
    }
    if (id === "palette") {
      state.overlay = "palette";
      state.paletteQ = "";
      state.paletteI = 0;
      return;
    }
    clearMarks(preview);
    const task = previewTask();
    if (!task) return;
    if (id === "edit" && stepSelected(previewSteps)) {
      previewSteps.begin(task, previewSteps.selected);
      return;
    }
    if (id === "edit") openPreviewTaskPage("title");
    if (id === "start") previewPrimaryVerb();
    if (id === "next") previewSetStatus("ready");
    if (id === "inbox") previewSetStatus("open");
    if (id === "done") previewSetStatus("done");
    if (id === "block") previewToggleBlock();
    if (id === "undo") previewUndoDelete();
  }

  function runPreviewVerb(id) {
    const row = previewRows().find(
      (item) => item.selectable && item.id === preview.selectedId,
    );
    if (id === "open" && row?.kind === "group") openGroupTarget(row.target);
    else if (id === "open") openPreviewTaskPage();
    if (id === "fold" || id === "unfold")
      foldHeader(row, id === "fold", preview);
    if (id === "capture") openQuickAdd("preview");
    if (id === "start") previewPrimaryVerb();
    if (id === "next") previewSetStatus("ready");
    if (id === "inbox") previewSetStatus("open");
    if (id === "done") previewSetStatus("done");
    if (id === "block") previewToggleBlock();
    if (id === "undo") previewUndoDelete();
    if (id === "file") previewFileSelected();
    if (id === "delete") previewDeleteSelected();
    if (id === "help") {
      state.overlay = "help";
      state.helpQ = "";
    }
    if (id === "palette") {
      state.overlay = "palette";
      state.paletteQ = "";
      state.paletteI = 0;
    }
  }

  // The wide task column: a header rule on the selector row (dim in split, bold when the task
  // owns focus) and the page body under it. Narrow: the same page fills the frame.
  function taskColumnWidth() {
    const cols = terminalColumns();
    return state.stage === "split"
      ? cols - Math.floor(cols * 0.4) - 2
      : state.stage === "rail"
        ? cols - 34
        : cols;
  }

  function renderTaskPage(task, { preview: previewMode, embedded }) {
    const pageSteps = previewMode ? previewSteps : steps;
    const editing = previewMode ? preview.editField : state.editField;
    const editDraft = previewMode ? preview.editDraft : state.editDraft;
    const focused = previewMode || taskFocus();
    const narrow = !previewMode && !isWideSplit();
    const editId = previewMode ? "tsk-preview-edit" : "tsk-edit";
    const stepEditId = previewMode ? "tsk-preview-step-edit" : "tsk-step-edit";
    const stepAttribute = previewMode ? "data-preview-step" : "data-step";
    const addAttribute = previewMode
      ? "data-preview-step-add"
      : "data-step-add";
    const project = previewMode
      ? preview.project || "project"
      : task
        ? projectName(task)
        : "desk";
    if (!task) {
      if (embedded) {
        return `<div class="tsk-task-column tsk-surface" aria-label="${previewMode ? "project " : ""}task column"><div class="tsk-task-header dim"><span class="sec">no task</span></div><div class="tsk-task-rule" aria-hidden="true"></div><div class="tsk-task-surface"><div class="dim">  select a task to preview it here</div></div></div>`;
      }
      return `<div class="tsk-overlay"><div class="dim">no task</div><div class="dim">  select a task to preview it here</div></div>`;
    }
    pageSteps.bind(task);
    const statusLabel = task.archived ? "archived" : task.status;
    const stateSlot = pageSteps.editor
      ? "editing step"
      : pageSteps.dirty
        ? "unsaved"
        : editing
          ? `editing ${editing}`
          : narrow
            ? statusLabel
            : `${statusLabel} · ${project}`;
    const headTitle =
      editing === "title"
        ? `<input class="tsk-field" id="${editId}" value="${esc(editDraft)}" />`
        : esc(task.title);
    const glyph = taskGlyph(task);
    let header = `<div class="tsk-task-header ${focused ? "is-bold" : "dim"}"><span class="glyph">${glyph}</span> <span class="tsk-task-id" data-copy-task="${esc(task.id)}" title="copy T${task.number}">T${task.number}</span> <span class="sec">${headTitle}</span><span class="tsk-state-slot">${esc(stateSlot)}</span></div><div class="tsk-task-rule" aria-hidden="true"></div>`;
    if (narrow && !editing) {
      const room = terminalColumns() - 9 - stateSlot.length;
      const titleRows = wrapText(task.title, room);
      const headerStatus =
        titleRows[0].length + 8 + stateSlot.length <= terminalColumns() - 2
          ? stateSlot
          : "";
      header = `<div class="tsk-task-header tsk-narrow-header"><span class="tsk-page-prefix">${glyph} <span class="tsk-task-id" data-copy-task="${esc(task.id)}">T${task.number}</span> </span><span class="tsk-page-title">${titleRows.map((line) => `<span>${esc(line)}</span>`).join("")}</span><span class="tsk-state-slot">${esc(headerStatus)}</span></div><div class="tsk-task-rule"></div>`;
    }
    // A dispatched task lists its dispatch under the notes, a blank line between.
    const noteWidth = taskColumnWidth() - 6;
    const dispatchRows = dispatchLines(task).flatMap((line) =>
      wrapText(line, noteWidth),
    );
    const noteRows = (task.notes || "").trim()
      ? wrapText(task.notes, noteWidth)
      : [];
    const pageNoteRows = dispatchRows.length
      ? [...noteRows, ...(noteRows.length ? [""] : []), ...dispatchRows]
      : wrapText(task.notes || "no notes yet", noteWidth);
    const notes =
      editing === "notes"
        ? `<textarea class="tsk-field tsk-notes" id="${editId}">${esc(editDraft)}</textarea>`
        : `<div class="tsk-page-notes">${pageNoteRows
            .map((line) => `<span>${esc(line) || " "}</span>`)
            .join("")}</div>`;
    const stepRows = pageSteps.rows(task);
    const block = editing ? "" : blockSection(task, taskColumnWidth() - 6);
    const inlineEditor = `<textarea id="${stepEditId}" class="tsk-field" aria-label="Step text" rows="${wrapText(pageSteps.editor?.text ?? "", taskColumnWidth() - 8).length}">${esc(pageSteps.editor?.text ?? "")}</textarea><span class="tsk-step-refusal">${esc(pageSteps.refusal)}</span>`;
    const stepList = `<div class="tsk-steps"><div class="tsk-steps-heading dim">steps ${stepRows.filter((step) => step.done).length}/${stepRows.length}</div>${stepRows
      .map(
        (step) =>
          `<div class="tsk-step" ${stepAttribute}="${esc(step.id)}" role="option" aria-selected="${pageSteps.selected === step.id}"><span class="tsk-step-glyph">${pageSteps.selected === step.id ? "▸ " : "  "}${pageSteps.marked === step.id ? "✗" : step.done ? "✓" : "▪"} </span>${
            pageSteps.editor?.id === step.id
              ? inlineEditor
              : `<span class="tsk-step-text">${wrapText(
                  step.text,
                  narrow
                    ? terminalColumns() - 8
                    : Math.max(8, taskColumnWidth() - 8),
                )
                  .map((line) => `<span>${esc(line)}</span>`)
                  .join("")}</span>`
          }</div>${
            pageSteps.editor &&
            !pageSteps.editor.id &&
            pageSteps.editor.after === step.id
              ? `<div class="tsk-step-new">${inlineEditor}</div>`
              : ""
          }`,
      )
      .join(
        "",
      )}${pageSteps.editor && !pageSteps.editor.id && !pageSteps.editor.after ? `<div class="tsk-step-new">${inlineEditor}</div>` : `<button type="button" class="tsk-step-add dim" ${addAttribute}="1">   + step</button>`}</div>`;
    // Match the TUI's pinned, wrapped footer, including bases without a repo/default lookup.
    const base =
      task.base || (task.project && !fixture ? "main (default)" : "default");
    const afterIds = (task.after || []).filter((n) => liveTask(n));
    const beforeIds = beforeNumbers(task);
    const parts = [
      task.assignee && { field: "assignee", text: `@${task.assignee}` },
      { field: "base", text: `⎇ ${base}` },
      task.due && { field: "due", text: `due ${task.due}` },
      afterIds.length && {
        field: "after",
        text: `after ${taskList(afterIds)}`,
      },
      beforeIds.length && {
        field: "before",
        text: `before ${taskList(beforeIds)}`,
      },
      (task.thread || editing === "thread") && {
        field: "thread",
        text: task.thread ? `#${task.thread}` : "thread",
      },
      (previewMode || narrow || editing) && { field: "scope", text: project },
    ].filter(Boolean);
    let position = 0;
    const fields = parts.map((part) => {
      const start = position;
      position += [...part.text].length;
      const end = position;
      position += 3;
      return { ...part, start, end };
    });
    let offset = 0;
    const metaRows = wrapText(
      parts.map((part) => part.text).join(" · "),
      taskColumnWidth() - 2,
    ).map((line) => {
      const chars = [...line];
      const end = offset + chars.length;
      let painted = "";
      let cursor = offset;
      for (const part of fields) {
        const left = Math.max(offset, part.start);
        const right = Math.min(end, part.end);
        if (right <= left) continue;
        painted += esc(chars.slice(cursor - offset, left - offset).join(""));
        const text = esc(chars.slice(left - offset, right - offset).join(""));
        painted +=
          editing === part.field
            ? `<span class="tsk-meta-selected" data-page-field="${part.field}">${text}</span>`
            : text;
        cursor = right;
      }
      painted += esc(chars.slice(cursor - offset).join(""));
      offset = end;
      return `<span class="tsk-meta-row">${painted}</span>`;
    });
    const meta = `<div class="tsk-page-meta dim">${metaRows.join("")}</div>`;
    const editField = editing?.startsWith("step:") ? "steps" : editing || "";
    const editTarget = editing?.startsWith("step:")
      ? editing.slice("step:".length)
      : "";
    return `<div class="tsk-task-column tsk-surface ${narrow ? "is-narrow" : ""}" aria-label="T${task.number}${previewMode ? " project" : ""} task column" data-status="${esc(task.status)}" data-edit-state="${pageSteps.editor ? "editing" : pageSteps.dirty ? "unsaved" : "view"}" data-edit-field="${esc(editField)}" data-edit-target="${esc(editTarget)}">${header}<div class="tsk-task-surface tsk-page">${block}${notes}${stepList}${paperTrail(task, pageSteps, previewMode ? "preview" : "main")}</div>${meta}</div>`;
  }

  function renderPage(embedded = false) {
    return renderTaskPage(selectedTask(), { preview: false, embedded });
  }

  function previewPageVerbBar() {
    // An open editor or unsaved steps own the footer: their keys only, nothing to click.
    const verbs = pageVerbs(previewTask(), previewSteps, preview.editField);
    if (previewSteps.editor || previewSteps.dirty || preview.editField)
      return verbBar(verbs);
    return verbBar(verbs, "preview-page-verb");
  }

  function previewBoardWidth() {
    const columns = terminalColumns();
    return Math.max(
      8,
      (state.stage === "split"
        ? columns - Math.floor(columns * 0.4) - 3
        : columns - 34) - 4,
    );
  }

  function renderPreviewPage() {
    return renderTaskPage(previewTask(), { preview: true, embedded: true });
  }

  function renderPreviewBoard(rail) {
    ensurePreviewSelection();
    const width = previewBoardWidth();
    const previewRowsNow = previewRows();
    const body = previewRowsNow
      .map((row) => {
        if (row.kind === "section")
          return `<div class="tsk-sec"><span class="sec">${esc(row.label)}</span><span class="rule" aria-hidden="true"></span><span class="count">${row.count}</span></div>`;
        if (row.kind === "inbox") {
          const mark = preview.inboxOpen ? "▾" : "▸";
          const selected = row.id === preview.selectedId;
          return `<button type="button" class="tsk-group tsk-inbox" data-preview-inbox="1"><span>${mark}</span> <span class="sec">${selected ? "<strong>inbox</strong>" : "inbox"}</span> · <span class="count">${row.count}</span></button>`;
        }
        if (row.kind === "archived") {
          const mark = preview.archivedOpen ? "▾" : "▸";
          const selected = row.id === preview.selectedId;
          return `<button type="button" class="tsk-group" data-preview-archived="1"><span class="dim">${mark}</span> <span class="sec">${selected ? "<strong>archived</strong>" : "archived"}</span><span class="rule" aria-hidden="true"></span><span class="count dim">${row.count}</span></button>`;
        }
        if (row.kind === "group") {
          const mark = row.collapsed ? "▸" : "▾";
          const label =
            row.id === preview.selectedId
              ? `<strong>${esc(row.label)}</strong>`
              : esc(row.label);
          return `<button type="button" class="tsk-group tsk-subgroup dim" data-preview-collapse="${esc(row.collapseKey)}"><span>${mark}</span> <span class="sec">${label}</span> · <span class="count">${row.count}</span></button>`;
        }
        const task = row.task;
        const selected = task.id === preview.selectedId;
        const marked = preview.markedIds.has(task.id);
        const rowMark = selected
          ? marked
            ? "▸▪"
            : "▸ "
          : marked
            ? "▪ "
            : "  ";
        const flash = task.id === state.flashId;
        const glyph = taskGlyph(task);
        const titleRoom = Math.max(
          8,
          width - 2 - 4 - `T${task.number} `.length,
        );
        const titleLines = wrapText(task.title, titleRoom);
        const peekOpen = rail && preview.peekId === task.id;
        // An open peek states the label on its closing line, so the row leaves it out.
        const rowLabelText = peekOpen ? "" : fullRowLabel(task, row.label);
        const title = titleLinesHtml(titleLines, rowLabelText, titleRoom);
        const peek = peekOpen
          ? peekHtml(task, width, row.label, row.assignee)
          : "";
        const live = peekOpen ? "" : liveHtml(task, width);
        const gutter = liveGutter(
          live || peekOpen,
          [
            ...titleLines,
            ...labelOverflow(titleLines, rowLabelText, titleRoom),
          ],
          4 + `T${task.number} `.length,
        );
        return `<button type="button" class="tsk-row ${row.dim ? "dim" : ""} ${live ? "has-live" : ""} ${selected ? "is-sel" : ""} ${flash ? "is-flash" : ""}" data-preview-task="${esc(task.id)}"><span class="tsk-row-main"><span class="tsk-row-prefix">${rowMark}<span class="tsk-row-glyph">${glyph}</span> <span class="tsk-task-id" data-copy-task="${esc(task.id)}" title="copy T${task.number}">T${task.number}</span> ${gutter}</span><span class="tsk-row-title">${title}</span></span>${live}</button>${peek}`;
      })
      .join("");
    const project = esc(preview.project || "project");
    // The preview header carries the same controls as a project board's tab row.
    const previewColumns = Math.floor(terminalColumns() * 0.6);
    const previewFit = fittedLayout(
      preview.layout,
      previewFilterLabel(),
      false,
      previewColumns - Math.min(project.length, 8) - 2,
    );
    const filter = `${layoutButtons(previewFit.layout, "preview-")}<button type="button" class="tsk-view-control dim" data-preview-filter="1" style="margin-left:1ch">${esc(previewFilterLabel())} ▾</button>`;
    const empty = preview.searchQuery.trim()
      ? `no tasks match &quot;${esc(preview.searchQuery.trim())}&quot;`
      : "nothing here";
    return `<div class="tsk-project-preview tsk-surface ${rail ? "is-live" : "is-preview"}" aria-label="${project} project preview"><div class="tsk-project-preview-header ${rail ? "is-bold" : "dim"}"><span class="sec">${project}</span>${filter}</div><div class="tsk-task-rule" aria-hidden="true"></div><div class="tsk-list">${body || `<div class="dim">  ${empty}</div>`}</div></div>`;
  }

  // The wide status row's dim stage crumb and stage keys. The verb row carries the
  // surface's own keys, so this never repeats them; an edit in progress drops the keys.
  function stageHint() {
    if (!isWideSplit()) return null;
    if (projectsOverview()) {
      if (state.stage === "board")
        return { crumb: null, keys: "→ project pane" };
      if (state.stage === "split")
        return { crumb: "index ▸ project", keys: "→ project · ← close" };
      if (projectsPreviewPage())
        return { crumb: "project task page", keys: "← close" };
      return {
        crumb: "index ◂ project",
        keys: previewHasUnsavedWork() ? "" : "← index",
      };
    }
    const editing = Boolean(state.editField || steps.editor || steps.dirty);
    if (state.stage === "board") return { crumb: null, keys: "→ task pane" };
    if (state.stage === "split")
      return { crumb: "board ▸ task", keys: "→ task · ← close" };
    if (state.stage === "rail")
      return {
        crumb: "board ◂ task",
        keys: editing ? "" : "← board · → full page",
      };
    return { crumb: null, keys: editing ? "" : "← rail" };
  }

  // The hint that fits beside the status row's left text, which always wins the row: the
  // crumb and keys, else the keys alone, else nothing. Never cut.
  function fittedStageHint(left) {
    const hint = stageHint();
    if (!hint) return "";
    const fits = (text) =>
      1 + [...left].length + 2 + [...text].length < terminalColumns();
    const full =
      hint.crumb && (hint.keys ? `${hint.crumb}    ${hint.keys}` : hint.crumb);
    if (full && fits(full)) return full;
    return hint.keys && fits(hint.keys) ? hint.keys : "";
  }

  // Same overflow rule as the native threads_cell: reserve room for hidden names.
  function threadCell(threads, width) {
    let out = "",
      shown = 0;
    for (const thread of threads) {
      const candidate = out ? out + " #" + thread : "#" + thread;
      const remaining = threads.length - shown - 1;
      const suffix = remaining ? "  +" + remaining : "";
      if (candidate.length + suffix.length > width) break;
      out = candidate;
      shown++;
    }
    if (!shown)
      return threads.length ? ("+" + threads.length).slice(0, width) : "";
    return (
      out + (shown < threads.length ? "  +" + (threads.length - shown) : "")
    );
  }

  function renderBoard(rows, rail = false, bare = false) {
    const tabs = TABS.map(([tab, label]) => {
      const on = state.tab === tab;
      const text = tab === "project" ? state.selectedProject : label;
      return `<span class="tsk-tab-group ${on ? "is-on" : ""}"><button type="button" class="tsk-tab ${on ? "is-on" : ""}" data-tab="${tab}">${esc(text)}</button>${tab === "project" ? `<button class="tsk-tab-arrow" data-chip="1" aria-label="choose project">▾</button>` : ""}</span>`;
    }).join(`<span class="dim"> · </span>`);
    const filter = state.focusProject
      ? filterLabel(state.threadFilter, state.assigneeFilter)
      : state.tab === "projects"
        ? state.projectView === null
          ? "Overview"
          : state.projectView.startsWith("@")
            ? state.projectView
            : `#${state.projectView}`
        : null;
    const index =
      state.tab === "projects" &&
      state.projectView === null &&
      !state.focusProject;
    const boardColumns =
      index && isWideSplit() && state.stage === "split"
        ? Math.floor(terminalColumns() * 0.4)
        : index && rail
          ? 32
          : terminalColumns();
    // The desk's filter chip and the group / sort controls left of it; the projects index
    // has only its project sort.
    const headerColumns = rail
      ? 32
      : isWideSplit() && state.stage === "split"
        ? Math.floor(terminalColumns() * 0.4)
        : terminalColumns();
    // Measured with the TUI's tab spacing so the chip drops at the same widths.
    const tabsWidth = TABS.map(([tab, label]) =>
      tab === "project" ? `${state.selectedProject} ▾` : label,
    ).join("  ·  ").length;
    const deskChipLabel = isDeskLens() ? deskFilterLabel() : null;
    const chipLabel = filter === null ? deskChipLabel : filter;
    const fit = fittedLayout(
      index
        ? { sort: PROJECT_SORT_WORDS[state.projectSort], defaultSort: "name" }
        : boardLayout(),
      chipLabel,
      filter === null && deskChipLabel === "all",
      headerColumns - 6 - tabsWidth,
    );
    const indicator = layoutButtons(fit.layout);
    const chipGap = indicator ? ' style="margin-left:1ch"' : "";
    const deskChip =
      deskChipLabel !== null && fit.chip
        ? `<button type="button" class="tsk-view-control dim" data-desk-filter="1"${chipGap}>${esc(deskChipLabel)} ▾</button>`
        : "";
    const control =
      indicator +
      (filter === null
        ? deskChip
        : `<button class="tsk-view-control dim" data-filter="1"${chipGap}>${esc(filter)} ▾</button>`);
    const showThreads = index && boardColumns >= 100;
    const available = boardColumns - (showThreads ? 34 : 0);
    const nameWidth = Math.max(24, Math.floor(available * 0.4));
    const threadWidth = Math.max(0, available - nameWidth - 2);
    const count = (n) => n || "·";
    const body = rows
      .map((row) => {
        if (row.kind === "section" || row.kind === "sub") {
          const cls = row.kind === "sub" ? "tsk-sub" : "tsk-sec";
          return `<div class="${cls}"><span class="sec">${esc(row.label)}</span><span class="rule" aria-hidden="true"></span><span class="count">${row.count}</span></div>`;
        }
        if (row.kind === "project") {
          const selected = row.id === state.selectedId;
          if (rail) {
            return `<button type="button" class="tsk-row tsk-rail-project-row ${selected ? "is-sel" : ""}" data-project-row="${esc(row.project)}" data-nav-id="${esc(row.id)}"><span class="tsk-row-main"><span class="tsk-rail-project-name">${selected ? "▸" : " "} ${esc(row.label)}</span><span class="dim tsk-rail-project-counts">${count(row.needs)} ${count(row.motion)} ${count(row.onDeck)} ${count(row.done)}</span></span></button>`;
          }
          const threads = [
            ...new Set(
              state.tasks
                .filter(
                  (t) =>
                    t.project === row.project &&
                    !t.archived &&
                    t.status !== "done",
                )
                .map((t) => t.thread)
                .filter(Boolean),
            ),
          ].sort();
          return `<button type="button" class="tsk-project-row ${selected ? "is-selected" : ""}" data-project-row="${esc(row.project)}" data-nav-id="${esc(row.id)}"><span class="tsk-project-name">${selected ? "▸" : " "} <span>${esc(row.label)}</span>${row.project === launchProject() ? `<span class="dim"> · here</span>` : ""}</span>${showThreads ? `<span class="dim tsk-project-threads">${esc(threadCell(threads, threadWidth))}</span>` : ""}<span class="${row.needs ? "is-bold" : "dim"}">${count(row.needs)}</span><span>${count(row.motion)}</span><span class="dim">${count(row.onDeck)}</span><span class="dim">${count(row.done)}</span></button>`;
        }
        if (row.kind === "group") {
          // A dim, foldable sub-header; selectable (and bold under the cursor) only while
          // folded. The section header above keeps the total.
          const mark = row.collapsed ? "▸" : "▾";
          const selected = row.id === state.selectedId;
          const label = selected
            ? `<strong>${esc(row.label)}</strong>`
            : esc(row.label);
          return `<button type="button" class="tsk-group tsk-subgroup dim" data-collapse="${esc(row.collapseKey)}"><span>${mark}</span> <span class="sec">${label}</span> · <span class="count">${row.count}</span></button>`;
        }
        if (row.kind === "inbox") {
          const mark = state.inboxOpen ? "▾" : "▸";
          const selected = row.id === state.selectedId;
          return `<button type="button" class="tsk-group tsk-inbox" data-inbox-header="1"><span>${mark}</span> <span class="sec">${selected ? "<strong>inbox</strong>" : "inbox"}</span> · <span class="count">${row.count}</span></button>`;
        }
        if (row.kind === "inbox") {
          const mark = preview.inboxOpen ? "▾" : "▸";
          const selected = row.id === preview.selectedId;
          return `<button type="button" class="tsk-group tsk-inbox" data-preview-inbox="1"><span>${mark}</span> <span class="sec">${selected ? "<strong>inbox</strong>" : "inbox"}</span> · <span class="count">${row.count}</span></button>`;
        }
        if (row.kind === "archived") {
          const mark = state.archivedOpen ? "▾" : "▸";
          const selected = row.id === state.selectedId;
          return `<button type="button" class="tsk-group" data-archived-header="1"><span class="dim">${mark}</span> <span class="sec">${selected ? "<strong>archived</strong>" : "archived"}</span><span class="rule" aria-hidden="true"></span><span class="count dim">${row.count}</span></button>`;
        }
        const task = row.task;
        const selected = task.id === state.selectedId;
        const marked = state.markedIds.has(task.id);
        const rowMark = selected
          ? marked
            ? "▸▪"
            : "▸ "
          : marked
            ? "▪ "
            : "  ";
        const flash = task.id === state.flashId;
        const glyph = taskGlyph(task);
        const indent = "  ".repeat(row.indent || 0);
        if (rail) {
          const prefix = `${rowMark}${glyph} `;
          const room = 32 - 1 - 4 - `T${task.number} `.length;
          const lines = wrapText(task.title, room);
          // The label flows after the title as on a full-width row, or wraps under it.
          const label = fullRowLabel(task, row.label);
          const inline =
            label && lines[lines.length - 1].length + 2 + label.length <= room;
          const labelSpan = `<span class="tsk-row-label dim">  ${esc(label)}</span>`;
          const titleHtml = lines.map((line, i) => {
            const text = `${esc(line)}${inline && i === lines.length - 1 ? labelSpan : ""}`;
            return i
              ? `<span class="tsk-rail-continuation">    ${text}</span>`
              : text;
          });
          const labelLines =
            label && !inline
              ? wrapText(label, room).map(
                  (line) =>
                    `<span class="tsk-rail-continuation tsk-row-label dim">    ${esc(line)}</span>`,
                )
              : [];
          return `<button type="button" class="tsk-row tsk-rail-row" data-task="${task.id}"><span class="tsk-row-main">${prefix}<span class="tsk-task-id" data-copy-task="${esc(task.id)}">T${task.number}</span> ${titleHtml.join("")}${labelLines.join("")}</span></button>`;
        }
        const columns =
          isWideSplit() && state.stage === "split"
            ? Math.floor(terminalColumns() * 0.4)
            : terminalColumns();
        const titleRoom = columns - 2 - 4 - `T${task.number} `.length;
        const titleLines = wrapText(task.title, titleRoom);
        // An open peek states the label on its closing line, so the row leaves it out.
        const peeked = state.peekId === task.id && !isWideSplit();
        const rowLabelText = peeked ? "" : fullRowLabel(task, row.label);
        const title = titleLinesHtml(titleLines, rowLabelText, titleRoom);
        const peekOpen = peeked;
        const peek = peekOpen
          ? peekHtml(task, columns, row.label, row.assignee)
          : "";
        const dimRow = row.dim ? "dim" : "";
        // The peek replaces the live line.
        const live = peekOpen ? "" : liveHtml(task, columns);
        const gutter = liveGutter(
          live || peekOpen,
          [
            ...titleLines,
            ...labelOverflow(titleLines, rowLabelText, titleRoom),
          ],
          indent.length + 4 + `T${task.number} `.length,
        );
        return `<button type="button" class="tsk-row ${dimRow} ${live ? "has-live" : ""} ${selected ? "is-sel" : ""} ${flash ? "is-flash" : ""}" data-task="${task.id}"><span class="tsk-row-main"><span class="tsk-row-prefix">${indent}${rowMark}<span class="tsk-row-glyph">${glyph}</span> <span class="tsk-task-id" data-copy-task="${esc(task.id)}" title="copy T${task.number}">T${task.number}</span> ${gutter}</span><span class="tsk-row-title">${title}</span></span>${live}</button>${peek}`;
      })
      .join("");

    const empty = index
      ? "no projects match"
      : state.searchQuery.trim()
        ? `no tasks match &quot;${esc(state.searchQuery.trim())}&quot;`
        : "nothing here";
    const column = `
      <div class="tsk-tabs">${tabs}${control}</div>
      <div class="tsk-list ${index ? "tsk-project-table" : ""} ${showThreads ? "with-threads" : ""}" style="--project-name-width:${nameWidth + 2}ch;--project-thread-width:${threadWidth + 2}ch">${index ? `<div class="tsk-project-legend"><span>  PROJECT</span>${showThreads ? "<span>THREADS</span>" : ""}<span>NEEDS YOU</span><span>IN MOTION</span><span>ON DECK</span><span>DONE</span></div>` : ""}${body || `<div class="dim">  ${empty}</div>`}</div>`;
    // Wide stages paint one shared footer under both columns, so a column omits its own.
    return rail || bare ? column : column + renderFooter();
  }

  function pageVerbBar() {
    // Same guard as previewPageVerbBar: a title or notes editor owns the footer, so the
    // verbs are not clickable while typing.
    const verbs = pageVerbs(selectedTask(), steps, state.editField);
    if (steps.editor || steps.dirty || state.editField) return verbBar(verbs);
    return verbBar(verbs, "page-verb");
  }

  // One footer for the frame: a rule, the status row (active lens · stage crumb), and the verb
  // bar for whichever side owns focus. Wide stages paint it under both columns, as the app does.
  function renderFooter() {
    const previewOwnsFooter = projectsPreviewFocused() || projectsPreviewPage();
    const owner = previewOwnsFooter ? preview : state;
    const selectedCount = owner.markedIds.size;
    const selectionMessage = owner.markMode
      ? selectedCount
        ? `multi-select · ${selectedCount} selected · esc clear`
        : "multi-select · space/click mark · esc exit"
      : "";
    const baseContext = previewOwnsFooter
      ? preview.project || "project"
      : state.tab === "projects" && state.projectView === null
        ? projectsPreviewActive() && preview.message
          ? preview.message
          : selectedRow()?.project
            ? projectPath(selectedRow().project)
            : "projects"
        : state.tab === "desk"
          ? "desk"
          : state.focusProject
            ? `${state.focusProject}${filterLabel(state.threadFilter, state.assigneeFilter) === "all" ? "" : ` · ${filterLabel(state.threadFilter, state.assigneeFilter)}`}`
            : state.tab;
    const scopedContext =
      owner.searchPinned && owner.searchQuery.trim()
        ? `${baseContext} · /${owner.searchQuery.trim()}`
        : baseContext;
    const context = owner.message || selectionMessage || scopedContext;
    const verbs = projectsPreviewPage()
      ? previewPageVerbBar()
      : taskFocus()
        ? pageVerbBar()
        : verbBar(
            boardVerbs(owner),
            previewOwnsFooter ? "preview-verb" : "verb",
          );
    const footer =
      state.overlay === "quick" && !state.quickExpanded
        ? `<div class="tsk-input-row"><span class="tsk-prompt">+</span><input class="tsk-field" id="tsk-add" value="${esc(state.draft)}" placeholder="title…   !p project · !t thread · !a assignee · !b base · !d due" autocomplete="off" /><span class="cursor">█</span></div>
           <div class="foot dim tsk-verbs">${
             state.refuse
               ? esc(state.refuse)
               : verbBar(
                   [
                     verb("enter", "add", 0, "save"),
                     verb("tab", "notes", 1, "details"),
                     verb("esc", "close", 0, "close"),
                   ],
                   "hint",
                 )
           }</div>`
        : state.overlay === "quick"
          ? `<div class="tsk-status-row"><span class="foot">expanded quick-add</span></div><div class="foot dim tsk-verbs">${
              state.refuse
                ? esc(state.refuse)
                : verbBar(
                    [
                      verb("shift+enter", "save", 0, "save-expanded"),
                      verb("tab", "next field", 1, "next-field"),
                      verb("esc", "one-line draft", 0, "collapse"),
                    ],
                    "hint",
                  )
            }</div>`
          : state.overlay === "search"
            ? `<div class="tsk-input-row"><span class="tsk-prompt">/</span><input class="tsk-field" id="tsk-project-search" value="${esc(searchOwner().searchQuery)}" placeholder="${projectsOverview() && !projectsPreviewFocused() ? "search projects…" : "search tasks…"}" autocomplete="off" /><span class="cursor">█</span></div>
             <div class="foot dim tsk-verbs">${verbBar(
               [
                 verb("enter", "pin", 0, "pin"),
                 verb("esc", "clear", 0, "close"),
               ],
               "hint",
             )}</div>`
            : `<div class="tsk-status-row"><button type="button" class="tsk-done-count foot" data-${previewOwnsFooter ? "preview-" : ""}drawer="1">${esc(context)}</button><span class="foot dim tsk-stage-hint">${esc(fittedStageHint(context))}</span></div>
           <div class="foot dim tsk-verbs">${verbs}</div>
           ${state.copyNotice ? `<div class="foot dim">${esc(state.copyNotice)}</div>` : ""}`;
    return `
      <div class="tsk-foot">
        <div class="foot-rule" aria-hidden="true"></div>
        ${footer}
      </div>`;
  }

  // Paint terminal-cell chrome separately from note/step text. The final blank row
  // belongs to the scrolling stream, just as in ui/render.rs::page_content_layout.
  function refreshPageScrollbars() {
    root.querySelectorAll(".tsk-task-surface.tsk-page").forEach((content) => {
      const column = content.closest(".tsk-task-column");
      let track = column.querySelector(".tsk-page-scrollbar");
      if (!track) {
        track = document.createElement("div");
        track.className = "tsk-page-scrollbar dim";
        track.setAttribute("aria-hidden", "true");
        column.append(track);
      }
      const paint = () => {
        const lineHeight = parseFloat(getComputedStyle(content).lineHeight);
        const viewport = Math.floor(content.clientHeight / lineHeight);
        const total = Math.round(content.scrollHeight / lineHeight);
        track.style.top = `${content.offsetTop}px`;
        track.hidden = viewport === 0 || total <= viewport;
        if (track.hidden) return;
        const rows = Math.min(
          viewport,
          Math.max(1, Math.ceil((viewport * viewport) / total)),
        );
        const travel = viewport - rows;
        const scroll = Math.round(content.scrollTop / lineHeight);
        const start = Math.min(
          travel,
          Math.floor((scroll * travel) / (total - viewport)),
        );
        track.innerHTML = Array.from(
          { length: viewport },
          (_, row) =>
            `<span>${row >= start && row < start + rows ? "▌" : " "}</span>`,
        ).join("");
      };
      content.onscroll = paint;
      paint();
    });
  }

  function render() {
    renderColumns = terminalColumns();
    try {
      const rows = buildRows();
      ensureSelection(rows);
      // Preview refusals belong to unresolved work, not the retained seat.
      if (!previewHasUnsavedWork()) preview.message = "";
      const wide = isWideSplit();
      let html;
      if (wide && projectsOverview() && state.stage === "split") {
        html = `<div class="tsk-wide-split is-split" style="grid-template-columns:${Math.floor(terminalColumns() * 0.4)}ch 2ch minmax(0,1fr)">
           <div class="tsk-board-surface tsk-surface">${renderBoard(rows, false, true)}</div>
           <div class="tsk-rule-column dim" aria-hidden="true"></div>
           ${renderPreviewBoard(false)}
         </div>${renderFooter()}`;
      } else if (wide && projectsOverview() && state.stage === "rail") {
        html = `<div class="tsk-wide-split is-rail">
           <div class="tsk-board-surface tsk-rail tsk-surface dim">${renderBoard(rows, true, true)}</div>
           <div class="tsk-rule-column dim" aria-hidden="true"></div>
           ${preview.page ? renderPreviewPage() : renderPreviewBoard(true)}
         </div>${renderFooter()}`;
      } else if (wide && state.stage === "split") {
        html = `<div class="tsk-wide-split is-split" style="grid-template-columns:${Math.floor(terminalColumns() * 0.4)}ch 2ch minmax(0,1fr)">
           <div class="tsk-board-surface tsk-surface">${renderBoard(rows, false, true)}</div>
           <div class="tsk-rule-column dim" aria-hidden="true"></div>
           ${renderPage(true)}
         </div>${renderFooter()}`;
      } else if (wide && state.stage === "rail") {
        html = `<div class="tsk-wide-split is-rail">
           <div class="tsk-board-surface tsk-rail tsk-surface dim">${renderBoard(rows, true)}</div>
           <div class="tsk-rule-column dim" aria-hidden="true"></div>
           ${renderPage(true)}
         </div>${renderFooter()}`;
      } else if (wide && state.stage === "page") {
        html = `<div class="tsk-wide-split is-page">${renderPage(true)}</div>${renderFooter()}`;
      } else if (taskFocus()) {
        html = `<div class="tsk-single-task">${renderPage(true)}</div>${renderFooter()}`;
      } else {
        html = renderBoard(rows);
      }
      if (state.overlay === "help") html += renderHelp();
      if (state.overlay === "palette") html += renderPalette();
      if (state.overlay === "picker") html += renderPicker();
      if (state.overlay === "filter") html += renderFilter();
      if (state.overlay === "preview-filter") html += renderPreviewFilter();
      if (state.overlay === "desk-filter") html += renderDeskFilter();
      if (state.overlay === "group" || state.overlay === "sort")
        html += renderLayoutPicker(state.overlay);
      const oldScroll = root.querySelector(".tsk-task-surface")?.scrollTop ?? 0;
      // A scrolled list keeps its place across a repaint, so a second click lands where
      // the first one did.
      const listScrolls = [...root.querySelectorAll(".tsk-list")].map(
        (list) => list.scrollTop,
      );
      const activeSearch = document.activeElement?.id === "tsk-project-search";
      const keepKeys =
        document.activeElement === frame ||
        frame.contains(document.activeElement);
      // A repaint (a resize repaints too) rebuilds the focused field: keep its selection
      // while its text is unchanged, or keys typed next land at the wrong place.
      const field = document.activeElement;
      const selection =
        field?.id && root.contains(field) && field.selectionStart != null
          ? {
              id: field.id,
              value: field.value,
              start: field.selectionStart,
              end: field.selectionEnd,
              direction: field.selectionDirection,
            }
          : null;
      root.innerHTML = html;
      const content = root.querySelector(".tsk-task-surface");
      if (content) content.scrollTop = oldScroll;
      const lists = root.querySelectorAll(".tsk-list");
      if (lists.length === listScrolls.length)
        lists.forEach((list, index) => (list.scrollTop = listScrolls[index]));
      refreshPageScrollbars();
      const stepInput = root.querySelector("#tsk-step-edit");
      const previewStepInput = root.querySelector("#tsk-preview-step-edit");
      if (stepInput || previewStepInput) {
        const input = stepInput || previewStepInput;
        const stepState = stepInput ? steps : previewSteps;
        input.addEventListener("input", () => {
          stepState.editor.text = input.value;
          stepState.refusal = "";
          root.querySelector(".tsk-step-refusal").textContent = "";
          input.rows = wrapText(input.value, taskColumnWidth() - 8).length;
          refreshPageScrollbars();
        });
        input.focus({ preventScroll: true });
        input.setSelectionRange(input.value.length, input.value.length);
        input.scrollIntoView({ block: "nearest" });
      }
      const add = document.getElementById("tsk-add");
      const edit = document.getElementById("tsk-edit");
      const previewEdit = document.getElementById("tsk-preview-edit");
      const search = document.getElementById("tsk-project-search");
      if (search) {
        search.addEventListener("input", () => {
          const owner = searchOwner();
          updateSearchQuery(owner, search.value);
          render();
        });
      }
      if (!stepInput && !previewStepInput) {
        if (add) {
          add.focus();
          add.selectionStart = add.value.length;
          add.addEventListener("input", () => {
            state.draft = add.value;
            state.refuse = "";
          });
        } else if (edit) {
          edit.focus();
          edit.addEventListener("input", () => {
            state.editDraft = edit.value;
          });
        } else if (previewEdit) {
          previewEdit.focus();
          previewEdit.addEventListener("input", () => {
            preview.editDraft = previewEdit.value;
          });
        } else if (search && activeSearch) {
          search.focus();
          search.selectionStart = search.value.length;
          search.selectionEnd = search.value.length;
        } else if (keepKeys) {
          frame.focus({ preventScroll: true });
        }
      }
      const refocused = document.activeElement;
      if (
        selection &&
        refocused?.id === selection.id &&
        refocused.value === selection.value
      )
        refocused.setSelectionRange(
          selection.start,
          selection.end,
          selection.direction,
        );
      frame.classList.toggle(
        "is-focused",
        document.activeElement === frame ||
          frame.contains(document.activeElement),
      );
    } finally {
      renderColumns = null;
    }
  }

  function move(delta) {
    state.pendingDelete = null;
    state.message = "";
    if (projectsOverview()) {
      moveProjectCursor(delta);
      return;
    }
    if (steps.dirty || steps.editor) return;
    const ids = selectableIds(buildRows());
    if (!ids.length) return;
    let i = ids.indexOf(state.selectedId);
    if (i < 0) i = 0;
    i = (i + delta + ids.length) % ids.length;
    state.selectedId = ids[i];
    state.peekId =
      state.peekId && state.peekId === state.selectedId ? state.peekId : null;
  }

  function commitEdit() {
    const task = selectedTask();
    if (!task || !state.editField) return;
    if (state.editField === "title") {
      const title = state.editDraft.trim();
      if (title) task.title = title;
    } else if (state.editField === "notes") {
      task.notes = state.editDraft;
    }
    task.updatedAt = clock();
    state.editField = null;
    state.editDraft = "";
  }

  function persistPageText(form, task) {
    if (!task) return;
    if (form.editField === "title") {
      const title = form.editDraft.trim();
      if (title) task.title = title;
    }
    if (form.editField === "notes") task.notes = form.editDraft;
  }

  // The same reversible ring drives full pages, preview pages, and expanded capture:
  // Title → Notes → each step → + step → Thread → Scope → Title.
  function movePageFocus(reverse = false, previewMode = false) {
    const form = previewMode ? preview : state;
    const task = previewMode ? previewTask() : selectedTask();
    const pageSteps = previewMode ? previewSteps : steps;
    if (!task || !form.editField) return;
    persistPageText(form, task);
    const stops = [
      "title",
      "notes",
      ...pageSteps.rows(task).map((step) => `step:${step.id}`),
      "step:add",
      "thread",
      "scope",
    ];
    let index = stops.indexOf(form.editField);
    if (index < 0) index = 0;
    index = (index + (reverse ? -1 : 1) + stops.length) % stops.length;
    form.editField = stops[index];
    form.editDraft =
      form.editField === "title"
        ? task.title
        : form.editField === "notes"
          ? task.notes || ""
          : "";
    if (form.editField.startsWith("step:")) {
      pageSteps.selected = form.editField.slice("step:".length);
      pageSteps.marked = null;
    }
  }

  function handlePreviewPageKey(e) {
    // An open Help or palette owns the keys, as it does over any other page.
    if (!projectsPreviewPage() || ["help", "palette"].includes(state.overlay))
      return false;
    const task = previewTask();
    const bare = !e.ctrlKey && !e.metaKey && !e.altKey;
    if (preview.editField) {
      if (e.key === "Tab") {
        e.preventDefault();
        movePageFocus(e.shiftKey, true);
        render();
      } else if (e.key === "Escape") {
        e.preventDefault();
        preview.editField = null;
        preview.editDraft = "";
        render();
      } else if (e.key === "Enter" && preview.editField === "title" && bare) {
        e.preventDefault();
        commitPreviewEdit();
        render();
      } else if ((e.shiftKey || e.ctrlKey || e.metaKey) && e.key === "Enter") {
        e.preventDefault();
        commitPreviewEdit();
        render();
      }
      return true;
    }
    if (!task) return true;
    if (["s", "n", "o", "d", "b", "r", "x", "f"].includes(e.key)) {
      clearMarks(preview);
    }
    if (previewSteps.editor) {
      if (e.key === "Escape") {
        e.preventDefault();
        previewSteps.cancel();
        render();
      } else if (e.key === "Enter" && bare) {
        e.preventDefault();
        const persists = !previewSteps.editor.id || e.shiftKey;
        if (previewSteps.save(task, e.shiftKey) && persists)
          task.updatedAt = clock();
        render();
      }
      return true;
    }
    if (previewSteps.dirty && e.key === "Escape") {
      e.preventDefault();
      previewSteps.cancel();
      render();
      return true;
    }
    if (previewSteps.dirty && e.key === "Enter" && e.shiftKey && bare) {
      e.preventDefault();
      previewSteps.save(task, true);
      task.updatedAt = clock();
      render();
      return true;
    }
    if (
      e.altKey &&
      !e.ctrlKey &&
      !e.metaKey &&
      ["ArrowUp", "ArrowDown"].includes(e.key)
    ) {
      e.preventDefault();
      if (previewSteps.shift(task, e.key === "ArrowUp" ? -1 : 1)) {
        task.updatedAt = clock();
        render();
      }
      return true;
    }
    if (bare && ["Tab", "ArrowDown", "ArrowUp", "j", "k"].includes(e.key)) {
      e.preventDefault();
      previewSteps.move(
        task,
        e.shiftKey || ["ArrowUp", "k"].includes(e.key) ? -1 : 1,
        ["trail"],
      );
      render();
      root
        .querySelector(`[data-preview-step="${previewSteps.selected}"]`)
        ?.scrollIntoView({ block: "nearest" });
      return true;
    }
    if (bare && e.key === "Enter" && previewSteps.selected) {
      e.preventDefault();
      if (previewSteps.selected === "add") previewSteps.begin(task);
      else if (previewSteps.selected === "trail")
        previewSteps.trailOpen = !previewSteps.trailOpen;
      else {
        previewSteps.toggle(task);
        task.updatedAt = clock();
      }
      render();
      return true;
    }
    if (bare && e.key === "a") {
      e.preventDefault();
      previewSteps.begin(task);
      render();
      return true;
    }
    if (bare && e.key === "g") {
      e.preventDefault();
      previewSteps.trailOpen = !previewSteps.trailOpen;
      render();
      return true;
    }
    if (bare && e.key === "e") {
      e.preventDefault();
      clearMarks(preview);
      if (stepSelected(previewSteps))
        previewSteps.begin(task, previewSteps.selected);
      else openPreviewTaskPage("title");
      render();
      return true;
    }
    if (bare && e.key === "x" && stepSelected(previewSteps)) {
      e.preventDefault();
      if (previewSteps.remove(task)) task.updatedAt = clock();
      render();
      return true;
    }
    if (bare && ["ArrowLeft", "h"].includes(e.key)) {
      e.preventDefault();
      // Like the native parked task form, leaving the page keeps an unfinished preview
      // draft available when the right seat is focused again.
      preview.page = false;
      render();
      return true;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      leavePreviewTaskPage();
      render();
      return true;
    }
    if (bare && e.key === "d") {
      e.preventDefault();
      previewSetStatus("done");
      render();
      return true;
    }
    if (bare && e.key === "b") {
      e.preventDefault();
      previewToggleBlock();
      render();
      return true;
    }
    if (bare && e.key === "r") {
      e.preventDefault();
      previewToggleReview();
      render();
      return true;
    }
    // The page's status verbs match its footer, as on the main task page.
    if (bare && e.key === "s") {
      e.preventDefault();
      previewPrimaryVerb();
      render();
      return true;
    }
    if (bare && (e.key === "n" || e.key === "o")) {
      e.preventDefault();
      previewSetStatus(e.key === "n" ? "ready" : "open");
      render();
      return true;
    }
    if (bare && e.key === "u") {
      e.preventDefault();
      previewUndoDelete();
      render();
      return true;
    }
    if (bare && e.key === "?") {
      e.preventDefault();
      state.overlay = "help";
      state.helpQ = "";
      render();
      return true;
    }
    if (bare && e.key === ":") {
      e.preventDefault();
      state.overlay = "palette";
      state.paletteQ = "";
      state.paletteI = 0;
      render();
      return true;
    }
    return true;
  }

  function handlePreviewBoardKey(e) {
    if (!projectsPreviewFocused() || preview.page || state.overlay)
      return false;
    const bare = !e.ctrlKey && !e.metaKey && !e.altKey;
    if (e.key === "Escape") {
      e.preventDefault();
      if (preview.searchPinned) {
        preview.searchQuery = "";
        preview.searchPinned = false;
        ensurePreviewSelection();
      } else if (preview.peekId) preview.peekId = null;
      else state.stage = "split";
      render();
      return true;
    }
    if (bare && e.shiftKey && e.key === "M") {
      e.preventDefault();
      if (!markFoldedGroup(preview)) toggleMarkMode(preview);
      preview.message = "";
      render();
      return true;
    }
    if (bare && (e.key === "j" || e.key === "ArrowDown")) {
      e.preventDefault();
      if (e.shiftKey && !preview.markMode) return true;
      if (e.shiftKey) markCurrent(preview);
      movePreview(1);
      render();
      return true;
    }
    if (bare && (e.key === "k" || e.key === "ArrowUp")) {
      e.preventDefault();
      if (e.shiftKey && !preview.markMode) return true;
      if (e.shiftKey) markCurrent(preview);
      movePreview(-1);
      render();
      return true;
    }
    if (
      bare &&
      ["ArrowRight", "l", "ArrowLeft", "h"].includes(e.key) &&
      foldHeader(
        previewRows().find(
          (item) => item.selectable && item.id === preview.selectedId,
        ),
        ["ArrowLeft", "h"].includes(e.key),
        preview,
      )
    ) {
      e.preventDefault();
      render();
      return true;
    }
    if (bare && ["ArrowRight", "l"].includes(e.key)) {
      e.preventDefault();
      preview.peekId = preview.selectedId;
      render();
      return true;
    }
    if (bare && ["ArrowLeft", "h"].includes(e.key)) {
      e.preventDefault();
      if (preview.peekId) preview.peekId = null;
      else state.stage = "split";
      render();
      return true;
    }
    if (bare && e.key === " ") {
      e.preventDefault();
      if (preview.markMode) toggleMark(preview);
      render();
      return true;
    }
    if (bare && e.key === "Enter") {
      e.preventDefault();
      const row = previewRows().find(
        (item) => item.selectable && item.id === preview.selectedId,
      );
      if (row?.kind === "group") openGroupTarget(row.target);
      else if (row?.kind === "archived") {
        // Headers fold with ← / →; Enter on the archived heading does nothing.
      } else if (previewTask()) openPreviewTaskPage();
      render();
      return true;
    }
    if (bare && e.key === "+") {
      e.preventDefault();
      openQuickAdd("preview");
      render();
      return true;
    }
    if (bare && e.key === "s") {
      e.preventDefault();
      previewPrimaryVerb();
      render();
      return true;
    }
    if (bare && e.key === "d") {
      e.preventDefault();
      previewSetStatus("done");
      render();
      return true;
    }
    if (bare && e.key === "b") {
      e.preventDefault();
      previewToggleBlock();
      render();
      return true;
    }
    if (bare && e.key === "r") {
      e.preventDefault();
      previewToggleReview();
      render();
      return true;
    }
    if (bare && e.key === "o") {
      e.preventDefault();
      previewSetStatus("open");
      render();
      return true;
    }
    if (bare && e.key === "f") {
      e.preventDefault();
      previewFileSelected();
      render();
      return true;
    }
    if (bare && e.key === "x") {
      e.preventDefault();
      previewDeleteSelected();
      render();
      return true;
    }
    if (bare && e.key === "u") {
      e.preventDefault();
      previewUndoDelete();
      render();
      return true;
    }
    if (bare && (e.key === "z" || e.key === "D")) {
      e.preventDefault();
      clearMarks(preview);
      preview.drawer = !preview.drawer;
      ensurePreviewSelection();
      render();
      return true;
    }
    if (bare && e.key === "g") {
      e.preventDefault();
      openLayoutPicker("group");
      render();
      return true;
    }
    if (bare && e.key === "S") {
      e.preventDefault();
      openLayoutPicker("sort");
      render();
      return true;
    }
    if (bare && e.key === "F") {
      e.preventDefault();
      foldAllGroups(preview);
      render();
      return true;
    }
    if (bare && e.key === "e") {
      e.preventDefault();
      if (previewTask()) openPreviewTaskPage("title");
      render();
      return true;
    }
    if (bare && e.key === "n") {
      e.preventDefault();
      previewSetStatus("ready");
      render();
      return true;
    }
    if (bare && e.key === "t") {
      e.preventDefault();
      openPreviewFilter();
      render();
      return true;
    }
    if (bare && e.key === "?") {
      e.preventDefault();
      state.overlay = "help";
      state.helpQ = "";
      render();
      return true;
    }
    return false;
  }

  function onKey(e) {
    // Never swallow keys pressed on the landing chrome inside the pane
    // (pane bar, layout toggle, divider): those keep their own keyboard
    // behavior. Buttons inside the board canvas (rows, tabs, chips, verbs,
    // close boxes) also keep native activation, except while the quick-add
    // overlay is open and borrowing the frame's keys for its input.
    const el = e.target;
    if (el !== frame) {
      if (el.closest(".pane-bar, .layout-toggle, [data-divider]")) return;
      if (state.overlay !== "quick" && el.closest("button")) return;
    }
    if (e.key.toLowerCase() !== "x") {
      state.pendingDelete = null;
      preview.pendingDelete = null;
    }
    const markOwner =
      projectsPreviewFocused() || projectsPreviewPage() ? preview : state;
    const textEntryOwnsCapitalM =
      [
        "quick",
        "help",
        "palette",
        "search",
        "filter",
        "preview-filter",
        "desk-filter",
        "group",
        "sort",
      ].includes(state.overlay) ||
      Boolean(
        state.editField ||
        preview.editField ||
        steps.editor ||
        previewSteps.editor,
      );
    if (
      !textEntryOwnsCapitalM &&
      e.key === "M" &&
      e.shiftKey &&
      !e.ctrlKey &&
      !e.altKey &&
      !e.metaKey &&
      markOwner.markMode
    ) {
      e.preventDefault();
      clearMarks(markOwner);
      markOwner.message = "";
      render();
      return;
    }
    if (
      e.key === "Escape" &&
      !e.shiftKey &&
      !e.ctrlKey &&
      !e.altKey &&
      !e.metaKey &&
      markOwner.markMode
    ) {
      e.preventDefault();
      clearMarks(markOwner);
      markOwner.message = "";
      render();
      return;
    }
    if (el.id === "tsk-project-search") {
      const owner = searchOwner();
      if (e.key === "Escape") {
        e.preventDefault();
        updateSearchQuery(owner, "");
        owner.searchPinned = false;
        state.overlay = null;
        render();
        frame.focus({ preventScroll: true });
        return;
      }
      if (e.key === "Enter" && !e.ctrlKey && !e.altKey && !e.metaKey) {
        e.preventDefault();
        pinSearch(owner);
        state.overlay = null;
        render();
        frame.focus({ preventScroll: true });
        return;
      }
      return;
    }
    const wide = isWideSplit();
    const taskPageActive = taskFocus();
    if (state.overlay === "quick") {
      if (state.quickExpanded) {
        if (e.key === "Escape") {
          e.preventDefault();
          collapseQuickAdd();
          render();
          return;
        }
        if (e.key === "Tab") {
          e.preventDefault();
          movePageFocus(e.shiftKey, state.quickOwner === "preview");
          render();
          return;
        }
        if ((e.shiftKey || e.ctrlKey || e.metaKey) && e.key === "Enter") {
          e.preventDefault();
          saveExpandedDraft();
          render();
          return;
        }
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        state.overlay = null;
        state.quickOwner = "outer";
        state.refuse = "";
        frame.focus();
        render();
        return;
      }
      if (e.key === "Enter" && !e.ctrlKey && !e.altKey && !e.metaKey) {
        e.preventDefault();
        saveDraft(e.shiftKey);
        if (!e.shiftKey) frame.focus();
        render();
        return;
      }
      if (e.key === "Tab") {
        e.preventDefault();
        expandQuickAdd();
        render();
      }
      return;
    }

    if (handlePreviewPageKey(e) || handlePreviewBoardKey(e)) return;

    if (taskPageActive && !state.overlay && !state.editField) {
      const task = selectedTask();
      const bare = !e.ctrlKey && !e.metaKey && !e.altKey;
      if (steps.editor) {
        if (e.key === "Escape") {
          e.preventDefault();
          steps.cancel();
          render();
        } else if (e.key === "Enter" && bare) {
          e.preventDefault();
          const persists = !steps.editor.id || e.shiftKey;
          if (steps.save(task, e.shiftKey) && persists)
            task.updatedAt = clock();
          render();
        }
        return;
      }
      if (steps.dirty && e.key === "Escape") {
        e.preventDefault();
        steps.cancel();
        render();
        return;
      }
      if (steps.dirty && e.key === "Enter" && e.shiftKey && bare) {
        e.preventDefault();
        steps.save(task, true);
        task.updatedAt = clock();
        render();
        return;
      }
      if (
        e.altKey &&
        !e.ctrlKey &&
        !e.metaKey &&
        ["ArrowUp", "ArrowDown"].includes(e.key)
      ) {
        e.preventDefault();
        if (steps.shift(task, e.key === "ArrowUp" ? -1 : 1)) {
          task.updatedAt = clock();
          render();
        }
        return;
      }
      if (bare && ["Tab", "ArrowDown", "ArrowUp", "j", "k"].includes(e.key)) {
        e.preventDefault();
        steps.move(
          task,
          e.shiftKey || ["ArrowUp", "k"].includes(e.key) ? -1 : 1,
          ["trail"],
        );
        render();
        root
          .querySelector(`[data-step="${steps.selected}"]`)
          ?.scrollIntoView({ block: "nearest" });
        return;
      }
      if (bare && e.key === "Enter" && steps.selected) {
        e.preventDefault();
        if (steps.selected === "add") steps.begin(task);
        else if (steps.selected === "trail") steps.trailOpen = !steps.trailOpen;
        else {
          steps.toggle(task);
          task.updatedAt = clock();
        }
        render();
        return;
      }
      if (bare && e.key === "a") {
        e.preventDefault();
        steps.begin(task);
        render();
        return;
      }
      if (bare && e.key === "g") {
        e.preventDefault();
        steps.trailOpen = !steps.trailOpen;
        render();
        return;
      }
      if (bare && e.key === "e" && stepSelected(steps)) {
        e.preventDefault();
        steps.begin(task, steps.selected);
        render();
        return;
      }
      if (bare && e.key === "x" && stepSelected(steps)) {
        e.preventDefault();
        if (steps.remove(task)) task.updatedAt = clock();
        render();
        return;
      }
      steps.marked = null;
      if (steps.dirty && ["e", "n", "f", "p"].includes(e.key)) {
        e.preventDefault();
        return;
      }
    }
    if (taskPageActive && state.editField) {
      if (e.key === "Tab") {
        e.preventDefault();
        movePageFocus(e.shiftKey);
        render();
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        state.editField = null;
        frame.focus();
        render();
        return;
      }
      // Shift+Enter saves, as the footer says; plain Enter saves the title and opens a
      // line in the notes.
      if (
        e.key === "Enter" &&
        (state.editField === "title" || e.shiftKey || e.ctrlKey || e.metaKey)
      ) {
        e.preventDefault();
        commitEdit();
        render();
      }
      return;
    }

    if (state.overlay === "help") {
      if (e.key === "Escape") {
        e.preventDefault();
        if (state.helpQ) state.helpQ = "";
        else state.overlay = null;
        render();
        return;
      }
      if (e.key === "Backspace") {
        e.preventDefault();
        state.helpQ = state.helpQ.slice(0, -1);
        render();
        return;
      }
      if (["ArrowUp", "ArrowDown", "PageUp", "PageDown"].includes(e.key)) {
        e.preventDefault();
        const body = frame.querySelector(".tsk-help-body");
        const direction = e.key === "ArrowUp" || e.key === "PageUp" ? -1 : 1;
        body?.scrollBy({
          top: direction * (e.key.startsWith("Page") ? body.clientHeight : 24),
        });
        return;
      }
      if (e.key.length === 1 && !e.altKey && !e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        state.helpQ += e.key;
        render();
      }
      return;
    }

    if (state.overlay === "palette") {
      if (e.key === "Escape") {
        e.preventDefault();
        state.overlay = null;
        render();
        return;
      }
      if (e.key === "Enter") {
        e.preventDefault();
        const cmds = paletteCommands();
        const cmd = cmds[state.paletteI];
        state.overlay = null;
        if (cmd) cmd.run();
        render();
        return;
      }
      if (e.key === "ArrowDown" || e.key === "j") {
        e.preventDefault();
        state.paletteI += 1;
        render();
        return;
      }
      if (e.key === "ArrowUp" || e.key === "k") {
        e.preventDefault();
        state.paletteI = Math.max(0, state.paletteI - 1);
        render();
        return;
      }
      if (e.key === "Backspace") {
        e.preventDefault();
        state.paletteQ = state.paletteQ.slice(0, -1);
        state.paletteI = 0;
        render();
        return;
      }
      if (e.key.length === 1 && !e.altKey && !e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        state.paletteQ += e.key;
        state.paletteI = 0;
        render();
      }
      return;
    }

    if (state.overlay === "search") {
      const owner = searchOwner();
      if (e.key === "Escape") {
        e.preventDefault();
        updateSearchQuery(owner, "");
        owner.searchPinned = false;
        state.overlay = null;
        render();
        return;
      }
      if (e.key === "Enter") {
        e.preventDefault();
        pinSearch(owner);
        state.overlay = null;
        render();
        return;
      }
      if (e.key === "Backspace") {
        e.preventDefault();
        updateSearchQuery(owner, owner.searchQuery.slice(0, -1));
        render();
        return;
      }
      if (e.key.length === 1 && !e.altKey && !e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        updateSearchQuery(owner, owner.searchQuery + e.key);
        render();
      }
      return;
    }

    if (state.overlay === "preview-filter") {
      e.preventDefault();
      if (e.key === "Escape") state.overlay = null;
      else if (["Tab", "ArrowLeft", "ArrowRight"].includes(e.key))
        switchFilterTab();
      else if (e.key === "Enter") choosePreviewFilter(state.filterI);
      else if (["ArrowDown", "j"].includes(e.key))
        state.filterI = Math.min(
          previewFilterOptions().length - 1,
          state.filterI + 1,
        );
      else if (["ArrowUp", "k"].includes(e.key))
        state.filterI = Math.max(0, state.filterI - 1);
      render();
      return;
    }
    if (state.overlay === "desk-filter") {
      e.preventDefault();
      if (e.key === "Escape") state.overlay = null;
      else if (e.key === "Enter") chooseDeskFilter(state.filterI);
      else if (["ArrowLeft", "ArrowRight", "h", "l", "Tab"].includes(e.key)) {
        // The three tabs wrap: ←, h and shift+tab step back.
        const back =
          ["ArrowLeft", "h"].includes(e.key) || (e.key === "Tab" && e.shiftKey);
        const at = DESK_FILTER_TABS.indexOf(state.deskFilterTab);
        const step = back ? DESK_FILTER_TABS.length - 1 : 1;
        openDeskFilter(DESK_FILTER_TABS[(at + step) % DESK_FILTER_TABS.length]);
      } else if (["ArrowDown", "j"].includes(e.key))
        state.filterI = Math.min(
          deskFilterOptions().length - 1,
          state.filterI + 1,
        );
      else if (["ArrowUp", "k"].includes(e.key))
        state.filterI = Math.max(0, state.filterI - 1);
      render();
      return;
    }
    if (state.overlay === "group" || state.overlay === "sort") {
      e.preventDefault();
      const kind = state.overlay;
      const count = (
        kind === "group"
          ? groupChoices(state.layoutOwner)
          : sortChoices(state.layoutOwner)
      ).length;
      if (e.key === "Escape") {
        state.overlay = null;
        state.layoutOwner = "outer";
      } else if (e.key === "Enter") chooseLayout(kind, state.filterI);
      else if (["ArrowDown", "j"].includes(e.key))
        state.filterI = Math.min(count - 1, state.filterI + 1);
      else if (["ArrowUp", "k"].includes(e.key))
        state.filterI = Math.max(0, state.filterI - 1);
      render();
      return;
    }
    if (state.overlay === "filter") {
      e.preventDefault();
      if (e.key === "Escape") state.overlay = null;
      else if (["Tab", "ArrowLeft", "ArrowRight"].includes(e.key))
        switchFilterTab();
      else if (e.key === "Enter") chooseFilter(state.filterI);
      else if (["ArrowDown", "j"].includes(e.key))
        state.filterI = Math.min(filterOptions().length - 1, state.filterI + 1);
      else if (["ArrowUp", "k"].includes(e.key))
        state.filterI = Math.max(0, state.filterI - 1);
      render();
      return;
    }
    if (!state.overlay && !taskPageActive && e.key === "t" && isDeskLens()) {
      e.preventDefault();
      openDeskFilter();
      render();
      return;
    }
    if (
      !state.overlay &&
      !taskPageActive &&
      ((e.key === "t" && state.focusProject) ||
        (e.key === "v" && state.tab === "projects"))
    ) {
      e.preventDefault();
      openFilter();
      render();
      return;
    }
    if (state.overlay === "picker") {
      const opts = pickerOptions();
      if (e.key === "Escape") {
        e.preventDefault();
        state.overlay = null;
        render();
        return;
      }
      if (e.key === "Enter") {
        e.preventDefault();
        const name = opts[state.pickerI];
        if (name === "desk") goTab("desk");
        else openProject(name);
        state.overlay = null;
        render();
        return;
      }
      if (e.key === "ArrowDown" || e.key === "j") {
        e.preventDefault();
        state.pickerI = Math.min(opts.length - 1, state.pickerI + 1);
        render();
        return;
      }
      if (e.key === "ArrowUp" || e.key === "k") {
        e.preventDefault();
        state.pickerI = Math.max(0, state.pickerI - 1);
        render();
      }
      // `s` steps to the next order; the highlight stays on its project.
      if (e.key === "s") {
        e.preventDefault();
        const name = opts[state.pickerI];
        state.projectSort =
          PROJECT_SORTS[
            (PROJECT_SORTS.indexOf(state.projectSort) + 1) %
              PROJECT_SORTS.length
          ];
        state.pickerI = Math.max(0, pickerOptions().indexOf(name));
        render();
      }
      return;
    }

    const alt = e.altKey || e.ctrlKey || e.metaKey;
    if (
      taskPageActive &&
      !e.altKey &&
      !e.ctrlKey &&
      ["j", "k", "ArrowDown", "ArrowUp", "1", "2", "3", "+", "z", "D"].includes(
        e.key,
      )
    ) {
      e.preventDefault();
      return;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      if (state.searchPinned) {
        state.searchQuery = "";
        state.searchPinned = false;
        ensureSelection(buildRows());
      } else if (taskPageActive) {
        state.overlay = null;
        leaveTaskPage();
      } else if (state.peekId) state.peekId = null;
      else if (wide && state.stage === "split") {
        if (projectsOverview() && previewHasUnsavedWork())
          preview.message = "save or cancel edits before switching tasks";
        else stageLeft();
      }
      // The terminal exits at the full-board root on any tab. A browser demo has no
      // process to exit, so release keyboard focus without changing the selected tab.
      else frame.blur();
      render();
      return;
    }
    if (e.key === "/" && !taskPageActive) {
      e.preventDefault();
      searchOwner().searchPinned = false;
      state.overlay = "search";
      render();
      return;
    }
    if (e.key === "?") {
      e.preventDefault();
      state.overlay = "help";
      state.helpQ = "";
      render();
      return;
    }
    if (e.key === ":") {
      e.preventDefault();
      state.overlay = "palette";
      state.paletteQ = "";
      state.paletteI = 0;
      render();
      return;
    }
    if (e.key === "+") {
      e.preventDefault();
      openQuickAdd();
      render();
      return;
    }
    if (e.key === "1" || e.key === "2" || e.key === "3") {
      e.preventDefault();
      goTab(TABS[Number(e.key) - 1][0]);
      render();
      return;
    }
    if (e.key === "p" || e.key === "P") {
      e.preventDefault();
      state.overlay = "picker";
      state.pickerI = Math.max(
        0,
        pickerOptions().indexOf(state.selectedProject),
      );
      render();
      return;
    }
    if (e.key === "z" || e.key === "D") {
      e.preventDefault();
      clearMarks();
      state.drawer = !state.drawer;
      render();
      return;
    }
    // Bare letters stay verbs in the demo, so the group picker is g, the sort picker
    // Shift+S and fold-all Shift+F; ←/→ folds one header, a click selects it, and Enter or a
    // double-click opens its board.
    if (e.key === "g" && !e.altKey && !e.ctrlKey && !e.metaKey) {
      e.preventDefault();
      openLayoutPicker("group");
      render();
      return;
    }
    if (e.key === "S" && !alt) {
      e.preventDefault();
      openLayoutPicker("sort");
      render();
      return;
    }
    if (e.key === "F" && !alt) {
      e.preventDefault();
      if (!taskPageActive) toggleAllGroups();
      render();
      return;
    }
    // `z` is the drawer here, so hiding the message lines is Shift+Z.
    if (e.key === "Z" && !alt) {
      e.preventDefault();
      if (!taskPageActive) toggleMessages();
      render();
      return;
    }
    if (!taskPageActive && !alt && e.shiftKey && e.key === "M") {
      e.preventDefault();
      if (!markFoldedGroup()) toggleMarkMode();
      state.message = "";
      render();
      return;
    }
    if (e.key === "j" || e.key === "ArrowDown") {
      e.preventDefault();
      if (e.shiftKey && !state.markMode) return;
      if (e.shiftKey) markCurrent();
      move(1);
      render();
      return;
    }
    if (e.key === "k" || e.key === "ArrowUp") {
      e.preventDefault();
      if (e.shiftKey && !state.markMode) return;
      if (e.shiftKey) markCurrent();
      move(-1);
      render();
      return;
    }
    if (
      !alt &&
      !taskPageActive &&
      ["ArrowRight", "l", "ArrowLeft", "h"].includes(e.key) &&
      foldHeader(selectedRow(), ["ArrowLeft", "h"].includes(e.key))
    ) {
      e.preventDefault();
      render();
      return;
    }
    if (!alt && ["ArrowRight", "l"].includes(e.key)) {
      e.preventDefault();
      if (wide) {
        stageRight();
        state.peekId = null;
      } else if (!taskPageActive) {
        state.peekId = state.selectedId;
      }
      render();
      return;
    }
    if (!alt && ["ArrowLeft", "h"].includes(e.key)) {
      e.preventDefault();
      if (wide) stageLeft();
      else state.peekId = null;
      render();
      return;
    }
    if (!taskPageActive && e.key === " ") {
      e.preventDefault();
      if (state.markMode) toggleMark();
      render();
      return;
    }
    if (e.key === "Enter") {
      e.preventDefault();
      if (taskPageActive && state.stage === "page") leaveTaskPage();
      else {
        const row = selectedRow();
        if (row?.kind === "project") openProject(row.project);
        else if (row?.kind === "group") openGroupTarget(row.target);
        else if (row?.kind === "inbox" || row?.kind === "archived") {
          // Headers fold with ← / →; Enter on the inbox or archived heading does nothing.
        } else openFullPage();
      }
      render();
      return;
    }
    if (
      taskPageActive &&
      ["s", "n", "o", "d", "b", "r", "x", "f"].includes(e.key)
    ) {
      clearMarks();
    }
    if (
      !state.markedIds.size &&
      ["s", "n", "o", "d", "b", "r", "x", "f"].includes(e.key) &&
      selectedRow()?.kind !== "task"
    ) {
      clearMarks();
      return;
    }
    if (e.key === "s") {
      e.preventDefault();
      primaryVerb();
      render();
      return;
    }
    if (e.key === "d") {
      e.preventDefault();
      setStatus("done");
      render();
      return;
    }
    if (e.key === "o") {
      e.preventDefault();
      setStatus("open");
      render();
      return;
    }
    if (e.key === "b") {
      e.preventDefault();
      toggleBlock();
      render();
      return;
    }
    if (e.key === "r") {
      e.preventDefault();
      toggleReview();
      render();
      return;
    }
    if (e.key === "f") {
      e.preventDefault();
      fileSelected();
      render();
      return;
    }
    if (e.key === "x") {
      e.preventDefault();
      deleteSelected();
      render();
      return;
    }
    if (e.key === "u") {
      e.preventDefault();
      undoDelete();
      render();
      return;
    }
    if (e.key === "e") {
      e.preventDefault();
      clearMarks();
      state.pendingDelete = null;
      const task = selectedTask();
      if (task) {
        enterTaskStage();
        state.editField = "title";
        state.editDraft = task.title;
      }
      render();
      return;
    }
    if (e.key === "n") {
      e.preventDefault();
      setStatus("ready");
      render();
      return;
    }
    if (e.key === "q" && alt) {
      e.preventDefault();
      frame.blur();
      render();
    }
  }

  let lastClick = { id: null, at: 0 };
  let lastGroupClick = { key: null, at: 0 };
  // A click on any fold header (a sub-header, the inbox, or archived) only selects it. A
  // second click inside the double-click window opens what a sub-header names, or folds or
  // unfolds a header that opens nothing (`no thread`, `desk` on the desk, inbox, archived).
  function headerClick(match, form = state) {
    const row = foldContext(form).rows.find(match);
    if (!row) return;
    const now = Date.now();
    const double =
      lastGroupClick.key === row.id && now - lastGroupClick.at < 350;
    form.selectedId = row.id;
    form.peekId = null;
    if (!double) {
      lastGroupClick = { key: row.id, at: now };
      return;
    }
    lastGroupClick = { key: null, at: 0 };
    if (row.kind === "group" && groupTargetOpens(row.target)) {
      openGroupTarget(row.target);
      return;
    }
    foldHeader(row, !headerFolded(row, form), form);
  }
  const groupHeaderClick = (key, form = state) =>
    headerClick(
      (item) => item.kind === "group" && item.collapseKey === key,
      form,
    );
  const cancelReflowClick = () => {
    delete lastClick.reflow;
  };
  frame.addEventListener(
    "keydown",
    () => {
      cancelReflowClick();
      lastClick = { id: null, at: 0 };
    },
    true,
  );
  root.addEventListener("wheel", cancelReflowClick, { passive: true });
  root.addEventListener("pointermove", (e) => {
    if (e.buttons) cancelReflowClick();
  });
  root.addEventListener("pointerdown", (e) => {
    const previous = lastClick.reflow;
    if (
      e.button !== 0 ||
      (previous && (e.clientX !== previous.x || e.clientY !== previous.y))
    )
      cancelReflowClick();
  });
  root.addEventListener("pointercancel", cancelReflowClick);
  window.addEventListener("resize", cancelReflowClick);
  window.addEventListener("scroll", cancelReflowClick, true);

  root.addEventListener("click", (e) => {
    const deleteControl = e.target.closest(
      '[data-verb="delete"], [data-page-verb="delete"], [data-preview-page-verb="delete"]',
    );
    if (!deleteControl) {
      state.pendingDelete = null;
      preview.pendingDelete = null;
    }
    // Any click off a fold header disarms a pending header double-click.
    if (
      !e.target.closest(
        "[data-collapse], [data-preview-collapse], [data-inbox-header], [data-archived-header], [data-preview-inbox], [data-preview-archived]",
      )
    )
      lastGroupClick = { key: null, at: 0 };
    const previous = lastClick.reflow;
    cancelReflowClick();
    // Reflow must not turn the second click into a newly exposed task control.
    if (
      previous &&
      e.detail > 0 &&
      state.stage === "split" &&
      state.selectedId === lastClick.id &&
      Date.now() - lastClick.at < 350 &&
      e.clientX === previous.x &&
      e.clientY === previous.y &&
      frame.clientWidth === previous.width &&
      !state.editField &&
      !steps.editor &&
      !steps.dirty
    ) {
      lastClick = { id: null, at: 0 };
      openFullPage();
      render();
      return;
    }
    // A stage A click inside the task column slides to G first, then the control runs.
    const previewFilterControl = e.target.closest("[data-preview-filter]");
    if (previewFilterControl && projectsPreviewActive()) {
      if (state.stage === "split") stageRight();
      openPreviewFilter();
      render();
      return;
    }
    const previewFilterOption = e.target.closest(
      "[data-preview-filter-option]",
    );
    if (previewFilterOption && state.overlay === "preview-filter") {
      choosePreviewFilter(
        Number(previewFilterOption.dataset.previewFilterOption),
      );
      render();
      return;
    }
    const filterTab = e.target.closest("[data-filter-tab]");
    if (
      filterTab &&
      (state.overlay === "filter" || state.overlay === "preview-filter")
    ) {
      switchFilterTab(filterTab.dataset.filterTab);
      render();
      return;
    }
    const previewGroupControl = e.target.closest(
      "[data-preview-group-control]",
    );
    if (previewGroupControl && projectsPreviewActive()) {
      if (state.stage === "split") stageRight();
      openLayoutPicker("group");
      render();
      return;
    }
    const previewSortControl = e.target.closest("[data-preview-sort-control]");
    if (previewSortControl && projectsPreviewActive()) {
      if (state.stage === "split") stageRight();
      openLayoutPicker("sort");
      render();
      return;
    }
    const groupControl = e.target.closest("[data-group-control]");
    if (groupControl) {
      openLayoutPicker("group");
      render();
      return;
    }
    const sortControl = e.target.closest("[data-sort-control]");
    if (sortControl) {
      openLayoutPicker("sort");
      render();
      return;
    }
    const layoutOption = e.target.closest(
      "[data-group-option], [data-sort-option]",
    );
    if (
      layoutOption &&
      (state.overlay === "group" || state.overlay === "sort")
    ) {
      chooseLayout(
        state.overlay,
        Number(
          layoutOption.dataset.groupOption ?? layoutOption.dataset.sortOption,
        ),
      );
      render();
      return;
    }
    const deskFilterControl = e.target.closest("[data-desk-filter]");
    if (deskFilterControl) {
      openDeskFilter();
      render();
      return;
    }
    const deskFilterTab = e.target.closest("[data-desk-filter-tab]");
    if (deskFilterTab && state.overlay === "desk-filter") {
      openDeskFilter(deskFilterTab.dataset.deskFilterTab);
      render();
      return;
    }
    const deskFilterOption = e.target.closest("[data-desk-filter-option]");
    if (deskFilterOption && state.overlay === "desk-filter") {
      chooseDeskFilter(Number(deskFilterOption.dataset.deskFilterOption));
      render();
      return;
    }
    const filterControl = e.target.closest("[data-filter]");
    if (filterControl) {
      openFilter();
      render();
      return;
    }
    const filterOption = e.target.closest("[data-filter-option]");
    if (filterOption) {
      chooseFilter(Number(filterOption.dataset.filterOption));
      render();
      return;
    }
    const previewStepTarget = e.target.closest(
      "[data-preview-step], [data-preview-step-add]",
    );
    if (
      projectsPreviewPage() &&
      previewStepTarget &&
      e.target.id !== "tsk-preview-step-edit"
    ) {
      const task = previewTask();
      if (
        previewSteps.editor &&
        !previewSteps.editor.text.trim() &&
        !previewSteps.editor.id
      )
        previewSteps.cancel();
      else if (previewSteps.editor && !previewSteps.save(task, false)) {
        render();
        return;
      }
      if (previewStepTarget.hasAttribute("data-preview-step-add"))
        previewSteps.begin(task);
      else previewSteps.selected = previewStepTarget.dataset.previewStep;
      render();
      return;
    }
    const trailToggle = e.target.closest("[data-trail-toggle]");
    if (trailToggle) {
      const pageSteps =
        trailToggle.dataset.trailToggle === "preview" ? previewSteps : steps;
      pageSteps.selected = "trail";
      pageSteps.trailOpen = !pageSteps.trailOpen;
      render();
      return;
    }
    const stepTarget = e.target.closest("[data-step], [data-step-add]");
    if (stepTarget && e.target.id !== "tsk-step-edit") {
      const task = selectedTask();
      if (steps.editor && !steps.editor.text.trim() && !steps.editor.id)
        steps.cancel();
      else if (steps.editor && !steps.save(task, false)) {
        render();
        return;
      }
      enterTaskStage();
      if (stepTarget.hasAttribute("data-step-add")) steps.begin(task);
      else {
        steps.selected = stepTarget.dataset.step;
        steps.marked = null;
      }
      render();
      return;
    }
    const previewGroupHeader = e.target.closest("[data-preview-collapse]");
    if (previewGroupHeader && projectsPreviewActive()) {
      if (state.stage === "split") stageRight();
      groupHeaderClick(previewGroupHeader.dataset.previewCollapse, preview);
      render();
      return;
    }
    const previewInboxHeader = e.target.closest("[data-preview-inbox]");
    if (previewInboxHeader && projectsPreviewActive()) {
      if (state.stage === "split") stageRight();
      headerClick((item) => item.kind === "inbox", preview);
      ensurePreviewSelection();
      render();
      return;
    }
    const previewArchivedHeader = e.target.closest("[data-preview-archived]");
    if (previewArchivedHeader && projectsPreviewActive()) {
      if (state.stage === "split") stageRight();
      headerClick((item) => item.kind === "archived", preview);
      ensurePreviewSelection();
      render();
      return;
    }
    const previewTaskRow = e.target.closest("[data-preview-task]");
    if (previewTaskRow && projectsPreviewActive()) {
      const copyTarget = e.target.closest("[data-copy-task]");
      if (
        copyTarget &&
        (!preview.markMode || e.ctrlKey || e.metaKey || e.altKey || e.shiftKey)
      ) {
        const task = state.tasks.find(
          (item) => item.id === copyTarget.getAttribute("data-copy-task"),
        );
        if (task) copyTaskIdentifier(task);
        render();
        return;
      }
      const id = previewTaskRow.getAttribute("data-preview-task");
      if (previewHasUnsavedWork() && id !== preview.selectedId) return;
      const now = Date.now();
      if (state.stage === "split") stageRight();
      const markClick =
        preview.markMode &&
        !e.ctrlKey &&
        !e.metaKey &&
        !e.altKey &&
        !e.shiftKey;
      if (markClick) {
        preview.selectedId = id;
        toggleMark(preview);
        preview.peekId = null;
        frame.focus({ preventScroll: true });
      } else if (
        preview.selectedId === id &&
        now - (preview.lastClick || 0) < 350
      ) {
        openPreviewTaskPage();
      } else {
        preview.selectedId = id;
        preview.peekId = null;
      }
      preview.lastClick = markClick ? 0 : now;
      render();
      return;
    }
    const taskColumn = e.target.closest(
      ".tsk-task-column, .tsk-project-preview",
    );
    if (taskColumn && isWideSplit() && state.stage === "split") {
      stageRight();
      render();
      return;
    }
    const close = e.target.closest("[data-close]");
    if (close) {
      state.overlay = null;
      state.quickOwner = "outer";
      state.paletteQ = "";
      state.helpQ = "";
      frame.focus();
      render();
      return;
    }
    const copy = e.target.closest("[data-copy-task]");
    if (
      copy &&
      (!state.markMode || e.ctrlKey || e.metaKey || e.altKey || e.shiftKey)
    ) {
      const task = state.tasks.find(
        (item) => item.id === copy.getAttribute("data-copy-task"),
      );
      if (task) copyTaskIdentifier(task);
      render();
      return;
    }
    const tab = e.target.closest("[data-tab]");
    if (tab) {
      goTab(tab.getAttribute("data-tab"));
      render();
      return;
    }
    const chip = e.target.closest("[data-chip]");
    if (chip) {
      state.overlay = "picker";
      state.pickerI = Math.max(
        0,
        pickerOptions().indexOf(state.selectedProject),
      );
      render();
      return;
    }
    const inboxHeader = e.target.closest("[data-inbox-header]");
    if (inboxHeader) {
      headerClick((item) => item.kind === "inbox");
      render();
      return;
    }
    const archivedHeader = e.target.closest("[data-archived-header]");
    if (archivedHeader) {
      headerClick((item) => item.kind === "archived");
      render();
      return;
    }
    const projectRow = e.target.closest("[data-project-row]");
    if (projectRow) {
      const id = projectRow.dataset.navId;
      const project = projectRow.dataset.projectRow;
      const now = Date.now();
      if (lastClick.id === id && now - lastClick.at < 350) {
        if (
          projectsOverview() &&
          projectsPreviewActive() &&
          previewHasUnsavedWork()
        ) {
          preview.message = "save or cancel edits before switching tasks";
          render();
          return;
        }
        openProject(project);
      } else {
        if (
          projectsOverview() &&
          projectsPreviewActive() &&
          preview.project !== project &&
          !bindProjectPreviewFor(project)
        ) {
          render();
          return;
        }
        state.selectedId = id;
        if (projectsOverview() && isWideSplit()) {
          if (state.stage === "board") openProjectPreview();
          else if (state.stage === "rail") {
            bindProjectPreview();
            state.stage = "split";
          } else bindProjectPreview();
        }
      }
      lastClick = { id, at: now };
      render();
      return;
    }
    const group = e.target.closest("[data-collapse]");
    if (group) {
      if (steps.dirty || steps.editor) return;
      groupHeaderClick(group.getAttribute("data-collapse"));
      render();
      return;
    }
    const row = e.target.closest("[data-task]");
    if (row) {
      const id = row.getAttribute("data-task");
      if ((steps.dirty || steps.editor) && id !== state.selectedId) return;
      if (
        state.markMode &&
        !e.ctrlKey &&
        !e.metaKey &&
        !e.altKey &&
        !e.shiftKey
      ) {
        state.selectedId = id;
        toggleMark();
        state.peekId = null;
        lastClick = { id: null, at: 0 };
        frame.focus({ preventScroll: true });
        render();
        return;
      }
      const now = Date.now();
      const reflow =
        e.detail > 0 &&
        isWideSplit() &&
        (state.stage === "board" || state.stage === "rail") &&
        !state.editField &&
        !steps.editor &&
        !steps.dirty
          ? { x: e.clientX, y: e.clientY, width: frame.clientWidth }
          : null;
      if (lastClick.id === id && now - lastClick.at < 350) {
        state.selectedId = id;
        state.peekId = null;
        openFullPage();
      } else if (isWideSplit()) {
        if (state.stage === "board" || state.stage === "rail")
          state.stage = "split";
        state.selectedId = id;
        state.peekId = null;
        state.overlay = null;
      } else {
        state.selectedId = id;
        state.peekId = state.peekId === id ? null : id;
      }
      lastClick = { id, at: now, reflow };
      render();
      return;
    }
    const previewDrawer = e.target.closest("[data-preview-drawer]");
    if (previewDrawer) {
      clearMarks(preview);
      preview.drawer = !preview.drawer;
      ensurePreviewSelection();
      render();
      return;
    }
    const previewPageVerb = e.target.closest("[data-preview-page-verb]");
    if (previewPageVerb) {
      runPreviewPageVerb(
        previewPageVerb.getAttribute("data-preview-page-verb"),
      );
      render();
      return;
    }
    const previewVerb = e.target.closest("[data-preview-verb]");
    if (previewVerb) {
      runPreviewVerb(previewVerb.getAttribute("data-preview-verb"));
      render();
      return;
    }
    const drawer = e.target.closest("[data-drawer]");
    if (drawer) {
      clearMarks();
      state.drawer = !state.drawer;
      render();
      return;
    }
    const cmd = e.target.closest("[data-cmd]");
    if (cmd && state.overlay === "palette") {
      const hit = paletteCommands().find(
        (c) => c.id === cmd.getAttribute("data-cmd"),
      );
      state.overlay = null;
      if (hit) hit.run();
      render();
      return;
    }
    const hint = e.target.closest("[data-hint]");
    if (hint && runHint(hint.getAttribute("data-hint"))) {
      render();
      return;
    }
    const pageVerb = e.target.closest("[data-page-verb]");
    if (pageVerb) {
      runPageVerb(pageVerb.getAttribute("data-page-verb"));
      render();
      return;
    }
    const verb = e.target.closest("[data-verb]");
    if (verb) {
      runVerb(verb.getAttribute("data-verb"));
      render();
      return;
    }
    const pick = e.target.closest("[data-pick]");
    if (pick) {
      const name = pick.getAttribute("data-pick");
      if (name === "desk") goTab("desk");
      else openProject(name);
      state.overlay = null;
      render();
    }
  });

  frame.addEventListener("keydown", onKey);
  // The landing page's layout toggle asks for a stage directly (full terminal opens in split).
  frame.addEventListener("tsk:set-stage", (e) => {
    const stage = e.detail;
    if (!["board", "split", "rail", "page"].includes(stage)) return;
    if (projectsOverview()) {
      if (stage === "page" || (stage === "board" && previewHasUnsavedWork()))
        return;
      if (stage === "board") dropProjectPreview();
      else {
        if (!bindProjectPreview()) return;
        leavePreviewTaskPage();
      }
      state.stage = stage;
      state.stageOrigin = null;
      state.peekId = null;
      if (state.overlay !== "quick") state.overlay = null;
      render();
      return;
    }
    if (stage !== "board" && !state.selectedId) return;
    state.stage = stage;
    state.stageOrigin = null;
    state.peekId = null;
    if (state.overlay !== "quick") state.overlay = null;
    render();
  });
  frame.addEventListener("tsk:reset", () => {
    resetDemo();
    render();
  });
  let agentSimStep = 0;
  frame.addEventListener("tsk:agent-sim", () => {
    const existing = state.tasks.find(
      (t) => t.title === "Make webhook delivery idempotent" && !t.archived,
    );
    const now = clock();
    if (!existing || agentSimStep % 3 === 0) {
      const id = `n${state.nextId++}`;
      const num = state.nextNumber++;
      state.tasks.unshift({
        id,
        number: num,
        title: "Verify webhook retry backoff on 429s",
        notes:
          "Added by coding agent via `tsk add`: confirm exponential backoff and jitter when upstream returns 429.",
        status: "open",
        project: "launchpad",
        thread: "api",
        assignee: "claude",
        steps: [
          { id: `${id}-s1`, text: "Simulate 429 burst in tests", done: false },
          { id: `${id}-s2`, text: "Cap retry window at 30s", done: false },
        ],
        archived: false,
        createdAt: now,
        updatedAt: now,
      });
      openProject("launchpad");
      state.inboxOpen = true;
      state.selectedId = id;
      state.flashId = id;
      state.message = `agent ran tsk add · T${num} landed in inbox`;
    } else if (agentSimStep % 3 === 1) {
      existing.status = "started";
      existing.updatedAt = now;
      if (existing.steps?.[0]) existing.steps[0].done = true;
      openProject("launchpad");
      state.selectedId = existing.id;
      state.flashId = existing.id;
      state.message = `agent ran tsk status T${existing.number} started · step 1 checked`;
    } else {
      existing.status = "review";
      existing.updatedAt = now;
      existing.block = {
        kind: "review",
        done: "Deduplicated webhook events and added concurrent retry test",
        checks: [
          {
            text: "Duplicate deliveries apply side effects once",
            state: "open",
          },
          { text: "Concurrent retries stay idempotent", state: "open" },
        ],
        round: 1,
        by: "claude",
        at: now,
      };
      goTab("desk");
      state.selectedId = existing.id;
      state.flashId = existing.id;
      state.message = `agent ran tsk status T${existing.number} review · moved to NEEDS YOU`;
    }
    agentSimStep += 1;
    render();
    window.setTimeout(() => {
      state.flashId = null;
      render();
    }, 900);
  });
  let lastWidth = root.clientWidth;
  let lastHeight = root.clientHeight;
  let lastCols = terminalColumns();
  let resizeFrame = 0;
  let scrollbarFrame = 0;
  new ResizeObserver(() => {
    const nextWidth = root.clientWidth;
    const nextHeight = root.clientHeight;
    const nextCols = terminalColumns();
    if (nextWidth === lastWidth && nextCols === lastCols) {
      if (nextHeight !== lastHeight) {
        lastHeight = nextHeight;
        if (!scrollbarFrame) {
          scrollbarFrame = window.requestAnimationFrame(() => {
            scrollbarFrame = 0;
            refreshPageScrollbars();
          });
        }
      }
      return;
    }
    lastWidth = nextWidth;
    lastHeight = nextHeight;
    lastCols = nextCols;
    if (resizeFrame) return;
    resizeFrame = window.requestAnimationFrame(() => {
      resizeFrame = 0;
      render();
    });
  }).observe(root);
  document.fonts?.ready?.then(() => {
    const nextCols = terminalColumns();
    if (nextCols !== lastCols) {
      lastCols = nextCols;
      render();
    }
  });
  frame.addEventListener("focusin", () => frame.classList.add("is-focused"));
  frame.addEventListener("focusout", (e) => {
    if (!frame.contains(e.relatedTarget)) frame.classList.remove("is-focused");
  });

  render();
  frame.dispatchEvent(new CustomEvent("tsk:ready"));
})();
