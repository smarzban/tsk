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

  // Every :goto link must point to a real section ID in document order.
  const gotoTargets = await page.evaluate(() => {
    const links = [...document.querySelectorAll(".goto-menu a")];
    return links.map((a) => {
      const id = a.getAttribute("href")?.replace(/^#/, "") || "";
      const target = document.getElementById(id);
      return {
        id,
        exists: Boolean(target),
        top: target ? target.getBoundingClientRect().top + window.scrollY : -1,
      };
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
  // Rapid second click during "copied" must still restore "copy" and stay "copy"
  // even after the second 1.4s timer expires (old bug overwrote back to "copied").
  await page.waitForTimeout(250);
  await heroCopy.click();
  await expect(heroCopy).toHaveText("copied");
  await page.waitForTimeout(1600);
  await expect(heroCopy).toHaveText("copy");

  // Switch hero install to agent tab and wait for "copied" before reading clipboard.
  await page.locator('[data-hero-method="agent"]').click();
  await expect(page.locator("[data-hero-shell-prompt]")).toBeHidden();
  await heroCopy.click();
  await expect(heroCopy).toHaveText("copied");
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(
    "Use tsk for my task board. Run `tsk guide` and follow it; if tsk is not installed, read https://gettsk.sh/docs/agents.md and ask me before installing.",
  );

  // Hero pin tour switches visible callout panel with zero height shift.
  const card = page.locator("#pin-card");
  const panel1 = card.locator('[data-pin-panel="1"]');
  const panel2 = card.locator('[data-pin-panel="2"]');
  await expect(panel1).toHaveAttribute("aria-hidden", "false");
  await expect(panel2).toHaveAttribute("aria-hidden", "true");
  const h1 = (await card.boundingBox()).height;
  await page.locator('[data-pin-step="1"]').click();
  await expect(page.locator("[data-pin-n]")).toHaveText("2");
  await expect(panel1).toHaveAttribute("aria-hidden", "true");
  await expect(panel1).not.toHaveClass(/\bis-on\b/);
  await expect(panel2).toHaveAttribute("aria-hidden", "false");
  await expect(panel2).toHaveClass(/\bis-on\b/);
  await expect(panel2).toContainText("NEEDS YOU.");
  const h2 = (await card.boundingBox()).height;
  expect(Math.abs(h2 - h1)).toBeLessThan(1);

  // Clicking a status rail card jumps the live status cycle preview.
  await page.locator('[data-rail-pick="review"]').click();
  await expect(page.locator("[data-cycle-glyph]")).toHaveText("▲");
  await expect(page.locator('[data-rail-status="review"]')).toHaveClass(
    /is-active/,
  );
});

test("Windows visitors automatically get the PowerShell install tab in the hero", async ({
  page,
}) => {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "userAgentData", {
      value: { platform: "Windows" },
      configurable: true,
    });
  });
  await page.goto("http://127.0.0.1:4180/");
  await expect(page.locator('[data-hero-method="ps1"]')).toHaveAttribute(
    "aria-pressed",
    "true",
  );
  await expect(page.locator("[data-hero-shell-prompt]")).toHaveText("PS> ");
  await expect(page.locator("[data-hero-shell-cmd]")).toHaveText(
    "irm https://www.gettsk.sh/install.ps1 | iex",
  );
});

test("docs copy for agent shows copied feedback, failure feedback, and restores label", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("http://127.0.0.1:4180/docs/board/");
  const btn = page.locator("[data-agent-copy]");
  await btn.click();
  await expect(btn).toHaveText("copied");
  await expect(btn).toHaveText("copy for agent", { timeout: 3000 });

  // Denied clipboard write shows "copy failed" and restores the original label.
  await page.evaluate(() => {
    Object.defineProperty(navigator, "clipboard", {
      value: {
        writeText: () => Promise.reject(new Error("denied")),
      },
      configurable: true,
    });
  });
  await btn.click();
  await expect(btn).toHaveText("copy failed");
  await expect(btn).toHaveText("copy for agent", { timeout: 3000 });
});

test("demo reset, agent simulation, palette commands, and preview inbox work", async ({
  page,
}) => {
  await page.goto("http://127.0.0.1:4180/");
  await page.locator("#board-demo").focus();

  // Palette "edit notes" on main board opens notes editor directly.
  await page.keyboard.press(":");
  await expect(page.getByRole("dialog", { name: "command" })).toBeVisible();
  await page.keyboard.type("edno");
  await expect(page.locator(".tsk-pal-row").first()).toContainText(
    "edit notes",
  );
  await page.keyboard.press("Enter");
  await expect(page.locator("textarea#tsk-edit")).toBeVisible();
  await page.keyboard.press("Escape");

  // Palette "move step down" / "move step up" reorders steps on an open task page.
  await page.keyboard.press("Tab");
  const steps = page.locator("[data-step] .tsk-step-text");
  const firstBefore = (await steps.nth(0).textContent()).trim();
  const secondBefore = (await steps.nth(1).textContent()).trim();
  await page.keyboard.press(":");
  await page.keyboard.type("stepdown");
  await expect(page.locator(".tsk-pal-row").first()).toContainText(
    "move step down",
  );
  await page.keyboard.press("Enter");
  await expect(steps.nth(0)).toHaveText(secondBefore);
  await expect(steps.nth(1)).toHaveText(firstBefore);
  await page.keyboard.press("Escape");

  // Palette "show done drawer" / "hide done drawer" toggles the done drawer.
  await page.keyboard.press(":");
  await page.keyboard.type("shdd");
  await expect(page.locator(".tsk-pal-row").first()).toContainText(
    "show done drawer",
  );
  await page.keyboard.press("Enter");
  await expect(page.locator(".tsk-sec", { hasText: "DONE" })).toBeVisible();
  await page.keyboard.press(":");
  await page.keyboard.type("hidd");
  await expect(page.locator(".tsk-pal-row").first()).toContainText(
    "hide done drawer",
  );
  await page.keyboard.press("Enter");
  await expect(page.locator(".tsk-sec", { hasText: "DONE" })).toHaveCount(0);

  // Projects Overview omits task-only commands, offers "sort by…", and preview
  // shows/hides open inbox tasks on fold and Shift+F without folding desk inbox.
  await page.locator('[data-tab="projects"]').click();
  await page.locator("#board-demo").focus();
  await page.keyboard.press(":");
  await expect(
    page.locator(".tsk-pal-row", { hasText: "edit notes" }),
  ).toHaveCount(0);
  await expect(
    page.locator(".tsk-pal-row", { hasText: "delete task" }),
  ).toHaveCount(0);
  await page.keyboard.type("sort");
  await expect(page.locator(".tsk-pal-row").first()).toContainText("sort by…");
  await page.keyboard.press("Escape");
  await page.locator('[data-project-row="launchpad"]').click();
  const preview = page.locator(".tsk-project-preview");
  const previewInbox = preview.locator("[data-preview-inbox]");
  await expect(previewInbox).toBeVisible();
  await expect(previewInbox).toContainText("▾");
  await expect(preview).toContainText("Trace worker queue saturation");
  await previewInbox.dblclick();
  await expect(previewInbox).toContainText("▸");
  await expect(preview).not.toContainText("Trace worker queue saturation");
  await previewInbox.dblclick();
  await expect(previewInbox).toContainText("▾");
  await expect(preview).toContainText("Trace worker queue saturation");
  // Shift+F on focused preview folds preview inbox while keeping desk inbox open.
  await page.keyboard.press("Shift+F");
  await expect(previewInbox).toContainText("▸");
  await expect(preview).not.toContainText("Trace worker queue saturation");
  await page.locator('[data-tab="desk"]').click();
  await expect(page.locator("[data-inbox-header]")).toContainText("▾");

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

test(":goto menu links navigate on click and keyboard, and close on Tab or outside click", async ({
  page,
}) => {
  await page.goto("http://127.0.0.1:4180/");
  const goto = page.locator("[data-goto]");
  const summary = page.locator(".goto-chip");

  // Mouse click on a :goto link must navigate to the target section and close the menu.
  // Also guard against macOS WebKit/Firefox where mousedown on <a> (or menu padding)
  // blurs <summary> with relatedTarget === null before click fires on the link.
  await summary.click();
  await expect(goto).toHaveJSProperty("open", true);
  const menuBox = await page.locator(".goto-menu").boundingBox();
  await page.mouse.click(menuBox.x + 4, menuBox.y + 2);
  await expect(goto).toHaveJSProperty("open", true);
  await page.locator('.goto-menu a[href="#install"]').click();
  await expect(page).toHaveURL(/#install$/);
  await expect(goto).toHaveJSProperty("open", false);
  await expect
    .poll(() => page.evaluate(() => window.scrollY))
    .toBeGreaterThan(200);

  // Explicit null-relatedTarget focusout (Safari/Firefox macOS mousedown on <a>)
  // must keep the menu open so the subsequent click navigates.
  await summary.click();
  await expect(goto).toHaveJSProperty("open", true);
  await summary.evaluate((el) => el.blur());
  await expect(goto).toHaveJSProperty("open", true);
  await page.locator('.goto-menu a[href="#agents"]').click();
  await expect(page).toHaveURL(/#agents$/);
  await expect(goto).toHaveJSProperty("open", false);

  // Keyboard ':' opens menu, ArrowDown moves focus, Enter navigates and closes.
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.locator("h1").click();
  await page.keyboard.press(":");
  await expect(goto).toHaveJSProperty("open", true);
  await page.keyboard.press("ArrowDown"); // #demo
  await page.keyboard.press("ArrowDown"); // #dispatch
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/#dispatch$/);
  await expect(goto).toHaveJSProperty("open", false);
  await expect
    .poll(() => page.evaluate(() => window.scrollY))
    .toBeGreaterThan(200);

  // Tabbing past the last link closes the menu without blocking outside navigation.
  await summary.click();
  await expect(goto).toHaveJSProperty("open", true);
  await page.locator('.goto-menu a[href="#install"]').focus();
  await page.keyboard.press("Tab");
  await expect(goto).toHaveJSProperty("open", false);

  // Clicking outside the menu still closes it.
  await summary.click();
  await expect(goto).toHaveJSProperty("open", true);
  await page.locator("h1").click();
  await expect(goto).toHaveJSProperty("open", false);
});

test("landing demo invitation swaps desktop and touch hints by pointer coarseness", async ({
  page,
  browser,
}) => {
  await page.goto("http://127.0.0.1:4180/");
  await expect(page.locator(".demo-invitation-desktop")).toBeVisible();
  await expect(page.locator(".demo-invitation-touch")).toBeHidden();

  // Every landing band renders immediately without scroll-reveal hiding.
  const bands = await page.locator(".band-inner").evaluateAll((els) =>
    els.map((el) => {
      const style = getComputedStyle(el);
      return { opacity: style.opacity, transform: style.transform };
    }),
  );
  expect(bands.length).toBeGreaterThanOrEqual(5);
  for (const band of bands) {
    expect(band).toEqual({ opacity: "1", transform: "none" });
  }

  const touchContext = await browser.newContext({
    hasTouch: true,
    viewport: { width: 390, height: 844 },
  });
  try {
    const touchPage = await touchContext.newPage();
    await touchPage.goto("http://127.0.0.1:4180/");
    await expect(touchPage.locator(".demo-invitation-touch")).toBeVisible();
    await expect(touchPage.locator(".demo-invitation-desktop")).toBeHidden();
  } finally {
    await touchContext.close();
  }
});
