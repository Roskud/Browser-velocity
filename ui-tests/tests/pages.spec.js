// The smaller velocity:// pages: settings, history, downloads, bookmarks,
// profiles, performance.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults } = require("../mock-host");

async function open(page, name, overrides = {}, lang = "en") {
  const errors = collectErrors(page);
  await installMockHost(page, overrides);
  await page.goto(`/pages/${name}.html?theme=dark&lang=${lang}`);
  await expect.poll(() => page.evaluate(() => window.__mock.count("page.init"))).toBe(1);
  return errors;
}

const last = (page, cmd) => page.evaluate((cmd) => window.__mock.last(cmd), cmd);
const count = (page, cmd) => page.evaluate((cmd) => window.__mock.count(cmd), cmd);

for (const [lang, locale] of [["en", "en-US"], ["ru", "ru-RU"], ["uk", "uk-UA"]]) {
  test(`downloads: cached byte formatting keeps locale and rounding for ${lang}`, async ({ page }) => {
    await open(page, "downloads", {}, lang);
    const mismatches = await page.evaluate(async locale => {
      const { formatBytes } = await import("/js/lib/format.js");
      const { t } = await import("/js/lib/i18n.js");
      const units = ["unit.b", "unit.kb", "unit.mb", "unit.gb", "unit.tb"];
      const samples = [-1, -0, 0, 1.5, 1023, 1024, 1025, 1024 * 10 - 1, 1024 * 10,
        1024 * 100 - 1, 1024 * 100, 1024 ** 2, 1024 ** 3, 1024 ** 4, Infinity, NaN];
      return samples.flatMap(bytes => {
        if (!Number.isFinite(bytes) || bytes < 0) return formatBytes(bytes) === "" ? [] : [String(bytes)];
        let value = bytes;
        let unit = 0;
        while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit++; }
        const digits = unit === 0 || value >= 100 ? 0 : value >= 10 ? 1 : 2;
        const expected = `${value.toLocaleString(locale, { maximumFractionDigits: digits })}\u00a0${t(units[unit])}`;
        return formatBytes(bytes) === expected ? [] : [String(bytes)];
      });
    }, locale);
    expect(mismatches).toEqual([]);
  });
}

test("settings: changes go to the host one key at a time", async ({ page }) => {
  const errors = await open(page, "settings", { "settings.set": { restart_required: false } });
  await expect(page.locator(".page-header h1")).toHaveText("General");
  await page.locator(".row", { hasText: "Search engine" }).locator("select").selectOption("google");
  expect(await last(page, "settings.set")).toEqual({ key: "search_engine", value: "google" });

  await page.locator(".nav-item", { hasText: "Appearance" }).click();
  await page.locator(".row", { hasText: "Show the Home button" }).locator(".switch").click();
  expect(await last(page, "settings.set")).toEqual({ key: "show_home_button", value: true });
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

test("settings: the default browser is offered through Windows Settings", async ({ page }) => {
  const errors = await open(page, "settings", {
    "settings.default_browser": { supported: true, is_default: false },
    "settings.set": { restart_required: false },
  });
  const status = page.locator(".row", { hasText: "Velocity is not your default browser" });
  await expect(status).toBeVisible();
  await status.locator('[data-action="make-default-browser"]').click();
  await expect.poll(() => count(page, "settings.make_default_browser")).toBe(1);
  await expect(status.locator('[data-action="make-default-browser"]')).toHaveText("Make default");
  // Back from Windows Settings, the page asks again and shows the outcome.
  await page.evaluate(() => {
    window.__mock.fixtures["settings.default_browser"] = { supported: true, is_default: true };
    window.dispatchEvent(new Event("focus"));
  });
  await expect(page.locator(".row", { hasText: "Velocity is your default browser" })).toBeVisible();
  await expect(page.locator('[data-action="make-default-browser"]')).toHaveCount(0);
  // The question at start-up can be turned off.
  await page.locator(".row", { hasText: "Ask at start-up" }).locator(".switch").click();
  expect(await last(page, "settings.set")).toEqual({ key: "default_browser_prompt", value: false });
  expect(errors).toEqual([]);
});

test("settings: no default browser section where it cannot be chosen", async ({ page }) => {
  const errors = await open(page, "settings");
  await expect(page.locator(".page-header h1")).toHaveText("General");
  await expect(page.getByText("Default browser")).toHaveCount(0);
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

for (const [engine, version] of [
  ["Microsoft Edge WebView2 (Chromium)", "157.0.4341.60"],
  ["Chromium (CEF)", "158.0.8127.108"],
]) {
  test(`settings: About Velocity shows ${engine} and checks for updates on demand`, async ({ page }) => {
    const { defaults } = require("../mock-host");
    const errors = await open(page, "settings", {
      "page.init": { ...defaults["page.init"], section: "about" },
      "app.info": { ...defaults["app.info"], engine, engine_version: version },
    });
    await expect(page.locator(".about-status")).toHaveText("Velocity is up to date");
    await expect(page.locator(".about-hero")).toContainText("Version 0.1.0 (official build), 64-bit");
    await expect(page.locator(".about-hero")).toContainText(`${engine} · ${version}`);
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
}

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
  await expect(page.locator(".dialog")).toContainText("Proxies, your note, bookmarks and history are not affected");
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
  expect(await last(page, "migration.run")).toEqual({ id: "0f1e2d3c4b5a6978", bookmarks: false, history: true, cookies: false, tabs: false });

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
  expect(await last(page, "migration.run")).toEqual({ id: "a1b2c3d4e5f60718", bookmarks: true, history: false, cookies: false, tabs: false });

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
  // Some came: the report says why the rest did not.
  const done = page.locator(".notice.ok");
  await expect(done).toContainText("Перенесено cookie: 20.");
  await expect(done).toContainText("Не перенесено cookie: 340 — Google Chrome шифрует их так, что прочитать может только он сам");
  await expect(done).toContainText("Не удалось расшифровать cookie: 2.");

  report.cookies = { imported: 0, app_bound: 0, unreadable: 0, skipped: 0, truncated: false, error: "migration_cookies_unreadable", unsupported: false };
  await page.evaluate((r) => (window.__mock.fixtures["migration.run"] = r), report);
  await page.locator('[data-action="import-run"]').click();
  // A file that cannot be read for another reason than a lock: said so,
  // with no advice that cannot help.
  await expect(page.locator(".notice.warn")).toContainText("Cookie не перенесены: файл входов на сайты браузера Google Chrome не удалось прочитать.");
  await expect(page.locator(".notice.warn")).not.toContainText("Закройте Google Chrome");

  // Locked by a browser that runs in the background: what to turn off.
  report.cookies = { imported: 0, app_bound: 0, unreadable: 0, skipped: 0, truncated: false, error: "migration_cookies_locked", unsupported: false };
  await page.evaluate((r) => (window.__mock.fixtures["migration.run"] = r), report);
  await page.locator('[data-action="import-run"]').click();
  await expect(page.locator(".notice.warn")).toContainText("работает в фоне");
  await expect(page.locator(".notice.warn")).toContainText("диспетчере задач");
  expect(errors).toEqual([]);
});

test("settings: the browser used last is offered first, and sign-ins it keeps to itself are not asked for", async ({ page }) => {
  const errors = await open(
    page,
    "settings",
    {
      "migration.sources": {
        sources: [
          { id: "a1b2c3d4e5f60718", browser: "Google Chrome", profile: "Default", sole: true, bookmarks: true, history: true, cookies: true, cookies_app_bound: false, last_used: 1600000000 },
          { id: "e1e2e3e4e5e6e7e8", browser: "Microsoft Edge", profile: "Личный", sole: true, bookmarks: true, history: true, cookies: true, cookies_app_bound: true, last_used: 1750000000 },
        ],
      },
    },
    "ru"
  );
  await page.locator(".nav-item", { hasText: "Перенос данных" }).click();
  // Edge was used last: it is the one chosen.
  await expect(page.locator(".import-source.selected")).toContainText("Microsoft Edge");
  // Its sign-ins are encrypted for it alone: not ticked, and said why.
  await expect(page.locator('[data-kind="cookies"]')).not.toBeChecked();
  await expect(page.locator('[data-note="app-bound"]')).toContainText("Microsoft Edge шифрует их так, что прочитать может только он сам");
  await page.locator('[data-action="import-run"]').click();
  expect(await last(page, "migration.run")).toEqual({ id: "e1e2e3e4e5e6e7e8", bookmarks: true, history: true, cookies: false, tabs: false });
  // Chrome keeps no such key: its sign-ins are asked for again.
  await page.locator(".import-source", { hasText: "Google Chrome" }).click();
  await expect(page.locator('[data-kind="cookies"]')).toBeChecked();
  expect(errors).toEqual([]);
});

test("settings: a part of an import that failed is said so, and the rest is reported", async ({ page }) => {
  const { defaults } = require("../mock-host");
  const report = JSON.parse(JSON.stringify(defaults["migration.run"]));
  report.browser = "Microsoft Edge";
  report.history = { imported: 0, already_present: 0, skipped: 0, truncated: false, limit: 20000, error: "migration_history_malformed" };
  report.cookies = { imported: 0, app_bound: 0, unreadable: 0, skipped: 0, truncated: false, error: "migration_cookies_locked", unsupported: false };
  const errors = await open(page, "settings", { "migration.run": report }, "ru");
  await page.locator(".nav-item", { hasText: "Перенос данных" }).click();
  await page.locator('[data-action="import-run"]').click();
  const done = page.locator(".notice.warn");
  await expect(done).toContainText("Перенос из браузера Microsoft Edge выполнен не полностью");
  // The bookmarks came...
  await expect(done).toContainText("124");
  // ...the history did not, and why.
  await expect(done).toContainText("История не перенесена: файл истории не удалось прочитать: он повреждён, в незнакомом формате или менялся, пока его копировали. Если Microsoft Edge открыт, закройте его и повторите перенос.");
  // No way to the history that did not come.
  await expect(done.locator("button.linkish")).toHaveCount(1);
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
  // The browser is named, as the page says it everywhere else.
  await expect(page.locator(".notice.danger")).toContainText("Close Google Chrome and try again.");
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
  expect(await last(page, "migration.run")).toEqual({ id: "00aa11bb22cc33dd", bookmarks: false, history: true, cookies: false, tabs: false });
  expect(errors).toEqual([]);
});

test("settings: without other browsers the import says so, in Russian too", async ({ page }) => {
  const errors = await open(page, "settings", { "migration.sources": { sources: [] } }, "ru");
  await page.locator(".nav-item", { hasText: "Перенос данных" }).click();
  await expect(page.locator(".empty-state")).toContainText("Другие браузеры не найдены");
  await expect(page.locator('[data-action="import-run"]')).toBeDisabled();
  await expect(page.locator(".content")).toContainText("Пароли не переносятся");
  expect(errors).toEqual([]);
});

test("bookmarks: file import opens a chooser and sends the selected HTML", async ({ page }) => {
  const errors = await open(page, "bookmarks", {
    "bookmarks.import": { bookmarks: 2, folders: 1, skipped: 0 },
  });
  await page.locator('[data-action="more"]').click();
  const chooserPromise = page.waitForEvent("filechooser");
  await page.getByRole("menuitem", { name: "Import bookmarks…" }).click();
  const chooser = await chooserPromise;
  await chooser.setFiles({
    name: "bookmarks.html",
    mimeType: "text/html",
    buffer: Buffer.from('<!DOCTYPE NETSCAPE-Bookmark-file-1><A HREF="https://example.com/">Example</A>'),
  });
  await expect.poll(() => count(page, "bookmarks.import")).toBe(1);
  expect(await last(page, "bookmarks.import")).toMatchObject({ html: expect.stringContaining("https://example.com/") });
  expect(errors).toEqual([]);
});

test("bookmarks: an import cut short by its limit says so", async ({ page }) => {
  const errors = await open(page, "bookmarks", {
    "bookmarks.import": { bookmarks: 50000, folders: 0, skipped: 0, truncated: true },
  });
  await page.locator('[data-action="more"]').click();
  const chooserPromise = page.waitForEvent("filechooser");
  await page.getByRole("menuitem", { name: "Import bookmarks…" }).click();
  const chooser = await chooserPromise;
  await chooser.setFiles({
    name: "bookmarks.html",
    mimeType: "text/html",
    buffer: Buffer.from('<!DOCTYPE NETSCAPE-Bookmark-file-1><A HREF="https://example.com/">Example</A>'),
  });
  await expect(page.locator(".page-toast")).toContainText("the rest were not imported");
  await expect(page.locator(".page-toast")).toHaveClass(/danger/);
  expect(errors).toEqual([]);
});

test("bookmarks: export creates a named HTML download", async ({ page }) => {
  const errors = await open(page, "bookmarks");
  await page.locator('[data-action="more"]').click();
  const downloadPromise = page.waitForEvent("download");
  await page.getByRole("menuitem", { name: "Export bookmarks…" }).click();
  const download = await downloadPromise;
  expect(download.suggestedFilename()).toBe("velocity-bookmarks.html");
  expect(await count(page, "bookmarks.export")).toBe(1);
  expect(errors).toEqual([]);
});

test("bookmarks: importing from another browser is offered", async ({ page }) => {
  const errors = await open(page, "bookmarks");
  // Import and export wait behind "more"; the title keeps its room.
  await expect(page.locator('[data-action="from-browser"]')).toHaveCount(0);
  await page.locator('.page-header [data-action="more"]').click();
  await expect(page.locator(".page-menu")).toBeVisible();
  await expect(page.locator(".page-menu-item")).toHaveText([
    "Sort by name (A–Z)",
    "Sort by name (Z–A)",
    "Sort by address",
    "Sort by newest",
    "Find duplicates…",
    "Import bookmarks…",
    "Export bookmarks…",
    "Import from another browser…",
  ]);
  await page.locator('[data-action="from-browser"]').click();
  expect(await last(page, "tabs.open")).toMatchObject({ url: "velocity://settings/import" });
  await expect(page.locator(".page-menu")).toHaveCount(0);
  // Escape closes the menu without choosing.
  await page.locator('.page-header [data-action="more"]').click();
  await page.keyboard.press("Escape");
  await expect(page.locator(".page-menu")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("bookmarks: the title is not squeezed by the buttons, in Russian and in a narrow window", async ({ page }) => {
  for (const width of [1280, 900, 700]) {
    await page.setViewportSize({ width, height: 700 });
    const errors = await open(page, "bookmarks", {}, "ru");
    const title = page.locator(".page-header h1");
    await expect(title).toHaveText("Закладки");
    const fits = await title.evaluate((node) => node.scrollWidth <= node.clientWidth);
    expect(fits, `at ${width}px`).toBe(true);
    // Nothing covers it.
    const box = await title.boundingBox();
    for (const button of await page.locator(".page-header .actions > *").all()) {
      const other = await button.boundingBox();
      const overlaps = other.x < box.x + box.width && box.x < other.x + other.width && other.y < box.y + box.height && box.y < other.y + other.height;
      expect(overlaps, `at ${width}px`).toBe(false);
    }
    expect(errors).toEqual([]);
  }
});

test("bookmarks: a profile without bookmarks shows how to add one", async ({ page }) => {
  const errors = await open(page, "bookmarks", {
    "bookmarks.tree": [
      { id: 1, parent_id: null, position: 0, is_folder: true, title: "Bookmarks bar", url: null, created_at: 1, children: [] },
      { id: 2, parent_id: null, position: 1, is_folder: true, title: "Other bookmarks", url: null, created_at: 1, children: [] },
    ],
  });
  await expect(page.locator(".empty-state")).toContainText("This folder is empty");
  await expect(page.locator(".list-item")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("history: grouped by day, searchable, and cleared only on request", async ({ page }) => {
  const errors = await open(page, "history");
  await expect(page.locator(".list-item")).toHaveCount(3);
  await expect(page.locator(".day-heading").first()).toHaveText("Today");
  await expect(page.locator(".tools .muted")).toHaveText("3 visits");
  // Everything is loaded: there is nothing earlier to show.
  await expect(page.getByRole("button", { name: "Show earlier" })).toBeHidden();
  await page.getByPlaceholder("Search history").fill("rust");
  await expect.poll(() => last(page, "history.query")).toMatchObject({ text: "rust" });

  // A row's actions are in its menu.
  await page.locator(".list-item").first().hover();
  await page.locator(".list-item").first().getByTitle("More").click();
  await expect(page.locator(".page-menu-item")).toHaveText([
    "Remove from history",
    "Remove all visits to this page",
    "Remove all visits to this site",
  ]);
  await page.locator('.page-menu [data-action="delete-visit"]').click();
  expect(await last(page, "history.delete_visit")).toEqual({ id: 31, stamp: "visit-31" });
  await expect(page.locator(".list-item")).toHaveCount(2);
  await page.locator(".list-item").first().hover();
  await page.locator(".list-item").first().getByTitle("More").click();
  await page.locator('.page-menu [data-action="delete-site"]').click();
  await expect(page.getByRole("dialog")).toContainText("including visits outside the current list");
  expect(await count(page, "history.delete_url")).toBe(0);
  await page.getByRole("dialog").getByRole("button", { name: "Delete", exact: true }).click();
  expect(await last(page, "history.delete_url")).toEqual({ id: 2, url: "https://docs.rs/" });

  // Clearing is an ordinary button; only the dialog's is red.
  await expect(page.locator('.page-header [data-action="clear"]')).not.toHaveClass(/danger/);
  await page.getByRole("button", { name: "Clear history" }).click();
  await page.locator(".dialog select").selectOption("week");
  await page.locator(".dialog").getByRole("button", { name: "Clear history" }).click();
  expect(await last(page, "history.clear")).toEqual({ range: "week" });
  expect(errors).toEqual([]);
});

test("links of the browser's pages carry their real address, so their context menu can act on it", async ({ page }) => {
  const history = [
    ...defaults["history.query"],
    { visit_id: 28, url_id: 3, url: "javascript:alert(1)", title: "Bookmarklet", host: "", visit_time: Date.now() - 120000, favicon: null },
  ];
  await open(page, "history", { "history.query": history });
  const learn = page.locator(".list-item a.title", { hasText: "Learn Rust" }).first();
  // The engine's link menu ("Open in new tab", "Copy link address") sees
  // the page's own address, not "#".
  await expect(learn).toHaveAttribute("href", "https://www.rust-lang.org/learn");
  // An address that is not a web address never becomes an href.
  await expect(page.locator(".list-item a.title", { hasText: "Bookmarklet" })).toHaveAttribute("href", "#");
  // A click still goes through the host, and the page itself stays.
  await learn.click();
  expect(await last(page, "tabs.open")).toEqual({ url: "https://www.rust-lang.org/learn", disposition: "current" });
  expect(page.url()).toContain("/pages/history.html");
  // So does a middle click.
  await learn.click({ button: "middle" });
  expect(await last(page, "tabs.open")).toEqual({ url: "https://www.rust-lang.org/learn", disposition: "background" });
  expect(page.url()).toContain("/pages/history.html");
});

test("history: several specific visits are ticked and deleted together, across different days", async ({ page }) => {
  const errors = await open(page, "history");
  const rows = page.locator(".list-item");
  await expect(rows).toHaveCount(3);
  expect(await page.locator(".bulk-bar").isHidden()).toBe(true);

  // The first ("today") and third ("2 days ago") rows - not the one
  // between them - the same non-contiguous pattern the Proxies page
  // already supports with its own checkboxes.
  await rows.nth(0).locator(".check").check();
  await expect(page.locator(".bulk-bar")).toContainText("1 selected");
  await rows.nth(2).locator(".check").check();
  await expect(page.locator(".bulk-bar")).toContainText("2 selected");

  await page.locator(".bulk-bar").getByRole("button", { name: "Delete selected" }).click();
  const dialog = page.locator(".dialog");
  await expect(dialog).toContainText("2 visits will be removed from history.");
  await dialog.getByRole("button", { name: "Delete" }).click();

  await expect.poll(() => count(page, "history.delete_selected")).toBe(1);
  expect(await last(page, "history.delete_selected")).toEqual({ ids: [31, 29], stamps: ["visit-31", "visit-29"] });
  expect(await count(page, "history.delete_visit")).toBe(0);
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toContainText("Docs.rs");
  await expect(page.locator(".bulk-bar")).toBeHidden();
  expect(errors).toEqual([]);
});

test("history: a failed batch keeps every selected visit for retry", async ({ page }) => {
  await open(page, "history", { "history.delete_selected": { __error: { code: "internal", message: "Disk full" } } });
  const rows = page.locator(".list-item");
  await rows.nth(0).locator(".check").check();
  await rows.nth(1).locator(".check").check();
  await page.locator(".bulk-bar").getByRole("button", { name: "Delete selected" }).click();
  await page.locator(".dialog").getByRole("button", { name: "Delete" }).click();
  await expect.poll(() => count(page, "history.delete_selected")).toBe(1);
  await expect(page.locator(".bulk-bar").getByRole("button", { name: "Delete selected" })).toBeEnabled();
  await expect(rows).toHaveCount(3);
  await expect(page.locator(".check:checked")).toHaveCount(2);
});

test("history: clearing a selection, or deleting one of its rows by itself, leaves the bulk bar correct", async ({ page }) => {
  const errors = await open(page, "history");
  const rows = page.locator(".list-item");
  await rows.nth(0).locator(".check").check();
  await rows.nth(1).locator(".check").check();
  await expect(page.locator(".bulk-bar")).toContainText("2 selected");

  // Clearing the selection hides the bar without deleting anything.
  await page.locator(".bulk-bar").getByRole("button", { name: "Clear selection" }).click();
  await expect(page.locator(".bulk-bar")).toBeHidden();
  expect(await count(page, "history.delete_visit")).toBe(0);

  // A row removed on its own, through its own menu, comes off a fresh
  // selection too - it cannot be bulk-deleted a second time.
  await rows.nth(0).locator(".check").check();
  await rows.nth(1).hover();
  await rows.nth(1).getByTitle("More").click();
  await page.locator('.page-menu [data-action="delete-visit"]').click();
  await expect(rows).toHaveCount(2);
  await expect(page.locator(".bulk-bar")).toContainText("1 selected");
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

test("history: a long history offers earlier pages; an empty one shows no counts", async ({ page }) => {
  const visit = (index) => ({ visit_id: 1000 - index, url_id: index, url: `https://site${index}.example/`, title: `Site ${index}`, host: `site${index}.example`, visit_time: Date.now() - index * 60000, favicon: null });
  let errors = await open(page, "history", { "history.query": Array.from({ length: 150 }, (_, index) => visit(index)), "history.stats": { urls: 400, visits: 900 } });
  await expect(page.getByRole("button", { name: "Show earlier" })).toBeVisible();
  await expect(page.locator(".tools .muted")).toHaveText("900 visits");
  expect(errors).toEqual([]);

  errors = await open(page, "history", { "history.query": [], "history.stats": { urls: 0, visits: 0 } }, "ru");
  await expect(page.locator(".empty-state")).toContainText("История пока пуста");
  await expect(page.locator(".tools .muted")).toBeHidden();
  await expect(page.getByRole("button", { name: "Показать более ранние" })).toBeHidden();
  expect(errors).toEqual([]);
});

test("history: days are named with a capital letter", async ({ page }) => {
  const day = 86400000;
  const errors = await open(page, "history", {
    "history.query": [
      { visit_id: 2, url_id: 2, url: "https://a.example/", title: "A", host: "a.example", visit_time: Date.now() - 3 * day, favicon: null },
      { visit_id: 1, url_id: 1, url: "https://b.example/", title: "B", host: "b.example", visit_time: Date.now() - 10 * day, favicon: null },
    ],
  }, "ru");
  for (const heading of await page.locator(".day-heading").allTextContents()) {
    expect(heading.charAt(0), heading).toBe(heading.charAt(0).toUpperCase());
  }
  expect(errors).toEqual([]);
});

test("downloads: sizes, reasons and states in Russian", async ({ page }) => {
  const errors = await open(page, "downloads", {
    "downloads.list": [
      { id: 1, url: "https://example.com/a.zip", path: "C:\\Users\\me\\Downloads\\a.zip", mime: "", total_bytes: 87031808, received_bytes: 31457280, state: "in_progress", danger: "safe", error: null, started_at: 1, ended_at: null },
      { id: 2, url: "https://example.com/stream", path: "C:\\Users\\me\\Downloads\\stream.bin", mime: "", total_bytes: -1, received_bytes: 5242880, state: "in_progress", danger: "safe", error: null, started_at: 1, ended_at: null },
      { id: 3, url: "https://example.com/b.iso", path: "C:\\Users\\me\\Downloads\\b.iso", mime: "", total_bytes: 6203355136, received_bytes: 1610612736, state: "paused", danger: "safe", error: null, started_at: 1, ended_at: null },
      { id: 4, url: "https://example.com/v.mp4", path: "C:\\Users\\me\\Downloads\\v.mp4", mime: "", total_bytes: 1000, received_bytes: 10, state: "interrupted", danger: "safe", error: "interrupt_reason_12", started_at: 1, ended_at: 2 },
      { id: 5, url: "https://example.com/c.csv", path: "C:\\Users\\me\\Downloads\\c.csv", mime: "", total_bytes: 1000, received_bytes: 10, state: "interrupted", danger: "safe", error: "interrupt_reason_999", started_at: 1, ended_at: 2 },
      { id: 6, url: "https://example.com/d.txt", path: "C:\\Users\\me\\Downloads\\d.txt", mime: "", total_bytes: 1000, received_bytes: 10, state: "interrupted", danger: "safe", error: "browser_closed", started_at: 1, ended_at: 2 },
    ],
  }, "ru");
  const rows = page.locator(".list-item.download");
  await expect(rows.nth(0)).toContainText("30\u00a0МБ из 83\u00a0МБ");
  await expect(rows.nth(1)).toContainText("Получено 5\u00a0МБ");
  await expect(rows.nth(1).locator(".bar")).toHaveClass(/indeterminate/);
  await expect(rows.nth(0).locator(".bar")).not.toHaveClass(/indeterminate/);
  await expect(rows.nth(2)).toContainText("Приостановлено · 1,5\u00a0ГБ из 5,78\u00a0ГБ");
  // The engine's reason, in words, and in red.
  await expect(rows.nth(3).locator(".danger-text")).toHaveText("Ошибка: сбой сети");
  const colors = await rows.nth(3).locator(".sub").evaluateAll((nodes) => nodes.map((node) => getComputedStyle(node).color));
  expect(colors[1]).not.toBe(colors[0]);
  await expect(rows.nth(4).locator(".danger-text")).toHaveText("Ошибка");
  await expect(rows.nth(5).locator(".danger-text")).toHaveText("Ошибка: браузер был закрыт");
  await expect(page.locator(".content")).not.toContainText("interrupt_reason");
  await expect(page.locator(".content")).not.toContainText(/\b[KMG]B\b/);
  expect(errors).toEqual([]);
});

test("downloads: one the network stopped says so and can be resumed; one the user paused is a pause", async ({ page }) => {
  const errors = await open(page, "downloads", {
    "downloads.list": [
      { id: 1, url: "https://example.com/b.iso", path: "C:\\Users\\me\\Downloads\\b.iso", mime: "", total_bytes: 6203355136, received_bytes: 1610612736, state: "paused", danger: "safe", error: "interrupt_reason_14", started_at: 1, ended_at: null },
      { id: 2, url: "https://example.com/c.iso", path: "C:\\Users\\me\\Downloads\\c.iso", mime: "", total_bytes: 6203355136, received_bytes: 1610612736, state: "paused", danger: "safe", error: null, started_at: 1, ended_at: null },
      { id: 3, url: "https://example.com/d.iso", path: "C:\\Users\\me\\Downloads\\d.iso", mime: "", total_bytes: 1000, received_bytes: 0, state: "in_progress", danger: "safe", error: null, started_at: 1, ended_at: null },
    ],
  }, "ru");
  const rows = page.locator(".list-item.download");
  await expect(rows.nth(0).locator(".danger-text")).toHaveText("Прервано: сбой сети · 1,5\u00a0ГБ из 5,78\u00a0ГБ");
  await rows.nth(0).getByRole("button", { name: "Продолжить" }).click();
  expect(await page.evaluate(() => window.__mock.last("downloads.resume"))).toEqual({ id: 1 });
  await expect(rows.nth(1)).toContainText("Приостановлено · 1,5\u00a0ГБ из 5,78\u00a0ГБ");
  await expect(rows.nth(1).locator(".danger-text")).toHaveCount(0);
  // Nothing received yet: starting, as the toolbar's popup says.
  await expect(rows.nth(2)).toContainText("Начинается…");
  expect(errors).toEqual([]);
});

test("downloads: clearing is offered only when something has finished, and a failed removal is not reported as done", async ({ page }) => {
  let errors = await open(page, "downloads", {
    "downloads.list": [
      { id: 1, url: "https://example.com/a.zip", path: "C:\\Users\\me\\Downloads\\a.zip", mime: "", total_bytes: 100, received_bytes: 50, state: "in_progress", danger: "safe", error: null, started_at: 1, ended_at: null },
    ],
  });
  await expect(page.locator('[data-action="clear"]')).toBeHidden();
  expect(errors).toEqual([]);

  errors = await open(page, "downloads", { "downloads.remove": { __error: { code: "file_missing", message: "the file is no longer there" } } });
  await expect(page.locator('[data-action="clear"]')).toBeVisible();
  await page.locator('.list-item.download [data-action="remove"]').click();
  await expect(page.locator(".page-toast")).toHaveText("The file was moved or deleted.");
  await expect(page.locator(".page-toast")).toHaveClass(/danger/);
  expect(errors.filter((error) => !/downloads\.remove/.test(error))).toEqual([]);
});

test("downloads: a failed or cancelled web download offers Retry, a finished one and a page's own data do not", async ({ page }) => {
  const row = (id, url, state, retryable = false) => ({ id, url, path: `C:\\Users\\me\\Downloads\\f${id}.zip`, mime: "", total_bytes: 100, received_bytes: 40, state, danger: "safe", error: null, started_at: id, ended_at: id, retryable });
  const errors = await open(page, "downloads", {
    "downloads.list": [
      row(1, "https://example.com/a.zip", "interrupted", true),
      row(2, "https://example.com/b.zip", "cancelled", true),
      row(3, "https://example.com/c.zip", "completed", false),
      row(4, "blob:https://example.com/1", "interrupted", false),
    ],
    "downloads.retry": null,
  });
  const rows = page.locator(".list-item.download");
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(0).locator('[data-action="retry"]')).toBeVisible();
  await expect(rows.nth(1).locator('[data-action="retry"]')).toBeVisible();
  await expect(rows.nth(2).locator('[data-action="retry"]')).toHaveCount(0);
  await expect(rows.nth(3).locator('[data-action="retry"]')).toHaveCount(0);
  await rows.nth(0).locator('[data-action="retry"]').click();
  await expect.poll(() => page.evaluate(() => window.__mock.count("downloads.retry"))).toBe(1);
  expect(errors).toEqual([]);
});

test("downloads: progress updates rows in place and does not flood the host with requests", async ({ page }) => {
  const errors = await open(page, "downloads");
  const pause = page.locator('.list-item.download.in_progress button.icon-btn').first();
  await expect(pause).toBeVisible();
  await page.evaluate(() => {
    window.__pauseButton = document.querySelector(".list-item.download.in_progress button.icon-btn");
  });
  const before = await page.evaluate(() => window.__mock.count("downloads.list"));
  // Twenty progress reports in quick succession, as several running
  // downloads send them.
  await page.evaluate(() => {
    for (let i = 0; i < 20; i += 1) window.__mock.emit("downloads.changed", {});
  });
  await page.waitForTimeout(900);
  const after = await page.evaluate(() => window.__mock.count("downloads.list"));
  expect(after - before).toBeGreaterThan(0);
  expect(after - before).toBeLessThanOrEqual(3);
  // The button under the pointer is the very same element: a click is not
  // lost to a redraw.
  const same = await page.evaluate(
    () => window.__pauseButton === document.querySelector(".list-item.download.in_progress button.icon-btn")
  );
  expect(same).toBe(true);
  expect(errors).toEqual([]);
});

test("downloads: moving the system clock back does not freeze progress", async ({ page }) => {
  const errors = await open(page, "downloads");
  const transfer = page.locator(".list-item.download.in_progress");
  await expect(transfer.getByTitle("Pause")).toBeVisible();
  await page.clock.setFixedTime(new Date(Date.now() - 3_600_000));
  await page.evaluate(() => {
    const item = window.__mock.fixtures["downloads.list"][0];
    item.received_bytes = item.total_bytes;
    window.__mock.emit("downloads.changed", {});
  });
  await expect(transfer).toContainText("Finishing");
  expect(errors).toEqual([]);
});

test("downloads: focus follows Pause and Resume on the same transfer", async ({ page }) => {
  const errors = await open(page, "downloads");
  const transfer = page.locator(".list-item.download").first();
  await transfer.getByTitle("Pause").focus();
  for (const [state, title] of [["paused", "Resume"], ["in_progress", "Pause"]]) {
    await page.evaluate((next) => {
      window.__mock.fixtures["downloads.list"][0].state = next;
      window.__mock.emit("downloads.changed", {});
    }, state);
    await expect(transfer.getByTitle(title)).toBeFocused();
  }
  expect(errors).toEqual([]);
});

test("downloads: finalizing a file preserves focus on the other file", async ({ page }) => {
  const errors = await open(page, "downloads");
  const transfer = page.locator(".list-item.download.in_progress");
  const other = page.locator(".list-item.download.completed button.title");
  await expect(transfer.getByTitle("Pause")).toBeVisible();
  await other.focus();
  await page.evaluate(() => {
    const item = window.__mock.fixtures["downloads.list"][0];
    item.received_bytes = item.total_bytes;
    window.__mock.emit("downloads.changed", {});
  });
  await expect(transfer).toContainText("Finishing");
  await expect(transfer.getByTitle("Pause")).toHaveCount(0);
  await expect(transfer.getByTitle("Cancel")).toBeVisible();
  await expect(other).toBeFocused();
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

test("bookmarks: the other root has a way back without fetching the full tree", async ({ page }) => {
  const tree = JSON.parse(JSON.stringify(defaults["bookmarks.tree"]));
  tree[1].children.push({ id: 35, parent_id: 2, is_folder: false, title: "Other site", url: "https://other.example/" });
  const errors = await open(page, "bookmarks", { "bookmarks.tree": tree });
  await page.getByRole("button", { name: "Other bookmarks" }).click();
  await expect(page.locator(".list-item")).toHaveCount(1);
  await expect(page.locator(".list")).toContainText("Other site");
  await page.locator(".crumbs").getByRole("button", { name: "Bookmarks bar" }).click({ timeout: 2000 });
  await expect(page.locator(".list")).toContainText("Work");
  expect(await count(page, "bookmarks.tree")).toBe(0);
  expect(await last(page, "bookmarks.view")).toEqual({ id: 1 });
  expect(errors).toEqual([]);
});

test("bookmarks: folders, editing and a guarded folder delete", async ({ page }) => {
  const errors = await open(page, "bookmarks", { "bookmarks.add": { id: 99 } });
  // Bookmarks bar: one bookmark and one folder (the other root is empty).
  await expect(page.locator(".list-item")).toHaveCount(2);
  await page.getByRole("button", { name: "Work" }).click();
  await expect(page.locator(".crumbs")).toContainText("Work");
  await expect(page.locator(".list-item")).toHaveCount(1);

  await page.getByRole("button", { name: "Add bookmark" }).click();
  // Nested folders are named by their path.
  await expect(page.locator(".dialog select option")).toHaveText(["Bookmarks bar", "Bookmarks bar › Work", "Other bookmarks"]);
  await page.locator('.dialog input[type="text"]').fill("Example");
  await page.locator('.dialog input[type="url"]').fill("https://example.com/");
  await page.locator(".dialog").getByRole("button", { name: "Save" }).click();
  expect(await last(page, "bookmarks.add")).toEqual({ parent_id: 11, title: "Example", url: "https://example.com/" });

  await page.locator(".crumbs").getByRole("button", { name: "Bookmarks bar" }).click();
  await page.locator(".list-item", { hasText: "Work" }).hover();
  await page.locator(".list-item", { hasText: "Work" }).getByTitle("Delete").click();
  await expect(page.locator(".dialog-body")).toHaveText('The folder "Work" and everything in it will be deleted.');
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "bookmarks.remove")).toBe(0);
  expect(errors).toEqual([]);
});

test("bookmarks: keyboard navigation keeps focus in the folder path", async ({ page }) => {
  const tree = structuredClone(defaults["bookmarks.tree"]);
  tree[0].children.find(item => item.title === "Work").children = [];
  const errors = await open(page, "bookmarks", { "bookmarks.tree": tree });
  const crumbs = page.locator(".crumbs");
  const work = page.locator(".list").getByRole("button", { name: "Work" });
  const current = crumbs.locator('[aria-current="location"]');

  await work.press("Enter");
  await expect(page.getByText("This folder is empty", { exact: true })).toBeVisible();
  await expect(current).toHaveText("Work");
  await expect(current).toBeFocused();

  await crumbs.getByRole("button", { name: "Bookmarks bar" }).press("Enter");
  await expect(work).toBeVisible();
  await expect(current).toHaveText("Bookmarks bar");
  await expect(current).toBeFocused();

  // If the user goes to search while the folder request is still in flight,
  // completion must not take focus away from the search box.
  await page.evaluate(() => {
    const post = window.ipc.postMessage.bind(window.ipc);
    window.ipc.postMessage = (text) => {
      const { cmd, args } = JSON.parse(text);
      if (cmd === "bookmarks.view" && args.id === 11) window.releaseBookmarkFolder = () => post(text);
      else post(text);
    };
  });
  await work.press("Enter");
  await page.waitForFunction(() => !!window.releaseBookmarkFolder);
  const search = page.getByRole("searchbox", { name: "Search bookmarks" });
  await search.focus();
  await page.evaluate(() => window.releaseBookmarkFolder());
  await expect(current).toHaveText("Work");
  await expect(search).toBeFocused();
  expect(errors).toEqual([]);
});

test("bookmarks: a folder shown empty still needs confirmation before deletion", async ({ page }) => {
  const tree = structuredClone(defaults["bookmarks.tree"]);
  const work = tree[0].children.find(item => item.title === "Work");
  work.children = [];
  const errors = await open(page, "bookmarks", { "bookmarks.tree": tree });
  const row = page.locator(".list-item", { hasText: "Work" });
  await row.hover();
  await row.getByTitle("Delete").click();
  const dialog = page.locator(".dialog");
  await expect(dialog).toContainText('The folder "Work" and everything in it will be deleted.');
  expect(await count(page, "bookmarks.remove")).toBe(0);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "bookmarks.remove")).toBe(0);
  await row.getByTitle("Delete").click();
  await dialog.getByRole("button", { name: "Delete" }).click();
  expect(await count(page, "bookmarks.remove")).toBe(1);
  expect(await last(page, "bookmarks.remove")).toEqual({ id: work.id });
  expect(errors).toEqual([]);
});

test("profiles: a keyboard color selection keeps its focus", async ({ page }) => {
  const profiles = defaults["profiles.list"];
  const color = profiles.colors[1];
  const errors = await open(page, "profiles", {
    "profiles.list": { ...profiles, colors: [...profiles.colors, "#10b981"] },
    "profiles.create": null,
  });
  await expect(page.locator(".profile-card.current")).toBeVisible();
  await page.locator(".page-header .btn.primary").press("Enter");
  const dialog = page.getByRole("dialog");
  await expect(dialog.locator("input")).toBeFocused();
  await page.keyboard.type("Keyboard profile");
  const swatches = dialog.locator(".swatch");
  await page.keyboard.press("Tab");
  await expect(swatches.nth(0)).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(swatches.nth(1)).toBeFocused();
  await page.keyboard.press("Space");
  await expect(swatches.nth(1)).toHaveAttribute("aria-pressed", "true");
  await expect(swatches.nth(1)).toBeFocused();
  expect(await count(page, "profiles.create")).toBe(0);
  await page.keyboard.press("Tab");
  await expect(swatches.nth(2)).toBeFocused();
  await dialog.getByRole("button", { name: "Create" }).click();
  expect(await last(page, "profiles.create")).toEqual({ name: "Keyboard profile", color });
  expect(errors).toEqual([]);
});

test("profiles: dismissing an edit restores focus without reloading", async ({ page }) => {
  const errors = await open(page, "profiles");
  const edit = page.locator(".profile-card.current").getByTitle("Edit");
  await edit.focus();
  const listCalls = await count(page, "profiles.list");
  for (const dismiss of ["Escape", "Cancel"]) {
    await page.keyboard.press("Enter");
    const dialog = page.getByRole("dialog");
    await expect(dialog.locator("input")).toBeFocused();
    if (dismiss === "Escape") await page.keyboard.press("Escape");
    else await dialog.getByRole("button", { name: "Cancel" }).press("Enter");
    await expect(dialog).toHaveCount(0);
    expect(await count(page, "profiles.list")).toBe(listCalls);
    await expect(edit).toBeFocused();
  }
  expect(await count(page, "profiles.rename")).toBe(0);
  expect(await count(page, "profiles.set_color")).toBe(0);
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
  // One warning sign, in the notice.
  await expect(dialog.locator(".icon")).toHaveCount(1);
  await dialog.getByRole("button", { name: "Delete profile" }).click();
  expect(await count(page, "profiles.delete")).toBe(0);
  await dialog.locator("input").fill("Work");
  await dialog.getByRole("button", { name: "Delete profile" }).click();
  expect(await last(page, "profiles.delete")).toEqual({ id: "work-1a2b", confirm_name: "Work" });
  expect(errors).toEqual([]);
});

test("profiles: a profile that is not current offers Open, which switches to it", async ({ page }) => {
  const errors = await open(page, "profiles");
  const current = page.locator(".profile-card.current");
  await expect(current).toContainText("Personal");
  await expect(current.getByRole("button", { name: "Open" })).toHaveCount(0);

  const work = page.locator(".profile-card", { hasText: "Work" });
  await expect(work.locator(".sub")).toHaveText("Closed");
  await work.getByRole("button", { name: "Open" }).click();
  expect(await last(page, "profiles.open")).toEqual({ id: "work-1a2b" });
  await expect(page.locator(".page-toast")).toContainText('Opening "Work"…');
  expect(errors).toEqual([]);
});

test("profiles: a profile already running elsewhere can still be opened, but not deleted", async ({ page }) => {
  const running = {
    "profiles.list": {
      profiles: [
        { id: "default", name: "Personal", color: "#7c5cff", running: true },
        { id: "work-1a2b", name: "Work", color: "#3b82f6", running: true },
      ],
      current: "default",
      colors: ["#7c5cff", "#3b82f6"],
    },
  };
  const errors = await open(page, "profiles", running);
  const work = page.locator(".profile-card", { hasText: "Work" });
  // The status line says "Open" too, same word as the button below it.
  await expect(work.locator(".sub")).toHaveText("Open");
  await expect(work.getByTitle("Delete")).toHaveCount(0);
  await expect(work.getByTitle("Edit")).toHaveCount(1);
  await work.getByRole("button", { name: "Open" }).click();
  expect(await last(page, "profiles.open")).toEqual({ id: "work-1a2b" });
  expect(errors).toEqual([]);
});

test("profiles: a new profile needs a name, and the host's English never shows", async ({ page }) => {
  const errors = await open(page, "profiles", { "profiles.create": null }, "ru");
  await page.locator(".page-header .btn.primary").click();
  const dialog = page.locator(".dialog");
  await expect(dialog).toContainText("Профиль создаётся пустым.");
  // An empty name is answered here, in words, and nothing is sent.
  await dialog.getByRole("button", { name: "Создать" }).click();
  expect(await count(page, "profiles.create")).toBe(0);
  await expect(dialog.locator("input")).toHaveClass(/invalid/);
  await expect(dialog.locator(".error")).toHaveText("Введите название профиля");
  // The colours are not named by their codes.
  await expect(dialog.locator(".swatch[title]")).toHaveCount(0);
  await dialog.locator("input").fill("Работа");
  await expect(dialog.locator(".error")).toBeHidden();
  await dialog.getByRole("button", { name: "Создать" }).click();
  expect(await last(page, "profiles.create")).toEqual({ name: "Работа", color: "#7c5cff" });
  await expect(page.locator(".profile-card.current .sub")).toHaveText("Текущий");
  expect(errors).toEqual([]);
});

test("performance: shows measurements and can unload a tab", async ({ page }) => {
  const errors = await open(page, "performance", { "tabs.discard": { discarded: true } });
  await expect(page.locator(".tile").first()).toContainText("Running for");
  // Start-up milestones with their measured times.
  await expect(page.locator(".mark")).toHaveCount(5);
  await expect(page.locator(".mark", { hasText: "Toolbar usable" })).toContainText("644 ms");
  // The number and its unit never part at a line break.
  await expect(page.locator(".mark", { hasText: "Toolbar usable" }).locator(".mark-value")).toHaveText(/^644\u00a0ms$/);
  // Host process plus the engine's processes by role.
  await expect(page.locator(".table").first().locator("tbody tr")).toHaveCount(4);
  await expect(page.locator(".table").first()).toContainText("Engine: page");
  await expect(page.locator(".content")).toContainText("Measured during this session.");
  // How often the prepared view saved a tab the creation of one.
  const prepared = page.locator(".tile", { hasText: "Instant tab starts" });
  await expect(prepared.locator(".tile-value")).toHaveText("2");
  await expect(prepared).toContainText("3 ms on average");
  // The column headers explain themselves on hover, not in a paragraph.
  await expect(page.locator("th", { hasText: "Private" })).toHaveAttribute("title", "Memory that belongs to this process alone");
  await expect(page.locator(".perf-tabs button").first()).toHaveAccessibleName(/^Unload — .+/);
  await page.locator(".table").nth(1).getByRole("button", { name: "Unload" }).first().click();
  expect(await last(page, "tabs.discard")).toEqual({ id: 1 });
  await expect.poll(() => count(page, "perf.snapshot")).toBeGreaterThan(1);
  expect(await count(page, "tabs.list")).toBe(0);
  await expect(page.locator(".perf-tabs tbody tr").nth(1).getByRole("button")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("performance: a refused unload keeps the row and explains why", async ({ page }) => {
  const errors = await open(page, "performance", { "tabs.discard": { discarded: false } }, "ru");
  const row = page.locator(".perf-tabs tbody tr").first();
  await row.getByRole("button", { name: "Выгрузить" }).click();
  await expect(page.getByText("Вкладка осталась открытой", { exact: false })).toBeVisible();
  await expect(row).toContainText("Velocity Browser");
  expect(errors).toEqual([]);
});

test("performance: the memory of the system, and what a shortage of it did", async ({ page }) => {
  const snapshot = JSON.parse(JSON.stringify(defaults["perf.snapshot"]));
  const errors = await open(page, "performance", { "perf.snapshot": snapshot });
  const note = page.locator(".perf-memory");
  await expect(note).toHaveText("System memory: 7.14\u00a0GB free of 15.9\u00a0GB.");
  await expect(note).not.toHaveClass(/is-short/);
  await expect(page.locator(".tile", { hasText: "Tabs paused" })).toContainText("1 unloaded");
  // Short of memory: said so, in the warning colour, and the counter tells
  // how many tabs went for it.
  snapshot.system_memory = { total_mb: 8192, available_mb: 300, short: true };
  snapshot.counters = { ...snapshot.counters, tabs_discarded: 3, tabs_unloaded_for_memory: 2 };
  await page.evaluate((value) => (window.__mock.fixtures["perf.snapshot"] = value), snapshot);
  await expect(note).toContainText("System memory: 300\u00a0MB free of 8\u00a0GB. Memory is short:", { timeout: 6000 });
  await expect(note).toHaveClass(/is-short/);
  await expect(page.locator(".tile", { hasText: "Tabs paused" })).toContainText("3 unloaded, 2 of them for lack of memory");
  // A host that cannot read it shows no line.
  snapshot.system_memory = null;
  await page.evaluate((value) => (window.__mock.fixtures["perf.snapshot"] = value), snapshot);
  await expect(note).toBeHidden({ timeout: 6000 });
  expect(errors).toEqual([]);
});

test("performance: Russian units, and a long address does not widen the page", async ({ page }) => {
  await page.setViewportSize({ width: 900, height: 700 });
  const snapshot = JSON.parse(JSON.stringify(defaults["perf.snapshot"]));
  snapshot.tab_report.rows.push({ id: 9, title: "", url: "https://example.com/" + "a".repeat(400), state: "live", can_unload: true });
  snapshot.tab_report.live++;
  snapshot.tabs++;
  const errors = await open(page, "performance", { "perf.snapshot": snapshot }, "ru");
  await expect(page.locator(".perf-tabs tbody tr")).toHaveCount(5);
  await expect(page.locator(".mark", { hasText: "Панель инструментов готова" })).toContainText("644 мс");
  await expect(page.locator(".content")).not.toContainText(/\d\s(ms|MB|KB)\b/);
  const overflow = await page.evaluate(() => {
    const main = document.querySelector(".main");
    return main.scrollWidth - main.clientWidth;
  });
  expect(overflow).toBeLessThanOrEqual(0);
  // The counters fill two even rows.
  const tops = await page.locator(".tiles.counters .tile").evaluateAll((tiles) => tiles.map((tile) => Math.round(tile.getBoundingClientRect().top)));
  expect(new Set(tops).size).toBe(2);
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
  await expect(page.locator(".field-error")).toHaveText("Адрес домашней страницы должен начинаться с https:// или velocity://.");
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
  // The site's name is part of the sentence, in bold.
  await expect(page.locator(".err-text strong")).toHaveText("example.com");
  await expect(page.locator(".err-details")).toContainText(failed);
  // One line for the code, with the number from the detail.
  await expect(page.locator(".err-details")).toContainText("Error codeDNS (13)");
  // The route is named; a site that does not resolve is not the proxy's doing.
  await expect(page.locator(".err-details")).toContainText("RouteFrankfurt 1");
  await expect(page.locator(".err-note")).toHaveCount(0);
  await page.locator(".err-actions .btn.primary").click();
  expect(await last(page, "nav.retry")).toEqual({ url: failed });
  expect(errors).toEqual([]);
});

test("error page: a tab held back until the restart offers no retry", async ({ page }) => {
  const errors = await openError(
    page,
    { url: "https://example.com/", code: "proxy_restart" },
    { "error.info": { route: { kind: "paused", why: null, name: null }, via_proxy: false, problem: null, kill_switch_active: true, restart_needed: true, http_fallback: null } }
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
  await expect(page.locator(".err-details")).toContainText("Not loaded until the restart");
  expect(errors).toEqual([]);
});

test("error page: the route and the reason are words in the user's language, not codes", async ({ page }) => {
  const info = (route, problem) => ({ "error.info": { route, via_proxy: route.kind === "proxy", problem, kill_switch_active: true, restart_needed: false, http_fallback: null } });
  let errors = await openError(
    page,
    { url: "https://www.youtube.com/watch?v=1", code: "proxy_blocked", detail: "gateway 503" },
    info({ kind: "block", why: null, name: null }, { code: "kill_switch", proxy: "Frankfurt 1" }),
    "ru"
  );
  await expect(page.locator("h1")).toHaveText("Нет соединения через прокси");
  const details = page.locator(".err-details");
  await expect(details).toContainText("МаршрутЗаблокировано");
  await expect(details).toContainText("ПричинаПрокси «Frankfurt 1» не работает, а прямые соединения запрещены");
  await expect(details).toContainText("Код ошибкиPROXY_BLOCKED (503)");
  // The text of the page already says nothing went around the proxy.
  await expect(page.locator(".err-note")).toHaveCount(0);
  const text = await page.locator("main.err").innerText();
  expect(text).not.toMatch(/kill_switch|Blocked|Direct|gateway|status \d/);
  expect(errors).toEqual([]);

  // A tab's own proxy that rejects the password.
  errors = await openError(
    page,
    { url: "https://example.com/", code: "proxy_auth", detail: "gateway 407" },
    info({ kind: "proxy", why: "pinned", name: "Frankfurt 1" }, { code: "auth_failed", proxy: "Frankfurt 1" }),
    "ru"
  );
  await expect(page.locator(".err-details")).toContainText("Frankfurt 1 (прокси вкладки)");
  await expect(page.locator(".err-details")).toContainText("Прокси «Frankfurt 1» отклонил имя пользователя или пароль");
  await expect(page.locator(".err-note")).toContainText("Velocity не открывает сайты в обход прокси.");
  expect(errors).toEqual([]);

  // The site's own error says nothing about the proxy: no note about it.
  errors = await openError(page, { url: "https://example.com/api", code: "http_error", detail: "HTTP 502" }, info({ kind: "direct", why: "rule", name: null }, null), "ru");
  await expect(page.locator(".err-text")).toHaveText("Сайт example.com пока не может обработать этот запрос.");
  await expect(page.locator(".err-details")).toContainText("Напрямую, по правилу для сайта");
  await expect(page.locator(".err-details")).toContainText("HTTP_ERROR (502)");
  await expect(page.locator(".err-details")).not.toContainText("Причина");
  await expect(page.locator(".err-note")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("error page: the failed address and the detail are text, never markup", async ({ page }) => {
  const hostile = 'https://example.com/<img src=x onerror="window.__pwned = 1">';
  const errors = await openError(page, { url: hostile, code: "<b>bold</b>", detail: "<script>window.__pwned = 2</script>" });
  await expect(page.locator(".err-details")).toContainText(hostile);
  // An unknown code falls back to the generic text; the detail is not shown.
  await expect(page.locator(".err-details")).toContainText("UNKNOWN");
  await expect(page.locator(".err-details")).not.toContainText("script");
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

test("bookmarks: a row is dragged to another place or into a folder, and moved with Alt+arrows", async ({ page }) => {
  const errors = await open(page, "bookmarks", { "bookmarks.move": null });
  const docs = page.locator('.list-item[data-id="10"]');
  const work = page.locator('.list-item[data-id="11"]');
  await expect(docs).toHaveAttribute("draggable", "true");
  // Onto the middle of a folder: into it.
  await docs.dragTo(work, { targetPosition: { x: 40, y: 22 } });
  await expect.poll(() => last(page, "bookmarks.move")).toEqual({ id: 10, parent_id: 11 });
  // Onto the lower edge of the last row: after it, which is the end.
  await docs.dragTo(work, { targetPosition: { x: 40, y: 40 } });
  await expect.poll(() => last(page, "bookmarks.move")).toEqual({ id: 10, parent_id: 1, position: 1 });
  // From the keyboard.
  await work.focus();
  await page.keyboard.press("Alt+ArrowUp");
  await expect.poll(() => last(page, "bookmarks.move")).toEqual({ id: 11, parent_id: 1, position: 0 });
  // A search result is not in a folder's order: it cannot be dragged.
  await page.locator('input[type="search"]').fill("track");
  await expect(page.locator('.list-item[data-id="20"]')).toBeVisible();
  await expect(page.locator('.list-item[data-id="20"]')).not.toHaveAttribute("draggable", "true");
  expect(errors).toEqual([]);
});

test("bookmarks: search shares icons and updates a site without reparsing every row", async ({ page }) => {
  const icon = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
  const items = Array.from({ length: 60 }, (_, i) => ({
    id: 100 + i, parent_id: 1, title: "Test " + i, is_folder: false,
    host: i < 2 ? "docs.example" : "other.example",
    url: "https://" + (i < 2 ? "docs.example" : "other.example") + "/" + i,
  }));
  const errors = await open(page, "bookmarks", {
    "bookmarks.search": { items, icons: { "other.example": icon } },
  });
  await page.getByRole("searchbox").fill("Test");
  await expect(page.locator(".list-item")).toHaveCount(60);
  await expect(page.locator(".list-item img.favicon")).toHaveCount(58);
  const parsed = await page.evaluate(data => {
    const Original = window.URL;
    let count = 0;
    window.URL = class extends Original {
      constructor(...args) { super(...args); count++; }
    };
    try {
      window.__mock.emit("favicons.changed", { host: "www.docs.example", data });
      return count;
    } finally { window.URL = Original; }
  }, icon);
  await expect(page.locator(".list-item img.favicon")).toHaveCount(60);
  expect(parsed).toBe(0);
  expect(errors).toEqual([]);
});

test("bookmarks: site rows render favicons and update live on favicons.changed", async ({ page }) => {
  const iconA = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
  const iconB = "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAxNiAxNiI+PGNpcmNsZSBjeD0iOCIgY3k9IjgiIHI9IjYiLz48L3N2Zz4=";
  const errors = await open(page, "bookmarks", {
    "bookmarks.tree": [
      {
        id: 1,
        parent_id: null,
        position: 0,
        is_folder: true,
        title: "Bookmarks bar",
        url: null,
        created_at: 1,
        children: [
          { id: 10, parent_id: 1, position: 0, is_folder: false, title: "Docs", url: "https://docs.rs/", favicon: iconA, created_at: 1, children: [] },
          { id: 11, parent_id: 1, position: 1, is_folder: false, title: "Gemini", url: "https://gemini.google.com/", favicon: null, created_at: 1, children: [] },
        ],
      },
      { id: 2, parent_id: null, position: 1, is_folder: true, title: "Other bookmarks", url: null, created_at: 1, children: [] },
    ],
  });
  await expect(page.locator('.list-item[data-id="10"] img.favicon')).toHaveAttribute("src", iconA);
  await expect(page.locator('.list-item[data-id="11"] span.favicon.letter')).toBeVisible();
  await page.evaluate((data) => window.__mock.emit("favicons.changed", { host: "gemini.google.com", data }), iconB);
  await expect(page.locator('.list-item[data-id="11"] img.favicon')).toHaveAttribute("src", iconB);
  expect(errors).toEqual([]);
});

test("a slash puts the cursor in the page's search field, and is typed as is in a field", async ({ page }) => {
  const errors = await open(page, "history");
  const search = page.locator('input[type="search"]');
  await expect(search).toBeVisible();
  await page.locator("body").click({ position: { x: 5, y: 5 } });
  await page.keyboard.press("/");
  await expect(search).toBeFocused();
  await expect(search).toHaveValue("");
  await page.keyboard.type("a/b");
  await expect(search).toHaveValue("a/b");

  // Under an open dialog it is not the page's.
  await search.blur();
  await page.evaluate(() => {
    const box = document.createElement("div");
    box.setAttribute("aria-modal", "true");
    document.body.append(box);
  });
  await page.keyboard.press("/");
  await expect(search).not.toBeFocused();
  expect(errors).toEqual([]);
});

test("history: clearing an empty search restores focus without reviving old selections", async ({ page }) => {
  const errors = await open(page, "history");
  const search = page.getByRole("searchbox", { name: "Search history" });
  await page.getByRole("checkbox", { name: /Docs.rs/ }).check();
  await page.evaluate(() => { window.__mock.fixtures["history.query"] = []; });
  await search.fill("missing");
  const reset = page.getByRole("button", { name: "Clear search" });
  await expect(reset).toBeVisible();
  await page.evaluate(rows => { window.__mock.fixtures["history.query"] = rows; }, defaults["history.query"]);
  await reset.click();
  await expect(search).toBeFocused();
  await expect(search).toHaveValue("");
  await expect(page.locator(".list-item")).toHaveCount(3);
  await expect(page.locator(".bulk-bar")).toBeHidden();
  await expect(page.locator(".check:checked")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("history: removing the entire first page reveals older visits", async ({ page }) => {
  const rows = Array.from({ length: 150 }, (_, i) => ({ ...defaults["history.query"][0], visit_id: 500 - i }));
  const errors = await open(page, "history", { "history.query": rows });
  await expect(page.locator(".list-item")).toHaveCount(150);
  await page.evaluate(row => { window.__mock.fixtures["history.query"] = [row]; }, defaults["history.query"][1]);
  await page.locator(".list-item").first().hover();
  await page.getByTitle("More", { exact: true }).first().click();
  await page.locator('.page-menu [data-action="delete-site"]').click();
  await expect(page.getByRole("dialog")).toContainText("including visits outside the current list");
  expect(await count(page, "history.delete_url")).toBe(0);
  await page.getByRole("dialog").getByRole("button", { name: "Delete", exact: true }).click();
  await expect(page.locator(".list-item")).toHaveCount(1);
  await expect(page.locator(".list-item")).toContainText("Docs.rs");
  expect(errors).toEqual([]);
});

for (const [name, command] of [["bookmarks", "bookmarks.search"], ["downloads", "downloads.list"]]) {
  test(name + ": empty search restores the full list and keyboard focus", async ({ page }) => {
    const errors = await open(page, name);
    const input = page.getByRole("searchbox");
    await expect(page.locator(".list-item").first()).toBeVisible();
    await page.evaluate(key => { window.__mock.fixtures[key] = []; }, command);
    await input.fill("not-found");
    if (name === "downloads") await expect(page.locator('[data-action="clear"]')).toBeHidden();
    const reset = page.getByRole("button", { name: "Clear search" });
    await expect(reset).toBeVisible();
    await page.evaluate(([key, data]) => { window.__mock.fixtures[key] = data; }, [command, defaults[command]]);
    await reset.click();
    await expect(input).toHaveValue("");
    await expect(input).toBeFocused();
    await expect(page.locator(".list-item").first()).toBeVisible();
    if (name === "downloads") await expect(page.locator('[data-action="clear"]')).toBeVisible();
    expect(errors).toEqual([]);
  });
}

test("downloads: progress exposes whole percentages and paused unknown transfers stay still", async ({ page }) => {
  const [file] = defaults["downloads.list"];
  const errors = await open(page, "downloads", {
    "downloads.list": [file, { ...file, id: 9, path: "stream", state: "paused", total_bytes: -1 }],
  });
  const bar = page.getByRole("progressbar", { name: "setup.exe" });
  await expect(bar).toHaveAttribute("aria-valuenow", "50");
  await expect(page.locator(".download-meter > span")).toHaveText("50%");
  const unknown = page.getByRole("progressbar", { name: "stream" });
  await expect(unknown).not.toHaveAttribute("aria-valuenow", /.+/);
  await expect(unknown.locator("span")).toHaveCSS("animation-name", "none");
  await page.evaluate(() => {
    const item = window.__mock.fixtures["downloads.list"][0];
    item.received_bytes = item.total_bytes - 1;
    window.__mock.emit("downloads.changed", {});
  });
  await expect(bar).toHaveAttribute("aria-valuenow", "99");
  await expect(page.locator(".download-meter > span")).toHaveText("99%");
  expect(errors).toEqual([]);
});

test("downloads: clear explains the scope and waits for explicit confirmation", async ({ page }) => {
  const errors = await open(page, "downloads", { "downloads.clear": null });
  const clear = page.locator('[data-action="clear"]');
  await clear.click();
  await page.locator('.page-menu [data-action="clear-all"]').click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Files will stay on disk");
  await expect(dialog.getByRole("button", { name: "Cancel" })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(dialog).toHaveCount(0);
  expect(await count(page, "downloads.clear")).toBe(0);
  await clear.click();
  await page.locator('.page-menu [data-action="clear-all"]').click();
  await dialog.getByRole("button", { name: "Clear all" }).click();
  await expect.poll(() => count(page, "downloads.clear")).toBe(1);
  expect(errors).toEqual([]);
});

test("history: a long page address wraps and Escape keeps every visit", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 640 });
  const url = "https://example.org/" + "a".repeat(300);
  const errors = await open(page, "history", { "history.query": [{ ...defaults["history.query"][0], url }] });
  await page.locator(".list-item").hover();
  await page.getByTitle("More", { exact: true }).first().click();
  await page.locator('.page-menu [data-action="delete-site"]').click();
  await expect(page.getByRole("dialog")).toContainText(url);
  expect(await page.locator(".dialog-body").evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
  await page.keyboard.press("Escape");
  expect(await count(page, "history.delete_url")).toBe(0);
  await expect(page.locator(".list-item")).toHaveCount(1);
  expect(errors).toEqual([]);
});

test("downloads: two rapid Retry clicks send one request until the host answers", async ({ page }) => {
  const errors = await open(page, "downloads", {
    "downloads.list": [{ id: 8, url: "https://example.com/f.zip", path: "f.zip", total_bytes: 100, received_bytes: 40,
      state: "interrupted", danger: "safe", error: null, started_at: 1, ended_at: 2, retryable: true }],
    "downloads.retry": { __delay: 300, __data: null },
  });
  const retry = page.locator('[data-action="retry"]');
  await retry.evaluate(button => { button.click(); button.click(); });
  expect(await page.evaluate(() => window.__mock.count("downloads.retry"))).toBe(1);
  await expect(retry).toBeEnabled();
  expect(errors).toEqual([]);
});

test("hidden downloads stop polling and catch up once on return", async ({ page }) => {
  await page.clock.install();
  const errors = await open(page, "downloads");
  await expect(page.locator(".download.in_progress").first()).toBeVisible();
  const calls = () => page.evaluate(() => window.__mock.count("downloads.list"));
  const before = await calls();
  await page.evaluate(() => {
    window.__mock.emit("downloads.changed", {});
    Object.defineProperty(document, "hidden", { configurable: true, value: true });
    document.dispatchEvent(new Event("visibilitychange"));
    window.__mock.emit("downloads.changed", {});
  });
  await page.clock.runFor(3000);
  expect(await calls()).toBe(before);
  await page.evaluate(() => {
    delete document.hidden;
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.clock.runFor(250);
  expect(await calls()).toBe(before + 1);
  expect(errors).toEqual([]);
});

test("performance waits for slow samples and resumes immediately when shown", async ({ page }) => {
  await page.clock.install();
  const errors = await open(page, "performance");
  await expect(page.locator(".tile").first()).toBeVisible();
  await page.evaluate(() => {
    const fixtures = window.__mock.fixtures;
    fixtures["perf.snapshot"] = { __delay: 4500, __data: fixtures["perf.snapshot"] };
  });
  await page.clock.runFor(6500);
  expect(await count(page, "perf.snapshot")).toBe(2);
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, value: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.clock.runFor(6000);
  expect(await count(page, "perf.snapshot")).toBe(2);
  await page.evaluate(() => {
    delete document.hidden;
    document.dispatchEvent(new Event("visibilitychange"));
  });
  expect(await count(page, "perf.snapshot")).toBe(3);
  expect(errors).toEqual([]);
});

test("performance: unchanged timeline keeps rows until history is cleared", async ({ page }) => {
  const errors = await open(page, "performance");
  const latest = page.getByText("broken.example", { exact: true });
  await expect(latest).toBeVisible();
  expect(await last(page, "perf.snapshot")).toEqual({ timeline: null });
  const row = await latest.elementHandle();
  await page.evaluate(() => {
    window.__mock.fixtures["perf.snapshot"].timeline = { revision: [5, 2] };
  });
  await expect.poll(() => last(page, "perf.snapshot"), { timeout: 6000 }).toEqual({ timeline: [5, 2] });
  await expect(page.locator(".mark")).toHaveCount(5);
  expect(await row.evaluate(node => node.isConnected)).toBe(true);
  await page.evaluate(() => {
    window.__mock.fixtures["perf.snapshot"].timeline = { revision: [5, 3], navigations: [] };
  });
  await expect(latest).toHaveCount(0, { timeout: 6000 });
  await expect(page.locator(".mark")).toHaveCount(5);
  expect(errors).toEqual([]);
});

test("history pagination preserves existing rows, selection and the last day group", async ({ page }) => {
  const visit = i => ({ ...defaults["history.query"][0], visit_id: 500 - i, visit_time: 1700000000000 - i });
  await open(page, "history", { "history.query": Array.from({ length: 150 }, (_, i) => visit(i)) });
  const rows = page.locator(".list-item");
  await expect(rows).toHaveCount(150);
  const original = await rows.first().elementHandle();
  await rows.first().locator(".check").check();
  await page.evaluate(data => { window.__mock.fixtures["history.query"] = data; }, [visit(150), visit(151)]);
  await page.getByRole("button", { name: "Show earlier" }).click();
  await expect(rows).toHaveCount(152);
  expect(await original.evaluate(el => el.isConnected)).toBe(true);
  await expect(page.locator(".day-heading")).toHaveCount(1);
  await expect(rows.first().locator(".check")).toBeChecked();
  await page.getByRole("button", { name: "Clear selection" }).click();
  expect(await original.evaluate(el => el.isConnected)).toBe(true);
  await expect(rows.first().locator(".check")).not.toBeChecked();
});

test("history shift click selects and clears ranges across days and resets after search", async ({ page }) => {
  await open(page, "history");
  const boxes = page.locator(".history-list .check");
  await boxes.first().click();
  await boxes.last().click({ modifiers: ["Shift"] });
  expect(await page.locator(".check:checked").count()).toBe(3);
  await boxes.nth(1).click({ modifiers: ["Shift"] });
  await expect(page.locator(".check:checked")).toHaveCount(1);
  await page.getByPlaceholder("Search history").fill("new");
  await expect(page.locator(".bulk-bar")).toBeHidden();
  await boxes.last().click({ modifiers: ["Shift"] });
  await expect(page.locator(".check:checked")).toHaveCount(1);
});

test("history cleared in another window immediately drops rows and pending replies", async ({ page }) => {
  await open(page, "history");
  await expect(page.locator(".list-item")).toHaveCount(3);
  await page.locator(".check").first().check();
  await page.evaluate(() => {
    window.__mock.fixtures["history.query"] = { __delay: 450, __data: window.__mock.fixtures["history.query"] };
  });
  await page.getByPlaceholder("Search history").fill("rust");
  await expect.poll(() => count(page, "history.query")).toBe(2);
  await page.evaluate(() => window.__mock.emit("history.cleared", {}));
  await page.waitForTimeout(550);
  expect(await page.locator(".list-item").count()).toBe(0);
  await expect(page.locator(".bulk-bar")).toBeHidden();
  await expect(page.locator(".tools .muted")).toBeHidden();
});

test("history: a stale selection is refreshed without retrying deletion", async ({ page }) => {
  await open(page, "history", { "history.delete_selected": { __error: { code: "history_changed", message: "stale" } } });
  await page.locator(".check").first().check();
  await page.locator(".bulk-bar").getByRole("button", { name: "Delete selected" }).click();
  await page.evaluate(() => {
    const row = window.__mock.fixtures["history.query"][0];
    window.__mock.fixtures["history.query"] = [{ ...row, title: "Replacement", stamp: "replacement" }];
  });
  await page.locator(".dialog").getByRole("button", { name: "Delete" }).click();
  await expect(page.getByText(/History changed. Nothing was deleted/)).toBeVisible();
  await expect(page.locator(".list-item")).toHaveText(/Replacement/);
  await expect(page.locator(".bulk-bar")).toBeHidden();
  expect(await count(page, "history.delete_selected")).toBe(1);
});

test("downloads: older files stay reachable and keep the first row intact", async ({ page }) => {
  const rows = Array.from({ length: 101 }, (_, i) => ({ ...defaults["downloads.list"][1], id: 400-i, started_at: 5 }));
  await open(page, "downloads", { "downloads.list": rows });
  await expect(page.locator(".download")).toHaveCount(100);
  await page.evaluate(() => {
    window.firstRow = document.querySelector(".download");
    window.__mock.fixtures["downloads.list"] = window.__mock.fixtures["downloads.list"].slice(-1);
  });
  await page.getByRole("button", { name: "Show earlier" }).click();
  expect(await last(page, "downloads.list")).toMatchObject({ before: [5,301], limit: 101 });
  await expect(page.locator(".download")).toHaveCount(101);
  expect(await page.evaluate(() => window.firstRow === document.querySelector(".download"))).toBe(true);
  await expect(page.getByRole("button", { name: "Show earlier" })).toBeHidden();
});

test("downloads: progress patches a single row without polling the database", async ({ page }) => {
  await page.clock.install();
  await open(page, "downloads");
  await expect(page.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "50");
  await page.evaluate(() => {
    window.fixed = document.querySelector(".download.completed");
    window.fixedChanges = 0;
    new MutationObserver(() => window.fixedChanges++).observe(window.fixed, {childList:true, attributes:true, subtree:true});
  });
  for (let n = 1; n <= 12; n++) {
    await page.evaluate(n => window.__mock.emit("downloads.progress", { id: 1, total_bytes: 120, received_bytes: 60 + n * 5 }), n);
    await page.clock.runFor(250);
  }
  expect(await count(page, "downloads.list")).toBe(1);
  await expect(page.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "100");
  await expect(page.locator(".download.in_progress")).toContainText("Finishing");
  expect(await page.evaluate(() => window.fixedChanges)).toBe(0);
});

for (const name of ["downloads", "history"]) {
  test(name + ": failed search hides previous results and offers a working retry", async ({ page }) => {
    const cmd = name === "history" ? "history.query" : "downloads.list";
    await open(page, name);
    await expect(page.locator(".list-item").first()).toBeVisible();
    await page.evaluate(cmd => { window.__mock.fixtures[cmd] = { __error: {code: "storage"} }; }, cmd);
    await page.locator("input[type=search]").fill("other");
    await expect.poll(() => count(page, cmd)).toBeGreaterThan(1);
    await expect(page.locator(".list-item")).toHaveCount(0);
    await page.evaluate(cmd => { window.__mock.fixtures[cmd] = []; }, cmd);
    await page.locator('[data-action="retry-list"]').click();
    await expect(page.locator('[data-action="retry-list"]')).toHaveCount(0);
    expect(await last(page,cmd)).toMatchObject({text:"other"});
  });
}

test("profiles: cancelling deletion keeps the focused action and does not reload", async ({page}) => {
  await open(page, "profiles");
  const button = page.locator(".profile-card").getByTitle("Delete");
  await button.press("Enter");
  await expect(page.getByRole("dialog")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(button).toBeFocused();
  expect(await count(page, "profiles.list")).toBe(1);
});

test("profiles: failed list can be retried from the keyboard", async ({page}) => {
  await open(page, "profiles", { "profiles.list": { __error: {code: "storage"} } });
  const retry = page.locator('.profile-grid [data-action="retry-list"]');
  await expect(retry).toBeVisible();
  await page.evaluate(value => { window.__mock.fixtures["profiles.list"] = value; }, defaults["profiles.list"]);
  await retry.press("Enter");
  await expect(page.locator(".profile-card.current").getByTitle("Edit")).toBeFocused();
});

for (const lang of ["en","ru","uk"]) {
  test(`profiles: narrow cards and distinct color labels in ${lang}`, async ({page}) => {
    await page.setViewportSize({width:320,height:620});
    await open(page, "profiles", {}, lang);
    const name = page.locator(".profile-card:not(.current) .name");
    await expect(name).toBeVisible();
    expect(await name.evaluate(el => el.clientWidth)).toBeGreaterThan(55);
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(320);
    await page.locator(".page-header .btn.primary").click();
    const labels = await page.locator(".swatch").evaluateAll(els => els.map(el => el.getAttribute("aria-label")));
    expect(new Set(labels).size).toBe(2);
  });
}

test("bookmarks: large folders render in 200-item chunks and expand with Show earlier", async ({ page }) => {
  const children = Array.from({ length: 450 }, (_, i) => ({
    id: 100 + i,
    parent_id: 1,
    position: i,
    is_folder: false,
    title: `Site ${i}`,
    url: `https://site-${i}.example/`,
    created_at: 1,
    children: [],
  }));
  const errors = await open(page, "bookmarks", {
    "bookmarks.tree": [
      { id: 1, parent_id: null, position: 0, is_folder: true, title: "Bookmarks bar", url: null, created_at: 1, children },
      { id: 2, parent_id: null, position: 1, is_folder: true, title: "Other bookmarks", url: null, created_at: 1, children: [] },
    ],
  });
  const rows = page.locator(".list-item");
  const more = page.getByRole("button", { name: "Show earlier" });

  await expect(rows).toHaveCount(200);
  await expect(rows.first()).toContainText("Site 0");
  await expect(more).toBeAttached();

  // Click without scrolling so IntersectionObserver does not race and double-expand.
  await more.evaluate((el) => el.click());
  await expect(rows).toHaveCount(400);
  await expect(rows.nth(200)).toContainText("Site 200");

  await more.evaluate((el) => el.click());
  await expect(rows).toHaveCount(450);
  await expect(rows.last()).toContainText("Site 449");
  await expect(more).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("downloads: delta known retries on missing ID and reuses unchanged completed row", async ({ page }) => {
  const day = 1700000000000;
  const row1 = { id: 1, url: "https://example.com/a.zip", path: "C:\\Users\\me\\Downloads\\a.zip", mime: "", total_bytes: 1000, received_bytes: 200, state: "in_progress", danger: "safe", error: null, started_at: day, ended_at: null, cache_key: "k1" };
  const row2 = { id: 2, url: "https://example.com/b.pdf", path: "C:\\Users\\me\\Downloads\\b.pdf", mime: "application/pdf", total_bytes: 500, received_bytes: 500, state: "completed", danger: "safe", error: null, started_at: day - 1000, ended_at: day, cache_key: "k2" };
  const errors = await open(page, "downloads", {
    "downloads.list": { items: [row1, row2], days: [[0, day]] },
  });
  await expect(page.locator(".list-item.download")).toHaveCount(2);
  await page.evaluate(() => {
    window.__completedNode = document.querySelector(".list-item.download.completed");
  });

  await page.evaluate(([updatedRow1, day]) => {
    const original = window.ipc.postMessage.bind(window.ipc);
    window.ipc.postMessage = (text) => {
      const msg = JSON.parse(text);
      if (msg.cmd === "downloads.list") {
        window.__mock.token = msg.t;
        window.__mock.calls.push({ cmd: msg.cmd, args: msg.args });
        const data = msg.args.known?.length
          // Return an unknown local ID (999) to force a retry without known.
          ? { items: [999, 2], days: [[0, day]] }
          : { items: [updatedRow1, 2], days: [[0, day]] };
        setTimeout(() => window["__vb_" + msg.t]({ id: msg.id, ok: true, data }), 0);
        return;
      }
      original(text);
    };
  }, [{ ...row1, received_bytes: 900, cache_key: "k1-next" }, day]);

  await page.evaluate(() => window.__mock.emit("downloads.changed", {}));
  await expect.poll(() => count(page, "downloads.list")).toBeGreaterThanOrEqual(3);
  expect("known" in (await last(page, "downloads.list"))).toBe(false);
  await expect(page.locator(".list-item.download.in_progress")).toContainText("900");
  expect(await page.evaluate(() => window.__completedNode === document.querySelector(".list-item.download.completed"))).toBe(true);
  expect(errors).toEqual([]);
});

test("bookmarks: cursor-without-offset paging appends next batch and stale page triggers reload", async ({ page }) => {
  const path = [{ id: 1, title: "Bookmarks bar", depth: 0 }];
  const bm = (id, title) => ({ id, parent_id: 1, position: id, is_folder: false, title, url: `https://bm-${id}.example/`, created_at: id });
  const errors = await open(page, "bookmarks", {
    "bookmarks.view": { path, items: [bm(10, "Alpha"), bm(11, "Beta")], more: true, icons: {} },
  });
  const rows = page.locator(".list-item");
  const more = page.getByRole("button", { name: "Show earlier" });
  await expect(rows).toHaveCount(2);
  await expect(more).toBeAttached();

  await page.evaluate(([path, third]) => {
    const original = window.ipc.postMessage.bind(window.ipc);
    window.ipc.postMessage = (text) => {
      const msg = JSON.parse(text);
      if (msg.cmd === "bookmarks.view") {
        window.__mock.token = msg.t;
        window.__mock.calls.push({ cmd: msg.cmd, args: msg.args });
        const data = msg.args.after === 11
          ? { path, items: [third], more: false, icons: {} }
          : { path, items: [], more: false, icons: {} };
        setTimeout(() => window["__vb_" + msg.t]({ id: msg.id, ok: true, data }), 0);
        return;
      }
      original(text);
    };
  }, [path, bm(12, "Gamma")]);

  await more.evaluate((el) => el.click());
  await expect(rows).toHaveCount(3);
  await expect(rows.last()).toContainText("Gamma");
  expect(await last(page, "bookmarks.view")).toMatchObject({ id: 1, offset: 2, after: 11 });
  await expect(more).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("bookmarks: stale cursor reply reloads folder without duplicates", async ({ page }) => {
  await page.addInitScript(() => {
    window.IntersectionObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
  });
  const path = [{ id: 1, title: "Bookmarks bar", depth: 0 }];
  const bm = (id, title) => ({ id, parent_id: 1, position: id, is_folder: false, title, url: `https://bm-${id}.example/`, created_at: id });
  const staleErrors = await open(page, "bookmarks", {
    "bookmarks.view": { path, items: [bm(10, "Alpha"), bm(11, "Beta")], more: true, icons: {} },
  });
  const staleMore = page.getByRole("button", { name: "Show earlier" });
  await expect(page.locator(".list-item")).toHaveCount(2);
  await expect(staleMore).toBeAttached();
  await page.evaluate(([path, fresh]) => {
    window.__mock.calls = [];
    const original = window.ipc.postMessage.bind(window.ipc);
    window.ipc.postMessage = (text) => {
      const msg = JSON.parse(text);
      if (msg.cmd === "bookmarks.view") {
        window.__mock.token = msg.t;
        window.__mock.calls.push({ cmd: msg.cmd, args: msg.args });
        const data = msg.args.after
          ? { stale: true, path, items: [] }
          : { path, items: fresh, more: false, icons: {} };
        setTimeout(() => window["__vb_" + msg.t]({ id: msg.id, ok: true, data }), 0);
        return;
      }
      original(text);
    };
  }, [path, [bm(10, "Alpha"), bm(11, "Beta")]]);

  await staleMore.evaluate((el) => el.click());
  await expect.poll(() => count(page, "bookmarks.view")).toBe(2);
  await expect(page.locator(".list-item")).toHaveCount(2);
  await expect(page.getByRole("button", { name: "Show earlier" })).toHaveCount(0);
  expect(staleErrors).toEqual([]);
});

test("history: deleting a visit removes only affected row and empty day heading while keeping Shift range", async ({ page }) => {
  const midday = new Date(2026, 5, 15, 12, 0, 0).getTime();
  const visits = [
    { visit_id: 31, stamp: "visit-31", url_id: 1, url: "https://www.rust-lang.org/learn", title: "Learn Rust", host: "www.rust-lang.org", visit_time: midday - 60_000, favicon: null },
    { visit_id: 30, stamp: "visit-30", url_id: 2, url: "https://docs.rs/", title: "Docs.rs", host: "docs.rs", visit_time: midday - 3_600_000, favicon: null },
    { visit_id: 29, stamp: "visit-29", url_id: 1, url: "https://www.rust-lang.org/learn", title: "Learn Rust", host: "www.rust-lang.org", visit_time: midday - 2 * 86_400_000, favicon: null },
  ];
  const errors = await open(page, "history", { "history.query": visits, "history.delete_visit": null });
  await expect(page.locator(".day-heading")).toHaveCount(2);
  await expect(page.locator(".list-item")).toHaveCount(3);
  await page.evaluate(() => {
    window.__firstVisit = document.querySelectorAll(".list-item")[0];
    window.__secondVisit = document.querySelectorAll(".list-item")[1];
  });

  const lastRow = page.locator(".list-item").nth(2);
  await lastRow.hover();
  await lastRow.locator('[data-action="more"]').click();
  await page.locator('.page-menu [data-action="delete-visit"]').click();
  await expect(page.locator(".list-item")).toHaveCount(2);
  await expect(page.locator(".day-heading")).toHaveCount(1);
  expect(await page.evaluate(() => {
    const items = document.querySelectorAll(".list-item");
    return items[0] === window.__firstVisit && items[1] === window.__secondVisit;
  })).toBe(true);

  await page.locator(".list-item").nth(0).locator(".check").check();
  await page.locator(".list-item").nth(1).locator(".check").click({ modifiers: ["Shift"] });
  await expect(page.locator(".bulk-bar")).toContainText("2 selected");
  expect(errors).toEqual([]);
});

test("extensions: deferred details load on expand and stats.problem deduplicates and filters", async ({ page }) => {
  const extA = {
    id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    name: "Broken blocker",
    version: "1.2.3",
    description: "Has a problem and missing files.",
    enabled: true,
    origin: "crx",
    source: "chrome_web_store",
    verified: true,
    manifest_version: 3,
    details_pending: true,
    options_page: null,
    popup_page: null,
    icon: null,
    installed_at: 1,
    updated_at: 10,
    problem: "failed to load",
    files_missing: true,
    pinned: false,
  };
  const extB = {
    ...extA,
    id: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    name: "Healthy helper",
    enabled: false,
    problem: null,
    files_missing: false,
    updated_at: 5,
  };
  const detailsReply = {
    revision: 5,
    id: extA.id,
    version: extA.version,
    updated_at: extA.updated_at,
    assessment: { blockers: [], sites: { kind: "listed", hosts: ["example.org"] }, files: false, warnings: [], other: ["storage"], optional: [], old_manifest: false, overrides_pages: false },
    sites: { kind: "listed", hosts: ["example.org"] },
    homepage_url: null,
    store_url: null,
  };
  const errors = await open(page, "extensions", {
    "extensions.list": {
      revision: 5,
      supported: true,
      running: true,
      restart_needed: false,
      held: false,
      piece_bytes: 1048576,
      max_bytes: 134217728,
      stats: { total: 2, enabled: 1, disabled: 1, problem: 1 },
      extensions: [extA, extB],
    },
  });
  await expect(page.locator(".ext-card")).toHaveCount(2);
  const stateSelect = page.getByLabel("State");
  await expect(stateSelect.locator('option[value="problem"]')).toHaveText("Didn't start (1)");

  await page.evaluate(([detailsReply, extAId]) => {
    const original = window.ipc.postMessage.bind(window.ipc);
    window.ipc.postMessage = (text) => {
      const msg = JSON.parse(text);
      if (msg.cmd === "extensions.list" && (msg.args.details || msg.args.filter)) {
        window.__mock.token = msg.t;
        window.__mock.calls.push({ cmd: msg.cmd, args: msg.args });
        const data = msg.args.details
          ? detailsReply
          : { revision: 5, ids: [extAId] };
        setTimeout(() => window["__vb_" + msg.t]({ id: msg.id, ok: true, data }), 0);
        return;
      }
      original(text);
    };
  }, [detailsReply, extA.id]);

  const cardA = page.locator(`.ext-card[data-id="${extA.id}"]`);
  await cardA.locator('[data-action="details"]').click();
  await expect(cardA.locator(".ext-details")).toContainText("example.org");
  expect(await last(page, "extensions.list")).toEqual({ details: extA.id });

  await stateSelect.selectOption("problem");
  await expect(page.locator(".ext-card")).toHaveCount(1);
  await expect(page.locator(".ext-card")).toContainText("Broken blocker");
  expect(await last(page, "extensions.list")).toEqual({ filter: { text: "", mode: "problem", recent: false } });
  expect(errors).toEqual([]);
});

test("download-state: patchBytes rejects non-finite rates/ETAs and clamps compact percent", async ({ page }) => {
  const errors = await open(page, "downloads");
  const result = await page.evaluate(async () => {
    const lib = await import("/js/lib/download-state.js");
    const bad = { id: 1, state: "in_progress", received_bytes: 50, total_bytes: 100 };
    lib.patchBytes(bad, { received_bytes: 50, total_bytes: 100, bytes_per_second: Infinity, seconds_left: -10 });
    const badLine = lib.stateLine(bad, true);
    const neg = { id: 2, state: "in_progress", received_bytes: 10, total_bytes: 100 };
    lib.patchBytes(neg, { received_bytes: -20, total_bytes: 100, bytes_per_second: NaN, seconds_left: Infinity });
    const good = { id: 3, state: "in_progress", received_bytes: 999, total_bytes: 1000 };
    lib.patchBytes(good, { received_bytes: 999, total_bytes: 1000, bytes_per_second: 1024, seconds_left: 5 });
    const goodLine = lib.stateLine(good, true);
    let expired = false;
    const expiry = lib.rateExpiry(() => { expired = true; });
    expiry.track(good);
    expiry.clear();
    return {
      badRate: bad.bytes_per_second,
      badEta: bad.seconds_left,
      badLine,
      negRate: neg.bytes_per_second,
      negEta: neg.seconds_left,
      negReceived: neg.received_bytes,
      goodLine,
      expired,
    };
  });
  expect(result.badRate).toBe(0);
  expect(result.badEta).toBe(0);
  expect(result.badLine).not.toMatch(/Infinity|NaN|-10/);
  expect(result.negRate).toBe(0);
  expect(result.negEta).toBe(0);
  expect(result.negReceived).toBe(0);
  expect(result.goodLine).toMatch(/^99% · /);
  expect(result.expired).toBe(false);
  expect(errors).toEqual([]);
});

test("downloads: named sort options send the order together with the active filters", async ({ page }) => {
  const errors = await open(page, "downloads", { "downloads.list": { items: defaults["downloads.list"] } });
  const sort = page.getByRole("combobox", { name: "Sort order" });
  await expect(sort).toHaveValue("newest");
  await page.getByLabel("File extension").fill(".pdf");
  await page.locator(".tools select").first().selectOption("paused");
  await sort.selectOption({ label: "Oldest first" });
  await expect.poll(async () => (await last(page, "downloads.list")).filter)
    .toMatchObject({ extension: ".pdf", state: "paused", oldest: true });
  await sort.selectOption({ label: "Newest first" });
  await expect.poll(async () => (await last(page, "downloads.list")).filter.oldest).toBe(false);
  expect(errors).toEqual([]);
});

test("history: a frequent site toggles off and clears its host filter", async ({ page }) => {
  const errors = await open(page, "history", {
    "history.top_sites": [{ host: "docs.rs", visits: 4 }],
    "history.query": { items: defaults["history.query"], days: [] },
  });
  const chip = page.locator('[data-action="top-site"]');
  await chip.click();
  await expect(page.getByRole("searchbox")).toHaveValue("docs.rs");
  await expect(chip).toHaveAttribute("aria-pressed", "true");
  await chip.click();
  await expect(chip).toHaveAttribute("aria-pressed", "false");
  await expect(page.getByRole("searchbox")).toHaveValue("");
  await expect.poll(() => last(page, "history.query")).toMatchObject({ text: "", mode: "all" });
  expect(errors).toEqual([]);
});

test("history: deleting a visit focuses the next link and keeps other rows intact", async ({ page }) => {
  const errors = await open(page, "history", { "history.delete_visit": null });
  const rows = page.locator(".list-item");
  await rows.first().getByTitle("More").press("Enter");
  await page.locator('[data-action="delete-visit"]').press("Enter");
  await expect(rows).toHaveCount(2);
  expect(await rows.first().locator("a.title").evaluate(el => el === document.activeElement)).toBe(true);
  await rows.first().locator(".check").check();
  await page.locator(".bulk-bar .linkish").press("Enter");
  await expect(rows.first().locator(".check")).toBeFocused();
  expect(errors).toEqual([]);
});

test("downloads: removing a row focuses the next file, never another remove button", async ({ page }) => {
  const done = defaults["downloads.list"][1];
  const errors = await open(page, "downloads", {
    "downloads.list": [done, { ...done, id: 8, path: "other.pdf" }], "downloads.remove": null,
  });
  const rows = page.locator(".download");
  await expect(rows).toHaveCount(2);
  await page.evaluate(() => window.__mock.fixtures["downloads.list"].shift());
  await rows.first().locator('[data-action="remove"]').press("Enter");
  await expect(rows).toHaveCount(1);
  expect(await rows.first().locator("button.title").evaluate(el => el === document.activeElement)).toBe(true);
  await page.evaluate(() => window.__mock.fixtures["downloads.list"].shift());
  await rows.first().locator('[data-action="remove"]').press("Enter");
  await expect(page.getByRole("searchbox")).toBeFocused();
  expect(errors).toEqual([]);
});

test("bookmarks: clearing search after deletion never resurrects the cached row", async ({ page }) => {
  const original = defaults["bookmarks.tree"][0].children[0];
  const other = { ...original, id: 42, title: "Docs 2", url: "https://example.test/" };
  const errors = await open(page, "bookmarks", {
    "bookmarks.view": { path: [{ id: 1 }], items: [original, other], more: false },
    "bookmarks.search": { items: [original, other] }, "bookmarks.remove": {},
  });
  const field = page.getByRole("searchbox");
  await field.fill("Docs");
  await expect.poll(() => count(page, "bookmarks.search")).toBe(1);
  await page.evaluate(() => {
    for (const cmd of ["bookmarks.view", "bookmarks.search"]) window.__mock.fixtures[cmd].items.shift();
  });
  const rows = page.locator(".list-item");
  await rows.first().getByTitle("Delete").press("Enter");
  await expect(rows).toHaveCount(1);
  const focused = await rows.first().locator("a.title").evaluate(el => el === document.activeElement);
  await field.fill("");
  await expect(page.locator('[aria-current="location"]')).toBeVisible();
  expect(await rows.count()).toBe(1);
  expect(focused).toBe(true);
  expect(errors).toEqual([]);
});

test("history: the selection stays reachable while scrolling and a refresh preserves the active link", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 600 });
  const visits = Array.from({ length: 60 }, (_, i) => ({
    ...defaults["history.query"][0], visit_id: i + 1, title: "Page " + (i + 1),
  }));
  const errors = await open(page, "history", { "history.query": visits }, "ru");
  await page.locator(".list-item .check").first().check();
  const link = page.getByRole("link", { name: "Page 48", exact: true });
  await link.focus();
  await expect(page.locator(".bulk-bar")).toBeInViewport({ ratio: 1 });
  await page.evaluate(() => {
    // A real IPC response contains new objects, unlike a reused fixture.
    const fresh = structuredClone(window.__mock.fixtures["history.query"]);
    fresh[47].title = "Renamed";
    window.__mock.fixtures["history.query"] = fresh;
    window.__mock.emit("history.changed", {});
  });
  await expect(page.getByRole("link", { name: "Renamed" })).toBeFocused();
  expect(errors).toEqual([]);
});

test("downloads: compact search and filter controls align without clipping at narrow widths", async ({ page }) => {
  const errors = await open(page, "downloads", { "downloads.list": { items: defaults["downloads.list"] } }, "ru");
  const controls = page.locator(".download-filters > *");
  await expect(controls).toHaveCount(4);
  for (const width of [320, 390, 600]) {
    await page.setViewportSize({ width, height: 640 });
    const [query, suffix, state, sort] = await controls.evaluateAll(items => items.map(el => el.getBoundingClientRect().toJSON()));
    expect(query.top).toBe(suffix.top);
    expect(query.width).toBeGreaterThan(suffix.width * 2);
    expect(state.top).toBe(sort.top);
    expect(state.top).toBeGreaterThanOrEqual(query.bottom);
    expect(sort.right).toBeCloseTo(suffix.right);
    expect(sort.right).toBeLessThan(width);
  }
  expect(errors).toEqual([]);
});

test("history: Escape in a row cancels the selection but Escape in the menu only closes the menu", async ({ page }) => {
  const errors = await open(page, "history");
  const row = page.locator(".list-item").first();
  const checkbox = row.locator(".check");
  await checkbox.check();
  await row.getByTitle("More").press("Enter");
  await expect(page.getByRole("menu")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("menu")).toHaveCount(0);
  await expect(checkbox).toBeChecked();
  await checkbox.press("Escape");
  await expect(checkbox).not.toBeChecked();
  await expect(checkbox).toBeFocused();
  await expect(page.locator(".bulk-bar")).toBeHidden();
  expect(await count(page, "history.delete_selected")).toBe(0);
  expect(errors).toEqual([]);
});

test("history: bulk removal keeps the keyboard on a surviving visit", async ({ page }) => {
  const errors = await open(page, "history", { "history.delete_selected": null });
  await page.locator(".list-item .check").first().check();
  await page.locator(".bulk-bar .danger").press("Enter");
  await page.locator(".dialog .danger").press("Enter");
  await expect(page.locator(".list-item")).toHaveCount(2);
  await expect(page.getByRole("link", { name: "Docs.rs" })).toBeFocused();
  expect(errors).toEqual([]);
});
