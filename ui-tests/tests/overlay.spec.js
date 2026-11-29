// Popup document: address-bar palette, menus, bubbles.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors } = require("../mock-host");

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
  const errors = await openPopup(page, "main_menu", { zoom: 1.1, show_bookmarks_bar: true, devtools: true });
  await expect(page.locator(".menu-item")).toHaveCount(17);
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
