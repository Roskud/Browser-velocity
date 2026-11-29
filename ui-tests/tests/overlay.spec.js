// Popup document: address-bar palette, menus, bubbles.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults } = require("../mock-host");

async function openPopup(page, kind, data = {}, overrides = {}) {
  const errors = collectErrors(page);
  await installMockHost(page, overrides);
  await page.goto("/overlay.html?theme=dark&lang=en");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(
    ([kind, data]) =>
      window.__mock.emit("overlay.show", { kind, data, generation: 7, max_width: 900, max_height: 600, anchor_width: 640 }),
    [kind, data]
  );
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.resize"))).toBeGreaterThan(0);
  return errors;
}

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
  await expect(page.locator(".menu-item", { hasText: "About" })).toHaveCount(1);
  // The host is told a height no greater than the window allows.
  const size = await page.evaluate(() => window.__mock.last("overlay.resize"));
  expect(size.height).toBeLessThanOrEqual(300);
  expect(errors).toEqual([]);
});

test("the main menu leads to the extensions", async ({ page }) => {
  await openPopup(page, "main_menu", {});
  await page.locator(".menu-item", { hasText: "Extensions" }).click();
  expect(await page.evaluate(() => window.__mock.last("command.run"))).toEqual({ name: "open_extensions" });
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
  await expect(page.locator(".proxy-current .name")).toHaveText("Frankfurt 1");
  await expect(page.locator(".proxy-option")).toHaveCount(6); // direct, system, rotation + 3 proxies
  await expect(page.locator(".proxy-option.active")).toContainText("Frankfurt 1");
  await expect(page.locator(".proxy-option", { hasText: "Amsterdam SOCKS" }).locator(".meta")).toContainText("NL");
  await page.locator(".proxy-option", { hasText: "Amsterdam SOCKS" }).click();
  expect(await page.evaluate(() => window.__mock.last("proxy.activate"))).toEqual({ id: 8 });
  expect(errors).toEqual([]);
});

test("proxy switcher says when a site rule decides the route of the open page", async ({ page }) => {
  const state = Object.assign({}, defaults["proxy.state"], {
    page: { label: "Amsterdam SOCKS", proxied: true, status: "ok", via: "rule" },
  });
  const errors = await openPopup(page, "proxy", {}, { "proxy.state": state });
  await expect(page.locator(".proxy-page")).toHaveText(/through the proxy “Amsterdam SOCKS” - a site rule says so/);
  // The list still shows and switches the default route.
  await expect(page.locator(".proxy-option.active")).toContainText("Frankfurt 1");
  expect(errors).toEqual([]);
});

test("proxy switcher has nothing to add for a page on the default route", async ({ page }) => {
  await openPopup(page, "proxy");
  await expect(page.locator(".proxy-current")).toBeVisible();
  await expect(page.locator(".proxy-page")).toHaveCount(0);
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

test("tab menu acts on the tab it was opened for", async ({ page }) => {
  await openPopup(page, "tab_menu", { id: 2 });
  await page.getByText("Duplicate").click();
  expect(await page.evaluate(() => window.__mock.last("tabs.duplicate"))).toEqual({ id: 2 });
});

test("tab menu can move a tab into a proxy container", async ({ page }) => {
  await openPopup(page, "tab_menu", { id: 2 });
  await page.locator(".menu-item", { hasText: "Amsterdam SOCKS" }).click();
  expect(await page.evaluate(() => window.__mock.last("tabs.set_proxy"))).toEqual({ id: 2, proxy_id: 8 });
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
  expect(await last("bookmarks.children")).toEqual({ id: 11 });

  // Into the folder and back.
  const sizes = await page.evaluate(() => window.__mock.count("overlay.resize"));
  await page.locator(".menu-item", { hasText: "Projects" }).click();
  await expect(page.locator(".bm-back")).toHaveText("Projects");
  expect(await last("bookmarks.children")).toEqual({ id: 30 });
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.resize"))).toBeGreaterThan(sizes);
  await page.locator(".bm-back").click();
  await expect(page.locator(".bm-back")).toHaveCount(0);
  expect(await last("bookmarks.children")).toEqual({ id: 11 });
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

test("downloads popup lists transfers with progress", async ({ page }) => {
  await openPopup(page, "downloads");
  await expect(page.locator(".dl-item")).toHaveCount(2);
  await expect(page.locator(".dl-item").first().locator(".dl-bar span")).toHaveAttribute("style", /width: 50%/);
  await page.locator(".dl-item").first().locator("button").click();
  expect(await page.evaluate(() => window.__mock.last("downloads.cancel"))).toEqual({ id: 1 });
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

const SIZED_POPUPS = [
  ["main_menu", { zoom: 1.1, show_bookmarks_bar: true, devtools: true }],
  ["tab_menu", { id: 2 }],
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
  ["shield", {}, { "privacy.site_state": { host: "", security: "internal", protection: false, blocked: 0, tracking_level: "balanced", adblock_enabled: true, route: "Direct" } }, "browser page"],
  ["site_info", {}],
  ["profile", {}],
  ["omnibox", { text: "" }],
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
  const problems = await page.evaluate(() => {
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
  return { size, problems };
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

test("the main menu switches the theme and stays open", async ({ page }) => {
  const errors = await openPopup(page, "main_menu", { zoom: 1, theme: "dark" }, { "ui.set_theme": { theme: "light" } });
  const buttons = page.locator(".menu-theme .icon-btn");
  await expect(buttons).toHaveCount(3);
  await expect(page.locator('.menu-theme .icon-btn[aria-pressed="true"]')).toHaveAttribute("data-mode", "dark");

  await page.locator('.menu-theme .icon-btn[data-mode="light"]').click();
  expect(await page.evaluate(() => window.__mock.last("ui.set_theme"))).toEqual({ theme: "light" });
  await expect(page.locator('.menu-theme .icon-btn[aria-pressed="true"]')).toHaveAttribute("data-mode", "light");
  // The host answers a change of theme with the new look for every document.
  await page.evaluate(() => window.__mock.emit("ui.config", { theme: "light", accent: "violet", density: "comfortable", lang: "en" }));
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(0);
  expect(errors).toEqual([]);
});
