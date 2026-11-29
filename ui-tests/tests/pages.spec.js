// The smaller velocity:// pages: settings, history, downloads, bookmarks,
// profiles, performance.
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

test("settings: About Velocity shows a newer version, installs it and turns the notices off", async ({ page }) => {
  const newer = {
    current: "0.1.6",
    latest: "0.1.7",
    newer: true,
    notes: "New things.",
    url: "https://github.com/Roskud/Browser-velocity/releases/tag/v0.1.7",
    installable: true,
    error: null,
  };
  const errors = await open(page, "settings", {
    "update.state": newer,
    "update.check": newer,
    "update.install": { launched: true },
    "settings.set": { restart_required: false },
  });
  await page.locator(".nav-item", { hasText: "About Velocity" }).click();
  await expect(page.locator(".page-header h1")).toHaveText("About Velocity");
  await expect(page.locator(".about-status")).toHaveText("A new version is available: 0.1.7");
  await expect(page.getByRole("button", { name: "What's new" })).toBeVisible();

  // Turn the notices off - sent as one setting.
  await page.locator(".row", { hasText: "Tell me about new versions" }).locator(".switch").click();
  expect(await last(page, "settings.set")).toEqual({ key: "update_notifications_enabled", value: false });

  // Install: the host is asked (the browser would quit to run the installer).
  await page.locator('[data-action="install-update"]').click();
  expect(await count(page, "update.install")).toBe(1);
  expect(errors).toEqual([]);
});

test("settings: About Velocity says the browser is up to date and checks on demand", async ({ page }) => {
  const errors = await open(page, "settings", { "page.init": { ...require("../mock-host").defaults["page.init"], section: "about" } });
  await expect(page.locator(".about-status")).toHaveText("Velocity is up to date");
  await expect(page.locator(".about-hero")).toContainText("Version 0.1.0 (official build), 64-bit");
  await expect(page.locator(".about-hero")).toContainText("Microsoft Edge WebView2: 157.0.4341.60");
  await page.locator('[data-action="check-update"]').click();
  expect(await count(page, "update.check")).toBe(1);
  // Support details are in words, not internal names.
  const details = page.locator(".section", { hasText: "Support details" });
  await expect(details).toContainText("Through Velocity's proxy");
  await expect(details).toContainText("Encrypted for your Windows account");
  await expect(details).not.toContainText("Gateway");
  await expect(details).not.toContainText("DPAPI");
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
  await expect(page.locator(".dialog")).toContainText("Proxies, bookmarks and history are not affected");
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "settings.reset")).toBe(0);
});

test("settings: import lists the other browsers and names the chosen one by its id", async ({ page }) => {
  const errors = await open(page, "settings");
  // Nothing is asked about other browsers until the section is opened.
  expect(await count(page, "migration.sources")).toBe(0);
  await page.locator(".nav-item", { hasText: "Import data" }).click();
  await expect(page.locator(".page-header h1")).toHaveText("Import data");
  await expect(page.locator(".import-source")).toHaveCount(3);
  expect(await count(page, "migration.sources")).toBe(1);
  await expect(page.locator(".import-source").nth(0)).toContainText("Google Chrome — Мария");
  await expect(page.locator(".import-source").nth(0)).toContainText("bookmarks and history");
  await expect(page.locator(".import-source").nth(1)).toContainText("history only");
  // The only profile of a browser goes by the browser's name.
  await expect(page.locator(".import-source").nth(2).locator(".grow")).toHaveText("Mozilla Firefox");
  await expect(page.locator(".import-source").nth(0).locator("input")).toBeChecked();
  await expect(page.locator('[data-kind="bookmarks"]')).toBeChecked();
  await expect(page.locator('[data-kind="history"]')).toBeChecked();
  // Sign-ins to sites come too, unless the box is cleared.
  await expect(page.locator('[data-kind="cookies"]')).toBeChecked();

  // A profile without bookmarks: that box cannot be ticked.
  await page.locator(".import-source").nth(1).click();
  await expect(page.locator('[data-kind="bookmarks"]')).toBeDisabled();
  await expect(page.locator('[data-kind="bookmarks"]')).not.toBeChecked();
  await expect(page.locator(".check-row.unavailable").first()).toContainText("this profile has none");
  // Nor the cookies of a profile that has none.
  await expect(page.locator('[data-kind="cookies"]')).toBeDisabled();
  await page.locator('[data-action="import-run"]').click();
  expect(await last(page, "migration.run")).toEqual({ id: "0f1e2d3c4b5a6978", bookmarks: false, history: true, cookies: false });

  // What was done is told in full.
  const report = page.locator(".notice.ok");
  await expect(report).toContainText("Import from Google Chrome finished");
  await expect(report).toContainText("Bookmarks imported: 124, folders: 12.");
  await expect(report).toContainText("Of them on the bookmarks bar: 18.");
  await expect(report).toContainText('The folder "Imported from Chrome — Мария" was added to "Other bookmarks".');
  await expect(report).toContainText("Already among Velocity's bookmarks: 3.");
  await expect(report).toContainText("Bookmarks left out: 2");
  await expect(report).toContainText("History addresses added: 5310; already in the history: 40.");
  await expect(report).toContainText("The latest 20000 addresses were imported");
  await expect(report).toContainText("Cookies imported: 812.");
  await expect(report).toContainText("Cookies left out: 3");
  await report.getByRole("button", { name: "Open bookmarks" }).click();
  expect(await last(page, "tabs.open")).toMatchObject({ url: "velocity://bookmarks" });

  // Nothing with both boxes cleared.
  await page.locator(".import-source").nth(0).click();
  await page.locator('[data-kind="bookmarks"]').uncheck();
  await page.locator('[data-kind="history"]').uncheck();
  await page.locator('[data-kind="cookies"]').uncheck();
  await expect(page.locator('[data-action="import-run"]')).toBeDisabled();
  await page.locator('[data-kind="bookmarks"]').check();
  await page.locator('[data-action="import-run"]').click();
  expect(await last(page, "migration.run")).toEqual({ id: "a1b2c3d4e5f60718", bookmarks: true, history: false, cookies: false });

  await page.locator('[data-action="import-refresh"]').click();
  await expect.poll(() => count(page, "migration.sources")).toBe(2);
  // No path of another browser is ever shown or sent.
  const calls = await page.evaluate(() => JSON.stringify(window.__mock.calls));
  expect(calls).not.toMatch(/User Data|AppData|places\.sqlite/);
  expect(errors).toEqual([]);
});

test("settings: cookies the other browser keeps to itself, or keeps locked, are explained", async ({ page }) => {
  const { defaults } = require("../mock-host");
  const report = JSON.parse(JSON.stringify(defaults["migration.run"]));
  report.cookies = { imported: 20, app_bound: 340, unreadable: 2, skipped: 0, truncated: false, error: null, unsupported: false };
  const errors = await open(page, "settings", { "migration.run": report }, "ru");
  await page.locator(".nav-item", { hasText: "Перенос данных" }).click();
  await page.locator('[data-action="import-run"]').click();
  const done = page.locator(".notice.ok");
  await expect(done).toContainText("Перенесено cookie: 20.");
  await expect(done).toContainText("Не перенесено cookie: 340 — Google Chrome шифрует их так, что прочитать может только он сам");
  await expect(done).toContainText("Не удалось расшифровать cookie: 2.");

  report.cookies = { imported: 0, app_bound: 0, unreadable: 0, skipped: 0, truncated: false, error: "migration_cookies_unreadable", unsupported: false };
  await page.evaluate((r) => (window.__mock.fixtures["migration.run"] = r), report);
  await page.locator('[data-action="import-run"]').click();
  await expect(page.locator(".notice.ok")).toContainText("Закройте Google Chrome и повторите перенос.");
  expect(errors).toEqual([]);
});

test("settings: in a private window sign-ins are not offered for import", async ({ page }) => {
  const { defaults } = require("../mock-host");
  const errors = await open(page, "settings", { "page.init": { ...defaults["page.init"], private: true } });
  await page.locator(".nav-item", { hasText: "Import data" }).click();
  await expect(page.locator('[data-kind="cookies"]')).toBeDisabled();
  await expect(page.locator(".check-row.unavailable", { hasText: "cookies" })).toContainText("not available in a private window");
  await page.locator('[data-action="import-run"]').click();
  expect((await last(page, "migration.run")).cookies).toBe(false);
  expect(errors).toEqual([]);
});

test("settings: an import that fails says why, and no browser found says so", async ({ page }) => {
  const errors = await open(page, "settings", {
    "migration.run": { __error: { code: "migration_history_malformed", message: "the other browser's history file is damaged" } },
  });
  await page.locator(".nav-item", { hasText: "Import data" }).click();
  await page.locator('[data-action="import-run"]').click();
  await expect(page.locator(".notice.danger")).toContainText("Nothing was imported. Close that browser and try again.");
  await expect(page.locator(".notice.ok")).toHaveCount(0);
  // The button is usable again.
  await expect(page.locator('[data-action="import-run"]')).toBeEnabled();
  expect(errors.filter((error) => !error.includes("migration.run"))).toEqual([]);
});

test("settings: bookmarks a browser keeps encrypted are explained, not offered", async ({ page }) => {
  const errors = await open(page, "settings", {
    "migration.sources": {
      sources: [{ id: "00aa11bb22cc33dd", browser: "Google Chrome", profile: "Default", sole: true, bookmarks: false, bookmarks_encrypted: true, history: true }],
    },
  });
  await page.locator(".nav-item", { hasText: "Import data" }).click();
  await expect(page.locator('[data-kind="bookmarks"]')).toBeDisabled();
  await expect(page.locator(".check-row.unavailable").first()).toContainText("keeps them encrypted for itself");
  await expect(page.locator(".check-row.unavailable").first()).toContainText("HTML file");
  await page.locator('[data-action="import-run"]').click();
  expect(await last(page, "migration.run")).toEqual({ id: "00aa11bb22cc33dd", bookmarks: false, history: true, cookies: false });
  expect(errors).toEqual([]);
});

test("settings: without other browsers the import says so, in Russian too", async ({ page }) => {
  const errors = await open(page, "settings", { "migration.sources": { sources: [] } }, "ru");
  await page.locator(".nav-item", { hasText: "Перенос данных" }).click();
  await expect(page.locator(".empty-state")).toContainText("Другие браузеры не найдены");
  await expect(page.locator('[data-action="import-run"]')).toBeDisabled();
  await expect(page.locator(".content")).toContainText("Пароли и расширения не переносятся");
  expect(errors).toEqual([]);
});

test("bookmarks: importing from another browser is offered", async ({ page }) => {
  const errors = await open(page, "bookmarks");
  await page.locator('[data-action="from-browser"]').click();
  expect(await last(page, "tabs.open")).toMatchObject({ url: "velocity://settings/import" });
  expect(errors).toEqual([]);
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

test("downloads: the folder opens from the page and from Settings, and the start notice can be turned off", async ({ page }) => {
  let errors = await open(page, "downloads");
  await page.locator('[data-action="open-folder"]').click();
  expect(await count(page, "downloads.open_dir")).toBe(1);
  expect(errors).toEqual([]);

  errors = await open(page, "settings", { "settings.set": { restart_required: false } });
  await page.locator(".nav-item", { hasText: "Downloads" }).click();
  await page.locator('[data-action="open-folder"]').click();
  expect(await count(page, "downloads.open_dir")).toBe(1);
  await page.locator(".row", { hasText: "Notify when a download starts" }).locator(".switch").click();
  expect(await last(page, "settings.set")).toEqual({ key: "notify_on_download_start", value: false });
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

test("about: the old address leads to the section of the settings", async ({ page }) => {
  await installMockHost(page);
  await page.goto("/pages/about.html?theme=dark&lang=en");
  await expect.poll(() => last(page, "tabs.open")).toEqual({ url: "velocity://settings/about", disposition: "current" });
});

test("settings: search finds rows in every section and marks the words", async ({ page }) => {
  const errors = await open(page, "settings");
  const search = page.locator('[data-action="search"]');
  await search.fill("download");
  await expect(page.locator(".page-header h1")).toHaveText("Search results");
  // Rows of Downloads and Tabs are found together; others are left out.
  await expect(page.locator(".row", { hasText: "Notify when a download starts" })).toBeVisible();
  await expect(page.locator(".row", { hasText: "Show the Home button" })).toHaveCount(0);
  await expect(page.locator("mark.found").first()).toBeVisible();
  // A hit in another page leads there.
  await search.fill("vpn");
  await expect(page.locator(".link-row", { hasText: "Proxy" })).toBeVisible();
  await page.locator(".link-row", { hasText: "Proxy" }).click();
  expect(await last(page, "tabs.open")).toEqual({ url: "velocity://proxy", disposition: "current" });
  // The recommended extension is found by what it does.
  await search.fill("youtube");
  await expect(page.locator(".row", { hasText: "Voice-over video translation (VOT)" })).toBeVisible();
  // Nothing found says so; Escape brings the section back.
  await search.fill("qwertyzzz");
  await expect(page.locator(".empty-state")).toContainText('No results for "qwertyzzz"');
  await search.press("Escape");
  await expect(page.locator(".page-header h1")).toHaveText("General");
  expect(errors).toEqual([]);
});

test("settings: VOT is installed from Extensions through the page of extensions", async ({ page }) => {
  const errors = await open(page, "settings");
  await page.locator(".nav-item", { hasText: "Extensions" }).click();
  const vot = page.locator(".row", { hasText: "Voice-over video translation (VOT)" });
  await expect(vot).toContainText("Yandex");
  await vot.locator('[data-action="install-vot"]').click();
  expect(await last(page, "extensions.suggest")).toEqual({ id: "dnioaagdjgpcokckfpokpndoblenmfcg" });
  await expect(page.locator(".link-row", { hasText: "All extensions" })).toContainText("Installed: 2");
  expect(errors).toEqual([]);
});

test("settings: an installed VOT is switched on and off here", async ({ page }) => {
  const { extensionList } = require("../mock-host");
  const list = JSON.parse(JSON.stringify(extensionList));
  list.extensions[0].id = "dnioaagdjgpcokckfpokpndoblenmfcg";
  list.extensions[0].enabled = true;
  const errors = await open(page, "settings", { "extensions.list": list, "extensions.set_enabled": list });
  await page.locator(".nav-item", { hasText: "Extensions" }).click();
  await page.locator(".row", { hasText: "Voice-over video translation (VOT)" }).locator(".switch").click();
  expect(await last(page, "extensions.set_enabled")).toEqual({ id: "dnioaagdjgpcokckfpokpndoblenmfcg", enabled: false });
  expect(errors).toEqual([]);
});

test("settings: a custom search engine asks for its address first", async ({ page }) => {
  const errors = await open(page, "settings", { "settings.set": { restart_required: false } });
  await page.locator(".row", { hasText: "Search engine" }).locator("select").selectOption("custom");
  // Nothing is saved yet: the address is asked for.
  expect(await count(page, "settings.set")).toBe(0);
  const field = page.locator('[data-field="custom-search"]');
  await expect(field).toBeFocused();
  await field.fill("https://search.example/?q=");
  await page.locator('[data-action="save-custom-search"]').click();
  await expect(page.locator(".field-error")).toHaveText("Put %s where the search terms go in the address.");
  expect(await count(page, "settings.set")).toBe(0);
  await field.fill("https://search.example/?q=%s");
  await field.press("Enter");
  await expect.poll(() => count(page, "settings.set")).toBe(2);
  const calls = await page.evaluate(() => window.__mock.calls.filter((c) => c.cmd === "settings.set").map((c) => c.args));
  expect(calls).toEqual([
    { key: "custom_search_url", value: "https://search.example/?q=%s" },
    { key: "search_engine", value: "custom" },
  ]);
  expect(errors).toEqual([]);
});

test("settings: translation of pages is offered, into the chosen language, except from the listed ones", async ({ page }) => {
  const errors = await open(page, "settings", { "settings.set": { restart_required: false } });
  await page.locator(".row", { hasText: "Offer to translate pages" }).locator(".switch").click();
  expect(await last(page, "settings.set")).toEqual({ key: "translate_offer", value: false });
  const target = page.locator(".row", { hasText: "Translate into" }).locator("select");
  // "The language of Windows" is named.
  await expect(target.locator("option").first()).toHaveText("Windows language (Russian)");
  await target.selectOption("uk");
  expect(await last(page, "settings.set")).toEqual({ key: "translate_target", value: "uk" });
  // A language turned down from the bar is listed and can be taken off.
  await expect(page.locator(".chip")).toHaveText("German");
  await page.locator('.chip [data-lang="de"]').click();
  expect(await last(page, "settings.set")).toEqual({ key: "translate_never", value: [] });
  expect(errors).toEqual([]);
});

test("settings: a value the host refuses is explained in words", async ({ page }) => {
  const errors = await open(page, "settings", {
    "settings.set": { __error: { code: "setting_invalid", message: "invalid value for 'homepage': homepage must be an http(s) or velocity:// URL" } },
  }, "ru");
  const field = page.locator(".row", { hasText: "Домашняя страница" }).locator("input");
  await field.fill("ftp://x");
  await field.press("Enter");
  await expect(page.locator(".page-toast")).toHaveText("Адрес домашней страницы должен начинаться с https:// или velocity://.");
  expect(errors.filter((error) => !/settings\.set/.test(error))).toEqual([]);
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

for (const name of ["settings", "history", "downloads", "bookmarks", "profiles", "performance"]) {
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
