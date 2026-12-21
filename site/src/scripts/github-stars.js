(() => {
  // Refresh the built-in star counts from GitHub when stale or missing.
  const slots = document.querySelectorAll("[data-gh-stars]");
  if (!slots.length) return;
  const KEY = "tsk-gh-stars";
  const CACHE_TTL = 6 * 3600 * 1000;
  const BUILD_TTL = 24 * 3600 * 1000;
  const now = Date.now();

  const format = (count) => {
    if (count < 1000) return String(count);
    const thousands = count / 1000;
    return `${thousands < 10 ? Math.floor(thousands * 10) / 10 : Math.floor(thousands)}k`;
  };

  const show = (count) => {
    slots.forEach((slot) => {
      slot.querySelector("[data-gh-stars-count]").textContent = format(count);
      slot.setAttribute("aria-label", `${count} GitHub stars`);
      slot.hidden = false;
    });
  };

  try {
    const cached = JSON.parse(localStorage.getItem(KEY) || "null");
    if (
      cached &&
      Number.isInteger(cached.count) &&
      cached.count >= 0 &&
      typeof cached.at === "number" &&
      Number.isFinite(cached.at)
    ) {
      const age = now - cached.at;
      if (age >= 0 && age < CACHE_TTL) {
        show(cached.count);
        return;
      }
    }
  } catch {}

  for (const slot of slots) {
    if (slot.hidden) continue;
    const rawAt = slot.getAttribute("data-gh-stars-at");
    if (!rawAt || !/^\d+$/.test(rawAt)) continue;
    const bakedAge = now - Number(rawAt);
    if (bakedAge >= 0 && bakedAge < BUILD_TTL) {
      return;
    }
  }

  fetch("https://api.github.com/repos/smarzban/tsk", {
    headers: { Accept: "application/vnd.github+json" },
  })
    .then((response) => (response.ok ? response.json() : null))
    .then((repo) => {
      const count = repo && repo.stargazers_count;
      if (!Number.isInteger(count) || count < 0) return;
      show(count);
      try {
        localStorage.setItem(KEY, JSON.stringify({ count, at: Date.now() }));
      } catch {}
    })
    .catch(() => {});
})();
