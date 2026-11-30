// velocity://settings: search, section addresses, fields that keep what was
// typed, names, layout and the download folder. Mostly in Russian, the
// interface's first language.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults, extensionList } = require("../mock-host");

const clone = (value) => JSON.parse(JSON.stringify(value));

async function open(page, overrides = {}, { lang = "ru", section = "" } = {}) {
  const errors = collectErrors(page);
  const init = { ...defaults["page.init"], section };
  await installMockHost(page, { "page.init": init, "settings.set": { restart_required: false }, ...overrides });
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
      ["пароль", "Предлагать сохранять пароли"],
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
});

test.describe("fields keep what was typed", () => {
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

test.describe("accent colours", () => {
  test("are named in words and say which one is chosen", async ({ page }) => {
    const errors = await open(page, {}, { section: "appearance" });
    const swatches = page.locator(".swatch");
    await expect(swatches).toHaveCount(6);
    for (const [accent, name] of [["violet", "Фиолетовый"], ["blue", "Синий"], ["cyan", "Бирюзовый"], ["emerald", "Изумрудный"], ["amber", "Янтарный"], ["rose", "Розовый"]]) {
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

test.describe("narrow window", () => {
  test.use({ viewport: { width: 720, height: 700 } });

  test("the icons of the list on the left are named, and About has its own icon", async ({ page }) => {
    const errors = await open(page);
    const about = nav(page, "about");
    await expect(about).toHaveAttribute("title", "О браузере Velocity");
    await expect(page.getByRole("button", { name: "Перенос данных" })).toBeVisible();
    const pathOf = (locator) => locator.locator("svg path").first().getAttribute("d");
    expect(await pathOf(about)).not.toBe(await pathOf(page.locator(".sidebar-title")));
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
