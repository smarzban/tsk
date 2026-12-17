import { test, expect } from "@playwright/test";

test("board illustration uses an arrow without a filled selection", async ({
  page,
}) => {
  await page.goto("http://127.0.0.1:4180/");
  const row = page.locator(".screen .s-task.is-sel");
  await expect(row).toContainText("▸ ▲ T31");
  await expect(row).toHaveCSS("background-image", "none");
  await expect(row).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
  await expect(row.locator(".sel-text")).toHaveCSS(
    "background-color",
    "rgba(0, 0, 0, 0)",
  );
});

for (const scope of ["project", "projects"]) {
  test(`archived drawer respects the ${scope} thread filter`, async ({
    page,
  }) => {
    await page.goto("http://127.0.0.1:4180/");
    await page.locator(`[data-tab="${scope}"]`).click();
    await page.locator("[data-filter]").click();
    await page
      .locator("[data-filter-option]")
      .filter({ hasText: "#api" })
      .click();
    await page.locator("#board-demo").focus();
    await page.keyboard.press("z");
    await page.locator("[data-archived-header]").dblclick();
    await expect(
      page
        .locator("[data-task]")
        .filter({ hasText: "Prototype a GraphQL gateway" }),
    ).toHaveCount(1);
    await page.locator("[data-filter]").click();
    await page
      .locator("[data-filter-option]")
      .filter({ hasText: "#auth" })
      .click();
    await expect(
      page
        .locator("[data-task]")
        .filter({ hasText: "Prototype a GraphQL gateway" }),
    ).toHaveCount(0);
    await expect(page.locator("[data-archived-header]")).toHaveCount(0);
  });
}

test("project picker lists destinations and opens the chosen project", async ({
  page,
}) => {
  await page.goto("http://127.0.0.1:4180/");
  await page.locator("[data-chip]").click();
  expect(
    await page
      .locator("[data-pick]")
      .evaluateAll((rows) => rows.map((row) => row.dataset.pick)),
  ).toEqual(["desk", "launchpad", "website"]);
  await page.locator('[data-pick="website"]').click();
  await expect(page.locator('[data-tab="project"]')).toHaveText("website");
  await expect(page.locator('[data-tab="project"]')).toHaveClass(/is-on/);
  await expect(page.locator('[role="dialog"]')).toHaveCount(0);
});

test("hero install switcher, Windows copy stripping, and pin tour work cleanly", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("http://127.0.0.1:4180/");

  // Every :goto link must point to a real section ID in page order.
  const gotoTargets = await page.evaluate(() => {
    const links = [...document.querySelectorAll(".goto-menu a")];
    return links.map((a) => {
      const id = a.getAttribute("href")?.replace(/^#/, "") || "";
      const target = document.getElementById(id);
      return { id, exists: Boolean(target), top: target?.offsetTop ?? -1 };
    });
  });
  expect(gotoTargets.map((t) => t.id)).toEqual([
    "workflow",
    "demo",
    "dispatch",
    "status",
    "cli",
    "agents",
    "install",
  ]);
  for (const t of gotoTargets) expect(t.exists).toBe(true);
  for (let i = 1; i < gotoTargets.length; i += 1) {
    expect(gotoTargets[i].top).toBeGreaterThan(gotoTargets[i - 1].top);
  }

  // Switch hero install to Windows and verify copy strips PS> prompt.
  await page.locator('[data-hero-method="ps1"]').click();
  await expect(page.locator("[data-hero-shell-prompt]")).toHaveText("PS> ");
  const heroCopy = page.locator(".hero-install [data-copy]");
  await heroCopy.click();
  await expect(heroCopy).toHaveText("copied");
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(
    "irm https://www.gettsk.sh/install.ps1 | iex",
  );
  // Rapid second click must still restore original "copy" label.
  await heroCopy.click();
  await expect(heroCopy).toHaveText("copy", { timeout: 3000 });

  // Switch hero install to agent tab and verify bootstrap prompt copies verbatim.
  await page.locator('[data-hero-method="agent"]').click();
  await expect(page.locator("[data-hero-shell-prompt]")).toBeHidden();
  await heroCopy.click();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(
    "Use tsk for my task board. Run `tsk guide` and follow it; if tsk is not installed, read https://gettsk.sh/docs/agents.md and ask me before installing.",
  );

  // Hero pin tour keeps stable .pin-card height (zero layout shift).
  const card = page.locator("#pin-card");
  const h1 = (await card.boundingBox()).height;
  await page.locator('[data-pin-step="1"]').click();
  await expect(page.locator("[data-pin-n]")).toHaveText("2");
  const h2 = (await card.boundingBox()).height;
  expect(Math.abs(h2 - h1)).toBeLessThan(1);

  // Clicking a status rail card jumps the live status cycle preview.
  await page.locator('[data-rail-pick="review"]').click();
  await expect(page.locator("[data-cycle-glyph]")).toHaveText("▲");
  await expect(page.locator('[data-rail-status="review"]')).toHaveClass(
    /is-active/,
  );
});

test("docs copy for agent shows copied feedback and restores label", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("http://127.0.0.1:4180/docs/board/");
  const btn = page.locator("[data-agent-copy]");
  await btn.click();
  await expect(btn).toHaveText("copied");
  await expect(btn).toHaveText("copy for agent", { timeout: 3000 });
});

test("demo reset, agent simulation, and task-page palette shortcut work", async ({
  page,
}) => {
  await page.goto("http://127.0.0.1:4180/");
  // Open task page and verify : opens the command palette.
  await page.locator("#board-demo").focus();
  await page.keyboard.press("Enter");
  await page.keyboard.press(":");
  await expect(page.getByRole("dialog", { name: "command" })).toBeVisible();
  await page.keyboard.press("Escape");
  await page.keyboard.press("Escape");

  // Switch to beside your agent, verify identical demo height, run example, and reset.
  const fullHeight = (await page.locator("[data-split]").boundingBox()).height;
  await page.locator('[data-layout="beside"]').click();
  await expect(page.locator("#board-demo")).toHaveClass(/is-beside/);
  const besideHeight = (await page.locator("[data-split]").boundingBox())
    .height;
  expect(Math.abs(besideHeight - fullHeight)).toBeLessThan(1);
  await page.locator("[data-agent-sim]").click();
  await expect(page.locator("#tsk-demo")).toContainText(
    "Verify webhook retry backoff on 429s",
  );
  await page.locator("[data-demo-reset]").click();
  await expect(page.locator("#tsk-demo")).not.toContainText(
    "Verify webhook retry backoff on 429s",
  );
});
