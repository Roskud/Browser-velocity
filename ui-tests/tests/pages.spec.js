// The smaller velocity:// pages: settings, history, downloads, bookmarks,
// profiles, performance, about.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors } = require("../mock-host");

async function open(page, name, overrides = {}, lang = "en") {
  const errors = collectErrors(page);
  await installMockHost(page, overrides);
  await page.goto(`/pages/${name}.html?theme=dark&lang=${lang}`);
  await expect.poll(() => page.evaluate(() => window.__mock.count("page.init"))).toBe(1);
  return errors;
}

const last = (page, cmd) => page.evaluate((cmd) => window.__mock.last(cmd), cmd);
const count = (page, cmd) => page.evaluate((cmd) => window.__mock.count(cmd), cmd);

test("settings: changes go to the host one key at a time", async ({ page }) => {
  const errors = await open(page, "settings", { "settings.set": { restart_required: false } });
  await expect(page.locator(".page-header h1")).toHaveText("General");
  await page.locator(".row", { hasText: "Show the Home button" }).locator(".switch").click();
  expect(await last(page, "settings.set")).toEqual({ key: "show_home_button", value: true });
  await page.locator(".row", { hasText: "Search engine" }).locator("select").selectOption("google");
  expect(await last(page, "settings.set")).toEqual({ key: "search_engine", value: "google" });

  await page.locator(".nav-item", { hasText: "Appearance" }).click();
  await page.locator('.swatch[data-accent="emerald"]').click();
  expect(await last(page, "settings.set")).toEqual({ key: "accent", value: "emerald" });

  await page.locator(".nav-item", { hasText: "Privacy" }).click();
  await page.getByText("Cookies and site data").click();
  expect(await last(page, "settings.set")).toEqual({
    key: "clear_on_exit",
    value: { history: false, downloads: false, cookies: true, cache: false },
  });
  expect(errors).toEqual([]);
});

test("settings: a pending restart is announced and reset asks first", async ({ page }) => {
  const { defaults } = require("../mock-host");
  const pending = JSON.parse(JSON.stringify(defaults["settings.get"]));
  pending.restart_pending = true;
  await open(page, "settings", { "settings.get": pending });
  await expect(page.locator(".notice.warn")).toContainText("after Velocity restarts");
  await page.locator(".notice.warn").getByRole("button", { name: "Restart now" }).click();
  expect(await count(page, "app.restart")).toBe(1);

  await page.locator(".nav-item", { hasText: "Advanced" }).click();
  await page.getByRole("button", { name: "Reset" }).click();
  await expect(page.locator(".dialog")).toContainText("Proxy settings stay as they are");
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "settings.reset")).toBe(0);
});

test("history: grouped by day, searchable, and cleared only on request", async ({ page }) => {
  const errors = await open(page, "history");
  await expect(page.locator(".list-item")).toHaveCount(3);
  await expect(page.locator(".day-heading").first()).toHaveText("Today");
  await expect(page.locator(".tools .muted")).toContainText("3 visits");
  await page.getByPlaceholder("Search history").fill("rust");
  await expect.poll(() => last(page, "history.query")).toMatchObject({ text: "rust" });

  await page.locator(".list-item").first().hover();
  await page.locator(".list-item").first().getByTitle("Remove this visit").click();
  expect(await last(page, "history.delete_visit")).toEqual({ id: 31 });
  await expect(page.locator(".list-item")).toHaveCount(2);

  await page.getByRole("button", { name: "Clear history" }).click();
  await page.locator(".dialog select").selectOption("week");
  await page.locator(".dialog").getByRole("button", { name: "Clear history" }).click();
  expect(await last(page, "history.clear")).toEqual({ range: "week" });
  expect(errors).toEqual([]);
});

test("downloads: a file that can run programs is opened only after a yes", async ({ page }) => {
  const errors = await open(page, "downloads", {
    "downloads.list": [
      { id: 3, url: "https://example.com/tool.exe", path: "C:\\Users\\me\\Downloads\\tool.exe", mime: "", total_bytes: 4096, received_bytes: 4096, state: "completed", danger: "executable", error: null, started_at: 1, ended_at: Date.now() - 5000 },
      { id: 1, url: "https://example.com/setup.iso", path: "C:\\Users\\me\\Downloads\\setup.iso", mime: "", total_bytes: 1048576, received_bytes: 524288, state: "paused", danger: "safe", error: null, started_at: 1, ended_at: null },
    ],
    "downloads.open": { __error: { code: "confirm_required", message: "confirm" } },
  });
  await expect(page.locator(".list-item.download")).toHaveCount(2);
  await expect(page.locator(".list-item.download").first()).toContainText("can run programs");
  await page.getByRole("button", { name: "tool.exe" }).click();
  await expect(page.locator(".dialog")).toContainText("can run programs on your computer");
  expect(await last(page, "downloads.open")).toEqual({ id: 3 });
  await page.locator(".dialog").getByRole("button", { name: "Open anyway" }).click();
  expect(await last(page, "downloads.open")).toEqual({ id: 3, confirmed: true });

  await page.locator(".list-item.download").nth(1).getByTitle("Resume").click();
  expect(await last(page, "downloads.resume")).toEqual({ id: 1 });
  expect(errors).toEqual([]);
});

test("bookmarks: folders, editing and a guarded folder delete", async ({ page }) => {
  const errors = await open(page, "bookmarks", { "bookmarks.add": { id: 99 } });
  // Bookmarks bar: one bookmark, one folder, plus the other root.
  await expect(page.locator(".list-item")).toHaveCount(3);
  await page.getByRole("button", { name: "Work" }).click();
  await expect(page.locator(".crumbs")).toContainText("Work");
  await expect(page.locator(".list-item")).toHaveCount(1);

  await page.getByRole("button", { name: "Add bookmark" }).click();
  await page.locator('.dialog input[type="text"]').fill("Example");
  await page.locator('.dialog input[type="url"]').fill("https://example.com/");
  await page.locator(".dialog").getByRole("button", { name: "Save" }).click();
  expect(await last(page, "bookmarks.add")).toEqual({ parent_id: 11, title: "Example", url: "https://example.com/" });

  await page.locator(".crumbs").getByRole("button", { name: "Bookmarks bar" }).click();
  await page.locator(".list-item", { hasText: "Work" }).hover();
  await page.locator(".list-item", { hasText: "Work" }).getByTitle("Delete").click();
  await expect(page.locator(".dialog")).toContainText("everything in it");
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "bookmarks.remove")).toBe(0);
  expect(errors).toEqual([]);
});

test("profiles: deleting needs the profile's name typed", async ({ page }) => {
  const errors = await open(page, "profiles", { "profiles.delete": null });
  await expect(page.locator(".profile-card")).toHaveCount(2);
  await expect(page.locator(".profile-card.current")).toContainText("Personal");
  // The profile in use cannot be deleted from here.
  await expect(page.locator(".profile-card.current").getByTitle("Delete")).toHaveCount(0);

  await page.locator(".profile-card", { hasText: "Work" }).getByTitle("Delete").click();
  const dialog = page.locator(".dialog");
  await expect(dialog).toContainText("cannot be undone");
  await dialog.getByRole("button", { name: "Delete profile" }).click();
  expect(await count(page, "profiles.delete")).toBe(0);
  await dialog.locator("input").fill("Work");
  await dialog.getByRole("button", { name: "Delete profile" }).click();
  expect(await last(page, "profiles.delete")).toEqual({ id: "work-1a2b", confirm_name: "Work" });
  expect(errors).toEqual([]);
});

test("performance: shows measurements and can unload a tab", async ({ page }) => {
  const errors = await open(page, "performance", { "tabs.discard": { discarded: true } });
  await expect(page.locator(".tile").first()).toContainText("Running for");
  // Start-up milestones with their measured times.
  await expect(page.locator(".mark")).toHaveCount(5);
  await expect(page.locator(".mark", { hasText: "Toolbar usable" })).toContainText("644 ms");
  // Host process plus the engine's processes by role.
  await expect(page.locator(".table").first().locator("tbody tr")).toHaveCount(4);
  await expect(page.locator(".table").first()).toContainText("Engine: page");
  await expect(page.locator(".content")).toContainText("Nothing is estimated");
  // How often the prepared view saved a tab the creation of one.
  const prepared = page.locator(".tile", { hasText: "Tabs that took a prepared view" });
  await expect(prepared.locator(".tile-value")).toHaveText("2");
  await expect(prepared).toContainText("handed over in 3 ms on average");
  await page.locator(".table").nth(1).getByRole("button", { name: "Unload" }).first().click();
  expect(await last(page, "tabs.discard")).toEqual({ id: 1 });
  expect(errors).toEqual([]);
});

test("about: states what renders pages and where data lives", async ({ page }) => {
  const errors = await open(page, "about");
  await expect(page.locator(".about-hero h1")).toHaveText("Velocity Browser");
  await expect(page.locator(".content")).toContainText("157.0.4341.60");
  await expect(page.locator(".content")).toContainText("does not contain a web engine of its own");
  await expect(page.locator(".content")).toContainText("DPAPI");
  expect(errors).toEqual([]);
});

test("a request larger than the bridge carries is refused at once, not left unanswered", async ({ page }) => {
  const errors = await open(page, "bookmarks");
  const outcome = await page.evaluate(async () => {
    const { call, MAX_MESSAGE_BYTES } = await import("/js/lib/bridge.js");
    const attempt = async (html) => {
      try {
        await call("bookmarks.import", { html });
        return "sent";
      } catch (error) {
        return error.code;
      }
    };
    return {
      // Characters that take three bytes each: counted as the host counts.
      wide: await attempt("\u20ac".repeat(Math.ceil(MAX_MESSAGE_BYTES / 3) + 16)),
      ascii: await attempt("x".repeat(MAX_MESSAGE_BYTES + 16)),
      small: await attempt("x".repeat(1024)),
    };
  });
  expect(outcome.wide).toBe("too_large");
  expect(outcome.ascii).toBe("too_large");
  expect(outcome.small).toBe("sent");
  // Only the small one reached the host.
  expect(await count(page, "bookmarks.import")).toBe(1);
  expect(errors).toEqual([]);
});

// ---------------------------------------------------------- error page --

async function openError(page, params, overrides = {}, lang = "en") {
  const errors = collectErrors(page);
  await installMockHost(page, overrides);
  const query = new URLSearchParams(Object.assign({ theme: "dark", lang }, params));
  await page.goto(`/pages/error.html?${query}`);
  await expect.poll(() => page.evaluate(() => window.__mock.count("page.init"))).toBe(1);
  await expect(page.locator("main.err")).toBeVisible();
  return errors;
}

test("error page: shows what failed and retries exactly that", async ({ page }) => {
  const failed = "https://example.com/path?x=1";
  const errors = await openError(page, { url: failed, code: "dns", detail: "status 13" });
  await expect(page.locator(".err-host")).toHaveText("example.com");
  await expect(page.locator(".err-details")).toContainText(failed);
  await page.locator(".err-actions .btn.primary").click();
  expect(await last(page, "nav.retry")).toEqual({ url: failed });
  expect(errors).toEqual([]);
});

test("error page: a tab held back until the restart offers no retry", async ({ page }) => {
  const errors = await openError(
    page,
    { url: "https://example.com/", code: "proxy_restart" },
    { "error.info": { route: "Not loaded until the browser is restarted", via_proxy: false, proxy_error: null, kill_switch_active: true, restart_needed: true, http_fallback: null } }
  );
  await expect(page.locator("h1")).toHaveText("Not loaded until Velocity is restarted");
  await expect(page.locator(".err-text")).toContainText("example.com was not contacted");
  await expect(page.locator(".err-note")).toContainText("Restart now");
  // Trying again would change nothing; the way out is the Proxy Manager
  // (or the bar at the top of the window).
  const actions = page.locator(".err-actions .btn");
  await expect(actions).toHaveCount(1);
  await expect(actions).toHaveText("Proxy Manager");
  expect(await count(page, "nav.retry")).toBe(0);
  expect(errors).toEqual([]);
});

test("error page: the failed address and the detail are text, never markup", async ({ page }) => {
  const hostile = 'https://example.com/<img src=x onerror="window.__pwned = 1">';
  const errors = await openError(page, { url: hostile, code: "<b>bold</b>", detail: "<script>window.__pwned = 2</script>" });
  await expect(page.locator(".err-details")).toContainText(hostile);
  // An unknown code falls back to the generic text.
  await expect(page.locator(".err-details")).toContainText("unknown");
  expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
  expect(await page.locator("img[src='x']").count()).toBe(0);
  expect(errors).toEqual([]);
});

test("error page renders in Russian", async ({ page }) => {
  const errors = await openError(page, { url: "https://example.com/", code: "proxy_restart" }, {}, "ru");
  await expect(page.locator("h1")).toContainText("до перезапуска");
  expect(errors).toEqual([]);
});

for (const name of ["settings", "history", "downloads", "bookmarks", "profiles", "performance", "about"]) {
  test(`${name} renders in Russian without errors`, async ({ page }) => {
    const errors = await open(page, name, {}, "ru");
    await expect(page.locator(".content")).toBeVisible();
    await expect(page.locator(".content")).toContainText(/[а-яё]{4,}/i);
    expect(errors).toEqual([]);
  });
}

test("pages repaint at once when the theme is changed", async ({ page }) => {
  const errors = await open(page, "history");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await page.evaluate(() => window.__mock.emit("ui.config", { theme: "light", accent: "violet", density: "comfortable", lang: "en" }));
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  // "system" follows the system from then on.
  await page.emulateMedia({ colorScheme: "light" });
  await page.evaluate(() => window.__mock.emit("ui.config", { theme: "system", accent: "violet", density: "comfortable", lang: "en" }));
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await page.emulateMedia({ colorScheme: "dark" });
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  expect(errors).toEqual([]);
});
