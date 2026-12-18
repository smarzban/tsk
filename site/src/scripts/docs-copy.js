const copyTimers = new WeakMap();

document.addEventListener("click", async (event) => {
  const btn = event.target.closest("[data-agent-copy]");
  if (!btn) return;
  const text = btn.getAttribute("data-copy-text") || "";
  if (!btn.dataset.label) btn.dataset.label = btn.textContent;
  let ok = false;
  try {
    await navigator.clipboard.writeText(text);
    ok = true;
  } catch (_) {
    /* clipboard may be denied; the control still names the twin */
  }
  const prev = copyTimers.get(btn);
  if (prev) window.clearTimeout(prev);
  btn.textContent = ok ? "copied" : "copy failed";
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
