const timers = new WeakMap();

document.addEventListener('click', async (event) => {
  const btn = event.target instanceof Element ? event.target.closest('.tsk-code-copy') : null;
  if (!btn) return;
  const pre = btn.closest('.tsk-code')?.querySelector('pre');
  if (!pre) return;
  let ok = false;
  try {
    await navigator.clipboard.writeText(pre.textContent || '');
    ok = true;
  } catch {
    /* clipboard may be denied */
  }
  const prev = timers.get(btn);
  if (prev) clearTimeout(prev);
  btn.textContent = ok ? 'copied' : 'failed';
  btn.classList.toggle('is-done', ok);
  timers.set(
    btn,
    setTimeout(() => {
      btn.textContent = 'copy';
      btn.classList.remove('is-done');
      timers.delete(btn);
    }, 1400),
  );
});
