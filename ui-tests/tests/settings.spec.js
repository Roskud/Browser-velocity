// velocity://settings: search, section addresses, fields that keep what was
// typed, names, layout and the download folder. Mostly in Russian, the
// interface's first language.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults, extensionList } = require("../mock-host");

const clone = (value) => JSON.parse(JSON.stringify(value));

/**
 * Opens the settings with the mock host. `delays` holds the answer to a
 * command back for so many milliseconds (a busy window thread); a delay of
 * -1 never answers.
 */
async function open(page, overrides = {}, { lang = "ru", section = "", delays = {} } = {}) {
  const errors = collectErrors(page);
  const init = { ...defaults["page.init"], section };
  await installMockHost(page, { "page.init": init, "settings.set": { restart_required: false }, ...overrides });
  if (Object.keys(delays).length) {
    await page.addInitScript((delays) => {
      const original = window.ipc.postMessage.bind(window.ipc);
      window.ipc.postMessage = (text) => {
        const wait = delays[JSON.parse(text).cmd] || 0;
        if (wait < 0) {
          const message = JSON.parse(text);
          window.__mock.token = message.t;
          window.__mock.calls.push({ cmd: message.cmd, args: message.args });
        } else if (wait) setTimeout(() => original(text), wait);
        else original(text);
      };
    }, delays);
  }
  await page.goto(`/pages/settings.html?theme=dark&lang=${lang}`);
  await expect.poll(() => page.evaluate(() => window.__mock.count("settings.get"))).toBeGreaterThan(0);
  await expect(page.locator(".page-header h1")).not.toBeEmpty();
  return errors;
}

const last = (page, cmd) => page.evaluate((cmd) => window.__mock.last(cmd), cmd);
const count = (page, cmd) => page.evaluate((cmd) => window.__mock.count(cmd), cmd);
// The sections in the list on the left, by the words each one shows.
const NAV = {
  general: "Основные",
  appearance: "Внешний вид",
  tabs: "Вкладки и память",
  downloads: "Загрузки",
  privacy: "Конфиденциальность",
  extensions: "Расширения",
  import: "Перенос данных",
  advanced: "Дополнительно",
  about: "Velocity",
};
const nav = (page, id) => page.locator(".nav-item", { hasText: NAV[id] });
/** The rows a search shows, by their names. */
const found = (page) => page.locator(".content .row").evaluateAll((rows) => rows.map((row) => (row.querySelector(".label, .about-name") || row).textContent.trim()));

test.describe("search", () => {
  test("switching sections discards input before the search debounce", async ({ page }) => {
    const errors = await open(page);
    const search = page.locator('[data-action="search"]');
    // Keep input and section activation in one task, before the timer.
    await nav(page, "downloads").evaluate((button) => {
      const field = document.querySelector('[data-action="search"]');
      field.value = "тема";
      field.dispatchEvent(new Event("input", { bubbles: true }));
      button.focus();
      button.click();
    });
    await expect(search).toHaveValue("");
    await expect(page.locator(".page-header h1")).toHaveText("Загрузки");
    await expect(nav(page, "downloads")).toBeFocused();
    expect(errors).toEqual([]);
  });

  test("finds the words people type, in any form, and the sections by their names", async ({ page }) => {
    const errors = await open(page);
    const search = page.locator('[data-action="search"]');
    const origins = page.locator(".search-origin");
    // (query, a row it must find)
    const queries = [
      ["конфиденциальность", "Защита от отслеживания"],
      ["внешний вид", "Акцентный цвет"],
      ["основные", "При запуске Velocity"],
      ["дополнительно", "Инструменты разработчика"],
      ["о velocity", "Сообщать о новых версиях"],
      ["пароль", "Предлагать сохранить пароль после входа"],
      ["реклама", "Блокировать рекламу"],
      ["загрузка", "Папка для загрузок"],
      ["новая вкладка", "Открывать новые вкладки рядом с текущей"],
      ["темная тема", "Тема"],
    ];
    for (const [query, row] of queries) {
      await search.fill(query);
      await expect(page.locator(".page-header h1")).toHaveText("Результаты поиска");
      await expect.poll(() => found(page), query).toContain(row);
    }
    // A section asked for by its name comes first, and its name is marked.
    await search.fill("о velocity");
    await expect(origins.first()).toHaveText("О браузере Velocity");
    await search.fill("внешний вид");
    await expect(origins.first().locator("mark.found")).toHaveText(["Внешний", "вид"]);
    // Every word must match: a row with only one of them is not found.
    await search.fill("новая вкладка");
    await expect.poll(() => found(page)).not.toContain("Приостанавливать неактивные вкладки через");
    expect(errors).toEqual([]);
  });

  test("matches at the start of words, not inside them nor in folded-away choices", async ({ page }) => {
    const errors = await open(page);
    const search = page.locator('[data-action="search"]');
    // "тема" is inside "система": the engine and the system are not themes.
    await search.fill("тема");
    await expect.poll(() => found(page)).toEqual(["Тема"]);
    // "Только через прокси" is a choice of the WebRTC list nobody sees
    // until the list is opened: it does not make the row a result.
    await search.fill("прокси");
    await expect.poll(() => found(page)).toContain("Менеджер прокси");
    expect(await found(page)).not.toContain("WebRTC");
    // The value of a fact is marked too.
    await expect(page.locator(".fact-value", { hasText: "Через прокси Velocity" }).locator("mark.found")).toHaveText("прокси");
    expect(errors).toEqual([]);
  });

  test("cookies and sign-ins lead to the import of another browser's data", async ({ page }) => {
    const errors = await open(page);
    const search = page.locator('[data-action="search"]');
    for (const query of ["cookie", "куки", "входы"]) {
      await search.fill(query);
      await expect(page.locator(".link-row", { hasText: "Перенос данных" }), query).toBeVisible();
    }
    await expect(page.locator(".link-row", { hasText: "Перенос данных" })).toContainText("Закладки, история и входы на сайты");
    // The way there is reached and opened from the keyboard, like the others.
    const result = page.locator(".link-row", { hasText: "Перенос данных" });
    await expect(result).toHaveAttribute("tabindex", "0");
    await expect(result).toHaveAttribute("role", "link");
    await result.focus();
    await page.keyboard.press("Enter");
    await expect(page.locator(".page-header h1")).toHaveText("Перенос данных");
    expect(errors).toEqual([]);
  });

  test("text without words finds nothing and says so", async ({ page }) => {
    await open(page);
    await page.locator('[data-action="search"]').fill("%%%");
    await expect(page.locator(".empty-state")).toContainText("Ничего не найдено по запросу «%%%»");
  });
});

test("a failed check for updates is shown as failed, with the reason in words", async ({ page }) => {
  const failed = { current: "0.1.10", latest: null, newer: false, notes: "", url: "", installable: false, error: "update_network" };
  // At start-up the automatic check had failed already.
  const errors = await open(page, { "update.state": failed, "update.check": failed }, { section: "about" });
  const status = page.locator(".about-status");
  await expect(status).toHaveText("Не удалось проверить обновления");
  await expect(page.locator(".about-hero")).toContainText("Не удалось связаться с GitHub. Проверьте подключение к интернету.");
  // Checking again on demand, with the same answer.
  await page.locator('[data-action="check-update"]').click();
  expect(await count(page, "update.check")).toBe(1);
  await expect(status).toHaveText("Не удалось проверить обновления");
  await expect(page.locator(".about-hero")).not.toContainText("update_network");
  expect(errors).toEqual([]);
});

test.describe("section addresses", () => {
  test("each section has an address of its own; the first one has none", async ({ page }) => {
    const errors = await open(page);
    const before = await page.evaluate(() => history.length);
    await nav(page, "privacy").click();
    await expect.poll(() => page.evaluate(() => location.hash)).toBe("#privacy");
    await nav(page, "about").click();
    await expect.poll(() => page.evaluate(() => location.hash)).toBe("#about");
    await nav(page, "general").click();
    await expect.poll(() => page.evaluate(() => location.href)).toMatch(/settings\.html\?theme=dark&lang=ru$/);
    // The address is replaced, not added to: Back still leaves the settings.
    expect(await page.evaluate(() => history.length)).toBe(before);
    expect(errors).toEqual([]);
  });

  test("the browser opens a section by its address in the page already shown", async ({ page }) => {
    const errors = await open(page, {}, { section: "privacy" });
    await expect(page.locator(".page-header h1")).toHaveText("Конфиденциальность");
    // The menu's "About Velocity" changes what follows "#"; the document stays.
    await page.evaluate(() => {
      window.__sameDocument = true;
      location.hash = "#about";
    });
    await expect(page.locator(".page-header h1")).toHaveText("О браузере Velocity");
    await expect(nav(page, "about")).toHaveClass(/active/);
    expect(await page.evaluate(() => window.__sameDocument)).toBe(true);
    // A search in progress gives way to the section asked for.
    await page.locator('[data-action="search"]').fill("тема");
    await expect(page.locator(".page-header h1")).toHaveText("Результаты поиска");
    await page.evaluate(() => {
      location.hash = "#downloads";
    });
    await expect(page.locator(".page-header h1")).toHaveText("Загрузки");
    await expect(page.locator('[data-action="search"]')).toHaveValue("");
    expect(errors).toEqual([]);
  });

  // The entry of the tab's history is what the page writes. The navigation
  // policy lets a step through the history return only to a document the
  // browser itself opened in the tab; what follows "#" may differ
  // (src/security/attribution.rs). So the page changes nothing else.
  test("the page writes nothing but its section after #, and Back comes back to it", async ({ page }) => {
    const errors = await open(page);
    // The address the browser opened.
    const opened = await page.evaluate(() => location.href);
    const entries = await page.evaluate(() => history.length);
    const written = [];
    for (const id of ["privacy", "downloads", "about", "general", "tabs"]) {
      await nav(page, id).click();
      await expect(page.locator(".page-header h1")).toHaveText(id === "about" ? "О браузере Velocity" : NAV[id]);
      written.push(await page.evaluate(() => location.href));
    }
    expect(written).toEqual([`${opened}#privacy`, `${opened}#downloads`, `${opened}#about`, opened, `${opened}#tabs`]);
    expect(await page.evaluate(() => history.length)).toBe(entries);

    // A row of the section opens another page in the tab; Back returns to
    // the section, Forward to that page again. (The host tells a page that
    // is loaded the section from the tab's address, velocity://settings/
    // privacy for this one: page.init answers as it would.)
    await page.addInitScript(() => {
      const section = location.hash.slice(1);
      if (window.__mock) window.__mock.fixtures["page.init"] = { ...window.__mock.fixtures["page.init"], section };
    });
    await nav(page, "privacy").click();
    await page.goto("/pages/proxy.html?theme=dark&lang=ru");
    await page.goBack();
    expect(page.url()).toBe(`${opened}#privacy`);
    await expect(page.locator(".page-header h1")).toHaveText("Конфиденциальность");
    await expect(nav(page, "privacy")).toHaveClass(/active/);
    await page.goForward();
    expect(page.url()).toMatch(/\/pages\/proxy\.html/);
    await page.goBack();
    expect(page.url()).toBe(`${opened}#privacy`);
    expect(errors).toEqual([]);
  });
});

test.describe("fields keep what was typed", () => {
  test("a custom search address stays editable from a search result", async ({ page }) => {
    const errors = await open(page);
    await page.locator('[data-action="search"]').fill("адресной строки");
    await expect(page.locator(".page-header h1")).toHaveText("Результаты поиска");
    const engine = page.locator(".row", { hasText: "Поисковая система" }).locator("select");
    await engine.selectOption("custom");
    const field = page.locator('[data-field="custom-search"]');
    await expect(field).toBeVisible();
    await expect(field).toBeFocused();
    expect(await count(page, "settings.set")).toBe(0);
    await field.fill("www.example.com/search?q=%s");
    await field.press("Enter");
    await expect.poll(() => count(page, "settings.set")).toBe(2);
    const calls = await page.evaluate(() => window.__mock.calls.filter(c => c.cmd === "settings.set").map(c => c.args));
    expect(calls).toEqual([
      { key: "custom_search_url", value: "https://www.example.com/search?q=%s" },
      { key: "search_engine", value: "custom" },
    ]);
    expect(errors).toEqual([]);
  });

  test("a custom search address that fails the check stays in the field, marked", async ({ page }) => {
    const errors = await open(page);
    await page.locator(".row", { hasText: "Поисковая система" }).locator("select").selectOption("custom");
    const field = page.locator('[data-field="custom-search"]');
    await field.fill("www.example.com/search?q=");
    await page.locator('[data-action="save-custom-search"]').click();
    await expect(field).toHaveValue("www.example.com/search?q=");
    await expect(field).toHaveAttribute("aria-invalid", "true");
    await expect(field).toHaveClass(/invalid/);
    const error = page.locator(".field-error");
    await expect(error).toHaveText("Добавьте %s в то место адреса, куда подставляется запрос.");
    await expect(field).toHaveAttribute("aria-describedby", new RegExp(await error.getAttribute("id")));
    expect(await count(page, "settings.set")).toBe(0);
    // Corrected without the scheme, as in the address bar: https:// is added.
    await field.fill("www.example.com/search?q=%s");
    await field.press("Enter");
    await expect.poll(() => count(page, "settings.set")).toBe(2);
    const calls = await page.evaluate(() => window.__mock.calls.filter((c) => c.cmd === "settings.set").map((c) => c.args));
    expect(calls[0]).toEqual({ key: "custom_search_url", value: "https://www.example.com/search?q=%s" });
    expect(errors).toEqual([]);
  });

  test("text being typed survives a change the host announces meanwhile", async ({ page }) => {
    const errors = await open(page);
    const field = page.locator('[data-field="homepage"]');
    await field.fill("https://half.example/pa");
    await page.evaluate(() => window.__mock.emit("settings.changed", {}));
    await expect.poll(() => count(page, "settings.get")).toBeGreaterThan(1);
    await expect(field).toHaveValue("https://half.example/pa");
    await expect(field).toBeFocused();
    expect(await count(page, "settings.set")).toBe(0);
    expect(errors).toEqual([]);
  });

  test("text a redraw carried into the field is saved when the field is left", async ({ page }) => {
    const errors = await open(page);
    const field = page.locator('[data-field="homepage"]');
    await field.fill("https://half.example/page");
    // A change made elsewhere (the theme, another window) draws the page
    // anew: the field typed in is replaced by a new one.
    await field.evaluate((node) => (node.__typedIn = true));
    await page.evaluate(() => window.__mock.emit("settings.changed", {}));
    await expect.poll(() => field.evaluate((node) => !node.__typedIn)).toBe(true);
    await expect(field).toBeFocused();
    await expect(field).toHaveValue("https://half.example/page");
    await page.keyboard.press("Tab");
    await expect.poll(() => last(page, "settings.set")).toEqual({ key: "homepage", value: "https://half.example/page" });
    expect(await count(page, "settings.set")).toBe(1);
    // Left again unchanged: nothing more is asked.
    await field.focus();
    await page.keyboard.press("Tab");
    await page.waitForTimeout(100);
    expect(await count(page, "settings.set")).toBe(1);
    expect(errors).toEqual([]);
  });

  test("minutes typed while the host still answers for the field before are saved too", async ({ page }) => {
    const errors = await open(page, {}, { section: "tabs", delays: { "settings.set": 150, "settings.get": 150 } });
    const sleep = page.locator('[data-field="tab_sleep_minutes"]');
    const discard = page.locator('[data-field="tab_discard_minutes"]');
    await sleep.fill("30");
    await page.keyboard.press("Tab");
    await expect(discard).toBeFocused();
    await page.keyboard.press("Control+A");
    await page.keyboard.type("90");
    // The first field's answer draws the page anew after the second is
    // typed in: that field is replaced by a new one.
    await discard.evaluate((node) => (node.__typedIn = true));
    await expect.poll(() => discard.evaluate((node) => !node.__typedIn)).toBe(true);
    await expect(discard).toBeFocused();
    await expect(discard).toHaveValue("90");
    await page.keyboard.press("Tab");
    await expect
      .poll(() => page.evaluate(() => window.__mock.calls.filter((call) => call.cmd === "settings.set").map((call) => call.args)))
      .toEqual([
        { key: "tab_sleep_minutes", value: 30 },
        { key: "tab_discard_minutes", value: 90 },
      ]);
    expect(errors).toEqual([]);
  });

  test("a home page typed without https:// is saved with it", async ({ page }) => {
    const errors = await open(page);
    const field = page.locator('[data-field="homepage"]');
    await field.fill("ya.ru");
    await field.press("Enter");
    await expect.poll(() => last(page, "settings.set")).toEqual({ key: "homepage", value: "https://ya.ru" });
    expect(errors).toEqual([]);
  });

  test("a home page the host refuses stays in the field with the reason under it", async ({ page }) => {
    const errors = await open(page, {
      "settings.set": { __error: { code: "setting_invalid", message: "invalid value for 'homepage': homepage must be an http(s) or velocity:// URL" } },
    });
    const field = page.locator('[data-field="homepage"]');
    await field.fill("ftp://ya.ru");
    await field.press("Enter");
    await expect(page.locator(".row", { hasText: "Домашняя страница" }).locator(".field-error")).toHaveText(
      "Адрес домашней страницы должен начинаться с https:// или velocity://."
    );
    await expect(field).toHaveValue("ftp://ya.ru");
    await expect(field).toHaveAttribute("aria-invalid", "true");
    // The cursor stays in the field to correct it, and nothing pops up.
    await expect(field).toBeFocused();
    await expect(page.locator(".page-toast")).toHaveCount(0);
    // A change announced by the host in the meantime keeps it too.
    await page.evaluate(() => window.__mock.emit("settings.changed", {}));
    await expect.poll(() => count(page, "settings.get")).toBeGreaterThan(1);
    await expect(field).toHaveValue("ftp://ya.ru");
    expect(errors.filter((error) => !/settings\.set/.test(error))).toEqual([]);
  });
});

test("Install keeps the keyboard focus while the update installs; another Enter opens nothing", async ({ page }) => {
  const newer = {
    current: "0.1.10", latest: "0.1.11", newer: true, notes: "", installable: true, error: null,
    url: "https://github.com/Roskud/Browser-velocity/releases/tag/v0.1.11",
  };
  // The installer is being fetched: no answer yet.
  const errors = await open(page, { "update.state": newer }, { section: "about", delays: { "update.install": -1 } });
  const install = page.locator('[data-action="install-update"]');
  await install.focus();
  await page.keyboard.press("Enter");
  await expect(page.locator(".about-status")).toHaveText("Загрузка обновления…");
  await expect(install).toHaveAttribute("aria-disabled", "true");
  await expect(install).toBeFocused();
  await page.keyboard.press("Enter");
  await page.waitForTimeout(150);
  expect(await count(page, "tabs.open")).toBe(0);
  expect(await count(page, "update.install")).toBe(1);
  expect(errors).toEqual([]);
});

test("About shows a pending restart like every other section", async ({ page }) => {
  const pending = clone(defaults["settings.get"]);
  pending.restart_pending = true;
  const errors = await open(page, { "settings.get": pending, "app.info": { ...defaults["app.info"], restart_pending: false } }, { section: "about" });
  await expect(page.locator(".notice.warn")).toContainText("после перезапуска");
  await page.locator(".notice.warn").getByRole("button", { name: "Перезапустить" }).click();
  expect(await count(page, "app.restart")).toBe(1);
  expect(errors).toEqual([]);
});

test("minutes are typed into a narrow field", async ({ page }) => {
  await open(page, {}, { section: "tabs" });
  for (const field of await page.locator(".input.number").all()) {
    expect((await field.boundingBox()).width).toBe(92);
  }
});

test.describe("modes of memory", () => {
  test("a memory mode sets the timers and the prepared tab together", async ({ page }) => {
    // The fixture's values are of no mode: none is chosen, and the row says so.
    const errors = await open(page, {}, { section: "tabs" });
    const modes = page.getByRole("radiogroup", { name: "Режим", exact: true });
    await expect(modes.getByRole("radio")).toHaveText(["Экономия памяти", "Баланс", "Скорость"]);
    await expect(modes.getByRole("radio", { checked: true })).toHaveCount(0);
    await expect(page.locator(".row", { has: modes })).toContainText("Свои значения");
    await modes.getByRole("radio", { name: "Экономия памяти" }).click();
    await expect
      .poll(() => page.evaluate(() => window.__mock.calls.filter((call) => call.cmd === "settings.set_many").map((call) => call.args)))
      .toEqual([
        {
          values: {
            tab_sleep_minutes: 5,
            tab_discard_minutes: 30,
            preload_new_tab: false,
          },
        },
      ]);
    expect(errors).toEqual([]);
  });

  test("the mode the values match is shown, and only what differs is saved", async ({ page }) => {
    const settings = clone(defaults["settings.get"]);
    Object.assign(settings.values, { tab_sleep_minutes: 10, tab_discard_minutes: 120, preload_new_tab: true });
    const errors = await open(page, { "settings.get": settings }, { section: "tabs" });
    const modes = page.getByRole("radiogroup", { name: "Режим", exact: true });
    await expect(modes.getByRole("radio", { checked: true })).toHaveText("Баланс");
    await expect(page.locator(".row", { has: modes })).toContainText("выгружаются через 2 часа");
    await modes.getByRole("radio", { name: "Скорость" }).click();
    await expect
      .poll(() => page.evaluate(() => window.__mock.calls.filter((call) => call.cmd === "settings.set_many").map((call) => call.args)))
      .toEqual([
        {
          values: {
            tab_sleep_minutes: 30,
            tab_discard_minutes: 480,
          },
        },
      ]);
    expect(errors).toEqual([]);
  });

  test("a value the host refuses stops the rest of a mode", async ({ page }) => {
    const errors = await open(
      page,
      { "settings.set_many": { __error: { code: "setting_invalid", message: "tab timeout is out of range" } } },
      { section: "tabs" }
    );
    await page.getByRole("radiogroup", { name: "Режим", exact: true }).getByRole("radio", { name: "Скорость" }).click();
    await expect.poll(() => count(page, "settings.set_many")).toBe(1);
    await page.waitForTimeout(150);
    expect(await count(page, "settings.set_many")).toBe(1);
    await expect(page.locator(".page-toast")).toBeVisible();
    expect(errors.filter((error) => !/out of range/.test(error))).toEqual([]);
  });
});

test.describe("accent colours", () => {
  test("are named in words and say which one is chosen", async ({ page }) => {
    const errors = await open(page, {}, { section: "appearance" });
    const swatches = page.locator(".swatch");
    await expect(swatches).toHaveCount(7);
    for (const [accent, name] of [["violet", "Фиолетовый"], ["blue", "Синий"], ["cyan", "Бирюзовый"], ["emerald", "Изумрудный"], ["amber", "Янтарный"], ["rose", "Розовый"], ["arctic", "Арктический"]]) {
      const swatch = page.locator(`.swatch[data-accent="${accent}"]`);
      await expect(swatch).toHaveAttribute("title", name);
      await expect(page.getByRole("button", { name, exact: true })).toHaveAttribute("aria-pressed", accent === "violet" ? "true" : "false");
    }
    expect(errors).toEqual([]);
  });

  test("show where the keyboard is", async ({ page }) => {
    await open(page, {}, { section: "appearance" });
    await page.locator('.swatch[data-accent="violet"]').focus();
    await page.keyboard.press("Tab");
    const blue = page.locator('.swatch[data-accent="blue"]');
    await expect(blue).toBeFocused();
    await expect.poll(() => blue.evaluate((node) => getComputedStyle(node).outlineColor)).not.toBe("rgba(0, 0, 0, 0)");
    expect(await blue.evaluate((node) => getComputedStyle(node).outlineStyle)).toBe("solid");
  });
});

test.describe("names for assistive technology and the keyboard", () => {
  test("switches, lists and fields are named by their rows", async ({ page }) => {
    const errors = await open(page);
    await expect(page.getByRole("combobox", { name: "При запуске Velocity" })).toBeVisible();
    await expect(page.getByRole("textbox", { name: "Домашняя страница" })).toBeVisible();
    await expect(page.getByRole("switch", { name: "Предлагать перевод страниц" })).toBeChecked();
    await nav(page, "appearance").click();
    await expect(page.getByRole("switch", { name: "Показывать кнопку «Домой»" })).not.toBeChecked();
    await expect(page.getByRole("radiogroup", { name: "Тема" })).toBeVisible();
    await expect(page.getByRole("radio", { name: "Тёмная" })).toBeChecked();
    expect(errors).toEqual([]);
  });

  test("the theme is chosen with the arrow keys, and the focus stays on it", async ({ page }) => {
    const errors = await open(page, {}, { section: "appearance" });
    const dark = page.getByRole("radio", { name: "Тёмная" });
    await dark.focus();
    await page.keyboard.press("ArrowRight");
    await expect.poll(() => last(page, "settings.set")).toEqual({ key: "theme", value: "light" });
    // (The fixture answers with the old value again; the focus is on the
    // chosen button of the redrawn row, whichever it is.)
    await expect.poll(() => page.evaluate(() => document.activeElement.getAttribute("role"))).toBe("radio");
    expect(errors).toEqual([]);
  });

  test("a switch keeps the focus when the page is drawn again", async ({ page }) => {
    await open(page, {}, { section: "tabs" });
    const toggle = page.getByRole("switch", { name: "Аппаратное ускорение" });
    await toggle.focus();
    await page.keyboard.press("Space");
    await expect.poll(() => last(page, "settings.set")).toEqual({ key: "hardware_acceleration", value: false });
    await expect.poll(() => count(page, "settings.get")).toBeGreaterThan(1);
    await expect(page.getByRole("switch", { name: "Аппаратное ускорение" })).toBeFocused();
  });
});

test.describe("moving between sections fades the pane in", () => {
  // These count the animations themselves.
  test.use({ reducedMotion: "no-preference" });
  /**
   * Starts counting the "fade-in" animations of the pane from here on. The
   * page's own first fade is still running when open() returns, so the wait
   * for it to end comes first: otherwise it would be counted as a move.
   */
  async function watchFades(page) {
    await page.waitForFunction(() => document.querySelector(".settings-pane").getAnimations().length === 0);
    await page.evaluate(() => {
      window.__fades = 0;
      document.querySelector(".settings-pane").addEventListener("animationstart", (event) => {
        if (event.animationName === "fade-in") window.__fades++;
      });
    });
  }
  const fades = (page) => page.evaluate(() => window.__fades);

  test("a sidebar click fades the pane in, once", async ({ page }) => {
    const errors = await open(page);
    await watchFades(page);
    await nav(page, "appearance").click();
    await expect(page.getByRole("radiogroup", { name: "Тема" })).toBeVisible();
    await expect.poll(() => fades(page)).toBe(1);
    expect(errors).toEqual([]);
  });

  test("a field changed in the open section does not fade the whole pane again", async ({ page }) => {
    const errors = await open(page, {}, { section: "tabs" });
    await watchFades(page);
    const toggle = page.getByRole("switch", { name: "Аппаратное ускорение" });
    await page.evaluate(() => {
      window.__drawn = document.querySelector(".settings-pane").firstElementChild;
    });
    await toggle.focus();
    await page.keyboard.press("Space");
    await expect.poll(() => count(page, "settings.get")).toBeGreaterThan(1);
    // mount() replaces the pane's children, so the old one being detached
    // means the redraw has happened - only then is "no fade" a real answer.
    await page.waitForFunction(() => !window.__drawn.isConnected);
    // The section itself never changed, so the pane was redrawn without
    // fading in again - unlike an actual move to another section. A fade
    // that started would still be running this soon after the redraw.
    const running = await page.evaluate(() =>
      document.querySelector(".settings-pane").getAnimations().filter((a) => a.animationName === "fade-in").length,
    );
    expect(running).toBe(0);
    expect(await fades(page)).toBe(0);
    expect(errors).toEqual([]);
  });

  test("entering and leaving search each fades the pane in", async ({ page }) => {
    const errors = await open(page);
    await watchFades(page);
    const search = page.locator('[data-action="search"]');
    await search.fill("тема");
    await expect.poll(() => fades(page)).toBe(1);
    await page.waitForFunction(() => document.querySelector(".settings-pane").getAnimations().length === 0);
    await search.fill("");
    await expect.poll(() => fades(page)).toBe(2);
    expect(errors).toEqual([]);
  });
});

test.describe("narrow window", () => {
  test.use({ viewport: { width: 720, height: 700 } });

  test("the icons of the list on the left are named, and About has its own icon", async ({ page }) => {
    const errors = await open(page);
    const about = nav(page, "about");
    await expect(about).toHaveAttribute("title", "О браузере Velocity");
    await expect(page.getByRole("button", { name: "Перенос данных" })).toBeVisible();
    // The title is the browser's logo; About has an icon of its own.
    const logo = page.locator(".sidebar-title .brand-logo");
    await expect(logo).toHaveAttribute("src", "/img/logo.png");
    expect(await logo.evaluate((img) => img.complete && img.naturalWidth > 0)).toBe(true);
    await expect(about.locator("svg path").first()).toHaveAttribute("d", /.+/);
    // The search box is under the title of the page, the title where the other pages have it.
    const search = await page.locator('[data-action="search"]').boundingBox();
    const title = await page.locator(".page-header h1").boundingBox();
    expect(search.y).toBeGreaterThan(title.y + title.height);
    expect(title.y).toBe(20);
    expect(errors).toEqual([]);
  });

  test("in a wide window the names are shown and need no tooltip", async ({ page }) => {
    await page.setViewportSize({ width: 1366, height: 768 });
    await open(page);
    await expect(nav(page, "about")).not.toHaveAttribute("title", /.*/);
    await expect(nav(page, "about")).toHaveAttribute("aria-label", "О браузере Velocity");
  });
});

test("the system is named with its build in the words of the page", async ({ page }) => {
  await open(page, {}, { section: "about" });
  await expect(page.locator(".row", { hasText: "Операционная система" }).locator(".fact-value")).toHaveText("Windows 11 (сборка 26100)");
});

test.describe("one name per thing", () => {
  test("About, privacy, the theme and Yandex", async ({ page }) => {
    const engines = clone(defaults["settings.get"]);
    engines.search_engines.push({ id: "yandex", name: "Yandex" });
    const errors = await open(page, { "settings.get": engines });
    // The menu says "О браузере Velocity"; so does the section it opens.
    await expect(nav(page, "about")).toHaveText("О браузере Velocity");
    await expect(page.locator(".row", { hasText: "Поисковая система" }).locator("option[value=yandex]")).toHaveText("Яндекс");
    await nav(page, "privacy").click();
    await expect(page.locator(".link-row", { hasText: "Cookie, разрешения сайтов" }).locator(".label")).toHaveText("Конфиденциальность");
    await nav(page, "appearance").click();
    await expect(page.locator(".row").first().locator(".label")).toHaveText("Тема");
    expect(errors).toEqual([]);
  });

  test("no heading repeats the title above it", async ({ page }) => {
    const errors = await open(page);
    for (const id of ["general", "appearance", "tabs", "downloads", "privacy", "extensions", "advanced", "about"]) {
      await nav(page, id).click();
      const title = (await page.locator(".page-header h1").textContent()).toLowerCase();
      const headings = await page.locator(".section > h2").allTextContents();
      expect(headings.map((text) => text.toLowerCase()), id).not.toContain(title);
    }
    expect(errors).toEqual([]);
  });
});

test.describe("layout like the other pages", () => {
  test("the search box heads the list of sections, the size of the other pages' boxes", async ({ page }) => {
    await page.setViewportSize({ width: 1366, height: 768 });
    const errors = await open(page);
    const box = page.locator('[data-action="search"]');
    await expect(page.locator(".sidebar").locator('[data-action="search"]')).toHaveCount(1);
    const metrics = await box.evaluate((node) => ({ height: node.getBoundingClientRect().height, radius: getComputedStyle(node).borderRadius }));
    expect(metrics).toEqual({ height: 32, radius: "8px" });
    // Above the first section, under the title of the list.
    const search = await box.boundingBox();
    const first = await nav(page, "general").boundingBox();
    expect(search.y + search.height).toBeLessThanOrEqual(first.y);
    // The title is where the history, downloads and bookmarks pages have it,
    // and nothing sticks over the sections when they scroll.
    expect((await page.locator(".page-header h1").boundingBox()).y).toBe(28);
    const sticky = await page.locator(".main *").evaluateAll((nodes) => nodes.filter((node) => getComputedStyle(node).position === "sticky").length);
    expect(sticky).toBe(0);
    expect(errors).toEqual([]);
  });
});

test.describe("ways to other pages, and the toolbar's switches together", () => {
  test("the proxy manager and the profiles are reached from the settings", async ({ page }) => {
    const errors = await open(page);
    const profiles = page.locator(".link-row", { hasText: "Профили" });
    await expect(profiles).toContainText("Открыт профиль «Personal»");
    await profiles.click();
    expect(await last(page, "tabs.open")).toEqual({ url: "velocity://profiles", disposition: "current" });
    await nav(page, "privacy").click();
    await expect(page.locator(".section", { has: page.locator("h2", { hasText: "Сеть" }) })).toContainText("Менеджер прокси");
    await page.locator(".link-row", { hasText: "Менеджер прокси" }).click();
    expect(await last(page, "tabs.open")).toEqual({ url: "velocity://proxy", disposition: "current" });
    expect(errors).toEqual([]);
  });

  test("the first profile, never named, is named as everywhere else", async ({ page }) => {
    // The host keeps the first profile's name empty until the user gives it one.
    const unnamed = { "page.init": { ...defaults["page.init"], profile: { id: "default", name: "", color: "#7c5cff" } } };
    for (const [lang, words] of [
      ["ru", "Открыт профиль «Профиль 1». "],
      ["en", 'Profile "Profile 1" is open. '],
    ]) {
      const errors = await open(page, unnamed, { lang });
      await expect(page.locator(".link-row").first().locator(".desc")).toContainText(words);
      expect(errors).toEqual([]);
    }
  });

  test("the Home button is switched next to the bookmarks bar", async ({ page }) => {
    const errors = await open(page);
    await expect(page.locator(".row", { hasText: "Показывать кнопку «Домой»" })).toHaveCount(0);
    await nav(page, "appearance").click();
    const group = page.locator(".section", { has: page.locator("h2", { hasText: "Панель инструментов" }) });
    await expect(group.locator(".row .label")).toHaveText(["Показывать кнопку «Домой»", "Показывать панель закладок"]);
    await group.locator(".row", { hasText: "Домой" }).locator(".switch").click();
    expect(await last(page, "settings.set")).toEqual({ key: "show_home_button", value: true });
    expect(errors).toEqual([]);
  });
});

test.describe("download folder", () => {
  test("is chosen in the system's folder picker", async ({ page }) => {
    const errors = await open(page, { "settings.choose_download_dir": { path: "D:\\Загрузки" } }, { section: "downloads" });
    const change = page.locator('[data-action="choose-folder"]');
    await expect(change).toHaveText("Изменить…");
    await change.click();
    // Nothing but the request: the folder comes from the picker, not the page.
    expect(await count(page, "settings.choose_download_dir")).toBe(1);
    expect(await last(page, "settings.choose_download_dir")).toEqual({});
    // The host saved it; the page reads the settings again.
    await expect.poll(() => count(page, "settings.get")).toBeGreaterThan(1);
    expect(errors).toEqual([]);
  });

  test("a folder that is not a full path is refused under the field", async ({ page }) => {
    const errors = await open(page, {
      "settings.set": { __error: { code: "setting_invalid", message: "invalid value for 'download_dir': the download folder must be a full path" } },
    }, { section: "downloads" });
    const field = page.locator('[data-field="download_dir"]');
    await field.fill("Загрузки");
    await field.press("Enter");
    await expect(page.locator(".row", { hasText: "Папка для загрузок" }).locator(".field-error")).toHaveText(
      "Укажите полный путь к папке, начиная с буквы диска, например D:\\Загрузки."
    );
    await expect(field).toHaveValue("Загрузки");
    await expect(field).toHaveAttribute("aria-invalid", "true");
    expect(errors.filter((error) => !/settings\.set/.test(error))).toEqual([]);
  });

  test("Change… keeps the keyboard focus while the picker opens; another Enter opens nothing else", async ({ page }) => {
    // The picker is still being prepared: the host has not answered yet.
    const errors = await open(page, {}, { section: "downloads", delays: { "settings.choose_download_dir": -1 } });
    const change = page.locator('[data-action="choose-folder"]');
    await change.focus();
    await page.keyboard.press("Enter");
    await expect(change).toHaveAttribute("aria-disabled", "true");
    await expect(change).toBeFocused();
    await page.keyboard.press("Enter");
    await page.keyboard.press("Space");
    await page.waitForTimeout(150);
    expect(await count(page, "downloads.open_dir")).toBe(0);
    expect(await count(page, "settings.choose_download_dir")).toBe(1);
    expect(errors).toEqual([]);
  });

  test("a picker open in another window is named as the reason", async ({ page }) => {
    const errors = await open(page, {
      "settings.choose_download_dir": { __error: { code: "folder_picker_open", message: "a folder picker is already open" } },
    }, { section: "downloads" });
    await page.locator('[data-action="choose-folder"]').click();
    await expect(page.locator(".page-toast")).toHaveText("Окно выбора папки уже открыто в другом окне Velocity. Сначала закройте его.");
    // The button can be pressed again once that one is closed.
    await expect(page.locator('[data-action="choose-folder"]')).not.toHaveAttribute("aria-disabled", "true");
    expect(errors).toEqual([]);
  });

  test("a network folder chosen in the picker is refused in words of its own", async ({ page }) => {
    const errors = await open(page, {
      "settings.choose_download_dir": { __error: { code: "network_folder", message: "downloads are saved to a drive of this computer" } },
    }, { section: "downloads" });
    await page.locator('[data-action="choose-folder"]').click();
    await expect(page.locator(".page-toast")).toHaveText("Сетевая папка для загрузок не подходит. Выберите папку на диске этого компьютера.");
    expect(errors).toEqual([]);
  });

  test("without a folder picker (the development shell) the field is all there is", async ({ page }) => {
    await open(page, { "page.init": { ...defaults["page.init"], section: "downloads", platform: "other" } });
    await expect(page.locator('[data-field="download_dir"]')).toBeVisible();
    await expect(page.locator('[data-action="choose-folder"]')).toHaveCount(0);
  });
});

test("the greyed-out Install button of VOT says why", async ({ page }) => {
  const errors = await open(page, { "extensions.list": { ...clone(extensionList), held: true, extensions: [] } }, { section: "extensions" });
  const vot = page.locator(".row", { hasText: "VOT" });
  await expect(vot.locator('[data-action="install-vot"]')).toBeDisabled();
  await expect(vot).toContainText("Расширения выключены, пока обязательный прокси ждёт перезапуска браузера.");
  expect(errors).toEqual([]);
});

test("a setting changing elsewhere while the Extensions list is still loading does not send a second extensions.list call", async ({ page }) => {
  // extensions.list's own round trip (request and reply alike) is held
  // back for a while - "a busy window thread" - which is enough on its
  // own: loadExtensions() sets its own "a load is already in flight" flag
  // synchronously, before ever reaching the network, so the race below
  // does not depend on winning a timing race against the reply itself.
  const errors = await open(page, {}, { section: "extensions", delays: { "extensions.list": 300 } });
  // A setting changes elsewhere (e.g. a proxy mode switch) and re-renders
  // the page - including extensionsView() - while that first load is
  // still held back, the same way update.changed would.
  await page.evaluate(() => window.__mock.emit("settings.changed"));
  // Long enough for the held-back extensions.list request (and, if the
  // bug is present, a second one just like it) to actually land.
  await page.waitForTimeout(500);
  expect(await count(page, "extensions.list")).toBe(1);
  expect(errors).toEqual([]);
});

test("the import's boxes look unavailable while it runs", async ({ page }) => {
  await open(page, {}, { section: "import" });
  await expect(page.locator(".import-source")).toHaveCount(3);
  // The host takes its time.
  await page.evaluate(() => {
    const post = window.ipc.postMessage;
    window.ipc.postMessage = (text) => {
      if (JSON.parse(text).cmd !== "migration.run") post(text);
    };
  });
  await page.locator('[data-action="import-run"]').click();
  const boxes = page.locator(".import-kinds .check");
  await expect(boxes.first()).toBeDisabled();
  for (const box of await boxes.all()) {
    expect(await box.evaluate((node) => getComputedStyle(node).opacity)).toBe("0.5");
  }
});

test("each animation has a switch of its own, held off while all animations are", async ({ page }) => {
  const base = defaults["settings.get"];
  const settings = { ...base, values: { ...base.values, ui_animations: false, tab_animations: true, popup_animations: true, page_animations: false } };
  await open(page, { "settings.get": settings }, { section: "appearance" });
  for (const name of ["Анимация вкладок", "Анимация меню и панелей", "Анимация страниц браузера"]) {
    await expect(page.locator(".row", { hasText: name }).locator("input")).toBeDisabled();
  }
  await expect(page.locator(".row", { hasText: "Анимация вкладок" }).locator("input")).toBeChecked();
  await page.evaluate(() =>
    window.__mock.emit("ui.config", { ui_animations: true, tab_animations: false, popup_animations: true, page_animations: false })
  );
  const data = await page.evaluate(() => ({ ...document.documentElement.dataset }));
  expect([data.animations, data.tabMotion, data.popupMotion, data.pageMotion]).toEqual(["on", "off", "on", "off"]);
});

test("appearance customization toggles update settings and document dataset", async ({ page }) => {
  await open(page, { ui_animations: true, floating_tabs: true, translucent_surfaces: true }, { section: "appearance" });
  const toggles = page.locator("input[type='checkbox']");
  // 14 of the look, and one for each of the new tab's 4 widgets.
  await expect(toggles).toHaveCount(18);
  await expect(page.locator(".widget-toggle input[type='checkbox']")).toHaveCount(4);

  await page.evaluate(() =>
    window.__mock.emit("ui.config", {
      theme: "dark",
      accent: "violet",
      density: "comfortable",
      ui_animations: false,
      floating_tabs: false,
      translucent_surfaces: false,
    })
  );
  expect(await page.evaluate(() => document.documentElement.dataset.animations)).toBe("off");
  expect(await page.evaluate(() => document.documentElement.dataset.floatingTabs)).toBe("off");
  expect(await page.evaluate(() => document.documentElement.dataset.surfaces)).toBe("off");
});

test("saved passwords: offering and saving have switches, and a site never offered can be offered again", async ({ page }) => {
  const errors = await open(page, {}, { lang: "en", section: "privacy" });
  const autofill = page.locator(".row", { hasText: "Offer saved passwords on sign-in pages" }).locator("input[type=checkbox]");
  await expect(autofill).toBeChecked();
  await autofill.locator("..").click();
  await expect.poll(() => page.evaluate(() => window.__mock.last("settings.set"))).toEqual({ key: "password_autofill", value: false });
  const suggest = page.locator(".row", { hasText: "Suggest a strong password when signing up" }).locator("input[type=checkbox]");
  await expect(suggest).toBeChecked();
  await suggest.locator("..").click();
  await expect.poll(() => page.evaluate(() => window.__mock.last("settings.set"))).toEqual({ key: "password_suggest", value: false });
  const chip = page.locator(".chip", { hasText: "http://old.example" });
  await expect(chip).toBeVisible();
  await chip.getByRole("button", { name: "Offer again for http://old.example" }).click();
  await expect.poll(() => page.evaluate(() => window.__mock.last("settings.set"))).toEqual({ key: "password_never_save", value: [] });
  expect(errors).toEqual([]);
});

test("the new tab's widgets are switched on and off in the appearance settings, in their order", async ({ page }) => {
  const errors = await open(page, {}, { section: "appearance" });
  const toggles = page.locator(".widget-toggle");
  await expect(toggles).toHaveCount(4);
  await expect(toggles.locator("input")).toHaveCount(4);
  for (const input of await toggles.locator("input").all()) await expect(input).not.toBeChecked();
  await page.locator('[data-widget-setting="note"] .switch').click();
  await expect.poll(() => last(page, "settings.set")).toEqual({ key: "newtab_widgets", value: ["note"] });
  expect(errors).toEqual([]);
});

test("the tabs of the last session are switched on and off where the tabs are set", async ({ page }) => {
  const settings = clone(defaults["settings.get"]);
  Object.assign(settings.values, { minimize_to_tray: true, startup_mode: "new_tab" });
  const errors = await open(page, { "settings.get": settings }, { section: "tabs" });
  const row = page.locator(".row", { hasText: "Открывать вкладки прошлого сеанса" });
  await expect(row).toBeVisible();
  // Closing the window to the tray keeps the tabs anyway: the row says so.
  await expect(row).toContainText("трей");
  await row.locator("input[type=checkbox], .toggle, [role=switch]").first().click();
  expect(await last(page, "settings.set")).toEqual({ key: "startup_mode", value: "restore_session" });
  expect(errors).toEqual([]);
});

test("denied update launch explains the failure and lets the user retry", async ({ page }) => {
  await open(page, {
    "update.state": { current: "0.1.10", latest: "0.1.11", newer: true, installable: true },
    "update.install": { __error: { code: "update_permission_denied", message: "Permission denied" } },
  }, { section: "about" });
  const button = page.locator('[data-action="install-update"]');
  await button.click();
  await expect(page.getByText(/Windows запретила запуск обновления/)).toBeVisible();
  await expect(button).not.toHaveAttribute("aria-disabled", "true");
  await button.click();
  await expect.poll(() => count(page, "update.install")).toBe(2);
});

for (const [code, reason] of [
  ["update_busy", "В другом окне уже идёт обновление"],
  ["update_interrupted", "Обновление прервано"],
  ["update_timeout", "Время обновления истекло"],
]) {
  test(`update failure ${code} keeps Settings open for another attempt`, async ({ page }) => {
    await open(page, {
      "update.state": { current: "0.1.10", latest: "0.1.11", newer: true, installable: true },
      "update.install": { __error: { code, message: "mock failure" } },
    }, { section: "about" });
    const button = page.locator('[data-action="install-update"]');
    await button.click();
    await expect(page.locator(".about-problem")).toContainText(reason);
    await expect(button).not.toHaveAttribute("aria-disabled", "true");
    await button.click();
    await expect.poll(() => count(page, "update.install")).toBe(2);
  });
}

test("a delayed startup update status cannot erase a newer manual check", async ({ page }) => {
  const stale = { current: "0.1.10", newer: false, error: "update_network" };
  const newer = { current: "0.1.10", latest: "0.1.11", newer: true, installable: true };
  await open(page, { "update.state": stale, "update.check": newer }, { section: "about" });
  await page.evaluate(() => {
    const post = window.ipc.postMessage;
    window.ipc.postMessage = (text) => {
      if (JSON.parse(text).cmd === "update.state") window.releaseOld = () => post(text);
      else post(text);
    };
    window.__mock.emit("update.changed", null);
  });
  await page.locator('[data-action="check-update"]').click();
  const install = page.locator('[data-action="install-update"]');
  await expect(install).toBeVisible();
  await page.evaluate(() => window.releaseOld());
  await expect.poll(() => count(page, "update.state")).toBe(2);
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await expect(install).toBeVisible();
});

test("website color preference is independent of the window theme", async ({ page }) => {
  const errors = await open(page, {}, { section: "appearance" });
  const control = page.getByRole("combobox", { name: "Оформление сайтов" });
  await expect(control).toBeVisible();
  await control.click();
  await page.getByRole("option", { name: "Светлое" }).click();
  await expect.poll(() => last(page, "settings.set")).toEqual({ key: "website_theme", value: "light" });
  await expect(page.getByRole("radio", { name: "Тёмная" })).toBeChecked();
  expect(errors).toEqual([]);
});

test("background icon downloads require opt-in in privacy settings", async ({ page }) => {
  const errors = await open(page, {}, { section: "privacy" });
  const control = page.getByRole("switch", { name: "Загружать значки сайтов в фоне" });
  await expect(control).toBeVisible();
  await expect(control).not.toBeChecked();
  await control.click();
  await expect.poll(() => last(page, "settings.set")).toEqual({ key: "prefetch_site_icons", value: true });
  expect(errors).toEqual([]);
});

test("the default startup opens previous tabs and the switch selects a fresh tab", async ({page}) => {
  const errors = await open(page, {}, { section: "tabs" });
  const row = page.locator(".row", { hasText: "Открывать вкладки прошлого сеанса" });
  await expect(row.locator("input")).toBeChecked();
  await expect(row).not.toContainText("трей");
  await row.locator(".switch").click();
  expect(await last(page, "settings.set")).toEqual({ key: "startup_mode", value: "new_tab" });
  expect(errors).toEqual([]);
});

test("sidebar arrows move focus without leaving the current section", async ({ page }) => {
  const errors = await open(page);
  const general = page.locator('[data-section="general"].nav-item');
  const appearance = page.locator('[data-section="appearance"].nav-item');
  await general.focus();
  await page.keyboard.press("ArrowUp");
  await expect(page.locator(".nav-item").last()).toBeFocused();
  await page.keyboard.press("Home");
  await expect(general).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(appearance).toBeFocused();
  await expect(general).toHaveAttribute("aria-current", "page");
  await page.keyboard.press("Enter");
  await expect(appearance).toHaveAttribute("aria-current", "page");
  await page.keyboard.press("/");
  await expect(page.locator(".settings-search input")).toBeFocused();
  await page.keyboard.press("End");
  await expect(page.locator(".settings-search input")).toBeFocused();
  expect(errors).toEqual([]);
});
