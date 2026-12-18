import { test, expect } from "@playwright/test";

test("docs search lazily loads Pagefind, supports keyboard ARIA navigation, and skips #_top duplicates", async ({
  page,
}) => {
  const errors = [];
  const pagefindReqs = [];
  page.on("pageerror", (err) => errors.push(err.message));
  page.on("request", (req) => {
    if (req.url().includes("/pagefind/")) pagefindReqs.push(req.url());
  });
  await page.route("**/_vercel/insights/**", (route) => route.abort());

  await page.goto("http://127.0.0.1:4180/docs/cli/");
  await expect(page.locator("tsk-search")).toHaveCount(1);
  expect(pagefindReqs).toEqual([]);

  // Synthetic keydown without `key` (Chrome autofill quirk) must not throw.
  await page.evaluate(() => {
    window.dispatchEvent(new Event("keydown"));
  });

  await page.keyboard.press("/");
  const dialog = page.locator("dialog.tsk-search-dialog");
  const input = page.locator(".tsk-search-input");
  await expect(dialog).toBeVisible();
  await expect(page.locator("body")).toHaveAttribute("data-search-modal-open", "");
  await expect(input).toBeFocused();

  await input.fill("dispatch");
  const options = page.locator('#tsk-search-results [role="option"]');
  await expect(options.first()).toBeVisible();
  expect(pagefindReqs.some((u) => u.includes("/pagefind/pagefind.js"))).toBe(true);

  await expect(input).toHaveAttribute("aria-expanded", "true");
  await expect(input).toHaveAttribute("aria-activedescendant", "tsk-sr-opt-0");
  await expect(options.nth(0)).toHaveAttribute("aria-selected", "true");

  // No duplicate #_top sub-result links right beneath page links.
  const subHrefs = await page
    .locator(".tsk-sr-sub")
    .evaluateAll((els) => els.map((el) => el.getAttribute("href")));
  expect(subHrefs.filter((h) => h && h.endsWith("#_top"))).toEqual([]);

  await page.keyboard.press("ArrowDown");
  await expect(input).toHaveAttribute("aria-activedescendant", "tsk-sr-opt-1");
  await expect(options.nth(1)).toHaveAttribute("aria-selected", "true");

  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await expect(input).toHaveAttribute("aria-expanded", "false");
  await expect(input).not.toHaveAttribute("aria-activedescendant", /.+/);
  await expect(page.locator("body")).not.toHaveAttribute("data-search-modal-open", "");
  expect(errors).toEqual([]);
});

test("docs search sanitizes hostile results, drops stale responses, and recovers from load/data errors", async ({
  page,
}) => {
  const errors = [];
  page.on("pageerror", (err) => errors.push(err.message));
  await page.route("**/_vercel/insights/**", (route) => route.abort());

  let failLoad = true;
  const mockPagefindModule = `
    let resolveSlow;
    let slowDataPromise;
    window.__releaseSlow = async () => {
      if (resolveSlow) resolveSlow();
      if (slowDataPromise) await slowDataPromise;
      await Promise.resolve();
      await Promise.resolve();
    };
    export async function init() {}
    export async function debouncedSearch(q) {
      if (q === "hostile") {
        return {
          results: [
            {
              data: async () => ({
                url: "javascript:alert(1)",
                meta: { title: "Hostile" },
                excerpt: '<img src=x onerror=alert(1)><mark>safe</mark> &lt;script&gt;',
                sub_results: [],
              }),
            },
            {
              data: async () => ({
                url: "/docs/dispatch/",
                meta: { title: "Dispatch" },
                excerpt: "dispatch overview",
                sub_results: [
                  { url: "/docs/dispatch/#_top", title: "Top dup", excerpt: "dup" },
                  { url: "//evil.com/phish", title: "Protocol-rel", excerpt: "bad" },
                  { url: "/\\\\evil.com/backslash", title: "Backslash", excerpt: "bad2" },
                  { url: "/docs/dispatch/#options", title: "Options", excerpt: "opts" },
                ],
              }),
            },
          ],
        };
      }
      if (q === "slow") {
        return {
          results: [{
            data: () => (slowDataPromise = new Promise((resolve) => {
              resolveSlow = () => resolve({
                url: "/docs/storage/",
                meta: { title: "STALE_RESULT" },
                excerpt: "stale",
                sub_results: [],
              });
            })),
          }],
        };
      }
      if (q === "fast") {
        return {
          results: [{
            data: async () => ({
              url: "/docs/cli/",
              meta: { title: "FRESH_RESULT" },
              excerpt: "fresh",
              sub_results: [],
            }),
          }],
        };
      }
      if (q === "boom") {
        return {
          results: [{ data: () => Promise.reject(new Error("fragment failed")) }],
        };
      }
      return { results: [] };
    }
  `;

  const loadUrls = [];
  await page.route("**/pagefind/pagefind.js*", (route) => {
    loadUrls.push(route.request().url());
    if (failLoad) {
      return route.fulfill({ status: 500, contentType: "text/plain", body: "unavailable" });
    }
    return route.fulfill({
      status: 200,
      contentType: "application/javascript",
      body: mockPagefindModule,
    });
  });

  await page.goto("http://127.0.0.1:4180/docs/");
  await page.locator("[data-open-search]").click();
  const status = page.locator(".tsk-search-status");
  const input = page.locator(".tsk-search-input");
  await expect(status).toHaveText("Search index unavailable.");
  expect(loadUrls).toHaveLength(1);

  // Allow pagefind.js to succeed on retry with cache-busting query (?r=2).
  failLoad = false;
  await input.fill("hostile");
  const links = page.locator("#tsk-search-results a");
  await expect(links).toHaveCount(5);
  expect(loadUrls).toHaveLength(2);
  expect(loadUrls[1]).toContain("?r=2");
  const hrefs = await links.evaluateAll((els) => els.map((el) => el.getAttribute("href")));
  expect(hrefs).toEqual(["/", "/docs/dispatch/", "/", "/", "/docs/dispatch/#options"]);
  expect(await page.locator("#tsk-search-results img, #tsk-search-results script").count()).toBe(0);
  await expect(page.locator("#tsk-search-results mark")).toHaveText("safe");
  await expect(page.locator("#tsk-search-results")).toContainText("<script>");

  // Stale slow query resolving after a newer fast query must not overwrite fresh results.
  await input.fill("slow");
  await expect(status).toHaveText("Searching…");
  await input.fill("fast");
  await expect(page.locator("#tsk-search-results")).toContainText("FRESH_RESULT");
  await page.evaluate(() => window.__releaseSlow());
  await expect(page.locator("#tsk-search-results")).toContainText("FRESH_RESULT");
  await expect(page.locator("#tsk-search-results")).not.toContainText("STALE_RESULT");

  // Fragment fetch rejection clears "Searching…" to "Search failed.".
  await input.fill("boom");
  await expect(status).toHaveText("Search failed.");
  expect(errors).toEqual([]);
});

test("docs code-copy buttons copy exact pre text and surface copied/failed states", async ({
  page,
}) => {
  await page.route("**/_vercel/insights/**", (route) => route.abort());
  await page.addInitScript(() => {
    window.__copied = [];
    window.__failCopy = false;
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: {
        writeText: (text) => {
          if (window.__failCopy) return Promise.reject(new Error("denied"));
          window.__copied.push(text);
          return Promise.resolve();
        },
      },
    });
  });

  await page.goto("http://127.0.0.1:4180/docs/cli/");
  const firstBlock = page.locator(".tsk-code").first();
  const expectedText = await firstBlock.locator("pre").textContent();
  const firstBtn = firstBlock.locator(".tsk-code-copy");

  await firstBtn.click();
  await expect(firstBtn).toHaveText("copied");
  await expect(firstBtn).toHaveClass(/\bis-done\b/);
  expect(await page.evaluate(() => window.__copied)).toEqual([expectedText]);

  await page.evaluate(() => {
    window.__failCopy = true;
  });
  const secondBtn = page.locator(".tsk-code .tsk-code-copy").nth(1);
  await secondBtn.click();
  await expect(secondBtn).toHaveText("failed");
  await expect(secondBtn).not.toHaveClass(/\bis-done\b/);
});
