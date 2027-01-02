// Popup document: address-bar palette, menus, bubbles.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults, extensionsMenu, extensionIcon } = require("../mock-host");

// Fixtures have the same shape as Rust's tab_popup::menu. The Rust
// tests exercise the selectors against the tabs the commands will close.
function tabMenu(id, changes = {}) {
  return {
    id, pinned: id === 1, muted: false, volume: 100, web_page: id !== 4,
    can_close_right: id !== 4, can_close_others: true, can_move: true, can_reopen: true,
    duplicates: 0, windows: [], default_proxy: id !== 3,
    proxies: defaults["proxy.state"].proxies.map(({ id: key, name }) => ({ id: key, name, checked: id === 3 && key === 7 })),
    ...changes,
  };
}

async function openPopup(page, kind, data = {}, overrides = {}, locale = "en") {
  const errors = collectErrors(page);
  // The picker receives ranked history rows from Rust. The history page
  // fixture instead contains unfiltered visits, including repeated URLs.
  if (kind === "tab_search") overrides = { "history.query": [], ...overrides };
  await installMockHost(page, overrides);
  await page.goto(`/overlay.html?theme=dark&lang=${locale}`);
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(
    ([kind, data]) =>
      window.__mock.emit("overlay.show", { kind, data, generation: 7, max_width: 900, max_height: 600, anchor_width: 640 }),
    [kind, data]
  );
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.resize"))).toBeGreaterThan(0);
  return errors;
}

test("Russian page menu requests translation only after an explicit selection", async ({ page }) => {
  const errors = await openPopup(page, "page_menu", {
    request_id: 29, items: [{ label: "page_menu.translate_selection", custom: 2, icon: "globe" }],
  }, { "selection.translate_menu": { text: "Переведённый фрагмент", language: "ru", truncated: true } }, "ru");
  await expect(page.getByText("Перевести выделенное")).toBeVisible();
  expect(await page.evaluate(() => window.__mock.count("selection.translate_menu"))).toBe(0);
  await page.getByText("Перевести выделенное").click();
  expect(await page.evaluate(() => window.__mock.last("contextmenu.select"))).toEqual({ request_id: 29, custom: 2 });
  await page.evaluate(() => window.__mock.emit("overlay.show", {
    kind: "selection_translation", generation: 51, data: {}, max_width: 900, max_height: 600, anchor_width: 480,
  }));
  await expect(page.getByText("Переведённый фрагмент")).toBeVisible();
  await expect(page.getByText("Переведена только первая часть выделения.")).toBeVisible();
  expect(await page.evaluate(() => window.__mock.last("selection.translate_menu"))).toEqual({ generation: 51 });
  await page.getByRole("button", { name: "Копировать" }).click();
  expect(await page.evaluate(() => window.__mock.last("selection.copy"))).toEqual({ text: "Переведённый фрагмент" });
  expect(errors).toEqual([]);
});

test("the main menu has a legible keyboard focus ring in both themes and every accent", async ({ page }) => {
  await openPopup(page, "main_menu", { zoom: 1, web_page: true });
  await page.keyboard.press("Tab");
  const focused = page.locator(".main-menu .menu-item:focus-visible");
  await expect(focused).toHaveCount(1);
  await expect(focused).toHaveCSS("outline-offset", "-1px");
  const results = await focused.evaluate(node => {
    const root = document.documentElement;
    const canvas = document.createElement("canvas");
    canvas.width = canvas.height = 1;
    const context = canvas.getContext("2d", { willReadFrequently: true });
    const luminance = color => {
      context.clearRect(0, 0, 1, 1);
      context.fillStyle = color;
      context.fillRect(0, 0, 1, 1);
      const channels = [...context.getImageData(0, 0, 1, 1).data].slice(0, 3).map(byte => {
        const c = byte / 255;
        return c <= .04045 ? c / 12.92 : ((c + .055) / 1.055) ** 2.4;
      });
      return channels[0] * .2126 + channels[1] * .7152 + channels[2] * .0722;
    };
    const result = [];
    for (const theme of ["dark", "light"]) {
      for (const accent of ["violet", "blue", "cyan", "emerald", "amber", "rose", "arctic"]) {
        root.dataset.theme = theme;
        root.dataset.accent = accent;
        const style = getComputedStyle(node);
        const focus = luminance(style.outlineColor);
        const background = luminance(getComputedStyle(document.body).backgroundColor);
        const ratio = (Math.max(focus, background) + .05) / (Math.min(focus, background) + .05);
        result.push({ theme, accent, ratio });
      }
    }
    return result;
  });
  for (const { theme, accent, ratio } of results) expect(ratio, `${theme}/${accent}`).toBeGreaterThanOrEqual(3);
});

/** The paths of an icon of the set, as `icon()` draws them. */
function iconPaths(page, name) {
  return page.evaluate(async (glyph) => {
    const { ICONS } = await import("/js/lib/icons.js");
    const data = ICONS[glyph];
    return Array.isArray(data) ? data : [data];
  }, name);
}

/** The paths of the first icon drawn in `locator`. */
function drawnIcon(locator) {
  return locator.locator("svg.icon").first().locator("path").evaluateAll((nodes) => nodes.map((node) => node.getAttribute("d")));
}

/** The dictionary of the interface's language, for words this file does not own. */
function words(page, lang = "en") {
  return page.evaluate(async (code) => (await import(`/i18n/${code}.js`)).default, lang);
}

test("overlay.hide while a popup's own host round trip is still pending does not crash", async ({ page }) => {
  // views.downloads (like several others) awaits a call() before returning
  // its node. The mock always answers on the next macrotask (setTimeout 0),
  // so firing both events synchronously, in the same evaluate(), lands
  // overlay.hide - and teardown()'s current = null - before that answer
  // ever arrives and resumes the still-pending overlay.show handler.
  const errors = collectErrors(page);
  await installMockHost(page);
  await page.goto("/overlay.html?theme=dark&lang=en");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() => {
    window.__mock.emit("overlay.show", { kind: "downloads", data: {}, generation: 1, max_width: 900, max_height: 600, anchor_width: 480 });
    window.__mock.emit("overlay.hide", {});
  });
  // Lets downloads.list's deferred reply actually arrive and resume the
  // (by then superseded) overlay.show handler.
  await page.waitForTimeout(50);
  expect(errors).toEqual([]);
});

test("main menu lists commands and reports its size", async ({ page }) => {
  const errors = await openPopup(page, "main_menu", { zoom: 1.1, show_bookmarks_bar: true, devtools: true, web_page: true });
  await expect(page.locator(".menu-item")).toHaveCount(18);
  // A web page can be translated from the menu.
  await expect(page.locator(".menu-item", { hasText: "Translate page" })).toBeEnabled();
  await expect(page.locator(".menu-zoom .value")).toHaveText("110%");
  const size = await page.evaluate(() => window.__mock.last("overlay.resize"));
  expect(size.generation).toBe(7);
  expect(size.width).toBeGreaterThan(200);
  expect(size.height).toBeGreaterThan(300);

  await page.getByText("New private window").click();
  expect(await page.evaluate(() => window.__mock.last("command.run"))).toEqual({ name: "new_private_window" });
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(1);
  expect(errors).toEqual([]);
});

test("a menu taller than a short window scrolls instead of hiding its last items", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page);
  await page.goto("/overlay.html?theme=dark&lang=en");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  // A short window: less room than the menu needs.
  await page.evaluate(() =>
    window.__mock.emit("overlay.show", {
      kind: "main_menu",
      data: { zoom: 1, show_bookmarks_bar: true, devtools: true },
      generation: 3,
      max_width: 900,
      max_height: 300,
      anchor_width: 0,
    })
  );
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.resize"))).toBeGreaterThan(0);
  // The menu scrolls, and its last items are present and reachable.
  const state = await page.evaluate(() => {
    const menu = document.querySelector(".menu");
    return { scrollable: menu.scrollHeight > menu.clientHeight + 2, clamped: menu.clientHeight <= 300 };
  });
  expect(state.scrollable).toBe(true);
  expect(state.clamped).toBe(true);
  await expect(page.locator(".menu-item", { hasText: "Settings" })).toHaveCount(1);
  await expect(page.locator(".menu-item", { hasText: "Exit" })).toHaveCount(1);
  // The host is told a height no greater than the window allows.
  const size = await page.evaluate(() => window.__mock.last("overlay.resize"));
  expect(size.height).toBeLessThanOrEqual(300);
  expect(errors).toEqual([]);
});

test("menus in a short window scroll instead of squeezing their rows", async ({ page }) => {
  const errors = collectErrors(page);
  // Twelve proxies make the tab menu long; a page menu as long as the
  // engine's can be.
  const proxies = Array.from({ length: 12 }, (_, index) => ({ ...defaults["proxy.state"].proxies[0], id: 100 + index, name: `Proxy ${index + 1}` }));
  const pageItems = Array.from({ length: 16 }, (_, index) =>
    index % 5 === 4
      ? { kind: "separator", label: "", icon: "", hint: "", enabled: false, checked: null, id: null, custom: null }
      : { kind: "item", label: `Entry ${index}`, icon: "dot", hint: "", enabled: true, checked: null, id: 100 + index, custom: null }
  );
  const cases = [
    ["main_menu", { zoom: 1, show_bookmarks_bar: true, devtools: true, web_page: true }, 300],
    ["tab_menu", tabMenu(2, { proxies }), 300],
    ["page_menu", { request_id: 1, items: pageItems }, 200],
    ["bookmark_menu", { id: 20 }, 160],
    ["extension_menu", { state: extensionsMenu.state, item: extensionsMenu.items[2] }, 160],
  ];
  await installMockHost(page, { "proxy.state": { ...defaults["proxy.state"], proxies } });
  await page.goto("/overlay.html?theme=dark&lang=ru");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  for (const [kind, data, maxHeight] of cases) {
    const before = await page.evaluate(() => window.__mock.count("overlay.resize"));
    await page.evaluate(
      ([kind, data, maxHeight]) => window.__mock.emit("overlay.show", { kind, data, generation: 9, max_width: 900, max_height: maxHeight, anchor_width: 0 }),
      [kind, data, maxHeight]
    );
    await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.resize"))).toBeGreaterThan(before);
    const shape = await page.evaluate(() => {
      const menu = document.querySelector("#popup > .menu");
      const heights = (selector) => Array.from(menu.querySelectorAll(`:scope > ${selector}`)).map((node) => Math.round(node.getBoundingClientRect().height * 10) / 10);
      return {
        rows: heights(".menu-item"),
        separators: heights(".menu-sep"),
        zoom: heights(".menu-zoom"),
        height: menu.getBoundingClientRect().height,
        scrolls: menu.scrollHeight > menu.clientHeight + 1,
      };
    });
    // Every row as tall as ever (30 px), every separator still there, and
    // the menu scrolls within the room it was given.
    expect(shape.rows.length, kind).toBeGreaterThan(3);
    expect(shape.rows.filter((height) => height !== 30), kind).toEqual([]);
    expect(shape.separators.filter((height) => height !== 1), kind).toEqual([]);
    expect(shape.zoom.filter((height) => height !== 30), kind).toEqual([]);
    expect(shape.height, kind).toBeLessThanOrEqual(maxHeight);
    expect(shape.scrolls, kind).toBe(true);
  }
  expect(errors).toEqual([]);
});

test("a bubble taller than a short window keeps its buttons in reach: its list gives way and scrolls", async ({ page }) => {
  const errors = collectErrors(page);
  const proxies = Array.from({ length: 12 }, (_, index) => ({ ...defaults["proxy.state"].proxies[0], id: 100 + index, name: `Proxy ${index + 1}` }));
  const proxyState = {
    ...defaults["proxy.state"],
    proxies,
    site: { site: "rust-lang.org", host: "www.rust-lang.org", bound: false, rules_apply: true, rule: null },
    page: { label: "Amsterdam SOCKS", proxied: true, status: "ok", via: "rule" },
  };
  const downloads = Array.from({ length: 8 }, (_, index) => ({ ...defaults["downloads.list"][1], id: 10 + index, path: `C:\\Users\\me\\Downloads\\file-${index}.pdf` }));
  await installMockHost(page, { "proxy.state": proxyState, "downloads.list": downloads });
  await page.goto("/overlay.html?theme=dark&lang=ru");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  for (const [kind, list, maxHeight] of [
    ["proxy", ".proxy-list", 420],
    ["downloads", ".dl-list", 260],
  ]) {
    const before = await page.evaluate(() => window.__mock.count("overlay.resize"));
    await page.evaluate(
      ([kind, maxHeight]) => window.__mock.emit("overlay.show", { kind, data: {}, generation: 4, max_width: 900, max_height: maxHeight, anchor_width: 0 }),
      [kind, maxHeight]
    );
    await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.resize"))).toBeGreaterThan(before);
    const size = await page.evaluate(() => window.__mock.last("overlay.resize"));
    await page.setViewportSize({ width: size.width, height: size.height });
    const shape = await page.evaluate((list) => {
      const popup = document.getElementById("popup").getBoundingClientRect();
      const actions = document.querySelector(".bubble > .bubble-actions").getBoundingClientRect();
      const rows = document.querySelector(list);
      return { popup: popup.bottom, actions: actions.bottom, listScrolls: rows.scrollHeight > rows.clientHeight + 1 };
    }, list);
    // The popup keeps to its room, the buttons at its foot are inside it,
    // and the list scrolls in what is left.
    expect(size.height, kind).toBeLessThanOrEqual(maxHeight);
    expect(shape.actions, kind).toBeLessThanOrEqual(shape.popup);
    expect(shape.listScrolls, kind).toBe(true);
  }
  expect(errors).toEqual([]);
});

test("the main menu leads to the extensions", async ({ page }) => {
  await openPopup(page, "main_menu", {});
  await page.locator(".menu-item", { hasText: "Extensions" }).click();
  expect(await page.evaluate(() => window.__mock.last("command.run"))).toEqual({ name: "open_extensions" });
});

test("every way to the extensions page has the puzzle of the toolbar's button", async ({ page }) => {
  const errors = await openPopup(page, "main_menu", {});
  const puzzle = await iconPaths(page, "puzzle");
  const sliders = await iconPaths(page, "settings");
  expect(await drawnIcon(page.locator(".menu-item", { hasText: "Extensions" }))).toEqual(puzzle);
  // The sliders stay with the settings.
  expect(await drawnIcon(page.locator(".menu-item", { hasText: "Settings" }))).toEqual(sliders);

  // The menu of the puzzle button: its link at the foot, and the same link
  // among an extension's actions, next to the extension's own options.
  await openPopup(page, "extensions_menu", extensionsMenu);
  expect(await drawnIcon(page.locator(".ext-menu > .menu-item", { hasText: "Manage extensions" }))).toEqual(puzzle);
  await page.locator('.ext-row[data-extension="ddkjiahejlhfcafbddmgiahcphecmpfh"] [data-action="more"]').click();
  expect(await drawnIcon(page.locator(".ext-more .menu-item", { hasText: "Manage extensions" }))).toEqual(puzzle);
  expect(await drawnIcon(page.locator(".ext-more .menu-item", { hasText: "Options" }))).toEqual(sliders);

  // The menu of a pinned extension.
  await openPopup(page, "extension_menu", { state: extensionsMenu.state, item: extensionsMenu.items[2] });
  expect(await drawnIcon(page.locator(".menu-item", { hasText: "Manage extensions" }))).toEqual(puzzle);
  expect(errors).toEqual([]);
});

test("menus can be driven with the keyboard", async ({ page }) => {
  await openPopup(page, "main_menu", {});
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await expect(page.locator(".menu-item.selected")).toContainText("New window");
  await page.keyboard.press("Enter");
  expect(await page.evaluate(() => window.__mock.last("command.run"))).toEqual({ name: "new_window" });
  await page.keyboard.press("Escape");
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBeGreaterThan(0);
});

test("address-bar palette queries suggestions and navigates", async ({ page }) => {
  const errors = await openPopup(page, "omnibox", { text: "" });
  const input = page.locator(".palette-input");
  await expect(input).toBeFocused();
  await input.pressSequentially("rust");
  await expect(page.locator(".suggestion")).toHaveCount(4);
  // Inline completion of the best history match, with the completion selected.
  await expect(input).toHaveValue("rust-lang.org");
  expect(await input.evaluate((el) => [el.selectionStart, el.selectionEnd])).toEqual([4, 13]);

  await page.keyboard.press("Enter");
  expect(await page.evaluate(() => window.__mock.last("nav.go"))).toEqual({
    input: "rust-lang.org",
    disposition: "current",
    typed: true,
  });
  expect(errors).toEqual([]);
});

test("Ctrl+Enter makes a single word a site's name, as in other browsers", async ({ page }) => {
  const errors = await openPopup(page, "omnibox", { text: "" }, { "omnibox.query": { items: [], autocomplete: null } });
  const input = page.locator(".palette-input");
  await input.pressSequentially("youtube");
  await page.keyboard.press("Control+Enter");
  expect(await page.evaluate(() => window.__mock.last("nav.go"))).toEqual({ input: "www.youtube.com", disposition: "current", typed: true });
  // Anything but a single word goes as it was typed.
  await openPopup(page, "omnibox", { text: "" }, { "omnibox.query": { items: [], autocomplete: null } });
  await page.locator(".palette-input").pressSequentially("rust book");
  await page.keyboard.press("Control+Enter");
  expect(await page.evaluate(() => window.__mock.last("nav.go"))).toEqual({ input: "rust book", disposition: "current", typed: true });
  expect(errors).toEqual([]);
});

test("palette arrow keys pick a suggestion; tab suggestions switch tabs", async ({ page }) => {
  await openPopup(page, "omnibox", { text: "" });
  const input = page.locator(".palette-input");
  await input.pressSequentially("rust");
  await expect(page.locator(".suggestion")).toHaveCount(4);
  await page.keyboard.press("ArrowDown");
  await expect(input).toHaveValue("https://www.rust-lang.org/");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await expect(page.locator(".suggestion.selected")).toContainText("Switch to tab");
  await page.keyboard.press("Enter");
  expect(await page.evaluate(() => window.__mock.last("tabs.activate"))).toEqual({ id: 9 });
});

test("palette opens with the current address selected", async ({ page }) => {
  await openPopup(page, "omnibox", { text: "https://example.com/path" });
  const input = page.locator(".palette-input");
  await expect(input).toHaveValue("https://example.com/path");
  expect(await input.evaluate((el) => el.selectionEnd - el.selectionStart)).toBe("https://example.com/path".length);
});

test("proxy switcher shows the route and switches proxies", async ({ page }) => {
  const errors = await openPopup(page, "proxy");
  expect(await page.evaluate(() => window.__mock.last("proxy.state"))).toEqual({ quick: true });
  await expect(page.locator(".proxy-current .name")).toHaveText("Frankfurt 1");
  await expect(page.locator(".proxy-option")).toHaveCount(6); // direct, system, rotation + 3 proxies
  await expect(page.locator(".proxy-option.active")).toContainText("Frankfurt 1");
  await expect(page.locator(".proxy-option", { hasText: "Amsterdam SOCKS" }).locator(".meta")).toContainText("NL");
  await page.locator(".proxy-option", { hasText: "Amsterdam SOCKS" }).click();
  expect(await page.evaluate(() => window.__mock.last("proxy.activate"))).toEqual({ id: 8 });
  expect(errors).toEqual([]);
});

test("proxy switcher lists every favorite first and keeps the proxy in use", async ({ page }) => {
  const base = defaults["proxy.state"].proxies[0];
  const proxies = Array.from({ length: 20 }, (_, index) => ({
    ...base,
    id: 200 + index,
    name: `Proxy ${index + 1}`,
    favorite: index >= 14,
    last_check: null,
  }));
  const state = { ...defaults["proxy.state"], proxies, mode: "fixed", active_id: 213, current_id: 213 };
  const errors = await openPopup(page, "proxy", {}, { "proxy.state": state });
  const names = page.locator(".proxy-option .name");
  // direct, system, rotation; then the 6 favorites; then others up to 12
  // rows, and the proxy in use although it comes later.
  await expect(names.nth(3)).toHaveText("Proxy 15");
  await expect(names.nth(8)).toHaveText("Proxy 20");
  await expect(page.locator(".proxy-option", { hasText: "Proxy 14" })).toHaveCount(1);
  await expect(page.locator(".proxy-option.active")).toContainText("Proxy 14");
  await expect(page.locator(".proxy-option")).toHaveCount(3 + 12 + 1);
  expect(errors).toEqual([]);
});

test("proxy switcher says when a site rule decides the route of the open page", async ({ page }) => {
  const state = Object.assign({}, defaults["proxy.state"], {
    page: { label: "Amsterdam SOCKS", proxied: true, status: "ok", via: "rule" },
  });
  const errors = await openPopup(page, "proxy", {}, { "proxy.state": state });
  await expect(page.locator(".proxy-page")).toHaveText(/opens through the proxy “Amsterdam SOCKS” by a site rule/);
  // The list still shows and switches the default route.
  await expect(page.locator(".proxy-option.active")).toContainText("Frankfurt 1");
  expect(errors).toEqual([]);
});

test("proxy switcher has nothing to add for a page on the default route", async ({ page }) => {
  await openPopup(page, "proxy");
  await expect(page.locator(".proxy-current")).toBeVisible();
  await expect(page.locator(".proxy-page")).toHaveCount(0);
});

function groupedRoutes() {
  return {
    mode: "direct", status: "ok", favorites: [], others: [], choices: [{ id: 7, name: "Manual" }],
    countries: [
      { country: [1, "DE", 100], id: 11, suffix: "First", count: 40, ms: 26 },
      { country: [2, "DE", 200], id: 12, suffix: "Second", count: 9, ms: 21 },
      { country: [1, "pool:ai", 100], id: 14, provider_pool: true, pool_name: "AI", count: 12, ms: 30 },
      { country: [2, "pool:gone", 200], id: null, provider_pool: true, pool_name: "Missing", count: 0 },
    ],
    site: { host: "github.com", site: "github.com", rule: null, bound: false, rules_apply: true },
  };
}

test("site picker groups servers and preserves the chosen subscription across equal countries", async ({ page }) => {
  const errors = await openPopup(page, "proxy", {}, { "proxy.state": groupedRoutes(), "proxy.site_route": { changed: 1 } }, "ru");
  const trigger = page.locator(".site-trigger");
  await trigger.click();
  await expect(page.locator(".proxy-list")).toBeHidden();
  const search = page.locator(".site-picker input");
  await expect(search).toBeFocused();
  await expect(page.locator(".site-choice")).toHaveCount(4);
  await expect(page.locator(".site-choice", { hasText: "First" })).toContainText("40");
  await search.fill("DE");
  await expect(page.locator(".site-choice")).toHaveCount(2);
  await search.press("Escape");
  await expect(trigger).toBeFocused();
  await expect(page.locator(".proxy-list")).toBeVisible();
  await trigger.click();
  await search.fill("Second");
  await search.press("ArrowDown");
  await page.keyboard.press("Enter");
  await expect(trigger).toContainText("Германия · Second");
  expect(await page.evaluate(() => window.__mock.count("proxy.site_route"))).toBe(0);
  await page.locator('[data-action="site-proxy"]').click();
  expect(await page.evaluate(() => window.__mock.last("proxy.site_route"))).toEqual({
    site: "github.com", proxy_pool: { subscription_id: 2, code: "DE" },
  });
  expect(await page.evaluate(() => window.__mock.count("proxy.activate") + window.__mock.count("proxy.set_mode"))).toBe(0);
  expect(errors).toEqual([]);
});

test("site picker targets the provider profile rather than its current server", async ({ page }) => {
  const state = groupedRoutes();
  state.choices = [];
  const errors = await openPopup(page, "proxy", {}, { "proxy.state": state, "proxy.site_route": { changed: 1 } });
  await page.locator(".site-trigger").click();
  const search = page.locator(".site-picker input");
  await search.fill("Missing");
  await expect(page.locator(".site-choice")).toHaveCount(0);
  await search.fill("ai");
  await search.press("Enter");
  await page.locator('[data-action="site-proxy"]').click();
  expect(await page.evaluate(() => window.__mock.last("proxy.site_route"))).toEqual({
    site: "github.com", proxy_pool: { subscription_id: 1, code: "pool:ai" },
  });
  expect(errors).toEqual([]);
});

test("site picker shows localized saved country and keeps standalone proxies separate", async ({ page }) => {
  const state = groupedRoutes();
  state.site.rule = { action: "proxy", proxy_pool: { subscription_id: 1, code: "DE" }, own: true };
  await openPopup(page, "proxy", {}, { "proxy.state": state }, "ru");
  await expect(page.locator(".proxy-site")).toContainText("Германия · First");
  await expect(page.locator(".site-trigger")).toHaveCount(0);
});

test("route popup sends the open site through a proxy with a rule of its own", async ({ page }) => {
  const state = Object.assign({}, defaults["proxy.state"], {
    site: { host: "www.github.com", site: "github.com", rule: null, bound: false, rules_apply: true },
  });
  const errors = await openPopup(page, "proxy", {}, { "proxy.state": state, "proxy.site_route": { changed: 1 } });
  const block = page.locator(".proxy-site");
  await expect(block.locator(".proxy-site-name")).toHaveText("github.com");
  await expect(block).toContainText("Open this site through");
  // The current proxy is offered first; another can be chosen.
  await expect(block.locator("select")).toHaveValue("7");
  await block.locator("select").selectOption("8");
  await block.locator('[data-action="site-proxy"]').click();
  expect(await page.evaluate(() => window.__mock.last("proxy.site_route"))).toEqual({ site: "github.com", proxy_id: 8 });
  expect(errors).toEqual([]);
});

test("route popup takes the site back out of its own rule", async ({ page }) => {
  const state = Object.assign({}, defaults["proxy.state"], {
    site: { host: "github.com", site: "github.com", rule: { id: 4, action: "proxy", proxy_id: 8, pattern: "github.com", own: true }, bound: false, rules_apply: true },
  });
  const errors = await openPopup(page, "proxy", {}, { "proxy.state": state, "proxy.site_route": { changed: 1 } });
  await expect(page.locator(".proxy-site")).toContainText("Opens through Amsterdam SOCKS by a rule");
  await page.locator('[data-action="site-clear"]').click();
  expect(await page.evaluate(() => window.__mock.last("proxy.site_route"))).toEqual({ site: "github.com" });
  expect(errors).toEqual([]);
});

test("route popup names a broader rule and has nothing to remove", async ({ page }) => {
  const state = Object.assign({}, defaults["proxy.state"], {
    site: { host: "github.com", site: "github.com", rule: { id: 4, action: "direct", proxy_id: null, pattern: "*.com", own: false }, bound: false, rules_apply: true },
  });
  await openPopup(page, "proxy", {}, { "proxy.state": state });
  await expect(page.locator(".proxy-site")).toContainText("Opens directly by a rule (*.com)");
  await expect(page.locator('[data-action="site-clear"]')).toHaveCount(0);
});

test("route popup says that rules do not apply with the system proxy", async ({ page }) => {
  const state = Object.assign({}, defaults["proxy.state"], {
    site: { host: "github.com", site: "github.com", rule: null, bound: false, rules_apply: false },
  });
  await openPopup(page, "proxy", {}, { "proxy.state": state });
  await expect(page.locator(".proxy-site")).toContainText("Site rules do not apply");
  await expect(page.locator('[data-action="site-proxy"]')).toHaveCount(0);
});

test("proxy switcher explains when a restart is needed", async ({ page }) => {
  await openPopup(page, "proxy", {}, { "proxy.set_mode": { restart_required: true } });
  await page.locator(".proxy-option", { hasText: "Direct" }).click();
  await expect(page.locator(".bubble-note").last()).toContainText("restart");
  await page.getByText("Restart now").click();
  expect(await page.evaluate(() => window.__mock.count("app.restart"))).toBe(1);
});

test("the proxy switcher says what went wrong in the interface's words, never the host's", async ({ page }) => {
  // A proxy another window has just deleted: the host's code has words.
  const gone = { __error: { code: "not_found", message: "the proxy no longer exists" } };
  const errors = await openPopup(page, "proxy", {}, { "proxy.activate": gone });
  await page.locator(".proxy-option", { hasText: "Amsterdam SOCKS" }).click();
  const note = page.locator(".bubble-note").last();
  await expect(note).toHaveText((await words(page))["error.not_found"]);
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(0);
  expect(errors).toEqual([]);
  // A code without words of its own: the general sentence, in Russian too.
  const odd = { __error: { code: "invalid_argument", message: "not the name of a site" } };
  await installMockHost(page, { "proxy.set_mode": odd });
  await page.goto("/overlay.html?theme=dark&lang=ru");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() => window.__mock.emit("overlay.show", { kind: "proxy", data: {}, generation: 2, max_width: 900, max_height: 600, anchor_width: 0 }));
  await page.locator(".proxy-option").first().click();
  await expect(note).toHaveText((await words(page, "ru"))["error.generic"]);
  await expect(page.locator("#popup")).not.toContainText("not the name of a site");
});

test("tab menu acts on the tab it was opened for", async ({ page }) => {
  await openPopup(page, "tab_menu", tabMenu(2));
  expect(await page.evaluate(() => window.__mock.count("tabs.list"))).toBe(0);
  expect(await page.evaluate(() => window.__mock.count("proxy.state"))).toBe(0);
  await page.getByText("Duplicate").click();
  expect(await page.evaluate(() => window.__mock.last("tabs.duplicate"))).toEqual({ id: 2 });
});

test("a missing tab closes the popup without exposing actions for another tab", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page);
  await page.goto("/overlay.html?theme=dark&lang=en");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() => window.__mock.emit("overlay.show", { kind: "tab_menu", data: null, generation: 1 }));
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.close"))).toBe(1);
  await expect(page.locator(".menu-item")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("internal tabs get no video action and the selected tab supplies the volume", async ({ page }) => {
  const errors = await openPopup(page, "tab_menu", tabMenu(4, { volume: 145, proxies: [] }));
  await expect(page.locator('[data-action="pip"]')).toHaveCount(0);
  await expect(page.locator('[data-action="volume-reset"]')).toHaveText("145%");
  await expect(page.getByText("Amsterdam SOCKS")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("tab menu closes duplicate tabs, offered only when there are some", async ({ page }) => {
  await openPopup(page, "tab_menu", tabMenu(2));
  await expect(page.locator('[data-action="close-duplicates"]')).toHaveCount(0);
  await openPopup(page, "tab_menu", tabMenu(2, { duplicates: 2 }));
  const item = page.locator('[data-action="close-duplicates"]');
  await expect(item).toHaveText("Close 2 duplicate tabs");
  await item.click();
  expect(await page.evaluate(() => window.__mock.last("tabs.close_duplicates"))).toEqual({ id: 2 });
});

test("tab menu puts a web page's video in picture in picture", async ({ page }) => {
  await openPopup(page, "tab_menu", tabMenu(2));
  await page.locator('[data-action="pip"]').click();
  expect(await page.evaluate(() => window.__mock.last("tabs.pip"))).toEqual({ id: 2 });
});

test("tab menu moves a tab to a new window, when the window has another tab", async ({ page }) => {
  await openPopup(page, "tab_menu", tabMenu(2));
  await page.getByText("Move to new window").click();
  expect(await page.evaluate(() => window.__mock.last("tabs.move_to_new_window"))).toEqual({ id: 2 });
  // The only tab of a window: nothing to move it away from.
  await openPopup(page, "tab_menu", tabMenu(2, { can_move: false, can_close_others: false, can_close_right: false }));
  await expect(page.getByText("Duplicate")).toBeVisible();
  await expect(page.getByText("Move to new window")).toHaveCount(0);
});

test("tab menu moves a tab to another of the browser's windows, named by the page it shows", async ({ page }) => {
  await openPopup(page, "tab_menu", tabMenu(2));
  // One window: no such entry.
  await expect(page.locator(".menu-item", { hasText: "Move to window" })).toHaveCount(0);
  const long = "A page with a title far too long to be shown whole in a menu of the browser";
  await openPopup(page, "tab_menu", tabMenu(2, { windows: [{ id: 7, title: long }, { id: 9, title: "" }] }));
  const items = page.locator(".menu-item", { hasText: "Move to window" });
  await expect(items).toHaveCount(2);
  await expect(items.nth(0)).toContainText("Move to window: A page with a title far too long to be…");
  await expect(items.nth(1)).toContainText("Move to window: Untitled");
  await items.nth(0).click();
  expect(await page.evaluate(() => window.__mock.last("tabs.move_to_window"))).toEqual({ id: 2, window: 7 });
});

test("the tab search narrows the window's tabs as words are typed and switches to the one chosen", async ({ page }) => {
  await openPopup(page, "tab_search");
  expect(await page.evaluate(() => window.__mock.last("tabs.list"))).toEqual({ for_search: true });
  const input = page.locator(".tab-search-input");
  await expect(input).toBeFocused();
  const rows = page.locator(".tab-search-list .menu-item");
  await expect(rows).toHaveCount(4);
  // The tab shown now is marked.
  await expect(rows.nth(1)).toContainText("Current");
  // Words of the title or the address, in any order and case.
  await input.fill("LEARN rust");
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toContainText("Rust Programming Language");
  await input.fill("example");
  await expect(rows).toHaveCount(1);
  await input.fill("");
  await expect(rows).toHaveCount(4);
  // The arrows choose, Enter switches.
  const original = await rows.nth(2).elementHandle();
  await input.press("ArrowDown");
  await input.press("ArrowDown");
  await expect(rows.nth(2)).toHaveClass(/selected/);
  expect(await original.evaluate((node) => node.isConnected)).toBe(true);
  await expect(rows.nth(2)).toHaveAttribute("aria-selected", "true");
  await expect(rows.nth(1)).toHaveAttribute("aria-selected", "false");
  await expect(input).toHaveAttribute("aria-activedescendant", "tab-search-opt-2");
  await input.press("ArrowUp");
  await input.press("Enter");
  expect(await page.evaluate(() => window.__mock.last("tabs.activate"))).toEqual({ id: 2 });
  await input.fill("nothing like this");
  await expect(page.locator(".tab-search-list .empty")).toHaveText("No matches");
});

test("tab search ranks literal matches first and finds abbreviations across sources", async ({ page }) => {
  const errors = await openPopup(page, "tab_search", {}, {
    "tabs.list": {
      tabs: [{ id: 1, title: "Гитхаб" }, { id: 2, title: "ГТХБ" }],
      closed: [{ title: "Гитхаб команды", url: "https://team.example" }],
    },
    "history.query": [
      { title: "Гитхаб проекта", url: "https://project.example" },
    ],
  });
  const input = page.locator(".tab-search-input");
  await input.fill("гтхб");
  const labels = page.locator(".tab-search-list .menu-item .label");
  await expect(labels).toHaveText(["ГТХБ", "Гитхаб", "Гитхаб команды", "Гитхаб проекта"]);
  await page.evaluate(() => { window.__mock.fixtures["history.query"] = []; });
  await input.fill("гх");
  await expect(labels).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("the tab search lists the tabs closed last after the open ones, and opens one again when chosen", async ({ page }) => {
  await openPopup(page, "tab_search");
  const list = await page.evaluate(() => window.__mock.fixtures["tabs.list"]);
  const closed = [
    { title: "Weather forecast", url: "https://weather.example/today" },
    { title: "Rust release notes", url: "https://blog.rust-lang.org/" },
  ];
  await installMockHost(page, { "tabs.list": { ...list, closed }, "history.query": [] });
  await page.goto("/overlay.html?theme=dark&lang=en");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() => window.__mock.emit("overlay.show", { kind: "tab_search", data: {}, generation: 3, max_width: 900, max_height: 600, anchor_width: 0 }));
  const rows = page.locator(".tab-search-list .menu-item");
  await expect(rows).toHaveCount(6);
  await expect(page.locator(".tab-search-list .menu-title")).toHaveText("Recently closed");
  // Narrowed by the same words: an open tab and a closed one.
  const input = page.locator(".tab-search-input");
  await input.fill("rust");
  await expect(rows).toHaveCount(2);
  await rows.nth(1).click();
  // The second closed last, by its place in the list of closed tabs.
  expect(await page.evaluate(() => window.__mock.last("tabs.reopen_closed"))).toEqual({ nth: 1 });
});

test("short tab search scrolls recently closed results without hiding the search field", async ({ page }) => {
  const closed = Array.from({ length: 12 }, (_, i) => ({
    closed_id: 100 + i,
    title: `Closed tab ${i + 1}`,
    url: `https://example.test/closed/${i + 1}`,
  }));
  await installMockHost(page, { "tabs.list": { tabs: [], closed }, "history.query": [] });
  await page.goto("/overlay.html?theme=dark&lang=en");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() =>
    window.__mock.emit("overlay.show", { kind: "tab_search", data: {}, generation: 3, max_width: 460, max_height: 160, anchor_width: 0 })
  );
  const input = page.getByRole("combobox");
  const results = page.getByRole("listbox");
  await expect(results.getByRole("option")).toHaveCount(closed.length);
  await input.press("End");
  await expect(input).toHaveAttribute("aria-activedescendant", "tab-search-opt-11");
  const layout = await results.evaluate(list => {
    const menu = list.closest(".tab-search");
    const popup = menu.closest(".popup").getBoundingClientRect();
    const search = menu.querySelector(".tab-search-input").getBoundingClientRect();
    return {
      resultsScroll: list.scrollTop,
      menuScroll: menu.scrollTop,
      searchVisible: search.top >= popup.top && search.bottom <= popup.bottom,
    };
  });
  expect(layout.menuScroll).toBe(0);
  expect(layout.searchVisible).toBe(true);
  expect(layout.resultsScroll).toBeGreaterThan(0);
  await input.press("Enter");
  expect(await page.evaluate(() => window.__mock.last("tabs.reopen_closed"))).toEqual({ closed_id: 111 });
});

test("the tab search searches recent history alongside tabs and supports Home, End, and Delete", async ({ page }) => {
  await openPopup(page, "tab_search", {}, { "history.query": [defaults["history.query"][1]] });
  const input = page.locator(".tab-search-input");
  const rows = page.locator(".tab-search-list .menu-item");

  // A ranked history result appears in its own section.
  await input.fill("docs");
  await expect(rows).toHaveCount(1);
  await expect(page.locator(".tab-search-list .menu-title")).toHaveText("History");
  await expect(rows.first()).toContainText("Docs.rs");
  await expect(rows.first()).toContainText("docs.rs");
  await expect(input).toHaveAttribute("aria-activedescendant", "tab-search-opt-0");

  // Enter opens the selected history entry in a new foreground tab.
  await input.press("Enter");
  expect(await page.evaluate(() => window.__mock.last("tabs.open"))).toEqual({
    url: "https://docs.rs/",
    disposition: "foreground",
  });

  // Home, End, and Delete on open tabs.
  await openPopup(page, "tab_search");
  await expect(rows).toHaveCount(4);
  await input.press("End");
  await expect(rows.nth(3)).toHaveClass(/selected/);
  await expect(input).toHaveAttribute("aria-activedescendant", "tab-search-opt-3");
  await input.press("Home");
  await expect(rows.nth(0)).toHaveClass(/selected/);
  await expect(input).toHaveAttribute("aria-activedescendant", "tab-search-opt-0");
  await input.press("Delete");
  expect(await page.evaluate(() => window.__mock.last("tabs.close"))).toEqual({ id: 1 });
  await expect(rows).toHaveCount(3);
});

test("private tab search never requests ordinary history", async ({ page }) => {
  const errors = await openPopup(page, "tab_search", {}, {
    "tabs.list": { private: true, tabs: [{ id: 5, title: "Private notes" }] },
  });
  const input = page.getByRole("combobox", { name: "Search private tabs" });
  await input.fill("notes");
  await expect(page.getByRole("option")).toContainText("Private notes");
  await input.fill("docs.rs");
  await expect(page.locator(".tab-search-list .empty")).toBeVisible();
  expect(await page.evaluate(() => window.__mock.count("history.query"))).toBe(0);
  expect(errors).toEqual([]);
});

test("tab search coalesces changes while history is busy", async ({ page }) => {
  const errors = await openPopup(page, "tab_search", {}, { "history.query": [defaults["history.query"][1]] });
  await page.locator(".tab-search-input").evaluate((field) => {
    for (const value of ["d", "do", "doc", "docs.rs"]) {
      field.value = value;
      field.dispatchEvent(new Event("input", { bubbles: true }));
    }
  });
  await expect(page.locator(".tab-search-list .menu-item")).toContainText("Docs.rs");
  const queries = await page.evaluate(() =>
    window.__mock.calls.filter(call => call.cmd === "history.query").map(call => call.args.text)
  );
  expect(queries).toEqual(["d", "docs.rs"]);
  expect(errors).toEqual([]);
});

test("tab search cannot open a stale history match while the new query is pending", async ({ page }) => {
  const errors = await openPopup(page, "tab_search", {}, { "history.query": [defaults["history.query"][1]] });
  const input = page.locator(".tab-search-input");
  await input.fill("docs.rs");
  await expect(page.locator(".tab-search-list .menu-item")).toHaveCount(1);
  // Dispatch both events in one turn, before the next host reply can arrive.
  await input.evaluate((field) => {
    window.__mock.fixtures["history.query"] = [];
    field.value = "docs";
    field.dispatchEvent(new Event("input", { bubbles: true }));
    field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
  });
  expect(await page.evaluate(() => window.__mock.count("tabs.open"))).toBe(0);
  await expect(page.locator(".tab-search-list .empty")).toBeVisible();
  await expect(input).not.toHaveAttribute("aria-activedescendant", /.+/);
  expect(errors).toEqual([]);
});

test("tab menu can move a tab into a proxy container", async ({ page }) => {
  await openPopup(page, "tab_menu", tabMenu(2));
  await page.locator(".menu-item", { hasText: "Amsterdam SOCKS" }).click();
  expect(await page.evaluate(() => window.__mock.last("tabs.set_proxy"))).toEqual({ id: 2, proxy_id: 8 });
});

test("the tab menu offers to close other tabs only when there are some it would close", async ({ page }) => {
  const others = (page) => page.locator(".menu-item", { hasText: "Close other tabs" });
  const right = (page) => page.locator(".menu-item", { hasText: "Close tabs to the right" });
  // The last of four tabs: none to its right.
  await openPopup(page, "tab_menu", tabMenu(4));
  await expect(right(page)).toBeDisabled();
  await expect(others(page)).toBeEnabled();
  // One in the middle: both.
  await openPopup(page, "tab_menu", tabMenu(2));
  await expect(right(page)).toBeEnabled();
  await expect(others(page)).toBeEnabled();
  await right(page).click();
  expect(await page.evaluate(() => window.__mock.last("tabs.close_right"))).toEqual({ id: 2 });
  // Pinned tabs are never closed this way: with only pinned ones beside it,
  // a tab has none to close...
  await openPopup(page, "tab_menu", tabMenu(3, { can_close_others: false, can_close_right: false }));
  await expect(right(page)).toBeDisabled();
  await expect(others(page)).toBeDisabled();
  // ...while a pinned tab has the unpinned ones to close.
  await openPopup(page, "tab_menu", tabMenu(1));
  await expect(right(page)).toBeEnabled();
  await expect(others(page)).toBeEnabled();
});

test("the tab menu's Pin and Mute rows read and toggle the tab's own state", async ({ page }) => {
  // "Pin" matches inside "Unpin", and "Mute tab" inside "Unmute tab" - exact
  // text, not a plain hasText: substring, tells the two rows apart.
  const row = (page, text) => page.locator(".menu-item", { hasText: new RegExp(`^${text}$`) });

  // Tab 2 starts unpinned and unmuted (it is only audible, which is not
  // the same thing - the row goes by muted, not by whether it is heard).
  await openPopup(page, "tab_menu", tabMenu(2));
  await expect(row(page, "Unpin")).toHaveCount(0);
  await row(page, "Pin").click();
  expect(await page.evaluate(() => window.__mock.last("tabs.pin"))).toEqual({ id: 2, pinned: true });
  await openPopup(page, "tab_menu", tabMenu(2));
  await expect(row(page, "Unmute tab")).toHaveCount(0);
  await row(page, "Mute tab").click();
  expect(await page.evaluate(() => window.__mock.last("tabs.mute"))).toEqual({ id: 2, muted: true });

  // Tab 1 starts pinned: the row reads, and acts, the other way around.
  await openPopup(page, "tab_menu", tabMenu(1));
  await expect(row(page, "Pin")).toHaveCount(0);
  await row(page, "Unpin").click();
  expect(await page.evaluate(() => window.__mock.last("tabs.pin"))).toEqual({ id: 1, pinned: false });

  // A tab already muted offers to unmute it instead, and says so.
  await openPopup(page, "tab_menu", tabMenu(3, { muted: true }));
  await expect(row(page, "Mute tab")).toHaveCount(0);
  await row(page, "Unmute tab").click();
  expect(await page.evaluate(() => window.__mock.last("tabs.mute"))).toEqual({ id: 3, muted: false });
});

const PIXEL = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

test("a folder of bookmarks opens the folders inside it in place", async ({ page }) => {
  const children = [
    { id: 30, title: "Projects", url: null, is_folder: true, favicon: null },
    { id: 20, title: "Tracker", url: "https://tracker.example/", is_folder: false, favicon: PIXEL },
    { id: 21, title: "Wiki", url: "https://wiki.example/", is_folder: false, favicon: null },
  ];
  const errors = await openPopup(page, "bookmark_folder", { id: 11 }, { "bookmarks.children": children });
  const last = (cmd) => page.evaluate((name) => window.__mock.last(name), cmd);
  await expect(page.locator(".menu-item")).toHaveCount(3);
  await expect(page.locator(".menu-item img.favicon")).toHaveCount(1);
  await expect(page.locator(".menu-item .favicon.letter")).toHaveCount(1);
  expect(await last("bookmarks.children")).toEqual({ id: 11, offset: 0 });

  // Into the folder and back.
  const sizes = await page.evaluate(() => window.__mock.count("overlay.resize"));
  await page.locator(".menu-item", { hasText: "Projects" }).click();
  await expect(page.locator(".bm-back")).toHaveText("Projects");
  expect(await last("bookmarks.children")).toEqual({ id: 30, offset: 0 });
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.resize"))).toBeGreaterThan(sizes);
  await page.locator(".bm-back").click();
  await expect(page.locator(".bm-back")).toHaveCount(0);
  expect(await last("bookmarks.children")).toEqual({ id: 11, offset: 0 });
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(0);

  await page.locator(".menu-item", { hasText: "Tracker" }).click();
  expect(await last("tabs.open")).toEqual({ url: "https://tracker.example/", disposition: "current" });
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(1);
  await page.locator(".menu-item", { hasText: "Wiki" }).click({ button: "middle" });
  expect(await last("tabs.open")).toEqual({ url: "https://wiki.example/", disposition: "background" });
  expect(errors).toEqual([]);
});

test("the chevron of the bookmarks bar lists only what did not fit on the bar", async ({ page }) => {
  await openPopup(page, "bookmark_folder", { id: 1, skip: 1 });
  await expect(page.locator(".menu-item")).toHaveCount(1);
  await expect(page.locator(".menu-item .label")).toHaveText("Wiki");
});

test("a folder of bookmarks can be driven with the keyboard, also once a folder inside it is entered", async ({ page }) => {
  const children = [
    { id: 30, title: "Projects", url: null, is_folder: true, favicon: null },
    { id: 20, title: "Tracker", url: "https://tracker.example/", is_folder: false, favicon: null },
    { id: 21, title: "Wiki", url: "https://wiki.example/", is_folder: false, favicon: null },
  ];
  const errors = await openPopup(page, "bookmark_folder", { id: 11 }, { "bookmarks.children": children });
  const selected = page.locator(".menu-item.selected .label");
  await page.keyboard.press("ArrowDown");
  await expect(selected).toHaveText("Projects");
  await page.keyboard.press("ArrowDown");
  await expect(selected).toHaveText("Tracker");
  await page.keyboard.press("ArrowUp");
  await expect(selected).toHaveText("Projects");
  // Into the folder: its rows are new, and the arrows start from the top.
  await page.keyboard.press("Enter");
  expect(await page.evaluate(() => window.__mock.last("bookmarks.children"))).toEqual({ id: 30, offset: 0 });
  await expect(page.locator(".bm-back")).toHaveText("Projects");
  await expect(selected).toHaveCount(0);
  await page.keyboard.press("ArrowDown");
  await expect(selected).toHaveText("Projects"); // the row that leads back
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await expect(selected).toHaveText("Tracker");
  await page.keyboard.press("Enter");
  expect(await page.evaluate(() => window.__mock.last("tabs.open"))).toEqual({ url: "https://tracker.example/", disposition: "current" });
  // Up from the top goes round to the bottom, in the chevron's list too.
  await openPopup(page, "bookmark_folder", { id: 1, skip: 1 });
  await page.keyboard.press("ArrowUp");
  await expect(selected).toHaveText("Wiki");
  expect(errors).toEqual([]);
});

test("repeated Enter while loading a bookmark folder still leaves one step back", async ({ page }) => {
  const parentRows = [{ id: 30, title: "Projects", url: null, is_folder: true }];
  const folderRows = [{ id: 20, title: "Tracker", url: "https://tracker.example/", is_folder: false }];
  const errors = await openPopup(page, "bookmark_folder", { id: 11 }, { "bookmarks.children": parentRows });
  await page.evaluate((folderRows) => {
    const post = window.ipc.postMessage;
    window.__folderReplies = [];
    window.ipc.postMessage = (text) => {
      const message = JSON.parse(text);
      if (message.cmd !== "bookmarks.children" || message.args.id !== 30) return post(text);
      window.__folderReplies.push(() => window["__vb_" + message.t]({
        id: message.id, ok: true, data: { items: folderRows, next_offset: null, icons: {} },
      }));
    };
  }, folderRows);

  await page.keyboard.press("Home");
  await page.keyboard.press("Enter");
  await page.keyboard.press("Enter");
  const requests = await page.evaluate(() => {
    const replies = window.__folderReplies.splice(0);
    replies.forEach((reply) => reply());
    return replies.length;
  });
  expect(requests).toBe(1);

  await expect(page.locator(".bm-back")).toHaveText("Projects");
  await expect(page.getByText("Tracker", { exact: true })).toBeVisible();
  await page.keyboard.press("Home");
  await page.keyboard.press("Enter");
  await expect(page.locator(".bm-back")).toHaveCount(0);
  await expect(page.getByText("Projects", { exact: true })).toBeVisible();
  expect(await page.evaluate(() => window.__mock.last("bookmarks.children"))).toEqual({ id: 11, offset: 0 });
  expect(errors).toEqual([]);
});

test("the arrows are left to the fields once a bookmark's menu turns into its editor", async ({ page }) => {
  await openPopup(page, "bookmark_menu", { id: 20 });
  await page.keyboard.press("ArrowDown");
  await expect(page.locator(".menu-item.selected")).toHaveText("Open in new tab");
  await page.getByText("Edit…").click();
  const folder = page.locator(".bubble select.select");
  await expect(folder).toHaveValue("11");
  await folder.focus();
  await page.keyboard.press("ArrowDown");
  await expect(folder).toHaveValue("2");
});

test("a long folder of bookmarks scrolls inside the popup", async ({ page }) => {
  const children = Array.from({ length: 80 }, (_, index) => ({
    id: 200 + index,
    title: `A bookmark with quite a long title, number ${index}, that would make the menu very wide`,
    url: `https://site${index}.example/`,
    is_folder: false,
    favicon: null,
  }));
  await openPopup(page, "bookmark_folder", { id: 11 }, { "bookmarks.children": children });
  const size = await page.evaluate(() => window.__mock.last("overlay.resize"));
  expect(size.height).toBeLessThanOrEqual(600);
  expect(size.width).toBeLessThanOrEqual(362);
  const scrolls = await page.evaluate(() => {
    const menu = document.querySelector(".bm-menu");
    return menu.scrollHeight > menu.clientHeight && menu.scrollWidth <= menu.clientWidth;
  });
  expect(scrolls).toBe(true);
});

test("the menu of a bookmark opens, edits and removes it", async ({ page }) => {
  const errors = await openPopup(page, "bookmark_menu", { id: 20 });
  const last = (cmd) => page.evaluate((name) => window.__mock.last(name), cmd);
  expect(await last("bookmarks.item")).toEqual({ id: 20 });
  await page.getByText("Open in new tab").click();
  expect(await last("tabs.open")).toEqual({ url: "https://tracker.example/", disposition: "foreground" });
  await page.getByText("Open in background tab").click();
  expect(await last("tabs.open")).toEqual({ url: "https://tracker.example/", disposition: "background" });
  await page.getByText("All bookmarks").click();
  expect(await last("tabs.open")).toEqual({ url: "velocity://bookmarks", disposition: "foreground" });
  await page.locator(".menu-item.danger").click();
  expect(await last("bookmarks.remove")).toEqual({ id: 20 });

  // "Edit" turns the menu into the editor of that bookmark.
  await page.getByText("Edit…").click();
  const name = page.locator(".bubble input.input");
  await expect(name).toHaveValue("Tracker");
  await expect(page.locator(".bubble select.select")).toHaveValue("11");
  await name.fill("Bug tracker");
  await page.locator(".bubble select.select").selectOption("2");
  await page.getByText("Done").click();
  expect(await last("bookmarks.update")).toEqual({ id: 20, title: "Bug tracker", parent_id: 2 });
  expect(errors).toEqual([]);
});

test("a delayed bookmark editor cannot replace a newer menu", async ({ page }) => {
  const errors = await openPopup(page, "bookmark_menu", { id: 20 });
  await page.evaluate(() => {
    const post = window.ipc.postMessage;
    window.ipc.postMessage = (text) => {
      const message = JSON.parse(text);
      if (message.cmd !== "bookmarks.folders") return post(text);
      window.__replyToBookmarkEditor = () => window["__vb_" + message.t]({
        id: message.id, ok: true, data: window.__mock.fixtures["bookmarks.folders"],
      });
    };
  });
  await page.getByText("Edit…").click();
  await expect.poll(() => page.evaluate(() => typeof window.__replyToBookmarkEditor)).toBe("function");
  await page.evaluate(() => window.__mock.emit("overlay.show", {
    kind: "main_menu", data: {}, generation: 18, max_width: 360, max_height: 180, anchor_width: 0,
  }));
  const mainMenu = page.locator(".main-menu");
  await expect(mainMenu).toBeVisible();

  await page.evaluate(() => window.__replyToBookmarkEditor());
  await expect(mainMenu).toBeVisible();
  await expect(page.locator(".bubble input.input")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("the menu of a folder on the bar leads to the bookmarks manager", async ({ page }) => {
  await openPopup(page, "bookmark_menu", { id: 11 }, {
    "bookmarks.item": { id: 11, parent_id: 1, position: 1, is_folder: true, title: "Work", url: null, created_at: 1 },
  });
  await expect(page.locator(".menu-item")).toHaveCount(1);
  await expect(page.locator(".menu-item")).toHaveText("All bookmarks");
});

test("bookmark bubble edits and removes the bookmark", async ({ page }) => {
  await openPopup(page, "bookmark");
  await expect(page.locator(".bubble-title")).toContainText("Bookmark added");
  await page.locator(".bubble input").fill("Rust");
  await page.locator(".bubble select").selectOption("11");
  await page.getByText("Done").click();
  expect(await page.evaluate(() => window.__mock.last("bookmarks.update"))).toEqual({ id: 55, title: "Rust", parent_id: 11 });
});

test("the bookmark bubble has the buttons of the other popups, and the star in the accent colour", async ({ page }) => {
  const look = (locator) =>
    locator.evaluate((node) => {
      const style = getComputedStyle(node);
      return {
        height: node.getBoundingClientRect().height,
        font: style.fontSize,
        border: `${style.borderTopWidth} ${style.borderTopStyle} ${style.borderTopColor}`,
        background: style.backgroundColor,
      };
    });
  // A plain action of another popup, for comparison.
  await openPopup(page, "downloads");
  const plain = await look(page.locator(".bubble-actions .btn"));
  const errors = await openPopup(page, "bookmark");
  const remove = page.locator('.bubble-actions [data-action="remove"]');
  const done = page.locator('.bubble-actions [data-action="done"]');
  await expect(remove).toHaveText("Remove");
  await expect(done).toHaveText("Done");
  // The removal is a plain bordered button, like the others'; "Done" is the
  // filled one, of the same size.
  expect(await look(remove)).toEqual(plain);
  await expect(done).toHaveClass(/primary/);
  const filled = await look(done);
  expect([filled.height, filled.font]).toEqual([plain.height, plain.font]);
  // The star is filled, in the accent colour.
  const star = page.locator(".bubble-title svg.icon");
  await expect(star).toHaveClass(/filled/);
  const colours = await star.evaluate((node) => {
    const probe = document.createElement("span");
    probe.style.color = "var(--accent-text)";
    document.body.appendChild(probe);
    const accent = getComputedStyle(probe).color;
    probe.remove();
    return [getComputedStyle(node).color, accent];
  });
  expect(colours[0]).toBe(colours[1]);
  await done.click();
  expect(await page.evaluate(() => window.__mock.last("bookmarks.update"))).toEqual({ id: 55, title: "Rust Programming Language", parent_id: 1 });
  expect(errors).toEqual([]);
});

test("downloads popup lists transfers with progress", async ({ page }) => {
  const errors = await openPopup(page, "downloads");
  await expect(page.locator(".dl-item")).toHaveCount(2);
  const running = page.locator(".dl-item").first();
  await expect(running.locator(".dl-bar span")).toHaveAttribute("style", /width: 50%/);
  // The state in words, as on the downloads page.
  await expect(running.locator(".sub")).toHaveText("512\u00a0KB of 1\u00a0MB");
  // A program that is still downloading is not flagged yet.
  await expect(running.locator(".icon.risky")).toHaveCount(0);
  await running.getByRole("button", { name: "Pause" }).click();
  expect(await page.evaluate(() => window.__mock.last("downloads.pause"))).toEqual({ id: 1 });
  await running.getByRole("button", { name: "Cancel" }).click();
  expect(await page.evaluate(() => window.__mock.last("downloads.cancel"))).toEqual({ id: 1 });
  expect(errors).toEqual([]);
});

const DOWNLOADS = [
  { id: 1, url: "https://example.com/VirtualBox.exe", path: "C:\\Users\\me\\Downloads\\VirtualBox.exe", mime: "", total_bytes: -1, received_bytes: 0, state: "in_progress", danger: "executable", error: null, started_at: 1, ended_at: null },
  { id: 2, url: "https://example.com/archive.zip", path: "C:\\Users\\me\\Downloads\\archive.zip", mime: "application/zip", total_bytes: 1048576, received_bytes: 524288, state: "paused", danger: "safe", error: null, started_at: 1, ended_at: null },
  { id: 3, url: "https://example.com/setup.msi", path: "C:\\Users\\me\\Downloads\\setup.msi", mime: "", total_bytes: 3048576, received_bytes: 1000, state: "interrupted", danger: "executable", error: "browser_closed", started_at: 1, ended_at: 2 },
  { id: 4, url: "https://example.com/data.bin", path: "C:\\Users\\me\\Downloads\\data.bin", mime: "", total_bytes: -1, received_bytes: 4096, state: "interrupted", danger: "safe", error: "interrupt_reason_12", started_at: 1, ended_at: 2 },
  { id: 5, url: "https://example.com/tool.exe", path: "C:\\Users\\me\\Downloads\\tool.exe", mime: "", total_bytes: 904800, received_bytes: 904800, state: "completed", danger: "executable", error: null, started_at: 1, ended_at: 2 },
  { id: 6, url: "https://example.com/photo.jpg", path: "C:\\Users\\me\\Downloads\\photo.jpg", mime: "image/jpeg", total_bytes: 204800, received_bytes: 204800, state: "completed", danger: "safe", error: null, started_at: 1, ended_at: 2 },
];

test("downloads popup says in words what each download is doing", async ({ page }) => {
  const errors = await openPopup(page, "downloads", {}, { "downloads.list": DOWNLOADS });
  const rows = page.locator(".dl-item");
  await expect(rows).toHaveCount(6);
  // Nothing received yet, size unknown: starting, with a moving stripe and
  // no warning sign.
  await expect(rows.nth(0).locator(".sub")).toHaveText("Starting…");
  await expect(rows.nth(0).locator(".dl-bar")).toHaveClass(/indeterminate/);
  await expect(rows.nth(0).locator(".icon.risky")).toHaveCount(0);
  // Paused: said so, and it can be resumed.
  await expect(rows.nth(1).locator(".sub")).toHaveText("Paused · 512\u00a0KB of 1\u00a0MB");
  await rows.nth(1).getByRole("button", { name: "Resume" }).click();
  expect(await page.evaluate(() => window.__mock.last("downloads.resume"))).toEqual({ id: 2 });
  // Failed: why, in words, not the engine's code.
  await expect(rows.nth(2).locator(".sub")).toHaveText("Failed: browser closed");
  await expect(rows.nth(2).locator(".sub")).toHaveClass(/failed/);
  await expect(rows.nth(3).locator(".sub")).toHaveText("Failed: network error");
  await expect(rows.nth(2).locator(".icon.risky")).toHaveCount(0);
  // Only a finished program carries the warning sign, and says why.
  await expect(rows.nth(4).locator(".icon.risky")).toHaveCount(1);
  await expect(rows.nth(4).locator(".sub")).toHaveText(/^Can run programs · 884 KB · /);
  await expect(rows.nth(5).locator(".icon.risky")).toHaveCount(0);
  // Every row's buttons line up with the others'.
  const rights = await page.locator(".dl-item .icon-btn:last-child").evaluateAll((nodes) => nodes.map((node) => Math.round(node.getBoundingClientRect().right)));
  expect(new Set(rights).size).toBe(1);
  expect(errors).toEqual([]);
});

test("downloads popup tells a download the network stopped from one the user paused", async ({ page }) => {
  const errors = await openPopup(page, "downloads", {}, {
    "downloads.list": [
      { id: 1, url: "https://example.com/big.iso", path: "C:\\Users\\me\\Downloads\\big.iso", mime: "", total_bytes: 1048576, received_bytes: 524288, state: "paused", danger: "safe", error: "interrupt_reason_12", started_at: 1, ended_at: null },
      { id: 2, url: "https://example.com/stream", path: "C:\\Users\\me\\Downloads\\stream.bin", mime: "", total_bytes: -1, received_bytes: 4096, state: "paused", danger: "safe", error: "interrupt_reason_999", started_at: 1, ended_at: null },
      { id: 3, url: "https://example.com/archive.zip", path: "C:\\Users\\me\\Downloads\\archive.zip", mime: "", total_bytes: 1048576, received_bytes: 524288, state: "paused", danger: "safe", error: null, started_at: 1, ended_at: null },
    ],
  });
  const rows = page.locator(".dl-item");
  // Stopped by the engine: why, in words, as a failure - and it can still
  // be resumed or cancelled.
  await expect(rows.nth(0).locator(".sub")).toHaveText("Interrupted: network error · 512\u00a0KB of 1\u00a0MB");
  await expect(rows.nth(0).locator(".sub")).toHaveClass(/failed/);
  await rows.nth(0).getByRole("button", { name: "Resume" }).click();
  expect(await page.evaluate(() => window.__mock.last("downloads.resume"))).toEqual({ id: 1 });
  await expect(rows.nth(0).getByRole("button", { name: "Cancel" })).toBeVisible();
  // A reason without words still says it was interrupted, not paused.
  await expect(rows.nth(1).locator(".sub")).toHaveText("Interrupted · 4\u00a0KB received");
  await expect(page.locator(".dl-item .sub")).not.toContainText(["interrupt_reason"]);
  // Paused by the user: a pause, not a failure.
  await expect(rows.nth(2).locator(".sub")).toHaveText("Paused · 512\u00a0KB of 1\u00a0MB");
  await expect(rows.nth(2).locator(".sub")).not.toHaveClass(/failed/);
  expect(errors).toEqual([]);
});

test("downloads popup keeps an initial list error visible and can retry", async ({ page }) => {
  await installMockHost(page, { "downloads.list": { __error: { code: "busy", message: "test storage error" } } });
  await page.goto("/overlay.html?theme=dark&lang=en");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() => window.__mock.emit("overlay.show", {
    kind: "downloads", data: {}, generation: 7, max_width: 900, max_height: 600, anchor_width: 640,
  }));
  const retry = page.getByRole("button", { name: "Retry", exact: true });
  await expect(page.getByRole("status")).toHaveText("Could not load downloads.");
  await expect(retry).toBeVisible();
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(0);
  await page.evaluate(items => { window.__mock.fixtures["downloads.list"] = items; }, DOWNLOADS);
  await retry.press("Enter");
  await expect(page.locator(".dl-item")).toHaveCount(DOWNLOADS.length);
  await expect(page.getByRole("button", { name: "All downloads" })).toBeFocused();
  expect(await page.evaluate(() => window.__mock.count("downloads.list"))).toBe(2);
});

test("a full transfer waits for CEF completion without offering a nonexistent review dialog", async ({ page }) => {
  const errors = await openPopup(page, "downloads", {}, {
    "downloads.list": [
      { id: 7, url: "https://example.com/velocity.exe", path: "C:\\Users\\me\\Downloads\\velocity.exe", mime: "", total_bytes: 11811328, received_bytes: 11811328, state: "in_progress", danger: "executable", error: null, started_at: 1, ended_at: null },
    ],
  });
  const row = page.locator(".dl-item").first();
  await expect(row.locator(".sub")).toHaveText("Finishing · 11.3\u00a0MB");
  await expect(row.getByRole("button", { name: "Review and keep" })).toHaveCount(0);
  await expect(row.getByRole("button", { name: "Pause" })).toHaveCount(0);
  await expect(row.locator("button")).toHaveCount(1);
  await expect(row.getByRole("button", { name: "Cancel" })).toBeVisible();
  expect(errors).toEqual([]);
});

test("downloads popup asks before opening a file that can run programs", async ({ page }) => {
  const errors = await openPopup(page, "downloads", {}, {
    "downloads.list": DOWNLOADS,
    "downloads.open": { __error: { code: "confirm_required", message: "this file type can run programs; confirm before opening" } },
  });
  const program = page.locator(".dl-item").nth(4);
  await program.getByRole("button", { name: "Open" }).click();
  const confirm = page.locator(".dl-confirm");
  await expect(confirm).toContainText("This file can run programs. Open it only if you trust its source.");
  expect(await page.evaluate(() => window.__mock.last("downloads.open"))).toEqual({ id: 5 });
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(0);
  // The yes is sent as such; a moved file is reported in the row.
  await page.evaluate(() => (window.__mock.fixtures["downloads.open"] = { __error: { code: "file_missing", message: "the file is no longer there" } }));
  await confirm.locator('[data-action="open-anyway"]').click();
  expect(await page.evaluate(() => window.__mock.last("downloads.open"))).toEqual({ id: 5, confirmed: true });
  await expect(page.locator(".dl-confirm")).toHaveCount(0);
  await expect(program.locator(".sub")).toHaveText("The file was moved or deleted");
  expect(errors).toEqual([]);
});

test("downloads keyboard confirmation focuses Cancel and restores Open", async ({ page }) => {
  await openPopup(page, "downloads", {}, {
    "downloads.list": DOWNLOADS,
    "downloads.open": { __error: { code: "confirm_required", message: "confirm before opening" } },
  });
  const open = page.locator('.dl-item[data-id="5"]').getByRole("button", { name: "Open", exact: true });
  await open.press("Enter");
  const confirm = page.locator(".dl-confirm");
  await expect(confirm.getByRole("button", { name: "Cancel", exact: true })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(confirm).toHaveCount(0);
  await expect(open).toBeFocused();
  expect(await page.evaluate(() => window.__mock.count("downloads.open"))).toBe(1);
  expect(await page.evaluate(() => window.__mock.last("downloads.open"))).toEqual({ id: 5 });
});

test("downloads confirmation does not move focus from another action", async ({ page }) => {
  await openPopup(page, "downloads", {}, { "downloads.list": DOWNLOADS });
  await page.evaluate(() => {
    const post = window.ipc.postMessage.bind(window.ipc);
    window.ipc.postMessage = (text) => {
      const message = JSON.parse(text);
      if (message.cmd !== "downloads.open") return post(text);
      window.finishDownloadOpen = () => window["__vb_" + message.t]({
        id: message.id, ok: false, error: { code: "confirm_required", message: "confirm before opening" },
      });
    };
  });
  const row = page.locator('.dl-item[data-id="5"]');
  await row.getByRole("button", { name: "Open", exact: true }).press("Enter");
  const show = row.getByRole("button", { name: "Show in folder", exact: true });
  await show.focus();
  await page.evaluate(() => window.finishDownloadOpen());
  await expect(page.locator(".dl-confirm")).toBeVisible();
  await expect(show).toBeFocused();
});

test("a late download open does not close its replacement popup", async ({ page }) => {
  const errors = await openPopup(page, "downloads", {}, { "downloads.list": DOWNLOADS });
  await page.evaluate(() => {
    const post = window.ipc.postMessage.bind(window.ipc);
    window.ipc.postMessage = (text) => {
      const message = JSON.parse(text);
      if (message.cmd !== "downloads.open") return post(text);
      window.finishDownloadOpen = () => window["__vb_" + message.t]({ id: message.id, ok: true, data: null });
    };
  });
  await page.locator(".dl-item").nth(5).getByRole("button", { name: "Open" }).click();
  await page.evaluate(() => window.__mock.emit("overlay.show", {
    kind: "main_menu", data: { zoom: 1.1, web_page: true }, generation: 8,
    max_width: 900, max_height: 600, anchor_width: 640,
  }));
  await expect(page.getByText("New private window")).toBeVisible();
  await page.evaluate(async () => { window.finishDownloadOpen(); await Promise.resolve(); });
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(0);
  await expect(page.getByText("New private window")).toBeVisible();
  expect(errors).toEqual([]);
});

test("downloads popup closes once a file is opened", async ({ page }) => {
  await openPopup(page, "downloads", {}, { "downloads.list": DOWNLOADS });
  await page.locator(".dl-item").nth(5).getByRole("button", { name: "Open" }).click();
  expect(await page.evaluate(() => window.__mock.last("downloads.open"))).toEqual({ id: 6 });
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.close"))).toBe(1);
});

test("downloads popup takes a failed or cancelled download off the list", async ({ page }) => {
  const cancelled = { ...DOWNLOADS[5], id: 7, path: "C:\\Users\\me\\Downloads\\photos.7z", state: "cancelled", received_bytes: 4096, ended_at: 2 };
  const errors = await openPopup(page, "downloads", {}, { "downloads.list": [...DOWNLOADS, cancelled], "downloads.remove": null });
  const rows = page.locator(".dl-item");
  await expect(rows).toHaveCount(7);
  // Only the failed and the cancelled ones; a running, paused or finished
  // download has its own buttons.
  const removable = await rows.evaluateAll((nodes) => nodes.filter((node) => node.querySelector('[data-action="remove"]')).map((node) => Number(node.dataset.id)));
  expect(removable).toEqual([3, 4, 7]);
  const remove = rows.nth(2).getByRole("button", { name: "Remove from list" });
  await expect(remove).toHaveAttribute("title", "Remove from list");
  // In line with the other rows' last buttons.
  const rights = await page.locator(".dl-item .icon-btn:last-child").evaluateAll((nodes) => nodes.map((node) => Math.round(node.getBoundingClientRect().right)));
  expect(new Set(rights).size).toBe(1);
  // Taken off at once; the host knows the popup's size (told again if it
  // changed); it stays open.
  await remove.click();
  expect(await page.evaluate(() => window.__mock.last("downloads.remove"))).toEqual({ id: 3 });
  await expect(rows).toHaveCount(6);
  await expect(page.locator('.dl-item[data-id="3"]')).toHaveCount(0);
  await expect
    .poll(() =>
      page.evaluate(() => {
        const rect = document.querySelector(".popup").getBoundingClientRect();
        const told = window.__mock.last("overlay.resize");
        return told.height === Math.ceil(rect.height) && told.width === Math.ceil(rect.width);
      })
    )
    .toBe(true);
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(0);
  // A failure is said in the row, in words of the interface.
  await page.evaluate(() => (window.__mock.fixtures["downloads.remove"] = { __error: { code: "invalid_argument", message: "the download is still running" } }));
  await page.locator('.dl-item[data-id="7"]').getByRole("button", { name: "Remove from list" }).click();
  await expect(page.locator('.dl-item[data-id="7"] .sub')).toHaveText((await words(page))["error.generic"]);
  await expect(page.locator('.dl-item[data-id="7"] .sub')).toHaveClass(/failed/);
  expect(errors).toEqual([]);
});

test("shield popup toggles protection for the site", async ({ page }) => {
  await openPopup(page, "shield");
  await expect(page.locator(".bubble")).toContainText("www.rust-lang.org");
  await page.locator(".switch").click();
  expect(await page.evaluate(() => window.__mock.last("privacy.set_site_protection"))).toEqual({
    host: "www.rust-lang.org",
    protect: false,
  });
});

test("shield popup clears the data of the current site only", async ({ page }) => {
  await openPopup(page, "shield");
  await page.getByRole("button", { name: "Clear site data" }).click();
  expect(await page.evaluate(() => window.__mock.last("privacy.clear_site"))).toEqual({ host: "www.rust-lang.org" });
});

test("the shield says when blocking is off for the site, and follows its switch", async ({ page }) => {
  const site = (changes) => ({ "privacy.site_state": { ...defaults["privacy.site_state"], ...changes } });
  const errors = await openPopup(page, "shield", {}, site({ protection: false }));
  const shield = await iconPaths(page, "shield");
  const checked = await iconPaths(page, "shield-check");
  const title = page.locator(".bubble-title");
  const adblock = page.locator(".kv dd").last();
  // Switched off for this site: the plain shield, as on the toolbar, and
  // ad blocking is said to be off here.
  await expect(page.locator(".switch input")).not.toBeChecked();
  expect(await drawnIcon(title)).toEqual(shield);
  await expect(adblock).toHaveText("Off on this site");
  // Switched on, as the host answers: the checked shield, and on.
  const answer = (protection) =>
    page.evaluate((on) => (window.__mock.fixtures["privacy.set_site_protection"] = { host: "www.rust-lang.org", protection: on }), protection);
  const sizes = await page.evaluate(() => window.__mock.count("overlay.resize"));
  await answer(true);
  await page.locator(".switch").click();
  expect(await page.evaluate(() => window.__mock.last("privacy.set_site_protection"))).toEqual({ host: "www.rust-lang.org", protect: true });
  await expect(adblock).toHaveText("On");
  expect(await drawnIcon(title)).toEqual(checked);
  expect(await page.evaluate(() => window.__mock.count("overlay.resize"))).toBeGreaterThanOrEqual(sizes);
  // And off again.
  await answer(false);
  await page.locator(".switch").click();
  await expect(adblock).toHaveText("Off on this site");
  expect(await drawnIcon(title)).toEqual(shield);

  // Blocking off everywhere: off, and the switch of one site cannot change that.
  await openPopup(page, "shield", {}, site({ protection: false, adblock_enabled: false }));
  await expect(adblock).toHaveText("Off");
  await expect(page.locator(".switch input")).toBeDisabled();
  expect(await drawnIcon(title)).toEqual(shield);
  // A protected site: as before.
  await openPopup(page, "shield");
  await expect(adblock).toHaveText("On");
  expect(await drawnIcon(title)).toEqual(checked);
  // In Russian.
  await installMockHost(page, site({ protection: false }));
  await page.goto("/overlay.html?theme=light&lang=ru");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() => window.__mock.emit("overlay.show", { kind: "shield", data: {}, generation: 2, max_width: 900, max_height: 600, anchor_width: 0 }));
  await expect(adblock).toHaveText("Выкл. на этом сайте");
  expect(errors).toEqual([]);
});

test("the shield's switch shows what the host did, not what was asked", async ({ page }) => {
  const title = page.locator(".bubble-title");
  const adblock = page.locator(".kv dd").last();
  const toggle = page.locator(".switch input");
  const asked = () => page.evaluate(() => window.__mock.count("privacy.set_site_protection"));
  // A subdomain of a site switched off as a whole: switched on, it stays
  // off, as the host answers.
  const errors = await openPopup(page, "shield", {}, {
    "privacy.site_state": { ...defaults["privacy.site_state"], host: "shop.example.com", protection: false },
    "privacy.set_site_protection": { host: "shop.example.com", protection: false },
  });
  const shield = await iconPaths(page, "shield");
  const checked = await iconPaths(page, "shield-check");
  await expect(toggle).not.toBeChecked();
  await page.locator(".switch").click();
  await expect.poll(asked).toBe(1);
  expect(await page.evaluate(() => window.__mock.last("privacy.set_site_protection"))).toEqual({ host: "shop.example.com", protect: true });
  await expect(toggle).not.toBeChecked();
  await expect(adblock).toHaveText("Off on this site");
  expect(await drawnIcon(title)).toEqual(shield);
  // A change the host refuses: the switch goes back, and nothing is said
  // to be off.
  await openPopup(page, "shield", {}, {
    "privacy.site_state": { ...defaults["privacy.site_state"], host: "[::1]", security: "insecure", protection: true },
    "privacy.set_site_protection": { __error: { code: "invalid_argument", message: "no site to change" } },
  });
  await expect(toggle).toBeChecked();
  await page.locator(".switch").click();
  await expect.poll(asked).toBe(1);
  await expect(toggle).toBeChecked();
  await expect(adblock).toHaveText("On");
  expect(await drawnIcon(title)).toEqual(checked);
  // The host's English stays in the console.
  await expect(page.locator(".bubble")).not.toContainText("no site to change");
  expect(errors).toEqual([]);
});

test("page menu: arrows focus and reveal commands in a short popup", async ({ page }) => {
  const requestId = 76;
  const items = Array.from({ length: 10 }, (_, index) => ({
    kind: "item", id: 33000 + index, label: `Command ${index + 1}`, enabled: index !== 1,
  }));
  const data = { request_id: requestId, items };
  const errors = await openPopup(page, "page_menu", data, {}, "ru");
  await page.evaluate((data) => window.__mock.emit("overlay.show", {
    kind: "page_menu", data, generation: 18, max_width: 250, max_height: 140, anchor_width: 0,
  }), data);
  const size = () => page.evaluate(() => window.__mock.last("overlay.resize"));
  await expect.poll(async () => (await size())?.generation).toBe(18);
  const { width, height } = await size();
  await page.setViewportSize({ width, height });

  const row = (index) => page.getByRole("menuitem", { name: `Command ${index}`, exact: true });
  await page.keyboard.press("Home");
  await expect(row(1)).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(row(3)).toBeFocused();
  await page.keyboard.press("End");
  await expect(row(10)).toBeFocused();
  await expect(row(10)).toBeInViewport({ ratio: 1 });
  await page.keyboard.press("Shift+Tab");
  await expect(row(9)).toBeFocused();
  await page.keyboard.press("Enter");
  await expect.poll(() => page.evaluate(() => window.__mock.last("contextmenu.select")))
    .toEqual({ request_id: requestId, id: 33008 });
  expect(errors).toEqual([]);
});

// Synthetic menu items only: owner decision 5fbb2ee removed Preview link from
// the default link context menu; this test guards overlay.close scoping.
test("page menu: choosing preview must not dismiss the new preview header", async ({ page }) => {
  const items = [{ kind: "item", label: "page_menu.peek", icon: "eye", enabled: true, custom: 0 }];
  const errors = await openPopup(page, "page_menu", { request_id: 48, items });
  await page.getByText("Preview link", { exact: true }).click();
  expect(await page.evaluate(() => window.__mock.last("contextmenu.select"))).toEqual({ request_id: 48, custom: 0 });
  // Rust closes the menu and opens the peek in the same IPC handler.
  // Any subsequent dismissal must be restricted to the old menu.
  expect(await page.evaluate(() => window.__mock.calls.filter(c => c.cmd === "overlay.close" && c.args.kind !== "page_menu"))).toEqual([]);
  expect(errors).toEqual([]);
});

// Synthetic menu items only: owner decision 5fbb2ee removed Open link through
// proxy from the default link context menu; this test guards custom vs engine replies.
test("page menu: the browser's entries and the engine's answer differently", async ({ page }) => {
  const items = [
    { kind: "item", label: "Open link in new tab", icon: "tab", hint: "", enabled: true, checked: null, id: null, custom: 0 },
    { kind: "item", label: "Open link in private window", icon: "private", hint: "", enabled: true, checked: null, id: null, custom: 1 },
    { kind: "title", label: "Open link through proxy", icon: "", hint: "", enabled: false, checked: null, id: null, custom: null },
    { kind: "item", label: "Frankfurt 1", icon: "proxy", hint: "", enabled: true, checked: null, id: null, custom: 2 },
    { kind: "separator", label: "", icon: "", hint: "", enabled: false, checked: null, id: null, custom: null },
    { kind: "item", label: "Copy link", icon: "link", hint: "", enabled: true, checked: null, id: 50151, custom: null },
    { kind: "item", label: "Check spelling", icon: "dot", hint: "", enabled: true, checked: true, id: 50200, custom: null },
    { kind: "item", label: "Paste", icon: "copy", hint: "Ctrl+V", enabled: false, checked: null, id: 50102, custom: null },
  ];
  const errors = await openPopup(page, "page_menu", { request_id: 42, items });
  await expect(page.locator(".menu-item")).toHaveCount(6);
  await expect(page.locator(".menu-title")).toHaveText("Open link through proxy");
  await expect(page.locator(".menu-sep")).toHaveCount(1);
  await expect(page.locator(".menu-item", { hasText: "Paste" })).toBeDisabled();
  await expect(page.locator(".menu-item", { hasText: "Paste" }).locator(".hint")).toHaveText("Ctrl+V");
  await expect(page.locator(".menu-item", { hasText: "Check spelling" }).locator(".check-mark")).toHaveCount(1);

  // One of the browser's own entries: answered by its index, no engine id.
  await page.locator(".menu-item", { hasText: "Frankfurt 1" }).click();
  expect(await page.evaluate(() => window.__mock.last("contextmenu.select"))).toEqual({ request_id: 42, custom: 2 });
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBeGreaterThan(0);
  expect(errors).toEqual([]);
});

test("page menu: an engine entry is answered with its command id", async ({ page }) => {
  const items = [
    { kind: "item", label: "Back", icon: "back", hint: "Alt+Left", enabled: true, checked: null, id: 33000, custom: null },
    { kind: "item", label: '<img src=x onerror="window.__pwned=1">', icon: "dot", hint: "", enabled: true, checked: null, id: 33001, custom: null },
  ];
  await openPopup(page, "page_menu", { request_id: 7, items });
  // A label is whatever the page's language pack or a spelling suggestion
  // says: text, never markup.
  await expect(page.locator(".menu-item").nth(1).locator(".label")).toHaveText('<img src=x onerror="window.__pwned=1">');
  expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
  await page.locator(".menu-item", { hasText: "Back" }).click();
  expect(await page.evaluate(() => window.__mock.last("contextmenu.select"))).toEqual({ request_id: 7, id: 33000 });
});

test("popup content from the host is text, not markup", async ({ page }) => {
  const hostile = '<img src=x onerror="window.__pwned=1">';
  const errors = await openPopup(
    page,
    "omnibox",
    { text: "" },
    { "omnibox.query": { items: [{ type: "history", title: hostile, url: "https://x.example/", detail: hostile }], autocomplete: null } }
  );
  await page.locator(".palette-input").pressSequentially("x");
  await expect(page.locator(".suggestion .title")).toHaveText(hostile);
  expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
  expect(await page.locator("img[src='x']").count()).toBe(0);
  expect(errors).toEqual([]);
});

test("losing focus dismisses the popup", async ({ page }) => {
  await openPopup(page, "main_menu", {});
  await page.evaluate(() => window.dispatchEvent(new Event("blur")));
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(1);
});

// ---------------------------------------------------------------- sizing --
//
// The host keeps one hidden window for every popup. While a popup is being
// measured that window still has the size of the previous popup (320x200
// before the first one), and the host then gives it exactly the size the
// document reported. So a popup has to report what it needs whatever the
// window's size is at that moment, and then fit what it reported.

// The menus of the extensions, as the host fills them.
const EXT_STATE = extensionsMenu.state;
const EXT_LONG = {
  state: { ...EXT_STATE, running: false, restart_needed: true },
  items: [
    ...extensionsMenu.items,
    {
      id: "zzzzyyyyxxxxwwwwvvvvuuuuttttssss",
      name: "A helper extension with a really long name that would make the menu very wide",
      icon: null,
      pinned: false,
      popup: true,
      options: false,
      problem: "Manifest is not valid (0x80004004)",
    },
  ],
  installed: 5,
};

const SIZED_POPUPS = [
  ["main_menu", { zoom: 1.1, show_bookmarks_bar: true, devtools: true }],
  ["tab_menu", tabMenu(2)],
  ["omnibox_menu", { text: "https://example.com/" }],
  [
    "page_menu",
    {
      request_id: 4,
      items: [
        { kind: "command", id: 11, label: "Открыть ссылку в новой вкладке", icon: "tab", custom: 0 },
        { kind: "separator" },
        { kind: "command", id: 12, label: "Копировать адрес ссылки", hint: "Ctrl+Shift+C" },
      ],
    },
  ],
  ["bookmark_folder", { id: 11 }],
  ["bookmark_menu", { id: 20 }],
  ["zoom", {}],
  ["bookmark", {}],
  ["proxy", {}],
  ["downloads", {}],
  ["downloads", {}, { "downloads.list": [] }, "empty"],
  ["shield", {}],
  ["shield", {}, { "privacy.site_state": { host: "", security: "internal", protection: false, blocked: 0, tracking_level: "balanced", adblock_enabled: true, route: null } }, "browser page"],
  ["downloads", {}, { "downloads.list": DOWNLOADS }, "every state"],
  ["proxy", {}, { "proxy.state": Object.assign({}, defaults["proxy.state"], { label: "", label_kind: "", status: "restart", paused: true }) }, "paused"],
  ["site_info", {}, { "privacy.site_state": { host: "", security: "internal", protection: false, blocked: 0, tracking_level: "balanced", adblock_enabled: true, route: null } }, "browser page"],
  ["site_info", {}],
  ["profile", {}],
  ["omnibox", { text: "" }],
  ["extensions_menu", extensionsMenu],
  ["extensions_menu", EXT_LONG, {}, "a note and a long name"],
  ["extensions_menu", { state: { ...EXT_STATE, held: true }, items: [], installed: 1 }, {}, "none on, held"],
  ["extension_menu", { state: EXT_STATE, item: extensionsMenu.items[2] }],
  ["extension_menu", { state: { ...EXT_STATE, page: "internal" }, item: EXT_LONG.items[3] }, {}, "a note and a long name"],
  ["extension_menu", { state: EXT_STATE, item: null }, {}, "gone"],
];

/** Shows a popup the way the host does and returns what does not fit. */
async function showAndMeasure(page, kind, data, overrides, lang, before) {
  await page.setViewportSize(before);
  await installMockHost(page, overrides || {});
  await page.goto(`/overlay.html?theme=dark&lang=${lang}`);
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(
    ([kind, data]) =>
      window.__mock.emit("overlay.show", { kind, data, generation: 3, max_width: 1268, max_height: 600, anchor_width: 640 }),
    [kind, data]
  );
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.resize"))).toBeGreaterThan(0);
  const size = await page.evaluate(() => window.__mock.last("overlay.resize"));
  // The host gives the window the reported size.
  await page.setViewportSize({ width: size.width, height: size.height });
  return { size, problems: await misfits(page) };
}

/** What sticks out of the popup in its window (as the host sized it). */
function misfits(page) {
  return page.evaluate(() => {
    const popup = document.getElementById("popup");
    const box = popup.getBoundingClientRect();
    const found = [];
    if (box.right > innerWidth + 0.5 || box.bottom > innerHeight + 0.5) {
      found.push(`the popup is ${box.width}x${box.height} in a window of ${innerWidth}x${innerHeight}`);
    }
    for (const element of popup.querySelectorAll("*")) {
      const rect = element.getBoundingClientRect();
      if (rect.width === 0 || rect.height === 0) continue;
      if (rect.left >= box.left - 0.5 && rect.right <= box.right + 0.5) continue;
      // Sticking out of something that cuts it on purpose (a long name
      // ending in an ellipsis) is fine, as long as that thing itself fits.
      let cut = false;
      for (let parent = element.parentElement; parent && parent !== popup; parent = parent.parentElement) {
        if (getComputedStyle(parent).overflowX === "visible") continue;
        const outer = parent.getBoundingClientRect();
        cut = outer.left >= box.left - 0.5 && outer.right <= box.right + 0.5;
        break;
      }
      if (!cut) {
        const text = (element.textContent || "").trim().slice(0, 40);
        found.push(`<${element.tagName.toLowerCase()} class="${element.className}"> "${text}" spans ${rect.left}..${rect.right}, the popup ${box.left}..${box.right}`);
      }
    }
    return found;
  });
}

for (const lang of ["ru", "en"]) {
  for (const [kind, data, overrides, variant] of SIZED_POPUPS) {
    const name = variant ? `${kind} (${variant})` : kind;
    test(`${name} popup fits the size it reports, ${lang}`, async ({ page }) => {
      const errors = collectErrors(page);
      // Measured in the window as the host first creates it.
      const small = await showAndMeasure(page, kind, data, overrides, lang, { width: 320, height: 200 });
      expect(small.problems).toEqual([]);
      // And the size does not depend on what the window was before.
      const large = await showAndMeasure(page, kind, data, overrides, lang, { width: 1280, height: 800 });
      expect(large.problems).toEqual([]);
      expect(small.size).toEqual(large.size);
      expect(errors).toEqual([]);
    });
  }
}

test("a bubble is as wide as its row of buttons needs", async ({ page }) => {
  // The Russian labels of this row do not fit the usual 320 px.
  const { size, problems } = await showAndMeasure(page, "profile", {}, {}, "ru", { width: 320, height: 200 });
  expect(problems).toEqual([]);
  expect(size.width).toBeGreaterThan(322);
  const buttons = page.locator(".bubble-actions .btn");
  await expect(buttons).toHaveCount(2);
  const tops = await buttons.evaluateAll((nodes) => nodes.map((node) => Math.round(node.getBoundingClientRect().top)));
  expect(tops[0]).toBe(tops[1]); // one row, not wrapped
});

test("in a window too narrow for a row of buttons they wrap instead of being cut", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 200 });
  await installMockHost(page, {});
  await page.goto("/overlay.html?theme=dark&lang=ru");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() =>
    window.__mock.emit("overlay.show", { kind: "profile", data: {}, generation: 3, max_width: 260, max_height: 600, anchor_width: 0 })
  );
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.resize"))).toBeGreaterThan(0);
  const size = await page.evaluate(() => window.__mock.last("overlay.resize"));
  expect(size.width).toBeLessThanOrEqual(260);
  await page.setViewportSize({ width: size.width, height: size.height });
  const edges = await page.locator(".bubble-actions .btn").evaluateAll((nodes) =>
    nodes.map((node) => {
      const rect = node.getBoundingClientRect();
      return [rect.left >= 0, rect.right <= innerWidth, Math.round(rect.top)];
    })
  );
  expect(edges.every(([left, right]) => left && right)).toBe(true);
  expect(edges[0][2]).not.toBe(edges[1][2]);
});

// ------------------------------------------------------------------ theme --

test("popups repaint at once when the theme is changed", async ({ page }) => {
  const errors = await openPopup(page, "profile");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await page.evaluate(() => window.__mock.emit("ui.config", { theme: "light", accent: "violet", density: "comfortable", lang: "en" }));
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  expect(errors).toEqual([]);
});

test("the whole main menu fits under its button in a maximized window on a 1366x768 screen", async ({ page }) => {
  // 720 px of window, less the button's bottom (78), the gap and the margin.
  const errors = collectErrors(page);
  await installMockHost(page);
  await page.goto("/overlay.html?theme=dark&lang=ru");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() =>
    window.__mock.emit("overlay.show", {
      kind: "main_menu",
      data: { zoom: 1, show_bookmarks_bar: true, devtools: true, web_page: true },
      generation: 5,
      max_width: 1354,
      max_height: 632,
      anchor_width: 0,
    })
  );
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.resize"))).toBeGreaterThan(0);
  const size = await page.evaluate(() => window.__mock.last("overlay.resize"));
  expect(size.height).toBeLessThanOrEqual(632);
  // Nothing to scroll to: Settings and Exit are in view.
  expect(await page.locator(".menu").evaluate((menu) => menu.scrollHeight <= menu.clientHeight + 1)).toBe(true);
  await expect(page.locator(".menu-item", { hasText: "Выход" })).toBeInViewport();
  // The zoom row keeps its buttons, with a glyph of its own for full screen.
  await expect(page.locator(".menu-zoom .icon-btn")).toHaveCount(3);
  expect(errors).toEqual([]);
});

// ------------------------------------------------------------ plain words --

test("the route card names the route in the user's language, with its state on a line of its own", async ({ page }) => {
  const show = async (changes) => {
    await openPopup(page, "proxy", {}, { "proxy.state": Object.assign({}, defaults["proxy.state"], changes) });
    return page.locator(".proxy-current");
  };
  let card = await show({ mode: "system", label: "", label_kind: "system", kill_switch: false });
  await expect(card.locator(".name")).toHaveText("System proxy");
  card = await show({ label: "", label_kind: "blocked", status: "blocked" });
  await expect(card.locator(".name")).toHaveText("Blocked");
  await expect(card.locator(".proxy-status")).toHaveText("No proxy available — connections are blocked");
  await expect(card.locator(".proxy-flag")).toBeVisible();
  // The text takes the width of the card: the address stays on one line.
  const widths = await card.evaluate((node) => ({
    card: node.getBoundingClientRect().width,
    text: node.querySelector(".grow").getBoundingClientRect().width,
    lines: Math.round(node.querySelector(".bubble-note").getBoundingClientRect().height / parseFloat(getComputedStyle(node.querySelector(".bubble-note")).lineHeight)),
  }));
  expect(widths.text).toBeGreaterThan(widths.card - 60);
  expect(widths.lines).toBe(1);
  // A pending restart says so, instead of repeating the popup's title.
  card = await show({ label: "", label_kind: "", status: "restart" });
  await expect(card.locator(".name")).toHaveText("Restart needed");
  await expect(card.locator(".proxy-status")).toContainText("takes effect after Velocity restarts");
  await expect(card.locator(".proxy-flag")).toHaveCount(0);
  // With a proxy per site: the rotation and its size.
  card = await show({ mode: "rotation", label: "", label_kind: "pool", pool_size: 3 });
  await expect(card.locator(".name")).toHaveText("Rotation");
  await expect(card.locator(".bubble-note").first()).toHaveText("3 proxies");
  // Direct: no kill switch is claimed, whatever the setting.
  card = await show({ mode: "direct", label: "", label_kind: "direct", kill_switch: true, current_id: null });
  await expect(card.locator(".name")).toHaveText("Direct");
  await expect(card.locator(".proxy-flag")).toHaveCount(0);
});

test("site information: the route in words, and nothing about a route on the browser's own pages", async ({ page }) => {
  const site = (changes) => ({ "privacy.site_state": Object.assign({}, defaults["privacy.site_state"], changes) });
  await installMockHost(page, site({ route: { kind: "proxy", why: "rule", name: "Frankfurt 1" } }));
  await page.goto("/overlay.html?theme=dark&lang=ru");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() => window.__mock.emit("overlay.show", { kind: "site_info", data: {}, generation: 1, max_width: 900, max_height: 600, anchor_width: 0 }));
  await expect(page.locator(".kv dd")).toHaveText("Frankfurt 1, по правилу для сайта");
  await expect(page.locator(".bubble-actions .btn")).toHaveText("Разрешения сайтов");

  await openPopup(page, "site_info", {}, site({ host: "neverssl.com", security: "insecure", route: { kind: "paused", why: null, name: null } }));
  await expect(page.locator(".bubble-title")).toHaveClass(/warn/);
  await expect(page.locator(".kv dd")).toHaveText("Not loaded until the restart");

  await openPopup(page, "site_info", {}, site({ host: "", security: "internal", route: null }));
  await expect(page.locator(".bubble-title")).toHaveText("Velocity page");
  await expect(page.locator(".kv")).toHaveCount(0);
  await expect(page.locator(".bubble-actions")).toHaveCount(0);
});

test("site information: shows stored permissions with quick toggle and forget", async ({ page }) => {
  const site = (changes) => ({ "privacy.site_state": Object.assign({}, defaults["privacy.site_state"], changes) });
  await openPopup(
    page,
    "site_info",
    {},
    site({
      host: "discord.com",
      origin: "https://discord.com",
      private: false,
      permissions: [{ origin: "https://discord.com", kind: "microphone", allow: true, updated_at: 1 }],
    })
  );
  const row = page.locator(".site-perm-row");
  await expect(row).toHaveCount(1);
  await expect(row.locator(".site-perm-name")).toHaveText("Microphone");
  await row.getByRole("button", { name: "Allowed" }).click();
  await expect.poll(() => page.evaluate(() => window.__mock.last("privacy.permission_set"))).toEqual({
    origin: "https://discord.com",
    kind: "microphone",
    allow: false,
  });
  await expect(row.getByRole("button", { name: "Blocked" })).toBeVisible();
  await row.getByRole("button", { name: "Forget" }).click();
  await expect.poll(() => page.evaluate(() => window.__mock.last("privacy.permission_remove"))).toEqual({
    origin: "https://discord.com",
    kind: "microphone",
  });
  await expect(page.locator(".site-perm-row")).toHaveCount(0);
});

test("the shield on a browser page has nothing to switch or count", async ({ page }) => {
  await openPopup(page, "shield", {}, { "privacy.site_state": { host: "", security: "internal", protection: false, blocked: 0, tracking_level: "balanced", adblock_enabled: true, route: null } });
  await expect(page.locator(".bubble-note")).toHaveText("There is nothing to block on browser pages");
  await expect(page.locator(".switch")).toHaveCount(0);
  await expect(page.locator(".kv")).toHaveCount(0);
  await expect(page.locator(".bubble-actions .btn")).toHaveText("Privacy settings");
});

test("the bookmark editor names the two root folders and indents the folders inside them", async ({ page }) => {
  await installMockHost(page, {
    "bookmarks.folders": [
      { id: 1, title: "Bookmarks bar", depth: 0 },
      { id: 11, title: "Работа", depth: 1 },
      { id: 12, title: "Проекты", depth: 2 },
      { id: 2, title: "Other bookmarks", depth: 0 },
    ],
  });
  await page.goto("/overlay.html?theme=dark&lang=ru");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() => window.__mock.emit("overlay.show", { kind: "bookmark", data: {}, generation: 1, max_width: 900, max_height: 600, anchor_width: 0 }));
  const options = await page.locator(".bubble select option").evaluateAll((nodes) => nodes.map((node) => node.text));
  expect(options).toEqual(["Панель закладок", "   Работа", "      Проекты", "Другие закладки"]);
});

test("menu rows without an icon keep the column empty instead of a bullet", async ({ page }) => {
  await openPopup(page, "tab_menu", tabMenu(2));
  const row = page.locator(".menu-item", { hasText: "Close other tabs" });
  await expect(row.locator("span.icon")).toHaveCount(1);
  await expect(row.locator("svg")).toHaveCount(0);
  // The heading of the group reads as words, not as a shouted label.
  await expect(page.locator(".menu-title").first()).toHaveCSS("text-transform", "none");
});

test("long tab proxy names wrap without hiding the checked route in a narrow menu", async ({ page }) => {
  const name = "Сервер для ИИ Нидерланды 19 / очень длинное имя ключа 443";
  const data = tabMenu(2, { default_proxy: false, proxies: [{ id: 8, name, checked: true }] });
  await openPopup(page, "tab_menu", data, {}, "ru");
  await page.evaluate((data) => window.__mock.emit("overlay.show", {
    kind: "tab_menu", data, generation: 19, max_width: 285, max_height: 205, anchor_width: 0,
  }), data);
  await expect.poll(() => page.evaluate(() => window.__mock.last("overlay.resize")?.generation)).toBe(19);
  const size = await page.evaluate(() => window.__mock.last("overlay.resize"));
  await page.setViewportSize({ width: size.width, height: size.height });

  const row = page.getByRole("menuitemcheckbox", { name, exact: true });
  await expect(row).toHaveAttribute("aria-checked", "true");
  await expect(row.locator(".check-mark")).toBeVisible();
  expect((await row.boundingBox()).height).toBeGreaterThan(30);
  await expect(row.locator(".label")).toHaveAttribute("title", name);
  expect(await misfits(page)).toEqual([]);
  await row.focus();
  await expect(row).toBeInViewport();
  await row.press("Enter");
  await expect.poll(() => page.evaluate(() => window.__mock.last("tabs.set_proxy"))).toEqual({ id: 2, proxy_id: 8 });
});

test("a volume slider keeps its keyboard controls in a short tab menu", async ({ page }) => {
  const errors = await openPopup(page, "tab_menu", tabMenu(2, { volume: 125 }));
  await page.evaluate((data) => window.__mock.emit("overlay.show", {
    kind: "tab_menu", data, generation: 18,
    max_width: 360, max_height: 180, anchor_width: 0,
  }), tabMenu(2, { volume: 125 }));
  await expect.poll(() => page.evaluate(() => window.__mock.last("overlay.resize")?.generation)).toBe(18);
  const slider = page.locator('[data-action="volume-slider"]');
  await slider.focus();
  await expect(slider).toBeInViewport();
  await slider.press("ArrowUp");
  await expect(slider).toHaveValue("130");
  await slider.press("ArrowDown");
  await expect(slider).toHaveValue("125");
  await slider.press("Home");
  await expect(slider).toHaveValue("0");
  await slider.press("End");
  await expect(slider).toHaveValue("300");
  await expect(slider).toBeFocused();
  await expect.poll(() => page.evaluate(() => window.__mock.last("tabs.volume"))).toEqual({ id: 2, percent: 300 });
  expect(errors).toEqual([]);
});

test("the tab menu offers a smooth 0-300% volume slider with quick mute and reset", async ({ page }) => {
  const errors = await openPopup(page, "tab_menu", tabMenu(2));
  await expect(page.locator(".menu-title", { hasText: "Volume" })).toHaveCount(1);
  const slider = page.locator('[data-action="volume-slider"]');
  await expect(slider).toHaveAttribute("min", "0");
  await expect(slider).toHaveAttribute("max", "300");
  await expect(page.locator('[data-action="volume-reset"]')).toHaveText("100%");
  await slider.fill("200");
  await slider.dispatchEvent("change");
  expect(await page.evaluate(() => window.__mock.last("tabs.volume"))).toEqual({ id: 2, percent: 200 });
  await expect(page.locator('[data-action="volume-reset"]')).toHaveText("200%");
  await page.locator('[data-action="volume-mute"]').click();
  expect(await page.evaluate(() => window.__mock.last("tabs.volume"))).toEqual({ id: 2, percent: 0 });
  await page.locator('[data-action="volume-reset"]').click();
  expect(await page.evaluate(() => window.__mock.last("tabs.volume"))).toEqual({ id: 2, percent: 100 });
  expect(errors).toEqual([]);
});

test("a level dragged to keeps itself when the menu closes before the slider settles", async ({ page }) => {
  const errors = await openPopup(page, "tab_menu", tabMenu(2));
  const slider = page.locator('[data-action="volume-slider"]');
  // A drag reports "input" only; the menu closes before any "change".
  await slider.evaluate((node) => {
    for (const value of ["150", "180", "240"]) {
      node.value = value;
      node.dispatchEvent(new Event("input", { bubbles: true }));
    }
  });
  await page.evaluate(() => window.__mock.emit("overlay.hide", {}));
  await expect.poll(() => page.evaluate(() => window.__mock.last("tabs.volume"))).toEqual({ id: 2, percent: 240 });
  expect(errors).toEqual([]);
});

test("the volume slider snaps to 100% near normal and sends while dragged", async ({ page }) => {
  await openPopup(page, "tab_menu", tabMenu(2));
  const slider = page.locator('[data-action="volume-slider"]');
  await slider.evaluate((node) => {
    node.value = "250";
    node.dispatchEvent(new Event("input", { bubbles: true }));
  });
  // A drag is heard as it goes, not only when the pointer lets go.
  await expect.poll(() => page.evaluate(() => window.__mock.last("tabs.volume"))).toEqual({ id: 2, percent: 250 });
  await slider.evaluate((node) => {
    node.value = "105";
    node.dispatchEvent(new Event("input", { bubbles: true }));
    node.dispatchEvent(new Event("change", { bubbles: true }));
  });
  await expect(page.locator('[data-action="volume-reset"]')).toHaveText("100%");
  expect(await page.evaluate(() => window.__mock.last("tabs.volume"))).toEqual({ id: 2, percent: 100 });
});

// ------------------------------------------------------------- extensions --

const UBLOCK = "ddkjiahejlhfcafbddmgiahcphecmpfh";
const DARK_READER = "eimadpbcbfnmbkopoojfekhnkhdbieeh";
const NOTES = "aaaabbbbccccddddeeeeffffgggghhhh";
const clone = (value) => JSON.parse(JSON.stringify(value));
const lastCall = (page, cmd) => page.evaluate((name) => window.__mock.last(name), cmd);
const calls = (page, cmd) => page.evaluate((name) => window.__mock.count(name), cmd);
const extRow = (page, id) => page.locator(`.ext-row[data-extension="${id}"]`);

test("the extensions menu lists the extensions that are on, like Edge's", async ({ page }) => {
  const errors = await openPopup(page, "extensions_menu", extensionsMenu);
  const menu = page.locator(".ext-menu");
  await expect(menu.locator(".menu-title")).toHaveText("Extensions");
  const rows = menu.locator(".ext-row");
  await expect(rows.locator(".ext-open .label")).toHaveText(["Dark Reader", "Notes helper", "uBlock Origin Lite"]);
  // Its picture when the host has one, else its first letter.
  await expect(rows.nth(2).locator("img.favicon")).toHaveAttribute("src", extensionIcon);
  await expect(rows.nth(0).locator(".favicon.letter")).toHaveText("D");
  // One that has no window of its own says so; the others say nothing.
  await expect(rows.nth(1).locator(".hint")).toHaveText("No window");
  await expect(rows.nth(0).locator(".hint")).toHaveCount(0);
  // Every row: its pin, which says where it is, and its other actions.
  const pinned = rows.nth(2).locator('[data-action="pin"]');
  await expect(pinned).toHaveClass(/active/);
  await expect(pinned).toHaveAttribute("aria-pressed", "true");
  await expect(pinned).toHaveAttribute("title", "Unpin from toolbar");
  const unpinned = rows.nth(0).locator('[data-action="pin"]');
  await expect(unpinned).not.toHaveClass(/active/);
  await expect(unpinned).toHaveAttribute("aria-pressed", "false");
  await expect(unpinned).toHaveAttribute("title", "Pin to toolbar");
  await expect(rows.locator('[data-action="more"]')).toHaveCount(3);
  await expect(rows.nth(0).locator('[data-action="more"]')).toHaveAttribute("title", "More actions");
  // The buttons of the rows line up.
  const rights = await rows.locator('[data-action="more"]').evaluateAll((nodes) => nodes.map((node) => Math.round(node.getBoundingClientRect().right)));
  expect(new Set(rights).size).toBe(1);
  // Nothing to explain while they run; the links at the foot.
  await expect(menu.locator(".ext-note")).toHaveCount(0);
  await expect(menu.locator(":scope > .menu-item")).toHaveText(["Manage extensions", "Open Chrome Web Store"]);
  await expect(menu.locator(".menu-sep")).toHaveCount(1);
  const size = await lastCall(page, "overlay.resize");
  expect(size.width).toBeGreaterThanOrEqual(300);
  expect(size.width).toBeLessThanOrEqual(382);
  expect(errors).toEqual([]);
});

test("a row of the extensions menu opens the extension's window, else its options, else the extensions page", async ({ page }) => {
  const data = clone(extensionsMenu);
  data.items[0].popup = false; // Dark Reader: options only
  const errors = await openPopup(page, "extensions_menu", data);
  // With a window: the host closes the menu and opens it under the button.
  await extRow(page, UBLOCK).locator(".ext-open").click();
  expect(await lastCall(page, "extensions.popup")).toEqual({ id: UBLOCK });
  expect(await calls(page, "overlay.close")).toBe(0);
  // Options only: they open in a tab, and the menu closes.
  await extRow(page, DARK_READER).locator(".ext-open").click();
  expect(await lastCall(page, "extensions.open")).toEqual({ id: DARK_READER, page: "options" });
  expect(await calls(page, "overlay.close")).toBe(1);
  // Neither: the extensions page.
  await extRow(page, NOTES).locator(".ext-open").click();
  expect(await lastCall(page, "command.run")).toEqual({ name: "open_extensions" });
  // The links at the foot.
  await page.locator(".ext-menu > .menu-item", { hasText: "Open Chrome Web Store" }).click();
  expect(await lastCall(page, "tabs.open")).toEqual({ url: "https://chromewebstore.google.com/", disposition: "foreground" });
  await page.locator(".ext-menu > .menu-item", { hasText: "Manage extensions" }).click();
  expect(await page.evaluate(() => window.__mock.calls.filter((call) => call.cmd === "command.run").map((call) => call.args.name))).toEqual([
    "open_extensions",
    "open_extensions",
  ]);
  expect(await calls(page, "extensions.popup")).toBe(1);
  expect(errors).toEqual([]);
});

test("the pin of a row pins and unpins in place, as the host answers", async ({ page }) => {
  const errors = await openPopup(page, "extensions_menu", extensionsMenu);
  const pin = extRow(page, DARK_READER).locator('[data-action="pin"]');
  await pin.evaluate((node) => (node.__kept = true));
  await pin.click();
  expect(await lastCall(page, "extensions.pin")).toEqual({ id: DARK_READER, pinned: true });
  await expect(pin).toHaveClass(/active/);
  await expect(pin).toHaveAttribute("aria-pressed", "true");
  await expect(pin).toHaveAttribute("title", "Unpin from toolbar");
  // The same button, and the menu stays open.
  expect(await pin.evaluate((node) => node.__kept === true)).toBe(true);
  expect(await calls(page, "overlay.close")).toBe(0);
  // What the host says counts: here it could not pin it after all.
  await page.evaluate(() => (window.__mock.fixtures["extensions.pin"] = { pinned: true }));
  const unpin = extRow(page, UBLOCK).locator('[data-action="pin"]');
  await unpin.click();
  expect(await lastCall(page, "extensions.pin")).toEqual({ id: UBLOCK, pinned: false });
  await expect(unpin).toHaveAttribute("aria-pressed", "true");
  await page.evaluate(() => (window.__mock.fixtures["extensions.pin"] = { pinned: false }));
  await unpin.click();
  await expect(unpin).toHaveAttribute("aria-pressed", "false");
  await expect(unpin).not.toHaveClass(/active/);
  // A failure changes nothing.
  await page.evaluate(() => (window.__mock.fixtures["extensions.pin"] = { __error: { code: "extension_unknown", message: "x" } }));
  await pin.click();
  await expect.poll(() => calls(page, "extensions.pin")).toBe(4);
  await expect(pin).toHaveAttribute("aria-pressed", "true");
  expect(errors).toEqual([]);
});

test("the other actions of an extension open under its row, one row at a time", async ({ page }) => {
  const errors = await openPopup(page, "extensions_menu", extensionsMenu, { "extensions.pin": { pinned: false } });
  const panel = page.locator(".ext-more");
  const more = (id) => extRow(page, id).locator('[data-action="more"]');
  const sizes = await calls(page, "overlay.resize");
  await more(UBLOCK).click();
  await expect(panel).toHaveCount(1);
  await expect(panel.locator(".menu-item")).toHaveText(["Extension window", "Options", "Unpin from toolbar", "Remove from Velocity", "Manage extensions"]);
  await expect(panel.locator(".menu-item.danger")).toHaveText("Remove from Velocity");
  await expect(more(UBLOCK)).toHaveAttribute("aria-expanded", "true");
  // Right under its row, and the popup is resized for it.
  expect(await panel.evaluate((node) => node.previousElementSibling.dataset.extension)).toBe(UBLOCK);
  await expect.poll(() => calls(page, "overlay.resize")).toBeGreaterThan(sizes);
  // Another row's actions take their place; a second click puts them away.
  await more(NOTES).click();
  await expect(panel).toHaveCount(1);
  await expect(panel.locator(".menu-item")).toHaveText(["Pin to toolbar", "Remove from Velocity", "Manage extensions"]);
  await expect(more(UBLOCK)).toHaveAttribute("aria-expanded", "false");
  await more(NOTES).click();
  await expect(panel).toHaveCount(0);

  // The actions do what they say.
  await more(UBLOCK).click();
  await panel.locator(".menu-item", { hasText: "Extension window" }).click();
  expect(await lastCall(page, "extensions.popup")).toEqual({ id: UBLOCK });
  expect(await calls(page, "overlay.close")).toBe(0);
  // Unpinned in place: the row's pin and this line follow, the panel stays.
  await panel.locator(".menu-item", { hasText: "Unpin from toolbar" }).click();
  expect(await lastCall(page, "extensions.pin")).toEqual({ id: UBLOCK, pinned: false });
  await expect(panel.locator(".menu-item").nth(2)).toHaveText("Pin to toolbar");
  await expect(extRow(page, UBLOCK).locator('[data-action="pin"]')).toHaveAttribute("aria-pressed", "false");
  await panel.locator(".menu-item", { hasText: "Options" }).click();
  expect(await lastCall(page, "extensions.open")).toEqual({ id: UBLOCK, page: "options" });
  await panel.locator(".menu-item", { hasText: "Manage extensions" }).click();
  expect(await lastCall(page, "command.run")).toEqual({ name: "open_extensions" });
  expect(errors).toEqual([]);
});

test("removing an extension from the menu asks first, then takes its row away", async ({ page }) => {
  const data = clone(extensionsMenu);
  data.items = data.items.slice(1); // Notes helper, uBlock Origin Lite
  const errors = await openPopup(page, "extensions_menu", data);
  const confirm = page.locator(".ext-confirm");
  const remove = async (id) => {
    await extRow(page, id).locator('[data-action="more"]').click();
    await page.locator(".ext-more .menu-item.danger").click();
  };
  await remove(UBLOCK);
  await expect(confirm).toHaveCount(1);
  await expect(confirm.locator(".text")).toHaveText('Remove "uBlock Origin Lite"?');
  await expect(confirm.locator('[data-action="remove-ok"]')).toHaveText("Remove");
  await expect(confirm.locator('[data-action="remove-cancel"]')).toHaveText("Cancel");
  await expect(page.locator(".ext-more")).toHaveCount(0);
  expect(await calls(page, "extensions.remove")).toBe(0);
  // No: back to its actions.
  await confirm.locator('[data-action="remove-cancel"]').click();
  await expect(confirm).toHaveCount(0);
  await expect(page.locator(".ext-more")).toHaveCount(1);
  // A failure is said in the question's place; the row stays.
  await page.evaluate(() => (window.__mock.fixtures["extensions.remove"] = { __error: { code: "extension_write_failed", message: "x" } }));
  await page.locator(".ext-more .menu-item.danger").click();
  await confirm.locator('[data-action="remove-ok"]').click();
  await expect(confirm.locator(".text")).toHaveText("Something went wrong. Try again.");
  await expect(extRow(page, UBLOCK)).toHaveCount(1);
  // Yes: removed, its row goes, the menu stays open and is resized.
  await page.evaluate(() => (window.__mock.fixtures["extensions.remove"] = null));
  const sizes = await calls(page, "overlay.resize");
  await confirm.locator('[data-action="remove-ok"]').click();
  await expect(extRow(page, UBLOCK)).toHaveCount(0);
  expect(await lastCall(page, "extensions.remove")).toEqual({ id: UBLOCK });
  await expect(page.locator(".ext-row")).toHaveCount(1);
  await expect(confirm).toHaveCount(0);
  await expect.poll(() => calls(page, "overlay.resize")).toBeGreaterThan(sizes);
  expect(await calls(page, "overlay.close")).toBe(0);
  // The last one: the menu says none is on.
  await remove(NOTES);
  await confirm.locator('[data-action="remove-ok"]').click();
  await expect(page.locator(".ext-list .empty")).toHaveText("No extensions are turned on");
  await expect(page.locator(".ext-menu > .menu-item")).toHaveCount(2);
  expect(errors).toEqual([]);
});

test("the extensions menu says why they do not run: one note, the first reason first", async ({ page }) => {
  const cases = [
    [{ supported: false, held: true, running: false, restart_needed: true, page: "internal" }, "Extensions run on Windows only."],
    [{ held: true, running: false, restart_needed: true, page: "internal" }, "Extensions are off while the mandatory proxy waits for a browser restart."],
    [{ running: false, restart_needed: true, page: "internal" }, "Extensions will run after the browser restarts."],
    [{ page: "internal" }, "Extensions don't run on browser pages"],
  ];
  for (const [state, text] of cases) {
    const errors = await openPopup(page, "extensions_menu", { ...extensionsMenu, state: { ...EXT_STATE, ...state } });
    await expect(page.locator(".ext-note")).toHaveCount(1);
    await expect(page.locator(".ext-note .text")).toHaveText(text);
    // Under the heading, above the list.
    expect(await page.locator(".ext-notes").evaluate((node) => node.previousElementSibling.className)).toBe("menu-title");
    // A restart is offered where a restart is what it takes.
    await expect(page.locator('[data-action="restart"]')).toHaveCount(text.includes("will run after") ? 1 : 0);
    expect(errors).toEqual([]);
  }
  await openPopup(page, "extensions_menu", { ...extensionsMenu, state: { ...EXT_STATE, running: false, restart_needed: true } });
  await page.locator('[data-action="restart"]').click();
  expect(await calls(page, "app.restart")).toBe(1);
  await expect(page.locator('[data-action="restart"]')).toHaveText("Restart");
  // Running, on a web page: nothing to say.
  await openPopup(page, "extensions_menu", extensionsMenu);
  await expect(page.locator(".ext-note")).toHaveCount(0);
});

test("the extensions menu follows the host while it is open, keeping the actions that are open", async ({ page }) => {
  const errors = await openPopup(page, "extensions_menu", extensionsMenu);
  const update = (data) => page.evaluate((next) => window.__mock.emit("extensions.update", next), data);
  await extRow(page, UBLOCK).locator('[data-action="more"]').click();
  await expect(page.locator(".ext-more")).toHaveCount(1);
  const sizes = await calls(page, "overlay.resize");

  // Dark Reader was turned off and another one turned on elsewhere, and
  // uBlock unpinned: drawn anew, its actions still open.
  const next = clone(extensionsMenu);
  next.items = [
    { id: "qqqqrrrrssssttttuuuuvvvvwwwwxxxx", name: "Clipboard tool", icon: null, pinned: true, popup: true, options: false, problem: null },
    next.items[1],
    { ...next.items[2], pinned: false },
  ];
  await update(next);
  await expect(page.locator(".ext-row .label")).toHaveText(["Clipboard tool", "Notes helper", "uBlock Origin Lite"]);
  await expect(page.locator(".ext-more")).toHaveCount(1);
  expect(await page.locator(".ext-more").evaluate((node) => node.previousElementSibling.dataset.extension)).toBe(UBLOCK);
  await expect(page.locator(".ext-more .menu-item").nth(2)).toHaveText("Pin to toolbar");
  await expect(extRow(page, UBLOCK).locator('[data-action="pin"]')).toHaveAttribute("aria-pressed", "false");
  expect(await calls(page, "overlay.resize")).toBeGreaterThanOrEqual(sizes);
  // The note follows the state (and grows the popup, reporting a new size).
  await update({ ...next, state: { ...EXT_STATE, held: true } });
  await expect(page.locator(".ext-note .text")).toHaveText("Extensions are off while the mandatory proxy waits for a browser restart.");
  await expect.poll(() => calls(page, "overlay.resize")).toBeGreaterThan(sizes);
  await expect(page.locator(".ext-more")).toHaveCount(1);
  // The one whose actions were open is gone: so are they.
  await update({ ...next, items: next.items.slice(0, 2) });
  await expect(page.locator(".ext-row")).toHaveCount(2);
  await expect(page.locator(".ext-more")).toHaveCount(0);
  await expect(page.locator(".ext-note")).toHaveCount(0);
  // None left.
  await update({ ...next, items: [] });
  await expect(page.locator(".ext-list .empty")).toHaveText("No extensions are turned on");

  // Once the popup is closed, an update draws nothing.
  await page.evaluate(() => window.__mock.emit("overlay.hide", {}));
  await update(next);
  await expect(page.locator("#popup > *")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("the extensions menu can be driven with the keyboard, the rows and the links alike", async ({ page }) => {
  await openPopup(page, "extensions_menu", extensionsMenu);
  const selected = page.locator(".menu-item.selected .label");
  await page.keyboard.press("ArrowDown");
  await expect(selected).toHaveText("Dark Reader");
  // The whole row lights up, buttons and all.
  const lit = await extRow(page, DARK_READER).evaluate((node) => getComputedStyle(node).backgroundColor);
  const plain = await extRow(page, NOTES).evaluate((node) => getComputedStyle(node).backgroundColor);
  expect(lit).not.toBe(plain);
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await expect(selected).toHaveText("Manage extensions");
  await page.keyboard.press("Enter");
  expect(await lastCall(page, "command.run")).toEqual({ name: "open_extensions" });
  // Up from the top goes round to the bottom.
  await openPopup(page, "extensions_menu", extensionsMenu);
  await page.keyboard.press("ArrowUp");
  await expect(selected).toHaveText("Open Chrome Web Store");
  // The rows of an open panel are reached too, between the rows.
  await openPopup(page, "extensions_menu", extensionsMenu);
  await extRow(page, UBLOCK).locator('[data-action="more"]').click();
  await expect(page.locator(".ext-more")).toHaveCount(1);
  for (let step = 0; step < 4; step += 1) await page.keyboard.press("ArrowDown");
  await expect(selected).toHaveText("Extension window");
  await page.keyboard.press("Enter");
  expect(await lastCall(page, "extensions.popup")).toEqual({ id: UBLOCK });
  // A row's own buttons work from the keyboard, and keep the focus while
  // the list is drawn anew under them.
  await openPopup(page, "extensions_menu", extensionsMenu);
  const more = extRow(page, NOTES).locator('[data-action="more"]');
  await more.focus();
  await page.keyboard.press("Enter");
  await expect(page.locator(".ext-more")).toHaveCount(1);
  await expect(more).toBeFocused();
  await expect(more).toHaveAttribute("aria-expanded", "true");
  await page.keyboard.press("Space");
  await expect(page.locator(".ext-more")).toHaveCount(0);
  await expect(more).toBeFocused();
});

test("Enter goes to the control that has the focus, not to a row the arrows lit before", async ({ page }) => {
  await openPopup(page, "extensions_menu", extensionsMenu);
  const selected = page.locator(".menu-item.selected");
  await page.keyboard.press("ArrowDown");
  await expect(selected.locator(".label")).toHaveText("Dark Reader");
  // Tab to Dark Reader's pin: the row is not lit any more, and Enter pins.
  // (Tab as many times as it takes to get there, each press waited for: a
  // slow machine must not see two quick presses land elsewhere.)
  const pin = extRow(page, DARK_READER).locator('[data-action="pin"]');
  const pinFocused = () => pin.evaluate((node) => node === document.activeElement);
  for (let presses = 0; presses < 4 && !(await pinFocused()); presses += 1) {
    await page.keyboard.press("Tab");
    await page.waitForTimeout(30);
  }
  await expect(pin).toBeFocused();
  await expect(selected).toHaveCount(0);
  await page.keyboard.press("Enter");
  await expect.poll(() => calls(page, "extensions.pin")).toBe(1);
  expect(await lastCall(page, "extensions.pin")).toEqual({ id: DARK_READER, pinned: true });
  // Its other actions open from their own button the same way.
  await page.keyboard.press("Tab");
  await expect(extRow(page, DARK_READER).locator('[data-action="more"]')).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.locator(".ext-more")).toHaveCount(1);
  expect(await calls(page, "extensions.popup")).toBe(0);
  // An arrow takes the keyboard back to the rows: Enter is the lit row's.
  await page.keyboard.press("ArrowDown");
  await expect(selected.locator(".label")).toHaveText("Dark Reader");
  await page.keyboard.press("Enter");
  expect(await lastCall(page, "extensions.popup")).toEqual({ id: DARK_READER });
  expect(await calls(page, "extensions.pin")).toBe(1);
});

test("a list the host sends keeps the row the arrows lit, and Enter is still that row's", async ({ page }) => {
  await openPopup(page, "extensions_menu", extensionsMenu);
  const selected = page.locator(".menu-item.selected");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await expect(selected.locator(".label")).toHaveText("Notes helper");
  // The host's new list (an extension pinned elsewhere) comes in meanwhile.
  const next = clone(extensionsMenu);
  next.items = next.items.map((item) => ({ ...item, pinned: !item.pinned }));
  next.items[1] = { ...next.items[1], popup: true, problem: null };
  await page.evaluate((data) => window.__mock.emit("extensions.update", data), next);
  await expect(selected).toHaveCount(1);
  await expect(selected.locator(".label")).toHaveText("Notes helper");
  await page.keyboard.press("Enter");
  expect(await lastCall(page, "extensions.popup")).toEqual({ id: next.items[1].id });
});

test("the keyboard stays in the extensions menu through the question before a removal", async ({ page }) => {
  const errors = await openPopup(page, "extensions_menu", extensionsMenu);
  const focusedText = () => page.evaluate(() => (document.activeElement.textContent || "").trim() || document.activeElement.tagName);
  // Tab to Dark Reader's ⋯ and open its actions; Tab down to the removal.
  for (let step = 0; step < 3; step += 1) await page.keyboard.press("Tab");
  await expect(extRow(page, DARK_READER).locator('[data-action="more"]')).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.locator(".ext-more")).toHaveCount(1);
  for (let step = 0; step < 4; step += 1) await page.keyboard.press("Tab");
  expect(await focusedText()).toBe("Remove from Velocity");
  // The question: its Cancel has the focus, and the next Tab is its Remove.
  await page.keyboard.press("Enter");
  const confirm = page.locator(".ext-confirm");
  await expect(confirm).toHaveCount(1);
  await expect(confirm.locator('[data-action="remove-cancel"]')).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(confirm.locator('[data-action="remove-ok"]')).toBeFocused();
  await page.keyboard.press("Shift+Tab");
  // No: back to the row that asked.
  await page.keyboard.press("Enter");
  await expect(confirm).toHaveCount(0);
  await expect(page.locator('.ext-more [data-action="remove-row"]')).toBeFocused();
  expect(await calls(page, "extensions.remove")).toBe(0);
  // Pinned from its actions: the focus stays on that row as it is drawn anew.
  await page.keyboard.press("Shift+Tab");
  await expect(page.locator('.ext-more [data-action="pin-row"]')).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.locator('.ext-more [data-action="pin-row"]')).toHaveText("Unpin from toolbar");
  await expect(page.locator('.ext-more [data-action="pin-row"]')).toBeFocused();
  // Yes: removed, and the keyboard goes on from the row in its place.
  await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  await expect(confirm.locator('[data-action="remove-cancel"]')).toBeFocused();
  await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  await expect(extRow(page, DARK_READER)).toHaveCount(0);
  expect(await lastCall(page, "extensions.remove")).toEqual({ id: DARK_READER });
  await expect(extRow(page, NOTES).locator('[data-action="open"]')).toBeFocused();
  expect(errors).toEqual([]);
});

test("a removal the host takes its time over keeps the keyboard in the extensions menu", async ({ page }) => {
  const errors = await openPopup(page, "extensions_menu", extensionsMenu);
  // As the real host does it: once the extension is out, the open menu is
  // sent the new list ("extensions.update"), and the answer to the removal
  // comes after the database, here 150 ms later. A removal that fails sends
  // no new list.
  await page.evaluate((menu) => {
    const post = window.ipc.postMessage;
    window.ipc.postMessage = (text) => {
      const message = JSON.parse(text);
      if (message.cmd !== "extensions.remove") return post(text);
      const fixture = window.__mock.fixtures["extensions.remove"];
      if (!(fixture && fixture.__error)) {
        const items = menu.items.filter((item) => item.id !== message.args.id);
        setTimeout(() => window.__mock.emit("extensions.update", { ...menu, items }), 20);
      }
      setTimeout(() => post(text), 150);
    };
  }, extensionsMenu);
  const resizes = () => calls(page, "overlay.resize");
  const remove = async () => {
    await extRow(page, NOTES).locator('[data-action="more"]').focus();
    await page.keyboard.press("Enter");
    await page.locator('.ext-more [data-action="remove-row"]').focus();
    await page.keyboard.press("Enter");
    await page.keyboard.press("Tab");
    await expect(page.locator('.ext-confirm [data-action="remove-ok"]')).toBeFocused();
    await page.keyboard.press("Enter");
  };
  // A failure: said in the question's place, and Remove has the focus again.
  await page.evaluate(() => (window.__mock.fixtures["extensions.remove"] = { __error: { code: "extension_write_failed", message: "x" } }));
  await remove();
  await expect(page.locator(".ext-confirm .text")).toHaveText("Something went wrong. Try again.");
  await expect(page.locator('.ext-confirm [data-action="remove-ok"]')).toBeFocused();
  // Removed: the new list comes first, and the keyboard goes on from the
  // row now in its place.
  await page.evaluate(() => (window.__mock.fixtures["extensions.remove"] = null));
  const before = await resizes();
  await page.keyboard.press("Enter");
  await expect(extRow(page, NOTES)).toHaveCount(0);
  await expect(extRow(page, UBLOCK).locator('[data-action="open"]')).toBeFocused();
  // The answer, once it comes, leaves it there (same-size re-renders skip
  // duplicate overlay.resize IPC, while the resized removal reports once).
  await expect.poll(resizes).toBeGreaterThanOrEqual(before + 1);
  expect(await page.evaluate(() => document.activeElement.closest(".ext-row")?.dataset.extension)).toBe(UBLOCK);
  await expect(extRow(page, UBLOCK).locator('[data-action="open"]')).toBeFocused();
  expect(errors).toEqual([]);
});

test("the menu of one extension keeps the keyboard through the question before its removal", async ({ page }) => {
  const errors = await openPopup(page, "extension_menu", { state: EXT_STATE, item: extensionsMenu.items[2] });
  await page.locator(".menu-item.danger").focus();
  await page.keyboard.press("Enter");
  await expect(page.locator('[data-action="remove-cancel"]')).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.locator(".ext-confirm")).toHaveCount(0);
  await expect(page.locator('[data-action="remove-row"]')).toBeFocused();
  expect(await calls(page, "extensions.remove")).toBe(0);
  expect(errors).toEqual([]);
});

test("the arrow keys go on from the row that has the focus: after a No, after a removal, after Tab", async ({ page }) => {
  const errors = await openPopup(page, "extensions_menu", extensionsMenu);
  const selected = page.locator(".menu-item.selected .label");
  // uBlock's actions, its removal asked and answered no: the keyboard is
  // back on "Remove from Velocity"; up is the row above it, and down from
  // there the row below that.
  await extRow(page, UBLOCK).locator('[data-action="more"]').focus();
  await page.keyboard.press("Enter");
  await page.locator('.ext-more [data-action="remove-row"]').focus();
  await page.keyboard.press("Enter");
  await expect(page.locator('[data-action="remove-cancel"]')).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.locator('.ext-more [data-action="remove-row"]')).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(selected).toHaveText("Unpin from toolbar");
  await page.locator('.ext-more [data-action="remove-row"]').focus();
  await expect(selected).toHaveCount(0);
  await page.keyboard.press("ArrowDown");
  await expect(selected).toHaveText("Manage extensions");
  await expect(page.locator(".ext-more .menu-item.selected")).toHaveCount(1);
  // Enter on a row that has the focus is that row's: nothing else opens.
  await page.locator('.ext-more [data-action="pin-row"]').focus();
  await page.keyboard.press("Enter");
  await expect.poll(() => calls(page, "extensions.pin")).toBe(1);
  expect(await calls(page, "tabs.open")).toBe(0);
  // Removed: the keyboard is on the row now in its place, and up is the
  // row above it.
  await openPopup(page, "extensions_menu", extensionsMenu);
  await extRow(page, NOTES).locator('[data-action="more"]').focus();
  await page.keyboard.press("Enter");
  await page.locator('.ext-more [data-action="remove-row"]').focus();
  await page.keyboard.press("Enter");
  await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  await expect(extRow(page, NOTES)).toHaveCount(0);
  await expect(extRow(page, UBLOCK).locator('[data-action="open"]')).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(selected).toHaveText("Dark Reader");
  // The menu of one extension, after a No.
  await openPopup(page, "extension_menu", { state: EXT_STATE, item: extensionsMenu.items[2] });
  await page.locator(".menu-item.danger").focus();
  await page.keyboard.press("Enter");
  await page.keyboard.press("Enter");
  await expect(page.locator('[data-action="remove-row"]')).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(selected).toHaveText("Unpin from toolbar");
  // The main menu, after Tab.
  await openPopup(page, "main_menu", { zoom: 1, show_bookmarks_bar: true, devtools: true, web_page: true });
  const privateWindow = page.locator(".menu-item", { hasText: "New private window" });
  for (let presses = 0; presses < 4 && !(await privateWindow.evaluate((node) => node === document.activeElement)); presses += 1) {
    await page.keyboard.press("Tab");
  }
  await expect(privateWindow).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(selected).toHaveText("History");
  await page.keyboard.press("ArrowUp");
  await expect(selected).toHaveText("New private window");
  expect(errors).toEqual([]);
});

test("an extension the engine did not start: its menus say why, and offer no page of it", async ({ page }) => {
  const item = { ...extensionsMenu.items[2], problem: "Manifest is not valid (0x80004004)" };
  // The menu of its button (which the toolbar opens when the window is refused).
  let errors = await openPopup(page, "extension_menu", { state: EXT_STATE, item });
  const words_en = await words(page);
  await expect(page.locator(".ext-note.warn .text")).toHaveText(words_en["ext.problem"]);
  // The engine's own words are not shown.
  await expect(page.locator("#popup")).not.toContainText("0x80004004");
  await expect(page.locator('[data-action="popup"]')).toBeDisabled();
  await expect(page.locator('[data-action="options"]')).toBeDisabled();
  await expect(page.locator('[data-action="remove-row"]')).toBeEnabled();
  await page.locator('[data-action="popup"]').click({ force: true });
  expect(await calls(page, "extensions.popup")).toBe(0);
  expect(errors).toEqual([]);
  // In the extensions menu its row opens its actions, which say why.
  const data = clone(extensionsMenu);
  data.items[2] = item;
  errors = await openPopup(page, "extensions_menu", data);
  await extRow(page, UBLOCK).locator(".ext-open").click();
  expect(await calls(page, "extensions.popup")).toBe(0);
  await expect(page.locator(".ext-more .ext-note.warn .text")).toHaveText(words_en["ext.problem"]);
  await expect(page.locator('.ext-more [data-action="popup"]')).toBeDisabled();
  await extRow(page, UBLOCK).locator(".ext-open").click();
  await expect(page.locator(".ext-more")).toHaveCount(0);
  // The others open their windows as before.
  await extRow(page, DARK_READER).locator(".ext-open").click();
  expect(await lastCall(page, "extensions.popup")).toEqual({ id: DARK_READER });
  expect(errors).toEqual([]);
});

test("a long list of extensions scrolls; the heading and the links stay in view", async ({ page }) => {
  const data = clone(extensionsMenu);
  data.items = Array.from({ length: 30 }, (_, index) => ({
    id: String.fromCharCode(97 + (index % 16)).repeat(16) + String(index).padStart(16, "a"),
    name: `Extension number ${index + 1}`,
    icon: null,
    pinned: index % 3 === 0,
    popup: true,
    options: true,
    problem: null,
  }));
  const { size, problems } = await showAndMeasure(page, "extensions_menu", data, {}, "en", { width: 320, height: 200 });
  expect(problems).toEqual([]);
  expect(size.height).toBeLessThanOrEqual(600);
  expect(await page.locator(".ext-list").evaluate((node) => node.scrollHeight > node.clientHeight)).toBe(true);
  await expect(page.locator(".ext-menu > .menu-title")).toBeInViewport();
  await expect(page.locator(".ext-menu > .menu-item", { hasText: "Open Chrome Web Store" })).toBeInViewport();
  // The last one is reached by scrolling the list.
  const last = page.locator(".ext-row").last();
  await last.scrollIntoViewIfNeeded();
  await expect(last).toBeInViewport();
});

test("the extensions menu fits what it reports with an extension's actions or the question open", async ({ page }) => {
  for (const lang of ["ru", "en"]) {
    const errors = collectErrors(page);
    const { problems } = await showAndMeasure(page, "extensions_menu", EXT_LONG, {}, lang, { width: 320, height: 200 });
    expect(problems).toEqual([]);
    // Waits for the size reported after `before` reports, and checks it.
    const refit = async (before) => {
      await expect.poll(() => calls(page, "overlay.resize")).toBeGreaterThan(before);
      const size = await lastCall(page, "overlay.resize");
      await page.setViewportSize({ width: size.width, height: size.height });
      return misfits(page);
    };
    // The long one, whose name is cut.
    let before = await calls(page, "overlay.resize");
    await page.locator(".ext-row").last().locator('[data-action="more"]').click();
    expect(await refit(before)).toEqual([]);
    before = await calls(page, "overlay.resize");
    await page.locator(".ext-more .menu-item.danger").click();
    await expect(page.locator(".ext-confirm")).toHaveCount(1);
    expect(await refit(before)).toEqual([]);
    // The question about a long name wraps instead of widening the menu.
    const confirm = await page.locator(".ext-confirm .text").evaluate((node) => node.getBoundingClientRect().height / parseFloat(getComputedStyle(node).lineHeight));
    expect(confirm).toBeGreaterThan(1.5);
    expect((await lastCall(page, "overlay.resize")).width).toBeLessThanOrEqual(382);
    expect(errors).toEqual([]);
  }
});

test("the menu of a pinned extension: its window, its options, its pin, its removal", async ({ page }) => {
  const item = extensionsMenu.items[2]; // uBlock Origin Lite, pinned
  const errors = await openPopup(page, "extension_menu", { state: EXT_STATE, item }, { "extensions.pin": { pinned: false } });
  await expect(page.locator(".menu-title")).toHaveText("uBlock Origin Lite");
  await expect(page.locator(".menu-item")).toHaveText(["Extension window", "Options", "Unpin from toolbar", "Remove from Velocity", "Manage extensions"]);
  await expect(page.locator(".menu-sep")).toHaveCount(2);
  await expect(page.locator(".menu-item.danger")).toHaveText("Remove from Velocity");
  // The host closes the menu itself when the window opens.
  await page.locator(".menu-item", { hasText: "Extension window" }).click();
  expect(await lastCall(page, "extensions.popup")).toEqual({ id: UBLOCK });
  expect(await calls(page, "overlay.close")).toBe(0);
  await page.locator(".menu-item", { hasText: "Options" }).click();
  expect(await lastCall(page, "extensions.open")).toEqual({ id: UBLOCK, page: "options" });
  expect(await calls(page, "overlay.close")).toBe(1);
  // Unpinned, then closed: the toolbar loses its button.
  await page.locator(".menu-item", { hasText: "Unpin from toolbar" }).click();
  expect(await lastCall(page, "extensions.pin")).toEqual({ id: UBLOCK, pinned: false });
  await expect.poll(() => calls(page, "overlay.close")).toBe(2);
  await page.locator(".menu-item", { hasText: "Manage extensions" }).click();
  expect(await lastCall(page, "command.run")).toEqual({ name: "open_extensions" });

  // Removing asks first, in place of the rows.
  await page.locator(".menu-item.danger").click();
  await expect(page.locator(".ext-confirm .text")).toHaveText('Remove "uBlock Origin Lite"?');
  await expect(page.locator(".menu-item")).toHaveCount(0);
  await expect(page.locator(".menu-title")).toHaveText("uBlock Origin Lite");
  await page.locator('[data-action="remove-cancel"]').click();
  await expect(page.locator(".menu-item")).toHaveCount(5);
  expect(await calls(page, "extensions.remove")).toBe(0);
  const closes = await calls(page, "overlay.close");
  await page.locator(".menu-item.danger").click();
  await page.locator('[data-action="remove-ok"]').click();
  expect(await lastCall(page, "extensions.remove")).toEqual({ id: UBLOCK });
  await expect.poll(() => calls(page, "overlay.close")).toBe(closes + 1);
  expect(errors).toEqual([]);
});

test("the menu of an extension that is gone, or that cannot run here", async ({ page }) => {
  let errors = await openPopup(page, "extension_menu", { state: EXT_STATE, item: null });
  await expect(page.locator(".empty")).toHaveText("No extensions are turned on");
  await expect(page.locator(".menu-item")).toHaveText(["Manage extensions"]);
  await page.locator(".menu-item").click();
  expect(await lastCall(page, "command.run")).toEqual({ name: "open_extensions" });
  expect(errors).toEqual([]);
  // On a browser page, with no window and no options: the note, and only
  // what it has.
  errors = await openPopup(page, "extension_menu", { state: { ...EXT_STATE, page: "internal" }, item: extensionsMenu.items[1] });
  await expect(page.locator(".ext-note .text")).toHaveText("Extensions don't run on browser pages");
  await expect(page.locator(".menu-item")).toHaveText(["Pin to toolbar", "Remove from Velocity", "Manage extensions"]);
  await expect(page.locator(".menu-sep")).toHaveCount(1);
  await page.locator(".menu-item", { hasText: "Pin to toolbar" }).click();
  expect(await lastCall(page, "extensions.pin")).toEqual({ id: NOTES, pinned: true });
  // Held back: a warning.
  errors = await openPopup(page, "extension_menu", { state: { ...EXT_STATE, held: true }, item: extensionsMenu.items[2] });
  await expect(page.locator(".ext-note")).toHaveClass(/warn/);
  expect(errors).toEqual([]);
});

test("the extension menus speak Russian", async ({ page }) => {
  await installMockHost(page);
  await page.goto("/overlay.html?theme=light&lang=ru");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  const show = (kind, data) =>
    page.evaluate(([kind, data]) => window.__mock.emit("overlay.show", { kind, data, generation: 2, max_width: 900, max_height: 600, anchor_width: 32 }), [kind, data]);
  await show("extensions_menu", { ...extensionsMenu, state: { ...EXT_STATE, running: false, restart_needed: true } });
  await expect(page.locator(".ext-menu > .menu-title")).toHaveText("Расширения");
  await expect(page.locator(".ext-note .text")).toHaveText("Расширения заработают после перезапуска браузера.");
  await expect(page.locator('[data-action="restart"]')).toHaveText("Перезапустить");
  await expect(extRow(page, NOTES).locator(".hint")).toHaveText("Без окна");
  await expect(extRow(page, UBLOCK).locator('[data-action="pin"]')).toHaveAttribute("title", "Открепить от панели");
  await expect(extRow(page, DARK_READER).locator('[data-action="pin"]')).toHaveAttribute("title", "Закрепить на панели");
  await expect(extRow(page, UBLOCK).locator('[data-action="more"]')).toHaveAttribute("title", "Другие действия");
  await expect(page.locator(".ext-menu > .menu-item")).toHaveText(["Управление расширениями", "Открыть Chrome Web Store"]);
  await extRow(page, UBLOCK).locator('[data-action="more"]').click();
  await expect(page.locator(".ext-more .menu-item")).toHaveText(["Окно расширения", "Параметры", "Открепить от панели", "Удалить из Velocity", "Управление расширениями"]);
  await page.locator(".ext-more .menu-item.danger").click();
  await expect(page.locator(".ext-confirm .text")).toHaveText("Удалить «uBlock Origin Lite»?");
  await expect(page.locator(".ext-confirm .btn")).toHaveText(["Отмена", "Удалить"]);
  const problem = { ...extensionsMenu.items[0], problem: "Manifest is not valid" };
  await show("extensions_menu", { ...extensionsMenu, items: [problem], state: { ...EXT_STATE, held: true } });
  await expect(page.locator(".ext-note .text")).toHaveText("Расширения выключены, пока обязательный прокси ждёт перезапуска браузера.");
  await expect(page.locator(".ext-row .hint")).toHaveText("Не запустилось");
  // Why, in Russian, not in the engine's English.
  await expect(page.locator(".ext-row .hint")).toHaveAttribute("title", (await words(page, "ru"))["ext.problem"]);
  await show("extensions_menu", { ...extensionsMenu, items: [], state: { ...EXT_STATE, supported: false } });
  await expect(page.locator(".ext-note .text")).toHaveText("Расширения работают только в Windows.");
  await expect(page.locator(".ext-list .empty")).toHaveText("Нет включённых расширений");
  await show("extension_menu", { state: { ...EXT_STATE, page: "internal" }, item: extensionsMenu.items[0] });
  await expect(page.locator(".ext-note .text")).toHaveText("Расширения не работают на страницах браузера");
  await expect(page.locator(".menu-item")).toHaveText(["Окно расширения", "Параметры", "Закрепить на панели", "Удалить из Velocity", "Управление расширениями"]);
});

test("what an extension calls itself is text in its menus, and only a data: picture is shown", async ({ page }) => {
  const hostile = '<img src=x onerror="window.__pwned=1">';
  const data = clone(extensionsMenu);
  data.items[0] = { ...data.items[0], name: hostile, problem: hostile, icon: "https://tracker.example/icon.png" };
  const errors = await openPopup(page, "extensions_menu", data);
  const row = extRow(page, DARK_READER);
  await expect(row.locator(".label")).toHaveText(hostile);
  await expect(row.locator(".ext-open")).toHaveAttribute("title", hostile);
  // The engine's own words about a failure are never shown: the tooltip
  // says why in words of the interface.
  await expect(row.locator(".hint")).toHaveText("Didn't start");
  await expect(row.locator(".hint")).toHaveAttribute("title", (await words(page))["ext.problem"]);
  await expect(row.locator("img")).toHaveCount(0);
  await expect(row.locator(".favicon.letter")).toHaveText("<");
  await row.locator('[data-action="more"]').click();
  await page.locator(".ext-more .menu-item.danger").click();
  await expect(page.locator(".ext-confirm .text")).toHaveText(`Remove "${hostile}"?`);
  await openPopup(page, "extension_menu", { state: EXT_STATE, item: data.items[0] });
  await expect(page.locator(".menu-title")).toHaveText(hostile);
  expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
  expect(await page.locator("img[src='x'], img[src^='https:']").count()).toBe(0);
  expect(errors).toEqual([]);
});

test("downloads popup updates a running download in place: a press on its button survives the progress", async ({ page }) => {
  const running = (received) => [
    { id: 1, url: "https://example.com/big.iso", path: "C:\\Users\\me\\Downloads\\big.iso", mime: "", total_bytes: 1048576, received_bytes: received, state: "in_progress", danger: "safe", error: null, started_at: 1, ended_at: null },
  ];
  const errors = await openPopup(page, "downloads", {}, { "downloads.list": running(262144) });
  const row = page.locator(".dl-item").first();
  await expect(row.locator(".dl-bar span")).toHaveAttribute("style", /width: 25%/);
  const resizes = await page.evaluate(() => window.__mock.count("overlay.resize"));
  await page.evaluate(() => {
    window.__pause = document.querySelector('.dl-item [aria-label="Pause"]');
  });
  // The pointer goes down on Pause; progress comes before it goes up.
  const pause = row.getByRole("button", { name: "Pause" });
  const box = await pause.boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.down();
  await page.evaluate((list) => {
    window.__mock.fixtures["downloads.list"] = list;
    window.__mock.emit("downloads.changed", null);
  }, running(524288));
  await expect(row.locator(".dl-bar span")).toHaveAttribute("style", /width: 50%/);
  await expect(row.locator(".sub")).toHaveText("512\u00a0KB of 1\u00a0MB");
  // The same button, still in the page, takes the click.
  expect(await page.evaluate(() => window.__pause.isConnected && window.__pause === document.querySelector('.dl-item [aria-label="Pause"]'))).toBe(true);
  await page.mouse.up();
  expect(await page.evaluate(() => window.__mock.last("downloads.pause"))).toEqual({ id: 1 });
  // Progress alone changes no size: the host is not told again.
  expect(await page.evaluate(() => window.__mock.count("overlay.resize"))).toBe(resizes);
  expect(errors).toEqual([]);
});

test("downloads popup serializes changes arriving before the initial list", async ({ page }) => {
  const errors = collectErrors(page);
  const start = Date.now();
  await page.clock.install({ time: start });
  await installMockHost(page);
  await page.goto("/overlay.html?theme=dark&lang=en");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.clock.pauseAt(start + 60_000);
  await page.evaluate(() => {
    const mock = window.__mock;
    mock.fixtures["downloads.list"] = { __delay: 1000, __data: mock.fixtures["downloads.list"] };
    mock.emit("overlay.show", { kind: "downloads", data: {}, generation: 7, max_width: 900, max_height: 600 });
  });
  await expect.poll(() => page.evaluate(() => window.__mock.count("downloads.list"))).toBe(1);
  await page.evaluate(() => {
    window.__mock.fixtures["downloads.list"] = [];
    window.__mock.emit("downloads.changed", null);
    window.__mock.emit("downloads.changed", null);
  });
  await page.clock.runFor(500);
  expect(await page.evaluate(() => window.__mock.count("downloads.list"))).toBe(1);
  await page.clock.runFor(600);
  await expect(page.locator(".dl-list")).toHaveText("No downloads yet");
  expect(await page.evaluate(() => window.__mock.count("downloads.list"))).toBe(2);
  expect(errors).toEqual([]);
});

test("downloads popup keeps the other rows when one download finishes or pauses, or another starts", async ({ page }) => {
  const iso = (state, received) => ({
    id: 1, url: "https://example.com/big.iso", path: "C:\\Users\\me\\Downloads\\big.iso", mime: "", total_bytes: 1048576, received_bytes: received,
    state, danger: "safe", error: null, started_at: 1, ended_at: state === "completed" ? 3 : null,
  });
  const pdf = { id: 2, url: "https://example.com/report.pdf", path: "C:\\Users\\me\\Downloads\\report.pdf", mime: "application/pdf", total_bytes: 20480, received_bytes: 20480, state: "completed", danger: "safe", error: null, started_at: 1, ended_at: 2 };
  const zip = { ...iso("in_progress", 1000), id: 3, path: "C:\\Users\\me\\Downloads\\photos.zip" };
  const push = async (list) => {
    await page.evaluate((next) => {
      window.__mock.fixtures["downloads.list"] = next;
      window.__mock.emit("downloads.changed", null);
    }, list);
  };
  const report = () => page.locator('.dl-item[data-id="2"]');
  const show = () => report().getByRole("button", { name: "Show in folder" });
  // Is the keyboard still on the report's "Show in folder", the very button
  // it was put on?
  const kept = () => page.evaluate(() => window.__show.isConnected && document.activeElement === window.__show);

  // The keyboard on the finished report's "Show in folder".
  const errors = await openPopup(page, "downloads", {}, { "downloads.list": [iso("in_progress", 262144), pdf], "downloads.show": null });
  await show().focus();
  await page.evaluate(() => (window.__show = document.activeElement));
  // The other download finishes: its row is drawn anew, the report's stays.
  await push([iso("completed", 1048576), pdf]);
  await expect(page.locator('.dl-item[data-id="1"]')).toHaveClass(/completed/);
  expect(await kept()).toBe(true);
  // A new one starts, at the top.
  await push([zip, iso("completed", 1048576), pdf]);
  await expect(page.locator(".dl-item")).toHaveCount(3);
  await expect(page.locator(".dl-item").first()).toHaveAttribute("data-id", "3");
  expect(await kept()).toBe(true);
  // One goes from the list.
  await push([zip, pdf]);
  await expect(page.locator(".dl-item")).toHaveCount(2);
  expect(await kept()).toBe(true);

  // The pointer goes down on the report's "Show in folder"; the other
  // download pauses before it goes up: the click still lands.
  await openPopup(page, "downloads", {}, { "downloads.list": [iso("in_progress", 262144), pdf], "downloads.show": null });
  const box = await show().boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.down();
  await push([iso("paused", 262144), pdf]);
  await expect(page.locator('.dl-item[data-id="1"]')).toHaveClass(/paused/);
  await page.mouse.up();
  await expect.poll(() => page.evaluate(() => window.__mock.count("downloads.show"))).toBe(1);
  expect(await page.evaluate(() => window.__mock.last("downloads.show"))).toEqual({ id: 2 });
  expect(errors).toEqual([]);
});

test("downloads popup keeps up with two downloads that report all the time", async ({ page }) => {
  const errors = await openPopup(page, "downloads", {}, { "downloads.list": [] });
  const before = await page.evaluate(() => window.__mock.count("downloads.list"));
  // Two downloads, each reporting four times a second on its own clock,
  // for two seconds: there is never a quiet moment.
  await page.evaluate(async () => {
    let received = 0;
    const list = () => [
      { id: 1, url: "https://example.com/a.iso", path: "C:\\a.iso", mime: "", total_bytes: 100000000, received_bytes: (received += 1000000), state: "in_progress", danger: "safe", error: null, started_at: 1, ended_at: null },
      { id: 2, url: "https://example.com/b.iso", path: "C:\\b.iso", mime: "", total_bytes: 100000000, received_bytes: received, state: "in_progress", danger: "safe", error: null, started_at: 1, ended_at: null },
    ];
    const end = Date.now() + 2000;
    while (Date.now() < end) {
      window.__mock.fixtures["downloads.list"] = list();
      window.__mock.emit("downloads.changed", null);
      await new Promise((resolve) => setTimeout(resolve, 125));
    }
  });
  const asked = (await page.evaluate(() => window.__mock.count("downloads.list"))) - before;
  // About every 300 ms, not once per report and not never.
  expect(asked).toBeGreaterThanOrEqual(4);
  expect(asked).toBeLessThanOrEqual(9);
  await expect(page.locator(".dl-item")).toHaveCount(2);
  expect(errors).toEqual([]);
});

test.describe("popup animations", () => {
  test.use({ reducedMotion: "no-preference" });

  test("what a popup shows fades in, and does not with the switch off", async ({ page }) => {
    const errors = await openPopup(page, "proxy");
    const running = () => page.evaluate(() => document.getAnimations().filter((a) => a.animationName === "popup-in").length);
    await expect(page.locator(".popup.entering")).toHaveCount(1);
    expect(await page.evaluate(() => getComputedStyle(document.querySelector(".popup > *")).animationName)).toBe("popup-in");
    await page.evaluate(() => window.__mock.emit("ui.config", { popup_animations: false }));
    expect(await page.evaluate(() => getComputedStyle(document.querySelector(".popup > *")).animationName)).toBe("none");
    expect(await running()).toBe(0);
    expect(errors).toEqual([]);
  });
});


test("a tab's card says its title, its site and how it is", async ({ page }) => {
  const errors = await openPopup(page, "tab_card", {
    id: 3,
    title: "A page <b>title</b>",
    url: "https://пример.рф/path?q=1",
    state: "sleeping",
    proxied: true,
    audible: false,
    muted: true,
    blocked: 4,
  });
  await expect(page.locator(".tab-card-title")).toHaveText("A page <b>title</b>");
  await expect(page.locator(".tab-card-site")).toHaveText(new URL("https://пример.рф/").host);
  await expect(page.locator(".tab-card-fact")).toHaveText(["Sleeping to save memory", "Through its own proxy", "Muted", "Blocked: 4"]);
  expect(errors).toEqual([]);
});

test("a tab's card of a tab the host no longer has closes", async ({ page }) => {
  await openPopup(page, "tab_card", { id: 5, title: "x", url: "https://a.example/" });
  await page.evaluate(() => window.__mock.emit("overlay.show", { kind: "tab_card", data: {}, generation: 8, max_width: 900, max_height: 600, anchor_width: 640 }));
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.close"))).toBe(1);
});

test("a right click on the address bar's field gives cut, copy, paste and select all", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const errors = await openPopup(page, "omnibox", { text: "не могу скопировать" });
  const input = page.locator(".palette-input");
  await expect(input).toHaveValue("не могу скопировать");
  await input.click({ button: "right" });
  const menu = page.locator(".edit-menu");
  await expect(menu).toBeVisible();
  await expect(menu.locator(".edit-menu-item")).toHaveText(["Cut", "Copy", "Paste", "Select all"]);
  // Select all, then copy: the text is on the clipboard.
  await menu.locator("[data-edit=select_all]").click();
  await expect(menu).toHaveCount(0);
  expect(await input.evaluate((el) => el.selectionEnd - el.selectionStart)).toBe("не могу скопировать".length);
  await input.click({ button: "right" });
  await page.locator("[data-edit=copy]").click();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe("не могу скопировать");
  // Paste puts it in place of the selection, as typing it would.
  await page.evaluate(() => navigator.clipboard.writeText("вставлено"));
  await input.evaluate((el) => el.select());
  await input.click({ button: "right" });
  await page.locator("[data-edit=paste]").click();
  await expect(input).toHaveValue("вставлено");
  // The menu stays inside the popup, and Escape closes it.
  await input.click({ button: "right" });
  const box = await page.locator(".edit-menu").boundingBox();
  const size = page.viewportSize();
  expect(box.x + box.width).toBeLessThanOrEqual(size.width);
  await page.keyboard.press("Escape");
  await expect(page.locator(".edit-menu")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("cut preserves selected text when the clipboard refuses the write", async ({ page }) => {
  const errors = await openPopup(page, "omnibox", { text: "keep this text" });
  const input = page.locator(".palette-input");
  await page.evaluate(() => {
    navigator.clipboard.writeText = () => {
      document.body.dataset.clipboardAttempted = "true";
      return Promise.reject(new Error("clipboard access denied"));
    };
  });
  await input.evaluate((field) => field.select());
  await input.click({ button: "right" });
  await page.locator("[data-edit=cut]").click();
  await expect(page.locator("body")).toHaveAttribute("data-clipboard-attempted", "true");
  await expect(input).toHaveValue("keep this text");
  expect(errors).toEqual([]);
});

test("the main menu zoom percentage resets zoom without closing the menu", async ({ page }) => {
  const errors = await openPopup(page, "main_menu", { zoom: 1.25 }, { "tabs.zoom": { zoom: 1 } });
  const control = page.locator(".menu-zoom button.value");
  await expect(control).toHaveText("125%");
  await control.press("Enter");
  await expect(control).toHaveText("100%");
  expect(await page.evaluate(() => window.__mock.last("tabs.zoom"))).toEqual({ dir: "reset" });
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(0);
  expect(errors).toEqual([]);
});

test("tab search keeps readable rows and reuses buttons across filtering and history", async ({ page }) => {
  const tabs = Array.from({ length: 200 }, (_, id) => ({
    id, title: id === 0 ? "Unique project notes" : "Project notes", url: "https://team" + id + ".example/docs",
  }));
  const errors = await openPopup(page, "tab_search", {}, {
    "tabs.list": { tabs, active: 199 },
    "history.query": [{ title: "Docs archive", url: "https://archive.example/docs" }],
  });
  const rows = page.getByRole("option");
  const input = page.getByRole("combobox");
  await expect(rows).toHaveCount(200);
  expect((await rows.first().boundingBox()).height).toBeGreaterThanOrEqual(32);
  await expect(rows.first()).toContainText("team0.example");
  const first = await rows.first().elementHandle();
  await input.evaluate(field => {
    field.value = "docs";
    field.dispatchEvent(new Event("input", { bubbles: true }));
    document.querySelector(".tab-search-list").scrollTop = 500;
  });
  await expect(rows).toHaveCount(201);
  expect(await page.locator(".tab-search-list").evaluate(list => list.scrollTop)).toBe(500);
  expect(await first.evaluate(el => el.isConnected)).toBe(true);
  await input.press("End");
  await expect(rows.last()).toBeInViewport();
  await page.evaluate(() => { window.__mock.fixtures["history.query"] = []; });
  await input.fill("unique");
  await expect(rows).toHaveCount(1);
  expect(await first.evaluate(el => el.isConnected)).toBe(true);
  await expect(rows.first()).toHaveAttribute("aria-selected", "true");
  await expect(input).toHaveAttribute("aria-activedescendant", "tab-search-opt-0");
  expect(errors).toEqual([]);
});

test("holding Enter in tab search opens a history result only once", async ({ page }) => {
  const errors = await openPopup(page, "tab_search", {}, {
    "tabs.list": { tabs: [], closed: [] },
    "history.query": [{ title: "Notes", url: "https://notes.example/" }],
  });
  const input = page.getByRole("combobox");
  await input.fill("notes");
  await expect(page.getByRole("option")).toContainText("Notes");
  await expect(input).toBeFocused();
  await page.keyboard.down("Enter");
  await page.keyboard.down("Enter");
  await page.keyboard.up("Enter");
  expect(await page.evaluate(() => window.__mock.count("tabs.open"))).toBe(1);
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(1);
  expect(errors).toEqual([]);
});

test("holding Delete in tab search closes only one tab per press", async ({ page }) => {
  await openPopup(page, "tab_search");
  await expect(page.getByRole("combobox")).toBeFocused();
  await page.keyboard.down("Delete");
  await page.keyboard.down("Delete");
  await page.keyboard.up("Delete");
  await expect(page.getByRole("option")).toHaveCount(3);
  await page.keyboard.press("Delete");
  await expect(page.getByRole("option")).toHaveCount(2);
  expect(await page.evaluate(() => window.__mock.count("tabs.close"))).toBe(2);
});

test("downloads popup ignores repeated Retry while the same download is being restarted", async ({ page }) => {
  const errors = await openPopup(page, "downloads", {}, {
    "downloads.list": [{ ...DOWNLOADS[2], url: "https://example.com/file.zip", state: "interrupted", retryable: true }],
    "downloads.retry": { __delay: 300, __data: null },
  });
  const button = page.locator('[data-action="retry"]');
  await button.evaluate(el => { el.click(); el.click(); });
  expect(await page.evaluate(() => window.__mock.count("downloads.retry"))).toBe(1);
  await expect(button).toBeEnabled();
  expect(errors).toEqual([]);
});

test("editing a selected suggestion makes Enter use the new text immediately", async ({ page }) => {
  const errors = await openPopup(page, "omnibox", { text: "rust" });
  const input = page.locator(".palette-input");
  await expect(page.locator(".suggestion")).toHaveCount(4);
  await input.press("ArrowDown");
  await page.evaluate(() => {
    window.__mock.fixtures["omnibox.query"] = { __delay: 1000, __data: { items: [] } };
  });
  await input.fill("fresh query");
  await input.press("Enter");
  expect(await page.evaluate(() => window.__mock.last("nav.go").input)).toBe("fresh query");
  await expect(input).toHaveAttribute("aria-expanded", "false");
  expect(errors).toEqual([]);
});

test("a delayed Paste and Go cannot navigate from a replaced address bar", async ({ page }) => {
  const errors = await openPopup(page, "omnibox", { text: "" });
  await page.evaluate(() => {
    navigator.clipboard.readText = () => new Promise(resolve => {
      window.__finishClipboardRead = resolve;
    });
  });
  const input = page.locator(".palette-input");
  await input.press("Control+Shift+KeyL");
  await page.evaluate(async () => {
    window.__mock.emit("overlay.show", {
      kind: "omnibox", data: { text: "replacement" }, generation: 8,
    });
    window.__finishClipboardRead("https://old-address.invalid/");
    await Promise.resolve();
  });
  await expect(input).toHaveValue("replacement");
  expect(await page.evaluate(() => window.__mock.count("nav.go"))).toBe(0);
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(0);
  expect(errors).toEqual([]);
});

test("the address bar keeps only the last pending query during a burst", async ({ page }) => {
  const errors = await openPopup(page, "omnibox", { text: "" });
  const sent = () => page.evaluate(() => window.__mock.calls.filter(c => c.cmd === "omnibox.query").map(c => c.args.text));
  await page.evaluate(() => {
    const input = document.querySelector(".palette-input");
    const fixtures = window.__mock.fixtures;
    fixtures["omnibox.query"] = { __delay: 150, __data: fixtures["omnibox.query"] };
    for (const text of ["r", "ru", "rus", "rust"]) {
      input.value = text;
      input.dispatchEvent(new InputEvent("input", { inputType: "insertText" }));
    }
  });
  await expect(page.locator(".palette-input")).toHaveValue("rust-lang.org");
  expect(await sent()).toEqual(["r", "rust"]);
  expect(errors).toEqual([]);
});

test("tab search reopens the chosen closed tab even after Delete shifts the list", async ({ page }) => {
  const errors = await openPopup(page, "tab_search", {}, {
    "tabs.list": {
      tabs: [{ id: 1, title: "First" }, { id: 2, title: "Second" }],
      closed: [{ title: "Notes", url: "https://notes.example/", closed_id: 42 }],
    },
  });
  const input = page.getByRole("combobox");
  await input.press("Delete");
  await expect(page.getByRole("option")).toHaveCount(2);
  await input.press("End");
  await input.press("Enter");
  expect(await page.evaluate(() => window.__mock.last("tabs.reopen_closed"))).toEqual({ closed_id: 42 });
  expect(errors).toEqual([]);
});

test("tab search preserves the host's history order and opens the selected URL", async ({ page }) => {
  const errors = await openPopup(page, "tab_search", {}, {
    "tabs.list": { tabs: [] },
    "history.query": [
      { title: "Latest notes", url: "https://one.example/" },
      { title: "Notes", url: "https://two.example/" },
    ],
  });
  const input = page.getByRole("combobox");
  await input.fill("notes");
  await expect(page.locator(".tab-search-list .label")).toHaveText(["Latest notes", "Notes"]);
  await input.press("ArrowDown");
  await input.press("Enter");
  expect(await page.evaluate(() => window.__mock.last("tabs.open").url)).toBe("https://two.example/");
  expect(errors).toEqual([]);
});

test("tab search uses the same ranking cases for local tabs and Rust history", async ({ page }) => {
  const { newestFirst, queries } = require("../tab-search-cases.json");
  const tabs = newestFirst.map((tab, id) => ({ ...tab, id: id + 1 }));
  const errors = await openPopup(page, "tab_search", {}, { "tabs.list": { tabs } });
  for (const [text, expected] of queries) {
    await page.getByRole("combobox").fill(text);
    await expect(page.locator(".tab-search-list .label"), text).toHaveText(expected.map(i => tabs[i].title));
  }
  expect(errors).toEqual([]);
});

test("country routes from different subscriptions have separate quick actions", async ({page})=>{
  const state=structuredClone(defaults["proxy.state"]);
  state.countries=[{id:7,country:[1,"DE",100],title:"First",suffix:"First",ms:26,selected:true},{id:8,country:[2,"DE",101],title:"Second",suffix:"Second",ms:40}];
  const errors=await openPopup(page,"proxy",{},{"proxy.state":state,"proxy.activate":{restart:false}});
  const rows=page.locator('.proxy-option[data-country="DE"]');
  await expect(rows).toHaveCount(2);
  await expect(rows.first()).toContainText("Germany · First");
  await expect(rows.first()).toContainText("26 ms");
  await rows.last().click();
  expect(await page.evaluate(()=>window.__mock.last("proxy.activate"))).toEqual({id:8,country:[2,"DE",101]});
  expect(errors).toEqual([]);
});

test("bookmark menu loads the next batch without rebuilding visible rows", async ({ page }) => {
  const items = Array.from({ length: 142 }, (_, i) => ({
    id: i + 10, title: "Link " + i, url: "https://test.example/" + i, is_folder: false
  }));
  const errors = await openPopup(page, "bookmark_folder", { id: 1, skip: 5 }, { "bookmarks.children": items });
  const links = page.locator(".bm-menu .menu-item:not(.bm-next)");
  const more = page.locator(".bm-menu .bm-next");
  await expect(links).toHaveCount(64);
  await expect(links.first().locator(".label")).toHaveText("Link 5");
  await links.first().evaluate((el) => { window.__firstLink = el; });
  await more.click();
  await expect(links).toHaveCount(128);
  expect(await links.first().evaluate((el) => el === window.__firstLink)).toBe(true);
  await more.click();
  await expect(links).toHaveCount(137);
  await expect(links.last().locator(".label")).toHaveText("Link 141");
  await expect(more).toHaveCount(0);
  expect(await page.evaluate(() => window.__mock.last("bookmarks.children"))).toEqual({ id: 1, offset: 133 });
  expect(errors).toEqual([]);
});

test("combined search groups bookmarks before history and opens the stored URL", async ({ page }) => {
  const errors = await openPopup(page, "tab_search", {}, {
    "history.query": [
      { title: "Work notes", url: "https://example.net/saved", bookmark: true },
      { title: "Travel notes", url: "https://example.net/travel", bookmark: false },
    ],
  });
  const input = page.getByRole("combobox");
  await input.fill("notes");
  await expect(page.locator(".tab-search-list .menu-title")).toHaveText(["Bookmarks", "History"]);
  await input.press("Enter");
  expect(await page.evaluate(() => window.__mock.last("tabs.open"))).toEqual({ url: "https://example.net/saved", disposition: "foreground" });
  expect(errors).toEqual([]);
});

test("saved sources reject late replies even when the query stays the same", async ({ page }) => {
  await openPopup(page, "tab_search", {}, {
    "history.query": { __delay: 350, __data: [{ title: "Old", url: "https://example.net/" }] },
  });
  await page.locator('[data-scope="history"]').click();
  await expect.poll(() => page.evaluate(() => window.__mock.count("history.query"))).toBe(1);
  await page.evaluate(() => {
    window.__mock.fixtures["history.query"] = [{ title: "Project", url: "https://example.org/", bookmark: true }];
  });
  await page.locator('[data-scope="bookmarks"]').click();
  await expect(page.getByRole("option")).toHaveText("Projectexample.org");
  await expect(page.getByRole("combobox")).toBeFocused();
  expect(await page.evaluate(() => window.__mock.last("history.query"))).toMatchObject({ scope: "bookmarks", text: "" });
  await page.locator('[data-scope="tabs"]').click();
  await page.getByRole("combobox").fill("rust");
  await expect(page.getByRole("option")).toHaveCount(1);
  expect(await page.evaluate(() => window.__mock.count("history.query"))).toBe(2);
});

test("private search never offers saved sources", async ({ page }) => {
  await openPopup(page, "tab_search", {}, { "tabs.list": { private: true, tabs: [] } });
  await expect(page.locator(".search-scopes")).toHaveCount(0);
  await page.getByRole("combobox").fill("notes");
  expect(await page.evaluate(() => window.__mock.count("history.query"))).toBe(0);
});

test("downloads popup patches bytes during a pending load and never revives a finished row", async ({ page }) => {
  const running = { ...defaults["downloads.list"][0], id: 33, total_bytes: 100, received_bytes: 5 };
  await openPopup(page, "downloads", {}, { "downloads.list": [running] });
  await expect(page.locator(".dl-bar span")).toHaveAttribute("style", /width: 5%/);
  expect(await page.evaluate(() => window.__mock.last("downloads.list"))).toEqual({limit:8, recent:true});
  await page.evaluate(() => {
    const m = window.__mock;
    m.fixtures["downloads.list"] = { __delay: 300, __data: m.fixtures["downloads.list"] };
    m.emit("downloads.changed", {});
  });
  await expect.poll(() => page.evaluate(() => window.__mock.count("downloads.list"))).toBe(2);
  const progress = () => page.evaluate(() => window.__mock.emit("downloads.progress", {id:33, total_bytes:100, received_bytes:85}));
  await progress();
  await page.waitForTimeout(380);
  await expect(page.locator(".dl-bar span")).toHaveAttribute("style", /width: 85%/);
  expect(await page.evaluate(() => window.__mock.count("downloads.list"))).toBe(2);
  await page.evaluate(row => {
    window.__mock.fixtures["downloads.list"] = [{ ...row, state:"completed" }];
    window.__mock.emit("downloads.changed", {});
  }, running);
  await expect(page.locator(".dl-item.completed")).toHaveCount(1);
  await progress();
  await expect(page.locator(".dl-bar")).toHaveCount(0);
});

test("tab search reads shared host icons from the history picker", async ({ page }) => {
  const items = [{ title: "Docs.rs", url: "https://docs.rs/", host: "docs.rs", bookmark: false }];
  const icons = { "docs.rs": "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==" };
  const errors = await openPopup(page, "tab_search", {}, { "history.query": { items, icons } });
  await page.locator(".tab-search-input").fill("docs.rs");
  await expect(page.locator(".tab-search-list .menu-item img.favicon")).toHaveCount(1);
  expect(await page.evaluate(() => window.__mock.last("history.query").grouped_icons)).toBe(true);
  expect(errors).toEqual([]);
});

test("tab search uses ranked snapshot IDs, drops stale answers and reuses buttons", async ({ page }) => {
  const snapshot = { search_generation: 19, tabs: [
    { id: 1, title: "First", url: "https://first.example" },
    { id: 2, title: "Second", url: "https://second.example" },
  ], closed: [{ closed_id: 3, title: "Closed", url: "https://closed.example" }] };
  const errors = await openPopup(page, "tab_search", {}, { "tabs.list": snapshot });
  const input = page.locator(".tab-search-input");
  const rows = page.locator(".tab-search-list .menu-item");
  await rows.nth(1).evaluate(node => { window.savedButton = node; });
  await page.evaluate(() => {
    window.__mock.fixtures["tabs.list"] = { __delay: 280, __data: { open: [1], closed: [] } };
  });
  await input.fill("old");
  await expect.poll(() => page.evaluate(() => window.__mock.count("tabs.list"))).toBe(2);
  await page.evaluate(() => { window.__mock.fixtures["tabs.list"] = { open: [2], closed: [3] }; });
  await input.fill("latest");
  await expect(rows).toHaveCount(2);
  expect(await rows.first().evaluate(node => node === window.savedButton)).toBe(true);
  await expect(rows.last()).toContainText("Closed");
  expect(await page.evaluate(() => window.__mock.last("tabs.list"))).toEqual({ for_search: true, query: "latest", search_generation: 19 });
  await input.press("Enter");
  await expect.poll(() => page.evaluate(() => window.__mock.last("tabs.activate"))).toEqual({ id: 2 });
  expect(errors).toEqual([]);
});

test("Enter while a tab ranking is pending uses the new query", async ({ page }) => {
  const snapshot = { ...defaults["tabs.list"], search_generation: 3 };
  const errors = await openPopup(page, "tab_search", {}, { "tabs.list": snapshot });
  await page.evaluate(() => { window.__mock.fixtures["tabs.list"] = { __delay: 300, __data: { open: [], closed: [] } }; });
  const input = page.locator(".tab-search-input");
  await input.fill("LEARN rust");
  await input.press("Enter");
  const rust = snapshot.tabs.find(tab => tab.title.includes("Rust Programming Language"));
  await expect.poll(() => page.evaluate(() => window.__mock.last("tabs.activate"))).toEqual({ id: rust.id });
  expect(errors).toEqual([]);
});

test("zoom controls expose localized aria-labels for zoom out, reset, zoom in and fullscreen", async ({ page }) => {
  const errors = await openPopup(page, "main_menu", { zoom: 1.25 });
  const zoom = page.locator(".menu-zoom");
  await expect(zoom.getByRole("button", { name: "Zoom out" })).toBeVisible();
  await expect(zoom.getByRole("button", { name: "Zoom in" })).toBeVisible();
  await expect(zoom.getByRole("button", { name: "Full screen" })).toBeVisible();
  await expect(zoom.locator("button.value")).toHaveAttribute("aria-label", /Reset zoom · 125%/);
  expect(errors).toEqual([]);
});

test("omnibox clears aria-activedescendant when suggestions disappear", async ({ page }) => {
  const errors = await openPopup(page, "omnibox", { text: "" });
  const input = page.locator(".palette-input");
  await input.pressSequentially("rust");
  await expect(page.locator(".suggestion")).toHaveCount(4);
  await input.press("ArrowDown");
  await expect(input).toHaveAttribute("aria-activedescendant", /.+/);
  await input.fill("");
  await expect(page.locator(".suggestion")).toHaveCount(0);
  await expect(input).not.toHaveAttribute("aria-activedescendant");
  expect(errors).toEqual([]);
});

test("page menu: translates legacy English image and link labels in ru and uk", async ({ page }) => {
  const cases = [
    ["ru", ["Сохранить изображение как…", "Копировать изображение", "Копировать адрес изображения", "Копировать адрес ссылки", "Просмотреть код"]],
    ["uk", ["Зберегти зображення як…", "Копіювати зображення", "Копіювати адресу зображення", "Копіювати адресу посилання", "Переглянути код"]],
  ];
  const raw = ["Save image as…", "Copy image", "Copy image address", "Copy link address", "Inspect"];
  for (const [locale, expected] of cases) {
    const items = raw.map((label, index) => ({
      kind: "item",
      label,
      icon: null,
      hint: "",
      enabled: true,
      checked: null,
      id: 50000 + index,
      custom: null,
    }));
    const errors = await openPopup(page, "page_menu", { request_id: 91, items }, {}, locale);
    await expect(page.locator(".menu-item .label"), locale).toHaveText(expected);
    for (const leaked of raw) {
      await expect(page.locator(".page-actions"), `${locale} leaked ${leaked}`).not.toContainText(leaked);
    }
    expect(errors).toEqual([]);
  }
});

test("page menu: type-ahead cycles labels safely and guards missing .label", async ({ page }) => {
  const items = [
    { kind: "item", label: "page_menu.save_image_as", icon: null, hint: "", enabled: true, checked: null, id: 1, custom: null },
    { kind: "item", label: "page_menu.inspect", icon: null, hint: "", enabled: true, checked: null, id: 2, custom: null },
  ];
  const errors = await openPopup(page, "page_menu", { request_id: 92, items });
  await page.keyboard.press("i");
  await expect(page.locator(".menu-item", { hasText: "Inspect" })).toBeFocused();
  await page.waitForTimeout(800);
  await page.keyboard.press("s");
  await expect(page.locator(".menu-item", { hasText: "Save image as…" })).toBeFocused();
  const source = require("fs").readFileSync(require("path").resolve(__dirname, "..", "..", "ui", "js", "overlay", "main.js"), "utf8");
  expect(source).toContain('row.querySelector(".label")?.textContent');
  expect(errors).toEqual([]);
});

test("site permission failure leaves the decision unchanged and retry accessible", async ({ page }) => {
  await openPopup(page, "site_info", {}, {
    "privacy.site_state": {
      ...defaults["privacy.site_state"], host: "meet.example", origin: "https://meet.example",
      private: false, permissions: [{ origin: "https://meet.example", kind: "camera", allow: true }],
    },
    "privacy.permission_set": { __error: { code: "storage", message: "disk full" } },
  });
  const button = page.getByRole("button", { name: /Allowed.*Camera.*meet\.example.*Block/ });
  await button.focus();
  await button.press("Enter");
  await expect(page.getByRole("alert")).toContainText("Could not save");
  await expect(button).toBeFocused();
  await expect(button).toBeEnabled();
});

test("secondary mouse button never opens an address suggestion", async ({ page }) => {
  const errors = await openPopup(page, "omnibox", { text: "rust" });
  const result = page.locator(".suggestion").nth(1);
  await result.click({ button: "right" });
  expect(await page.evaluate(() => window.__mock.count("nav.go"))).toBe(0);
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(0);
  await result.click({ button: "middle" });
  expect(await page.evaluate(() => window.__mock.last("nav.go"))).toMatchObject({
    input: "https://www.rust-lang.org/", disposition: "foreground",
  });
  expect(errors).toEqual([]);
});

test("clearing recently closed tabs needs confirmation and returns focus", async ({ page }) => {
  const errors = await openPopup(page, "tab_search", {}, {
    "tabs.list": { ...defaults["tabs.list"], closed: [{ closed_id: 57, title: "Work", url: "https://example.test/" }] },
  });
  const field = page.locator(".tab-search-input");
  const clear = page.locator('[data-action="clear-closed"]');
  await clear.click();
  expect(await page.evaluate(() => window.__mock.count("tabs.clear_closed"))).toBe(0);
  await expect(page.getByRole("button", { name: "Cancel" })).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(field).toBeFocused();
  await expect(page.getByRole("option", { name: /Work/ })).toHaveCount(1);
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(0);
  await clear.click();
  await page.locator('[data-action="confirm-clear-closed"]').click();
  await expect(field).toBeFocused();
  await expect(page.getByRole("option", { name: /Work/ })).toHaveCount(0);
  expect(await page.evaluate(() => window.__mock.count("tabs.clear_closed"))).toBe(1);
  await expect(clear).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("downloads popup never rounds an unfinished transfer to 100 percent", async ({ page }) => {
  const running = { ...defaults["downloads.list"][0], id: 33, total_bytes: 1000, received_bytes: 999, bytes_per_second: 250 };
  await openPopup(page, "downloads", {}, { "downloads.list": [running] });
  const bar = page.getByRole("progressbar");
  await expect(bar).toHaveCount(1);
  expect(await bar.getAttribute("aria-valuenow")).toBe("99");
  await expect(page.locator(".dl-percent")).toHaveText("99%");
  await expect(page.locator(".dl-item .sub")).not.toContainText("%");
  await expect(page.locator(".dl-item .sub")).toContainText("250");
  await page.evaluate(() => window.__mock.emit("downloads.progress", { id: 33, total_bytes: 1000, received_bytes: 1000 }));
  await expect(bar).toHaveAttribute("aria-valuenow", "100");
  await expect(page.locator(".dl-percent")).toHaveText("100%");
});

test("paging the tab picker keeps focus, selection and position in sync", async ({ page }) => {
  const tabs = Array.from({ length: 60 }, (_, i) => ({ id: i + 1, title: "Article " + i, url: "https://example.test/" + i }));
  await openPopup(page, "tab_search", {}, { "tabs.list": { tabs } });
  const input = page.locator(".tab-search-input");
  await input.press("PageDown");
  const index = await page.locator('[aria-selected="true"]').evaluate(el => Number(el.id.split("-").pop()));
  expect(index).toBeGreaterThan(1);
  await expect(input).toHaveAttribute("aria-activedescendant", "tab-search-opt-" + index);
  await expect(page.locator(".search-position")).toHaveText((index + 1) + " / 60");
  await input.press("PageUp");
  await expect(page.locator(".search-position")).toHaveText("1 / 60");
  await expect(input).toBeFocused();
  await input.fill("Article 59");
  await expect(page.locator(".search-position")).toHaveText("1 / 1");
});

test("literal address matches preserve the original text and Escape closes once", async ({ page }) => {
  const title = '<img src=x> A+B <b>text</b>';
  const errors = await openPopup(page, "omnibox", { text: "a+b" }, {
    "omnibox.query": { items: [{ type: "history", title, url: "https://example.test/a+b" }] },
  });
  const row = page.locator(".suggestion .title");
  await expect(row).toHaveText(title);
  await expect(row.locator("mark")).toHaveText("A+B");
  await expect(row.locator("img, b")).toHaveCount(0);
  await page.locator(".palette-input").press("Escape");
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(1);
  expect(errors).toEqual([]);
});

test("narrow tab search keeps the full accessible name and active filter tooltip", async ({ page }) => {
  const errors = await openPopup(page, "tab_search", {}, {
    "tabs.list": { ...defaults["tabs.list"], filters: { recent: [1, 2] } },
  }, "ru");
  await page.evaluate(() => window.__mock.emit("overlay.show", {
    kind: "tab_search", generation: 8, max_width: 310, max_height: 400, data: {},
  }));
  const field = page.getByRole("combobox", { name: "Поиск по вкладкам, закладкам и истории" });
  await expect(page.locator(".search-shortcuts")).toHaveCount(0);
  await expect(field).toHaveAttribute("placeholder", "Поиск");
  const filter = page.locator(".tab-search-filter");
  await filter.selectOption("recent");
  await expect(filter).toHaveAttribute("title", "Недавно использованные");
  await expect(field).toBeFocused();
  await page.locator('[data-scope="all"]').click();
  await expect(filter).toHaveValue("");
  await expect(filter).toHaveAttribute("title", "Фильтр открытых вкладок");
  expect(errors).toEqual([]);
});
