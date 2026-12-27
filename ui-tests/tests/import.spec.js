// Settings › Import data: the list of other browsers, what can be taken from
// each, the extensions of a Chromium profile, and what an import says when
// it fails.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults } = require("../mock-host");

const clone = (value) => JSON.parse(JSON.stringify(value));
const last = (page, cmd) => page.evaluate((cmd) => window.__mock.last(cmd), cmd);
const count = (page, cmd) => page.evaluate((cmd) => window.__mock.count(cmd), cmd);

const EDGE = {
  id: "e1e2e3e4e5e6e7e8",
  browser: "Microsoft Edge",
  profile: "Личный",
  sole: true,
  bookmarks: true,
  history: true,
  cookies: true,
  cookies_app_bound: true,
  extensions: true,
  family: "chromium",
  last_used: 1750000000,
};
const CHROME = { id: "a1b2c3d4e5f60718", browser: "Google Chrome", profile: "Мария", sole: false, bookmarks: true, history: true, cookies: true, extensions: true, family: "chromium", last_used: 1600000000 };
const CHROME_WORK = { id: "0f1e2d3c4b5a6978", browser: "Google Chrome", profile: "Work", sole: false, bookmarks: false, history: true, cookies: false, family: "chromium", last_used: 1 };
const FIREFOX = { id: "1122334455667788", browser: "Mozilla Firefox", profile: "default-release", sole: true, bookmarks: true, history: true, cookies: true, tabs: true, family: "firefox", last_used: 2 };
const SOURCES = { sources: [EDGE, CHROME, CHROME_WORK, FIREFOX] };

// What the host reads from Edge's preference files (src/migration/extensions.rs).
const EDGE_EXTENSIONS = {
  extensions: [
    { id: "odfafepnkmbhccpbejgmiehpchacaeak", name: "uBlock Origin", version: "1.68.0", store: "edge_addons", enabled: true, pinned: true, by_program: false, blocked: null, installed: null },
    { id: "nngceckbapebfimnlniiiahkandclblb", name: "Bitwarden", version: "2026.10.1", store: "chrome_web_store", enabled: true, pinned: false, by_program: false, blocked: null, installed: null },
    { id: "eimadpbcbfnmbkopoojfekhnkhdbieeh", name: "Dark Reader", version: "4.9.110", store: "chrome_web_store", enabled: false, pinned: false, by_program: false, blocked: null, installed: null },
    { id: "ddkjiahejlhfcafbddmgiahcphecmpfh", name: "uBlock Origin Lite", version: "2026.1124.1811", store: "chrome_web_store", enabled: true, pinned: true, by_program: false, blocked: null, installed: "2026.1124.1811" },
    { id: "kbfnbcaeplbcioakkpcpgfkobkghlhen", name: "Grammar helper", version: "14.1", store: "chrome_web_store", enabled: true, pinned: false, by_program: true, blocked: null, installed: null },
    { id: "abcdefghijklmnopabcdefghijklmnop", name: "my-extension", version: "", store: "unpacked", enabled: true, pinned: false, by_program: false, blocked: null, installed: null },
    { id: "bcdefghijklmnopabcdefghijklmnopa", name: "Company tools", version: "3.2", store: "edge_addons", enabled: true, pinned: false, by_program: false, blocked: "policy", installed: null },
    { id: "cdefghijklmnopabcdefghijklmnopab", name: "Opera thing", version: "1.0", store: "other", enabled: true, pinned: false, by_program: false, blocked: "other_store", installed: null },
    { id: "defghijklmnopabcdefghijklmnopabc", name: "Proxy switcher", version: "5.1", store: "chrome_web_store", enabled: true, pinned: false, by_program: false, blocked: "proxy_permission", installed: null },
  ],
  truncated: false,
};

/** The settings page, opened at the import section. */
async function open(page, overrides = {}, lang = "ru", viewport = null) {
  const errors = collectErrors(page);
  if (viewport) await page.setViewportSize(viewport);
  await installMockHost(page, {
    "page.init": { ...defaults["page.init"], ui: { ...defaults["page.init"].ui, lang }, section: "import" },
    "migration.sources": SOURCES,
    "migration.extensions": EDGE_EXTENSIONS,
    "migration.extensions_take": { handed: 2 },
    ...overrides,
  });
  await page.goto(`/pages/settings.html?theme=dark&lang=${lang}`);
  await expect(page.locator(".import-source").first()).toBeVisible();
  return errors;
}

/** Clears the boxes of these kinds (those the page has). */
async function untick(page, ...kinds) {
  for (const kind of kinds) {
    const box = page.locator(`[data-kind="${kind}"]`);
    if ((await box.count()) && (await box.isChecked())) await box.uncheck();
  }
}

/** Messages the page put on the console. */
function consoleOf(page) {
  const lines = [];
  page.on("console", (message) => lines.push(`${message.type()}: ${message.text()}`));
  return lines;
}

test("the note of a kind goes under its name, which stays on one line", async ({ page }) => {
  for (const viewport of [{ width: 1366, height: 768 }, { width: 900, height: 700 }]) {
    const errors = await open(page, {}, "ru", viewport);
    const row = page.locator(".import-kinds .check-row", { has: page.locator('[data-kind="cookies"]') });
    const label = row.locator("span:not(.muted)");
    const note = row.locator('[data-note="app-bound"]');
    await expect(note).toContainText("Microsoft Edge шифрует их так");
    const box = await label.boundingBox();
    const lineHeight = await label.evaluate((node) => parseFloat(getComputedStyle(node).lineHeight));
    // «Входы на сайты (cookie)» on one line, not two or three.
    expect(Math.round(box.height / lineHeight), JSON.stringify(viewport)).toBe(1);
    const noteBox = await note.boundingBox();
    expect(noteBox.y).toBeGreaterThanOrEqual(box.y + box.height - 1);
    // Beneath the name, its text past the box's column.
    const check = await row.locator("input").boundingBox();
    const indent = await note.evaluate((node) => parseFloat(getComputedStyle(node).paddingLeft));
    expect(noteBox.x + indent).toBeGreaterThan(check.x + check.width - 1);
    expect(noteBox.width).toBeGreaterThan(box.width);
    expect(errors).toEqual([]);
    await page.goto("about:blank");
  }
});

test("the profiles of other browsers are divided by lines like every other list", async ({ page }) => {
  const errors = await open(page);
  const rows = page.locator(".import-sources .import-source");
  await expect(rows).toHaveCount(4);
  const borders = await rows.evaluateAll((nodes) =>
    nodes.map((node) => {
      const style = getComputedStyle(node);
      return `${style.borderBottomStyle} ${style.borderBottomWidth}`;
    })
  );
  expect(borders.slice(0, 3)).toEqual(["solid 1px", "solid 1px", "solid 1px"]);
  expect(borders[3]).toBe("none 0px");
  // The colour is the one lines have everywhere (--line).
  const [line, color] = await rows.first().evaluate((node) => [
    getComputedStyle(document.documentElement).getPropertyValue("--line").trim(),
    getComputedStyle(node).borderBottomColor,
  ]);
  expect(line).not.toBe("");
  const probe = await page.evaluate((value) => {
    const node = document.createElement("div");
    node.style.color = value;
    document.body.appendChild(node);
    const resolved = getComputedStyle(node).color;
    node.remove();
    return resolved;
  }, line);
  expect(color).toBe(probe);
  expect(errors).toEqual([]);
});

test("an import of sign-ins alone that fails says why in the page's words, naming the browser", async ({ page }) => {
  const cases = [
    ["migration_cookies_unreadable", "Не удалось прочитать файл входов на сайты (cookie) браузера Microsoft Edge"],
    ["migration_cookies_malformed", "Файл входов на сайты (cookie) браузера Microsoft Edge повреждён или в незнакомом формате"],
    ["migration_cookies_too_large", "Файл входов на сайты (cookie) браузера Microsoft Edge слишком велик для переноса"],
    ["migration_cookies_locked", "Microsoft Edge работает в фоне и не даёт прочитать файл входов на сайты"],
    ["migration_scratch", "Не удалось сделать копию данных браузера Microsoft Edge в папке Velocity"],
    ["migration_history_malformed", "Файл истории браузера Microsoft Edge повреждён"],
    // Codes the page has no words for: plainly, never the host's English.
    ["internal", "Не удалось выполнить действие. Попробуйте ещё раз."],
    ["invalid_argument", "Не удалось выполнить действие. Попробуйте ещё раз."],
    ["something_new", "Не удалось выполнить действие. Попробуйте ещё раз."],
  ];
  const errors = await open(page);
  const lines = consoleOf(page);
  await untick(page, "bookmarks", "history", "extensions");
  await page.locator('[data-kind="cookies"]').check();
  for (const [code, text] of cases) {
    const message = `the other browser's cookies file could not be read (${code}, os error 5)`;
    await page.evaluate(([code, message]) => (window.__mock.fixtures["migration.run"] = { __error: { code, message } }), [code, message]);
    await page.locator('[data-action="import-run"]').click();
    const failure = page.locator(".notice.danger");
    await expect(failure).toContainText(text);
    await expect(failure).not.toContainText("the other browser");
    await expect(failure).not.toContainText("os error");
  }
  expect(await last(page, "migration.run")).toEqual({ id: EDGE.id, bookmarks: false, history: false, cookies: true, tabs: false });
  // The host's own words went to the console, for whoever looks there.
  expect(lines.some((line) => line.startsWith("warning:") && line.includes("os error 5"))).toBe(true);
  expect(errors.filter((error) => !error.includes("migration.run"))).toEqual([]);
});

test("in English the same failures name the browser too", async ({ page }) => {
  const errors = await open(page, { "migration.run": { __error: { code: "migration_cookies_unreadable", message: "x" } } }, "en");
  await untick(page, "bookmarks", "history", "extensions");
  await page.locator('[data-kind="cookies"]').check();
  await page.locator('[data-action="import-run"]').click();
  await expect(page.locator(".notice.danger")).toHaveText(
    "The sign-ins file (cookies) of Microsoft Edge could not be read."
  );
  expect(errors.filter((error) => !error.includes("migration.run"))).toEqual([]);
});

test("a search for browsers that failed is not told as no browsers, and can be tried again", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page, {
    "page.init": { ...defaults["page.init"], ui: { ...defaults["page.init"].ui, lang: "ru" }, section: "import" },
    "migration.sources": { __error: { code: "internal", message: "failed to spawn thread (os error 11)" } },
    "migration.extensions": EDGE_EXTENSIONS,
  });
  await page.goto("/pages/settings.html?theme=dark&lang=ru");
  const failure = page.locator(".notice.danger");
  await expect(failure).toContainText("Поиск других браузеров на этом компьютере не удался.");
  await expect(page.locator(".content")).not.toContainText("Другие браузеры не найдены");
  await expect(page.locator(".content")).not.toContainText("os error");
  await expect(page.locator('[data-action="import-run"]')).toBeDisabled();
  // Not tried again by itself, over and over.
  await page.waitForTimeout(300);
  expect(await count(page, "migration.sources")).toBe(1);
  await page.evaluate((sources) => (window.__mock.fixtures["migration.sources"] = sources), SOURCES);
  await failure.getByRole("button", { name: "Повторить" }).click();
  await expect(page.locator(".import-source")).toHaveCount(4);
  await expect(page.locator(".notice.danger")).toHaveCount(0);
  expect(errors.filter((error) => !error.includes("migration.sources"))).toEqual([]);
});

test("a part that failed with a code the page has no words for is said plainly", async ({ page }) => {
  const report = clone(defaults["migration.run"]);
  report.browser = "Microsoft Edge";
  report.bookmarks = { imported: 0, on_bar: 0, folders: 0, already_present: 0, skipped: 0, truncated: false, error: "migration_something_new" };
  const errors = await open(page, { "migration.run": report });
  await untick(page, "extensions");
  await page.locator('[data-action="import-run"]').click();
  const done = page.locator(".notice.warn");
  await expect(done).toContainText("Закладки не перенесены: произошла ошибка. Попробуйте ещё раз.");
  await expect(done).not.toContainText("[object Object]");
  await expect(done).not.toContainText("migration_something_new");
  expect(errors).toEqual([]);
});

test("files a browser running in the background keeps locked: what to turn off", async ({ page }) => {
  const report = clone(defaults["migration.run"]);
  report.browser = "Microsoft Edge";
  report.bookmarks = { imported: 0, error: "migration_bookmarks_locked" };
  report.history = { imported: 0, limit: 20000, error: "migration_history_locked" };
  const errors = await open(page, { "migration.run": report });
  await untick(page, "extensions");
  await page.locator('[data-action="import-run"]').click();
  const done = page.locator(".notice.warn");
  for (const part of ["Закладки не перенесены: Microsoft Edge работает в фоне и держит файл закладок закрытым", "История не перенесена: Microsoft Edge работает в фоне и держит файл истории закрытым"]) {
    await expect(done).toContainText(part);
  }
  await expect(done).toContainText("выключите ускорение запуска и работу в фоне или завершите его в диспетчере задач");
  // The whole import failing for it says the same.
  await page.evaluate(() => (window.__mock.fixtures["migration.run"] = { __error: { code: "migration_history_locked", message: "locked" } }));
  await page.locator('[data-kind="bookmarks"]').uncheck();
  await page.locator('[data-kind="cookies"]').uncheck();
  await page.locator('[data-action="import-run"]').click();
  await expect(page.locator(".notice.danger")).toContainText("Microsoft Edge работает в фоне и держит файл истории закрытым");
  await expect(page.locator(".notice.danger")).toContainText("диспетчере задач");
  expect(errors.filter((error) => !error.includes("migration.run"))).toEqual([]);
});

test("a locked file offers to close the other browser and runs the import again", async ({ page }) => {
  const report = clone(defaults["migration.run"]);
  report.browser = "Microsoft Edge";
  report.history = { imported: 0, limit: 20000, error: "migration_history_locked" };
  const errors = await open(page, { "migration.run": report, "migration.close_browser": { closed: ["Microsoft Edge"] } });
  await untick(page, "extensions");
  await page.locator('[data-action="import-run"]').click();
  const close = page.locator('[data-action="import-close-browser"]');
  await expect(close).toHaveText("Закрыть Microsoft Edge и повторить");
  // Nothing is closed before the click.
  expect(await count(page, "migration.close_browser")).toBe(0);
  const fine = clone(defaults["migration.run"]);
  fine.browser = "Microsoft Edge";
  await page.evaluate((fine) => (window.__mock.fixtures["migration.run"] = fine), fine);
  await close.click();
  await expect.poll(() => count(page, "migration.close_browser")).toBe(1);
  expect(await last(page, "migration.close_browser")).toEqual({ id: EDGE.id });
  await expect.poll(() => count(page, "migration.run")).toBe(2);
  await expect(close).toHaveCount(0);
  // A browser that would not close: said so, and the import is not repeated.
  report.history = { imported: 0, limit: 20000, error: "migration_history_locked" };
  await page.evaluate((report) => (window.__mock.fixtures["migration.run"] = report), report);
  await page.locator('[data-action="import-run"]').click();
  await page.evaluate(() => (window.__mock.fixtures["migration.close_browser"] = { __error: { code: "migration_close_failed", message: "x" } }));
  await page.locator('[data-action="import-close-browser"]').click();
  await expect(page.locator(".notice.danger")).toContainText("Не удалось закрыть Microsoft Edge");
  expect(await count(page, "migration.run")).toBe(3);
  expect(errors.filter((error) => !error.includes("migration.close_browser"))).toEqual([]);
});

test("a running import says which part it is at", async ({ page }) => {
  const report = clone(defaults["migration.run"]);
  const errors = await open(page, { "migration.run": { __delay: 1500, __data: report } });
  await untick(page, "extensions");
  const run = page.locator('[data-action="import-run"]');
  await run.click();
  await expect(run).toHaveText("Перенос…");
  for (const [stage, words] of [
    ["bookmarks", "Читаю закладки и историю…"],
    ["cookies", "Читаю входы на сайты…"],
    ["writing", "Сохраняю перенесённое…"],
  ]) {
    await page.evaluate((stage) => window.__mock.emit("migration.progress", { stage }), stage);
    await expect(run).toHaveText(words);
  }
  // An unknown stage keeps the general words.
  await page.evaluate(() => window.__mock.emit("migration.progress", { stage: "something_new" }));
  await expect(run).toHaveText("Перенос…");
  await expect(page.locator(".notice.ok, .notice.warn").first()).toBeVisible();
  await expect(run).toHaveText("Перенести");
  expect(errors).toEqual([]);
});

test("the hint about an HTML file names the menu item the bookmarks page has", async ({ page }) => {
  const errors = await open(page);
  const hint = page.locator(".section-note", { hasText: "файлом HTML" });
  await expect(hint).toHaveText("Закладки можно перенести и файлом HTML: на странице «Закладки» откройте меню «⋯» и выберите «Импортировать закладки…».");
  // The very words of the item in the bookmarks page's menu.
  const item = await page.evaluate(async () => (await import("/js/lib/i18n.js")).t("bm.import_file"));
  await expect(hint).toContainText(`«${item}»`);
  expect(errors).toEqual([]);
});

test("the extensions of a Chromium profile are listed, and the usual ones are chosen", async ({ page }) => {
  const errors = await open(page);
  // The note says what is taken over and that extension data is not.
  await expect(page.locator(".section-note").first()).toContainText("и расширения");
  const kind = page.locator('[data-kind="extensions"]');
  await expect(kind).toBeChecked();
  await expect.poll(() => last(page, "migration.extensions")).toEqual({ id: EDGE.id });
  const rows = page.locator(".import-extension");
  await expect(rows).toHaveCount(9);
  const row = (name) => rows.filter({ has: page.locator(".import-extension-name", { hasText: new RegExp(`^${name}$`) }) });
  await expect(row("uBlock Origin").locator(".import-extension-version")).toHaveText("1.68.0");
  await expect(row("uBlock Origin").locator(".import-extension-note")).toHaveText("Microsoft Edge Add-ons");
  await expect(row("Bitwarden").locator(".import-extension-note")).toHaveText("Chrome Web Store");
  // On, from a store, not here yet, installed by the user: chosen.
  for (const name of ["uBlock Origin", "Bitwarden"]) await expect(row(name).locator("input")).toBeChecked();
  // Off there, here already, or put there by a program: offered, not chosen.
  await expect(row("Dark Reader").locator(".import-extension-note")).toHaveText("Chrome Web Store · выключено");
  await expect(row("uBlock Origin Lite").locator(".import-extension-note")).toHaveText("Chrome Web Store · уже установлено");
  await expect(row("Grammar helper").locator(".import-extension-note")).toHaveText("Chrome Web Store · установлено другой программой");
  await expect(row("my-extension").locator(".import-extension-note")).toHaveText("распакованное: ставится копией папки, без подписи");
  for (const name of ["Dark Reader", "uBlock Origin Lite", "Grammar helper", "my-extension"]) {
    await expect(row(name).locator("input")).not.toBeChecked();
    await expect(row(name).locator("input")).toBeEnabled();
  }
  // What cannot be taken over says why and cannot be chosen.
  const withheld = [
    ["Company tools", "установлено организацией — не переносится"],
    ["Opera thing", "из другого магазина — Velocity его не загружает"],
    ["Proxy switcher", "управляет настройками прокси — не устанавливается"],
  ];
  for (const [name, why] of withheld) {
    await expect(row(name).locator(".import-extension-note")).toHaveText(why);
    await expect(row(name).locator("input")).toBeDisabled();
    await expect(row(name)).toHaveClass(/unavailable/);
  }
  await expect(page.locator(".import-extensions-count")).toHaveText("Выбрано: 2 из 6");
  await expect(page.locator(".import-extensions-note")).toContainText("Их настройки и данные не переносятся.");
  await page.locator(".import-extensions-note").getByRole("button", { name: "Открыть расширения" }).click();
  expect(await last(page, "tabs.open")).toMatchObject({ url: "velocity://extensions" });

  // All, none, and by hand - without the list being drawn anew.
  await page.locator('[data-action="extensions-all"]').click();
  await expect(page.locator(".import-extensions-count")).toHaveText("Выбрано: 6 из 6");
  await page.locator('[data-action="extensions-none"]').click();
  await expect(page.locator(".import-extensions-count")).toHaveText("Выбрано: 0 из 6");
  const scroller = page.locator(".import-extensions-list");
  const scrolled = await scroller.evaluate((node) => {
    node.scrollTop = node.scrollHeight;
    return node.scrollTop;
  });
  expect(scrolled).toBeGreaterThan(0);
  // (A click as the user's, without Playwright scrolling to the box.)
  await row("Grammar helper").locator("input").dispatchEvent("click");
  await expect(page.locator(".import-extensions-count")).toHaveText("Выбрано: 1 из 6");
  expect(await scroller.evaluate((node) => node.scrollTop)).toBe(scrolled);
  // Bookmarks, history and sign-ins cleared: the extensions alone are reason enough.
  for (const name of ["bookmarks", "history", "cookies"]) await page.locator(`[data-kind="${name}"]`).uncheck();
  await expect(page.locator('[data-action="import-run"]')).toBeEnabled();
  await row("Grammar helper").locator("input").uncheck();
  await expect(page.locator('[data-action="import-run"]')).toBeDisabled();
  // No path of another browser is ever shown or sent.
  const calls = await page.evaluate(() => JSON.stringify(window.__mock.calls));
  expect(calls).not.toMatch(/User Data|AppData|Preferences|Extensions\\\\|manifest\.json/);
  expect(errors).toEqual([]);
});

test("pressing Import runs the import, then hands the chosen extensions to their page", async ({ page }) => {
  const report = { ...clone(defaults["migration.run"]), browser: "Microsoft Edge" };
  const errors = await open(page, { "migration.run": report });
  await expect(page.locator(".import-extension")).toHaveCount(9);
  await page.locator('[data-action="import-run"]').click();
  await expect.poll(() => count(page, "migration.extensions_take")).toBe(1);
  expect(await last(page, "migration.run")).toEqual({ id: EDGE.id, bookmarks: true, history: true, cookies: false, tabs: false });
  expect(await last(page, "migration.extensions_take")).toEqual({ id: EDGE.id, ids: ["odfafepnkmbhccpbejgmiehpchacaeak", "nngceckbapebfimnlniiiahkandclblb"] });
  // Settings installs nothing itself.
  for (const command of ["extensions.fetch", "extensions.install", "extensions.install_many"]) expect(await count(page, command)).toBe(0);
  const done = page.locator(".notice.ok");
  await expect(done).toContainText("Перенос из браузера Microsoft Edge завершён");
  await expect(done).toContainText("Расширений передано на страницу «Расширения» для установки: 2.");
  await done.getByRole("button", { name: "Открыть расширения" }).click();
  expect(await last(page, "tabs.open")).toMatchObject({ url: "velocity://extensions" });

  // The extensions alone: nothing else is run.
  for (const name of ["bookmarks", "history"]) await page.locator(`[data-kind="${name}"]`).uncheck();
  await page.locator('[data-action="import-run"]').click();
  await expect.poll(() => count(page, "migration.extensions_take")).toBe(2);
  expect(await count(page, "migration.run")).toBe(1);
  await expect(page.locator(".notice.ok")).toContainText("Расширений передано на страницу «Расширения» для установки: 2.");

  // A hand-over the host refused is said so, in words.
  await page.evaluate(() => (window.__mock.fixtures["migration.extensions_take"] = { __error: { code: "migration_unknown_source", message: "this profile is not in the list any more" } }));
  await page.locator('[data-action="import-run"]').click();
  const warn = page.locator(".notice.warn");
  await expect(warn).toContainText("Расширения не переданы: Этого профиля больше нет в списке. Обновите список.");
  await expect(warn).not.toContainText("not in the list");
  expect(errors.filter((error) => !error.includes("migration.extensions_take"))).toEqual([]);
});

test("no more extensions are chosen than one import takes", async ({ page }) => {
  const many = {
    extensions: Array.from({ length: 40 }, (_, index) => ({
      id: String.fromCharCode(97 + (index % 16)).repeat(31) + String.fromCharCode(97 + Math.floor(index / 16)),
      name: `Extension ${String(index).padStart(2, "0")}`,
      version: "1.0",
      store: "chrome_web_store",
      enabled: true,
      pinned: false,
      by_program: false,
      blocked: null,
      installed: null,
    })),
    truncated: false,
  };
  const errors = await open(page, { "migration.extensions": many });
  await expect(page.locator(".import-extension")).toHaveCount(40);
  await expect(page.locator(".import-extensions-count")).toHaveText("Выбрано: 32 из 40");
  await expect(page.locator(".import-extensions-limit")).toBeVisible();
  await expect(page.locator(".import-extensions-limit")).toHaveText("За один перенос — не больше 32 расширений; остальные можно перенести следующим разом.");
  const unchosen = page.locator(".import-extension input:not(:checked)");
  await expect(unchosen).toHaveCount(8);
  await expect(unchosen.first()).toBeDisabled();
  // One less makes room for another.
  await page.locator(".import-extension input:checked").first().uncheck();
  await expect(page.locator(".import-extensions-limit")).toBeHidden();
  await expect(unchosen.first()).toBeEnabled();
  await page.locator('[data-action="import-run"]').click();
  await expect.poll(() => count(page, "migration.extensions_take")).toBe(1);
  expect((await last(page, "migration.extensions_take")).ids).toHaveLength(31);
  expect(errors).toEqual([]);
});

test("Firefox's extensions are not offered, and the page says so", async ({ page }) => {
  const errors = await open(page);
  await page.locator(".import-source", { hasText: "Mozilla Firefox" }).click();
  const kind = page.locator(".import-kinds .check-row", { has: page.locator('[data-kind="extensions"]') });
  await expect(kind.locator("input")).toBeDisabled();
  await expect(kind).toContainText("из Firefox не переносятся");
  await expect(page.locator(".import-extensions")).toHaveCount(0);
  // A profile with no record of extensions says it has none.
  await page.locator(".import-source", { hasText: "Work" }).click();
  await expect(kind).toContainText("в этом профиле их нет");
  // Only Edge's list was ever asked for.
  expect(await count(page, "migration.extensions")).toBe(1);
  await page.locator('[data-action="import-run"]').click();
  expect(await last(page, "migration.run")).toEqual({ id: CHROME_WORK.id, bookmarks: false, history: true, cookies: false, tabs: false });
  expect(await count(page, "migration.extensions_take")).toBe(0);
  expect(errors).toEqual([]);
});

test("a list of extensions that could not be read says why, and the rest is imported", async ({ page }) => {
  const errors = await open(page, {
    "migration.extensions": { __error: { code: "migration_extensions_malformed", message: "the other browser's extensions file is damaged" } },
  });
  await expect(page.locator(".import-extensions .notice.danger")).toHaveText(
    "Файл со списком расширений браузера Microsoft Edge повреждён или в незнакомом формате."
  );
  await expect(page.locator(".import-extensions")).not.toContainText("damaged");
  // Bookmarks and history are still imported; no extension is handed over.
  await expect(page.locator('[data-action="import-run"]')).toBeEnabled();
  await page.locator('[data-action="import-run"]').click();
  await expect(page.locator(".notice.ok")).toContainText("Перенос из браузера Google Chrome завершён");
  expect(await count(page, "migration.extensions_take")).toBe(0);
  expect(errors.filter((error) => !error.includes("migration.extensions"))).toEqual([]);
});

test("another profile's list of extensions, arriving late, is not taken for the chosen one's", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page, {
    "page.init": { ...defaults["page.init"], ui: { ...defaults["page.init"].ui, lang: "ru" }, section: "import" },
    "migration.sources": SOURCES,
  });
  // The host answers `migration.extensions` when the test says so.
  await page.addInitScript(() => {
    const post = window.ipc.postMessage;
    window.__held = [];
    window.ipc.postMessage = (text) => {
      const message = JSON.parse(text);
      if (message.cmd !== "migration.extensions") return post(text);
      window.__mock.token = message.t;
      window.__mock.calls.push({ cmd: message.cmd, args: message.args });
      window.__held.push(message);
    };
    window.__answer = (index, data) => {
      const message = window.__held[index];
      window["__vb_" + message.t]({ id: message.id, ok: true, data });
    };
  });
  await page.goto("/pages/settings.html?theme=dark&lang=ru");
  await expect.poll(() => count(page, "migration.extensions")).toBe(1);
  await page.locator(".import-source", { hasText: "Мария" }).click();
  await expect.poll(() => last(page, "migration.extensions")).toEqual({ id: CHROME.id });
  // Edge's answer comes now: Chrome's list is still being read.
  await page.evaluate((list) => window.__answer(0, list), EDGE_EXTENSIONS);
  await page.waitForTimeout(200);
  await expect(page.locator(".import-extension")).toHaveCount(0);
  await expect(page.locator(".import-extensions")).toContainText("Чтение списка расширений…");
  const chrome = { extensions: [{ ...EDGE_EXTENSIONS.extensions[1] }], truncated: false };
  await page.evaluate((list) => window.__answer(1, list), chrome);
  await expect(page.locator(".import-extension")).toHaveCount(1);
  await expect(page.locator(".import-extension-name")).toHaveText("Bitwarden");
  await page.locator('[data-action="import-run"]').click();
  await expect.poll(() => count(page, "migration.extensions_take")).toBe(1);
  expect(await last(page, "migration.extensions_take")).toEqual({ id: CHROME.id, ids: ["nngceckbapebfimnlniiiahkandclblb"] });
  expect(errors).toEqual([]);
});

test("the import screen in English, with extensions", async ({ page }) => {
  const errors = await open(page, {}, "en");
  await expect(page.locator(".import-kinds")).toContainText("Extensions");
  await expect(page.locator(".import-extensions-count")).toHaveText("Chosen: 2 of 6");
  await expect(page.locator(".import-extension", { hasText: "Company tools" })).toContainText("installed by an organization — not imported");
  await expect(page.locator(".import-extensions-note")).toContainText("Their settings and data are not imported.");
  await expect(page.locator(".section-note", { hasText: "HTML file" })).toHaveText(
    "Bookmarks can also be imported from an HTML file: on the Bookmarks page, open the ⋯ menu and choose Import bookmarks…"
  );
  expect(errors).toEqual([]);
});

test("the open tabs of a session are an option of their own for Chromium and Firefox, off until asked for", async ({ page }) => {
  const report = clone(defaults["migration.run"]);
  report.browser = "Mozilla Firefox";
  report.bookmarks = null;
  report.history = null;
  report.cookies = null;
  report.tabs = { imported: 3, already_present: 1, skipped: 2, truncated: false, folder: "Вкладки прошлой сессии: Firefox", error: null };
  const chromiumTabs = clone(CHROME);
  chromiumTabs.tabs = true;
  const errors = await open(page, {
    "migration.sources": { sources: [EDGE, chromiumTabs, CHROME_WORK, FIREFOX] },
    "migration.run": report,
  });
  // Without a saved session in the profile, the checkbox is disabled and says none.
  await expect(page.locator('[data-kind="tabs"]')).toBeDisabled();
  await expect(page.locator(".import-kinds")).toContainText("в этом профиле их нет");
  // Firefox offers open tabs, off by default until asked for.
  await page.locator(".import-source", { hasText: "Mozilla Firefox" }).click();
  const box = page.locator('[data-kind="tabs"]');
  await expect(box).toBeEnabled();
  await expect(box).not.toBeChecked();
  // A Chromium profile with a saved session offers its open tabs too, also off by default.
  await page.locator(".import-source", { hasText: "Мария" }).click();
  await expect(box).toBeEnabled();
  await expect(box).not.toBeChecked();
  await untick(page, "bookmarks", "history", "cookies", "extensions");
  await expect(page.locator('[data-action="import-run"]')).toBeDisabled();
  await box.check();
  await page.locator('[data-action="import-run"]').click();
  expect(await last(page, "migration.run")).toEqual({ id: CHROME.id, bookmarks: false, history: false, cookies: false, tabs: true });
  // And importing Firefox's session tabs likewise.
  await page.locator(".import-source", { hasText: "Mozilla Firefox" }).click();
  await expect(box).toBeChecked();
  await untick(page, "bookmarks", "history", "cookies", "extensions");
  await page.locator('[data-action="import-run"]').click();
  expect(await last(page, "migration.run")).toEqual({ id: FIREFOX.id, bookmarks: false, history: false, cookies: false, tabs: true });
  const done = page.locator(".import-report");
  await expect(done).toContainText("Вкладок вынесено в папку: 3.");
  await expect(done).toContainText("Уже есть в закладках, поэтому не добавлено повторно: 1.");
  await expect(done).toContainText("Папка «Вкладки прошлой сессии: Firefox» добавлена в закладки.");
  await expect(done).toContainText("Вкладок пропущено: 2");
  expect(errors.filter((error) => !error.includes("migration.run"))).toEqual([]);
});

test("cookies from a JSON or Netscape file can be imported from its own card", async ({ page }) => {
  const card = page.locator(".section", { has: page.locator("h2", { hasText: "Cookie (входы на сайты) из файла" }) });
  const errors = await open(page, {
    "migration.import_cookies_file": { imported: 8, app_bound: 0, unreadable: 0, skipped: 2, truncated: false, error: null, unsupported: false },
  });
  const run = page.locator('[data-action="cookies-import"]');
  await expect(run).toBeDisabled();
  const json = '[{"domain":".yandex.ru","name":"Session_id","value":"x"}]';
  await page.locator('[data-action="cookies-file"]').setInputFiles({ name: "cookies.json", mimeType: "application/json", buffer: Buffer.from(json) });
  await expect(run).toBeEnabled();
  await run.click();
  await expect.poll(() => count(page, "migration.import_cookies_file")).toBe(1);
  expect(await last(page, "migration.import_cookies_file")).toEqual({ text: json });
  const report = card.locator(".import-report");
  await expect(report).toContainText("Перенесено cookie: 8.");
  await expect(report).toContainText("Пропущено cookie: 2");
  expect(errors).toEqual([]);
});

test("a cookie file over 16 MB or malformed or in a private window is handled cleanly, and large JSON files chunk across messages", async ({ page }) => {
  // Files of 16 MB and more go to the page and through it: a slow machine
  // takes longer than the usual limit for that alone.
  test.setTimeout(60_000);
  const card = page.locator(".section", { has: page.locator("h2", { hasText: "Cookie (входы на сайты) из файла" }) });
  const errors = await open(page, {
    "migration.import_cookies_file": { __error: { code: "migration_cookies_file_malformed", message: "malformed" } },
  });
  await page.locator('[data-action="cookies-file"]').setInputFiles({
    name: "big.json",
    mimeType: "application/json",
    buffer: Buffer.alloc(16 * 1024 * 1024 + 1, "a"),
  });
  await expect(card.locator(".notice.warn")).toContainText("Файл больше 16 МБ");
  await expect(page.locator('[data-action="cookies-import"]')).toBeDisabled();

  await page.locator('[data-action="cookies-file"]').setInputFiles({
    name: "bad.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("not cookies"),
  });
  await page.locator('[data-action="cookies-import"]').click();
  await expect(card.locator(".notice.danger")).toContainText("Файл не распознан как JSON");
  expect(errors.filter((error) => !error.includes("migration.import_cookies_file"))).toEqual([]);

  // Large pretty-printed JSON (> 1.4 MB) splits cleanly into multiple valid chunks.
  await page.goto("about:blank");
  const chunkErrors = await open(page, {
    "migration.import_cookies_file": { imported: 250, app_bound: 0, unreadable: 0, skipped: 0, truncated: false, error: null, unsupported: false },
  });
  const bigEntry = { domain: ".yandex.ru", name: "k", value: "v".repeat(2000) };
  const bigJson = JSON.stringify(Array.from({ length: 850 }, (_, idx) => ({ ...bigEntry, name: `k${idx}` })), null, 2);
  await page.locator('[data-action="cookies-file"]').setInputFiles({
    name: "cookies_all.json",
    mimeType: "application/json",
    buffer: Buffer.from(bigJson),
  });
  await page.locator('[data-action="cookies-import"]').click();
  await expect.poll(() => count(page, "migration.import_cookies_file")).toBe(2);
  await expect(card.locator(".import-report")).toContainText("Перенесено cookie: 500.");
  expect(chunkErrors).toEqual([]);

  await page.goto("about:blank");
  const privErrors = await open(page, { "page.init": { ...defaults["page.init"], ui: { ...defaults["page.init"].ui, lang: "ru" }, private: true, section: "import" } });
  await expect(page.locator('[data-action="cookies-file"]')).toBeDisabled();
  await expect(page.locator('[data-action="cookies-import"]')).toBeDisabled();
  await expect(card.locator(".notice.warn")).toContainText("В приватном окне cookie не переносятся.");
  expect(privErrors).toEqual([]);
});

test("an app-bound browser report points directly to the file cookie importer", async ({ page }) => {
  const report = clone(defaults["migration.run"]);
  report.browser = "Microsoft Edge";
  report.cookies = { imported: 0, app_bound: 0, unreadable: 0, skipped: 0, truncated: false, error: "migration_cookies_locked", unsupported: false };
  const errors = await open(page, { "migration.run": report });
  await page.locator('[data-action="import-run"]').click();
  const btn = page.locator('[data-action="goto-cookies-file"]');
  await expect(btn).toBeVisible();
  await btn.click();
  await expect(page.locator('[data-action="cookies-file"]')).toBeFocused();
  expect(errors).toEqual([]);
});

test("cookies can be pasted from textarea or clipboard and detailed skip/duplicate breakdown is shown", async ({ page }) => {
  const card = page.locator(".section", { has: page.locator("h2", { hasText: "Cookie (входы на сайты) из файла" }) });
  const json = '[{"domain":".google.com","name":"SID","value":"tok"}]';
  const errors = await open(page, {
    "migration.import_cookies_file": {
      total: 15,
      imported: 6,
      duplicates: 3,
      app_bound: 0,
      unreadable: 0,
      skipped: 6,
      expired: 2,
      partitioned: 3,
      malformed: 1,
      truncated: false,
      error: null,
      unsupported: false,
    },
  });

  const textBox = page.locator('[data-action="cookies-text"]');
  const runText = page.locator('[data-action="cookies-import-text"]');
  await expect(runText).toBeDisabled();
  await textBox.fill(json);
  await expect(runText).toBeEnabled();
  await runText.click();
  await expect.poll(() => count(page, "migration.import_cookies_file")).toBe(1);
  expect(await last(page, "migration.import_cookies_file")).toEqual({ text: json });
  // Pasted cookie text is cleared right after import.
  await expect(textBox).toHaveValue("");

  const report = card.locator(".import-report");
  await expect(report).toContainText("Всего обнаружено записей cookie: 15.");
  await expect(report).toContainText("Перенесено cookie: 6.");
  await expect(report).toContainText("Уже есть в Velocity или дубликаты (повторно не записывались): 3.");
  await expect(report).toContainText("Пропущено cookie: 6");
  await expect(report).toContainText("истёкшие: 2");
  await expect(report).toContainText("изолированные / контейнеры (CHIPS): 3");
  await expect(report).toContainText("некорректный / неподдерживаемый формат: 1");

  // Clipboard paste button imports clipboard text and clears/handles unavailable clipboard cleanly.
  await page.evaluate((payload) => {
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { readText: async () => payload },
    });
  }, json);
  await page.locator('[data-action="cookies-paste"]').click();
  await expect.poll(() => count(page, "migration.import_cookies_file")).toBe(2);

  await page.evaluate(() => {
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { readText: async () => { throw new Error("denied"); } },
    });
  });
  await page.locator('[data-action="cookies-paste"]').click();
  await expect(card.locator(".notice.danger")).toContainText("Не удалось прочитать буфер обмена");
  expect(errors).toEqual([]);
});

test("extension selection uses host-projected positions and counts", async ({ page }) => {
  const choice = { offered: 6, defaults: [1], first: [0, 1, 2, 3, 4, 5], limit: 32 };
  const errors = await open(page, { "migration.extensions": { ...EDGE_EXTENSIONS, choice } });
  const boxes = page.locator(".import-extension input");
  await expect(boxes.nth(0)).not.toBeChecked();
  await expect(boxes.nth(1)).toBeChecked();
  await expect(page.locator(".import-extensions-count")).toHaveText("Выбрано: 1 из 6");
  await page.locator('[data-action="extensions-all"]').click();
  await expect(page.locator(".import-extension input:checked")).toHaveCount(6);
  await expect(boxes.nth(6)).toBeDisabled();
  expect(errors).toEqual([]);
});
