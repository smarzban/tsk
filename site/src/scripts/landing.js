(() => {
  // Mark JS availability before the first paint of any [data-reveal] band:
  // without this class every band stays fully visible (no-JS fallback).
  document.documentElement.classList.add("js");

  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  // ── reveal on scroll ─────────────────────────────────────────────────────
  const reveal = document.querySelectorAll("[data-reveal]");
  if ("IntersectionObserver" in window && !reduced) {
    const io = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting) {
            entry.target.classList.add("is-in");
            io.unobserve(entry.target);
          }
        }
      },
      { threshold: 0.12, rootMargin: "0px 0px -6% 0px" },
    );
    reveal.forEach((el) => io.observe(el));
  } else {
    reveal.forEach((el) => el.classList.add("is-in"));
  }

  // ── status cycle + interactive status rail ──────────────────────────────
  const cycle = document.querySelector("[data-cycle]");
  if (cycle) {
    const steps = [
      {
        status: "open",
        sec: "inbox",
        glyph: "◌",
        key: "ctrl+n",
        next: "ready",
      },
      {
        status: "ready",
        sec: "ON DECK",
        glyph: "○",
        key: "ctrl+s",
        next: "started",
      },
      {
        status: "started",
        sec: "IN MOTION",
        glyph: "●",
        key: "ctrl+b",
        next: "blocked",
      },
      {
        status: "blocked",
        sec: "NEEDS YOU",
        glyph: "■",
        key: "ctrl+b",
        next: "ready",
      },
      {
        status: "ready",
        sec: "ON DECK",
        glyph: "○",
        key: "ctrl+r",
        next: "review",
      },
      {
        status: "review",
        sec: "NEEDS YOU",
        glyph: "▲",
        key: "ctrl+d",
        next: "done",
      },
      {
        status: "done",
        sec: "DONE",
        glyph: "✓",
        key: "ctrl+o",
        next: "open",
      },
    ];
    const sec = cycle.querySelector("[data-cycle-sec]");
    const glyph = cycle.querySelector("[data-cycle-glyph]");
    const key = cycle.querySelector("[data-cycle-key]");
    const next = cycle.querySelector("[data-cycle-next]");
    const railItems = [...document.querySelectorAll("[data-rail-status]")];
    let i = 0;
    const paint = () => {
      const s = steps[i];
      sec.textContent = s.sec;
      glyph.textContent = s.glyph;
      key.textContent = s.key;
      next.textContent = s.next;
      railItems.forEach((li) => {
        const active = li.dataset.railStatus === s.status;
        li.classList.toggle("is-active", active);
        const btn = li.querySelector("[data-rail-pick]");
        if (btn) btn.setAttribute("aria-pressed", active ? "true" : "false");
      });
      cycle.classList.remove("is-tick");
      // restart the tick animation
      void cycle.offsetWidth;
      cycle.classList.add("is-tick");
    };
    paint();
    let timer = null;
    let inView = !("IntersectionObserver" in window);
    const start = () => {
      if (reduced || timer || document.hidden) return;
      timer = window.setInterval(() => {
        i = (i + 1) % steps.length;
        paint();
      }, 2200);
    };
    const stop = () => {
      if (!timer) return;
      window.clearInterval(timer);
      timer = null;
    };
    const restart = () => {
      stop();
      if (inView) start();
    };
    railItems.forEach((li) => {
      const btn = li.querySelector("[data-rail-pick]");
      if (!btn) return;
      btn.addEventListener("click", () => {
        const idx = steps.findIndex(
          (step) => step.status === btn.dataset.railPick,
        );
        if (idx >= 0) {
          i = idx;
          paint();
          restart();
        }
      });
    });
    if (!reduced) {
      if ("IntersectionObserver" in window) {
        const io = new IntersectionObserver(
          (entries) => {
            entries.forEach((e) => {
              inView = e.isIntersecting;
              if (inView) start();
              else stop();
            });
          },
          { threshold: 0.2 },
        );
        io.observe(cycle);
      } else {
        start();
      }
      document.addEventListener("visibilitychange", () => {
        if (document.hidden) stop();
        else if (inView) start();
      });
    }
  }

  // ── hero install switcher (sh · brew · windows · agent) ─────────────────
  const heroInstall = document.querySelector("[data-hero-install]");
  if (heroInstall) {
    const methodButtons = [
      ...heroInstall.querySelectorAll("[data-hero-method]"),
    ];
    const shellEl = heroInstall.querySelector("[data-hero-shell]");
    const promptEl = heroInstall.querySelector("[data-hero-shell-prompt]");
    const cmdEl = heroInstall.querySelector("[data-hero-shell-cmd]");
    const pickMethod = (id) => {
      const hit = methodButtons.find((b) => b.dataset.heroMethod === id);
      if (!hit || !promptEl || !cmdEl) return;
      methodButtons.forEach((b) =>
        b.setAttribute("aria-pressed", b === hit ? "true" : "false"),
      );
      const prompt = hit.dataset.heroPrompt || "";
      promptEl.textContent = prompt ? `${prompt} ` : "";
      promptEl.hidden = !prompt;
      cmdEl.textContent = hit.dataset.heroCmd || "";
      shellEl?.classList.toggle("is-prompt-text", !prompt);
    };
    methodButtons.forEach((btn) =>
      btn.addEventListener("click", () => pickMethod(btn.dataset.heroMethod)),
    );
    const platform =
      navigator.userAgentData?.platform || navigator.userAgent || "";
    if (/win/i.test(platform)) pickMethod("ps1");
  }

  // ── cycling agent name in `tsk setup <agent>` ───────────────────────────
  const setupRow = document.querySelector("[data-setup-cycle]");
  const setupAgent = setupRow?.querySelector("[data-setup-agent]");
  if (setupRow && setupAgent) {
    const agents = (setupRow.dataset.setupCycle || "")
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    if (agents.length > 1 && !reduced) {
      let idx = 0;
      let timer = null;
      let paused = false;
      let inView = !("IntersectionObserver" in window);
      const step = () => {
        idx = (idx + 1) % agents.length;
        setupAgent.textContent = agents[idx];
        setupAgent.classList.remove("is-tick");
        void setupAgent.offsetWidth;
        setupAgent.classList.add("is-tick");
      };
      const start = () => {
        if (timer || paused || document.hidden || !inView) return;
        timer = window.setInterval(step, 2000);
      };
      const stop = () => {
        if (!timer) return;
        window.clearInterval(timer);
        timer = null;
      };
      setupRow.addEventListener("mouseenter", () => {
        paused = true;
        stop();
      });
      setupRow.addEventListener("mouseleave", () => {
        paused = false;
        start();
      });
      setupRow.addEventListener("focusin", () => {
        paused = true;
        stop();
      });
      setupRow.addEventListener("focusout", (e) => {
        if (!setupRow.contains(e.relatedTarget)) {
          paused = false;
          start();
        }
      });
      if ("IntersectionObserver" in window) {
        new IntersectionObserver(
          (entries) => {
            entries.forEach((e) => {
              inView = e.isIntersecting;
              if (inView) start();
              else stop();
            });
          },
          { threshold: 0.2 },
        ).observe(setupRow);
      } else {
        start();
      }
      document.addEventListener("visibilitychange", () => {
        if (document.hidden) stop();
        else start();
      });
    }
  }

  // ── install tabs ─────────────────────────────────────────────────────────
  const install = document.querySelector("[data-install]");
  if (install) {
    const tabs = [...install.querySelectorAll("[data-install-tab]")];
    const panels = [...install.querySelectorAll("[data-install-panel]")];
    const select = (name, focus = false) => {
      tabs.forEach((tab) => {
        const on = tab.dataset.installTab === name;
        tab.setAttribute("aria-selected", on ? "true" : "false");
        tab.tabIndex = on ? 0 : -1;
        if (on && focus) tab.focus();
      });
      panels.forEach((panel) => {
        panel.hidden = panel.dataset.installPanel !== name;
      });
    };
    tabs.forEach((tab, idx) => {
      tab.addEventListener("click", () => select(tab.dataset.installTab));
      tab.addEventListener("keydown", (e) => {
        if (e.key !== "ArrowRight" && e.key !== "ArrowLeft") return;
        e.preventDefault();
        const delta = e.key === "ArrowRight" ? 1 : -1;
        const nextTab = tabs[(idx + delta + tabs.length) % tabs.length];
        select(nextTab.dataset.installTab, true);
      });
    });
  }

  // ── demo layouts: beside an agent (78 columns) or the full terminal ───────
  const split = document.querySelector("[data-split]");
  const board = document.getElementById("tsk-demo");
  const frame = document.getElementById("board-demo");
  if (split && board && frame) {
    const divider = split.querySelector("[data-divider]");
    const cols = document.querySelector("[data-cols]");
    const toggles = [...document.querySelectorAll("[data-layout]")];
    const resetBtn = document.querySelector("[data-demo-reset]");
    const agentSimBtn = document.querySelector("[data-agent-sim]");
    const DIVIDER = 9;
    const BESIDE_COLUMNS = 78;
    const measureCtx = document.createElement("canvas").getContext("2d");

    const charWidth = () => {
      const style = getComputedStyle(board);
      measureCtx.font = `${style.fontSize} ${style.fontFamily}`;
      return measureCtx.measureText("0").width;
    };
    const boardPadding = () => {
      const cs = getComputedStyle(board);
      return (
        (Number.parseFloat(cs.paddingLeft) || 0) +
        (Number.parseFloat(cs.paddingRight) || 0)
      );
    };
    // Match the demo: usable content width divided by the measured monospace cell.
    const columns = () =>
      Math.round((board.clientWidth - boardPadding()) / charWidth());
    const minAgent = 180;
    const maxAgent = () =>
      split.clientWidth - DIVIDER - (40 * charWidth() + boardPadding());

    const setAgent = (px) => {
      const w = Math.max(minAgent, Math.min(maxAgent(), Math.round(px)));
      split.style.setProperty("--agent-w", `${w}px`);
      if (divider) divider.setAttribute("aria-valuenow", String(w));
    };
    const agentForBoardColumns = (n) =>
      split.clientWidth - DIVIDER - (n * charWidth() + boardPadding());

    let currentLayout = "full";
    const setLayout = (name) => {
      currentLayout = name;
      const beside = name === "beside";
      split.classList.toggle("is-beside", beside);
      split.classList.toggle("is-full", !beside);
      frame.classList.toggle("is-beside", beside);
      toggles.forEach((t) =>
        t.setAttribute(
          "aria-pressed",
          t.dataset.layout === name ? "true" : "false",
        ),
      );
      if (beside) setAgent(agentForBoardColumns(BESIDE_COLUMNS));
      readout();
      // Full terminal opens straight into the split (stage A); beside an agent the board is
      // narrow, so it returns to the plain board. The demo module registers this listener
      // after the first call here; tsk:ready replays the selected layout through this event.
      frame.dispatchEvent(
        new CustomEvent("tsk:set-stage", {
          detail: beside ? "board" : "split",
        }),
      );
    };

    if (resetBtn) {
      resetBtn.addEventListener("click", () => {
        frame.dispatchEvent(new CustomEvent("tsk:reset"));
      });
    }
    if (agentSimBtn) {
      agentSimBtn.addEventListener("click", () => {
        frame.dispatchEvent(new CustomEvent("tsk:agent-sim"));
      });
    }

    const readout = () => {
      if (!cols) return;
      const n = columns();
      const wide = n >= 110;
      cols.innerHTML = `<b>${n}</b> cols · ${wide ? "stage slider" : "peek"}`;
    };

    toggles.forEach((t) =>
      t.addEventListener("click", () => setLayout(t.dataset.layout)),
    );

    if (divider) {
      let dragging = false;
      divider.addEventListener("pointerdown", (e) => {
        dragging = true;
        divider.classList.add("is-dragging");
        divider.setPointerCapture(e.pointerId);
        e.preventDefault();
      });
      divider.addEventListener("pointermove", (e) => {
        if (!dragging) return;
        const left = split.getBoundingClientRect().left;
        setAgent(e.clientX - left - DIVIDER / 2);
      });
      const stop = (e) => {
        if (!dragging) return;
        dragging = false;
        divider.classList.remove("is-dragging");
        try {
          divider.releasePointerCapture(e.pointerId);
        } catch (_) {}
      };
      divider.addEventListener("pointerup", stop);
      divider.addEventListener("pointercancel", stop);
      divider.addEventListener("keydown", (e) => {
        if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
        e.preventDefault();
        e.stopPropagation();
        const step = 4 * charWidth();
        const current =
          Number.parseFloat(
            getComputedStyle(split).getPropertyValue("--agent-w"),
          ) || 0;
        setAgent(current + (e.key === "ArrowLeft" ? -step : step));
      });
    }

    if ("ResizeObserver" in window) {
      new ResizeObserver(() => {
        if (split.classList.contains("is-beside")) {
          // Keep the board at 78 columns until the user drags the divider.
          if (!split.dataset.userSized)
            setAgent(agentForBoardColumns(BESIDE_COLUMNS));
        }
        readout();
      }).observe(split);
      new ResizeObserver(readout).observe(board);
      if (divider)
        divider.addEventListener("pointerdown", () => {
          split.dataset.userSized = "1";
        });
    }

    frame.addEventListener("tsk:ready", () => setLayout(currentLayout));
    document.fonts?.ready?.then(() => {
      if (split.classList.contains("is-beside") && !split.dataset.userSized) {
        setAgent(agentForBoardColumns(BESIDE_COLUMNS));
      }
      readout();
    });
    setLayout("full");
  }

  // ── goto disclosure ──────────────────────────────────────────────────────
  const goto = document.querySelector("[data-goto]");
  const gotoSummary = goto && goto.querySelector(".goto-chip");
  if (goto && gotoSummary) {
    const menu = goto.querySelector(".goto-menu");
    const menuLinks = () => [...(menu?.querySelectorAll("a") || [])];
    const close = () => {
      goto.open = false;
    };
    goto.addEventListener("toggle", () => {
      gotoSummary.setAttribute("aria-expanded", String(goto.open));
    });
    gotoSummary.setAttribute("aria-expanded", "false");
    gotoSummary.setAttribute("aria-haspopup", "true");
    menu?.addEventListener("click", (e) => {
      if (e.target instanceof Element && e.target.closest("a")) {
        window.setTimeout(close, 0);
      }
    });
    goto.addEventListener("focusout", (e) => {
      if (
        goto.open &&
        e.relatedTarget instanceof Node &&
        !goto.contains(e.relatedTarget)
      ) {
        close();
      }
    });
    menu?.addEventListener("keydown", (e) => {
      const links = menuLinks();
      const idx = links.indexOf(document.activeElement);
      if (idx < 0 || !links.length) return;
      if (e.key === "ArrowDown" || e.key === "j") {
        e.preventDefault();
        links[(idx + 1) % links.length].focus();
      } else if (e.key === "ArrowUp" || e.key === "k") {
        e.preventDefault();
        links[(idx - 1 + links.length) % links.length].focus();
      } else if (e.key === "Home") {
        e.preventDefault();
        links[0].focus();
      } else if (e.key === "End") {
        e.preventDefault();
        links[links.length - 1].focus();
      }
    });
    document.addEventListener("click", (e) => {
      if (!goto.open) return;
      if (!(e.target instanceof Node) || !goto.contains(e.target)) close();
    });
    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && goto.open) {
        close();
        gotoSummary.focus();
        return;
      }
      if (e.key !== ":") return;
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const t = e.target;
      if (!(t instanceof Element)) return;
      if (
        t.closest(
          "#board-demo, input, textarea, select, [contenteditable='true']",
        )
      ) {
        return;
      }
      e.preventDefault();
      goto.open = true;
      const first = menuLinks()[0];
      if (first instanceof HTMLElement) first.focus();
    });
  }

  // ── board pin callouts ───────────────────────────────────────────────────
  const pinRoot = document.querySelector("[data-board-pins]");
  if (pinRoot) {
    const pins = [...pinRoot.querySelectorAll("[data-pin]")];
    const panels = [...pinRoot.querySelectorAll("[data-pin-panel]")];
    const stepButtons = [...pinRoot.querySelectorAll("[data-pin-step]")];
    const nEl = pinRoot.querySelector("[data-pin-n]");
    const countEl = pinRoot.querySelector("[data-pin-count]");
    const order = pins.map((btn) => btn.dataset.pin);
    let sticky = order[0] || "1";
    let current = sticky;
    const paint = (n) => {
      if (!order.includes(n) || !nEl) return;
      current = n;
      nEl.textContent = n;
      if (countEl) countEl.textContent = `${n}/${order.length}`;
      panels.forEach((panel) => {
        const on = panel.dataset.pinPanel === n;
        panel.classList.toggle("is-on", on);
        panel.setAttribute("aria-hidden", on ? "false" : "true");
      });
      pins.forEach((btn) => {
        const on = btn.dataset.pin === n;
        btn.classList.toggle("is-on", on);
        btn.setAttribute("aria-expanded", String(on));
        btn.closest(".s-row")?.classList.toggle("is-on", on);
      });
    };
    const show = (n, stick) => {
      if (stick) sticky = n;
      paint(n);
    };
    const step = (delta) => {
      const idx = order.indexOf(current);
      if (idx < 0) return;
      const next = order[(idx + delta + order.length) % order.length];
      show(next, true);
    };
    pins.forEach((btn) => {
      btn.addEventListener("mouseenter", () => show(btn.dataset.pin, false));
      btn.addEventListener("focus", () => show(btn.dataset.pin, false));
      btn.addEventListener("click", () => show(btn.dataset.pin, true));
      btn.addEventListener("keydown", (e) => {
        if (e.key !== "ArrowRight" && e.key !== "ArrowLeft") return;
        e.preventDefault();
        step(e.key === "ArrowRight" ? 1 : -1);
        const target = pins.find((p) => p.dataset.pin === current);
        if (target) target.focus();
      });
    });
    stepButtons.forEach((btn) => {
      btn.addEventListener("click", () =>
        step(Number.parseInt(btn.dataset.pinStep, 10) || 1),
      );
    });
    pinRoot.addEventListener("mouseleave", () => paint(sticky));
    pinRoot.addEventListener("focusout", (e) => {
      if (!pinRoot.contains(e.relatedTarget)) paint(sticky);
    });
    paint(sticky);
  }

  // ── copy buttons ─────────────────────────────────────────────────────────
  const copyTimers = new WeakMap();
  document.querySelectorAll("[data-copy]").forEach((btn) => {
    btn.dataset.label = btn.textContent;
    btn.addEventListener("click", async () => {
      const wrap = btn.closest(".shell-wrap");
      const pre = wrap && wrap.querySelector("[data-copy-source]");
      if (!pre) return;
      // Strip "$ " and "PS> " prompts so pasted commands run as-is.
      const text = pre.innerText
        .split("\n")
        .map((line) => line.replace(/^(?:\$|PS>)\s?/, ""))
        .filter((line) => line.trim().length)
        .join("\n");
      let ok = false;
      try {
        await navigator.clipboard.writeText(text);
        ok = true;
      } catch (_) {
        ok = false;
      }
      const prev = copyTimers.get(btn);
      if (prev) window.clearTimeout(prev);
      btn.textContent = ok ? "copied" : "select to copy";
      btn.classList.toggle("is-done", ok);
      copyTimers.set(
        btn,
        window.setTimeout(() => {
          btn.textContent = btn.dataset.label;
          btn.classList.remove("is-done");
          copyTimers.delete(btn);
        }, 1400),
      );
    });
  });
})();
