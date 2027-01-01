// What the audit of the velocity:// pages found, fixed: the new tab, history,
// bookmarks, downloads, performance and error pages, and the dialogs the
// pages share.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults } = require("../mock-host");

const clone = (value) => JSON.parse(JSON.stringify(value));

/**
 * Opens a page with the mock host, in `theme` (the host says so too).
 * `delays` holds the answer to a command back for so many milliseconds (a
 * slow host); `init` is a script of the test's own, run after the mock's.
 */
async function open(page, name, { overrides = {}, lang = "en", theme = "dark", query = {}, delays = {}, init = null } = {}) {
  const errors = collectErrors(page);
  const pageInit = clone(defaults["page.init"]);
  pageInit.ui.theme = theme;
  await installMockHost(page, { "page.init": pageInit, ...overrides });
  await page.addInitScript((delays) => {
    const original = window.ipc.postMessage.bind(window.ipc);
    window.ipc.postMessage = (text) => {
      const wait = delays[JSON.parse(text).cmd] || 0;
      if (wait) setTimeout(() => original(text), wait);
      else original(text);
    };
  }, delays);
  if (init) await page.addInitScript(init);
  const params = new URLSearchParams(Object.assign({ theme, lang }, query));
  await page.goto(`/pages/${name}.html?${params}`);
  await expect.poll(() => page.evaluate(() => window.__mock.count("page.init"))).toBe(1);
  return errors;
}

const last = (page, cmd) => page.evaluate((cmd) => window.__mock.last(cmd), cmd);
const count = (page, cmd) => page.evaluate((cmd) => window.__mock.count(cmd), cmd);
const calls = (page, cmd) => page.evaluate((cmd) => window.__mock.calls.filter((call) => call.cmd === cmd).map((call) => call.args), cmd);

// ------------------------------------------------------------- new tab --

for (const sites of [1, 3, 7]) {
  test(`new tab: ${sites} manual shortcut(s) plus add button sit centred under the search box`, async ({ page }) => {
    await page.setViewportSize({ width: 1366, height: 768 });
    const list = Array.from({ length: sites }, (_, index) => ({
      id: index + 1,
      url: `https://s${index}.example/`,
      title: `Site ${index}`,
      host: `s${index}.example`,
      position: index + 1,
      favicon: null,
    }));
    const errors = await open(page, "newtab", { overrides: { "newtab.sites": list } });
    await expect(page.locator(".nt-site:not(.nt-site-add)")).toHaveCount(sites);
    await expect(page.locator(".nt-site-add")).toHaveCount(1);
    const geometry = await page.evaluate(() => {
      const box = document.querySelector(".nt-search-box").getBoundingClientRect();
      const tiles = [...document.querySelectorAll(".nt-site")].map((tile) => tile.getBoundingClientRect());
      const rows = new Map();
      for (const tile of tiles) rows.set(Math.round(tile.top), [...(rows.get(Math.round(tile.top)) || []), tile]);
      return {
        search: box.left + box.width / 2,
        rows: [...rows.values()].map((row) => (Math.min(...row.map((tile) => tile.left)) + Math.max(...row.map((tile) => tile.right))) / 2),
        perRow: [...rows.values()].map((row) => row.length),
      };
    });
    for (const middle of geometry.rows) expect(Math.abs(middle - geometry.search)).toBeLessThanOrEqual(1);
    // Six a row in a wide window; the "+" always last.
    expect(geometry.perRow).toEqual(sites === 7 ? [6, 2] : [sites + 1]);
    expect(await count(page, "history.top_sites")).toBe(0);
    expect(errors).toEqual([]);
  });
}

test("new tab: manual add, context menu edit and delete work without history", async ({ page }) => {
  const errors = await open(page, "newtab", { overrides: { "newtab.sites": [] } });
  await expect(page.locator(".nt-site:not(.nt-site-add)")).toHaveCount(0);
  await page.locator('[data-action="add-site"]').click();
  const addDialog = page.locator(".dialog");
  await expect(addDialog.locator(".field-label")).toHaveText(["Site name", "URL"]);
  await addDialog.locator('input[type="text"]').fill("My Site");
  await addDialog.locator('input[type="url"]').fill("https://mysite.example");
  await addDialog.getByRole("button", { name: "Add" }).click();
  expect(await last(page, "newtab.add_site")).toEqual({ title: "My Site", url: "https://mysite.example" });
  await expect(addDialog).toHaveCount(0);

  // An added shortcut: a real link, with a menu of its own.
  await open(page, "newtab");
  const firstTile = page.locator(".nt-site:not(.nt-site-add)").first();
  await expect(firstTile).toHaveAttribute("href", "https://github.com/");
  await firstTile.click({ button: "right" });
  const menu = page.locator(".page-menu");
  await expect(menu).toBeVisible();
  await expect(menu.locator(".page-menu-item")).toHaveText(["Open", "Open in new tab", "Open in new window", "Copy address", "Edit", "Delete"]);
  await page.locator('[data-action="tile-edit"]').click();
  const editDialog = page.locator(".dialog");
  await editDialog.locator('input[type="text"]').fill("GitHub Updated");
  await editDialog.getByRole("button", { name: "Save" }).click();
  expect(await last(page, "newtab.update_site")).toEqual({ id: 1, title: "GitHub Updated", url: "https://github.com/" });

  await firstTile.click({ button: "right" });
  await page.locator('[data-action="tile-open-window"]').click();
  expect(await last(page, "tabs.open")).toEqual({ url: "https://github.com/", disposition: "new_window" });

  // Deleting says so, with Undo that puts it back where it was.
  await firstTile.click({ button: "right" });
  await page.locator('[data-action="tile-delete"]').click();
  expect(await last(page, "newtab.delete_site")).toEqual({ id: 1 });
  await expect(page.locator(".page-toast")).toContainText("removed from the start page");
  await page.locator('.page-toast [data-action="toast-action"]').click();
  await expect.poll(() => count(page, "newtab.move_site")).toBe(1);
  expect(await last(page, "newtab.add_site")).toEqual({ title: "GitHub", url: "https://github.com/" });
  expect(await last(page, "newtab.move_site")).toEqual({ id: 4, index: 0 });
  expect(await count(page, "history.top_sites")).toBe(0);
  expect(errors).toEqual([]);
});

test("new tab: a wrong address is said in the dialog, which stays open", async ({ page }) => {
  await open(page, "newtab", {
    overrides: { "newtab.add_site": { __error: { code: "url_not_allowed", message: "please enter a valid web address" } } },
  });
  await page.locator('[data-action="add-site"]').click();
  const dialog = page.locator(".dialog");
  // Empty: asked for, nothing sent.
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog.locator(".field-error")).toHaveText("Enter the address of the site.");
  expect(await count(page, "newtab.add_site")).toBe(0);
  await dialog.locator('input[type="url"]').fill("javascript:alert(1)");
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog.locator(".field-error")).toContainText("This is not a web address");
  await expect(dialog).toBeVisible();
  await expect(page.locator(".page-toast")).toHaveCount(0);
});

test("new tab: shortcuts are reordered by dragging or Alt+arrows, and follow changes made elsewhere", async ({ page }) => {
  const errors = await open(page, "newtab", { overrides: { "newtab.move_site": { moved: true } } });
  const tiles = page.locator(".nt-site:not(.nt-site-add)");
  await expect(tiles).toHaveCount(3);
  // Drag the third before the first.
  await tiles.nth(2).dragTo(tiles.nth(0), { targetPosition: { x: 5, y: 20 } });
  await expect.poll(() => last(page, "newtab.move_site")).toEqual({ id: 3, index: 0 });
  // Alt+Right moves the focused one a place on.
  await tiles.nth(0).focus();
  await page.keyboard.press("Alt+ArrowRight");
  await expect.poll(() => last(page, "newtab.move_site")).toEqual({ id: 1, index: 1 });
  // The menu key opens the same menu as a right-click.
  await tiles.nth(1).focus();
  await page.keyboard.press("Shift+F10");
  await expect(page.locator(".page-menu")).toBeVisible();
  await page.keyboard.press("Escape");
  // Changed in another tab: shown here too. (A move above may still be
  // reading the list again: counted once the page has done so.)
  let before = -1;
  await expect
    .poll(async () => {
      const now = await count(page, "newtab.sites");
      const settled = now === before;
      before = now;
      return settled;
    }, { intervals: [250] })
    .toBe(true);
  await page.evaluate(() => window.__mock.emit("newtab.changed", {}));
  await expect.poll(() => count(page, "newtab.sites")).toBe(before + 1);
  expect(errors).toEqual([]);
});

test("new tab: onboarding wizard runs on first launch and saves basic settings", async ({ page }) => {
  const errors = await open(page, "newtab", {
    overrides: { "page.init": { ...defaults["page.init"], onboarding_completed: false } },
  });
  const overlay = page.locator(".ob-overlay");
  await expect(overlay).toBeVisible();
  await expect(overlay).toHaveAttribute("aria-labelledby", "ob-title");
  await expect(overlay.locator("#ob-title")).toHaveText("Welcome to Velocity");
  // The new logo, loaded from the browser's own files.
  expect(await overlay.locator(".ob-brand .brand-logo").evaluate((img) => img.complete && img.naturalWidth > 0)).toBe(true);
  await expect(overlay).toContainText("come back later");
  await overlay.locator('[data-action="ob-start"]').click();
  // Every theme with a preview; choosing one shows it at once.
  await expect(overlay.locator(".ob-theme-card .ob-preview")).toHaveCount(3);
  await overlay.locator('[data-theme-option="light"]').click();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await expect(overlay.locator('[data-theme-option="light"]')).toHaveAttribute("aria-checked", "true");
  await overlay.locator('[data-action="ob-next"]').click();
  // A proxy and a VPN are separate choices; only those that exist.
  const connection = overlay.locator("label.field").filter({ has: page.locator(".field-label", { hasText: /^Default connection$/ }) }).locator("select");
  await expect(connection.locator("option")).toHaveText(["Direct (no proxy)", "Windows system proxy", "Through a proxy", "Through a VPN"]);
  await connection.selectOption("vpn");
  const server = overlay.locator("label.field").filter({ has: page.locator(".field-label", { hasText: /^VPN key$/ }) });
  await expect(server.locator("select")).toHaveValue("12");
  await overlay.locator(".ob-toggle-row", { hasText: "Connect automatically" }).locator(".switch").click();
  await overlay.locator('[data-action="ob-next"]').click();
  await expect(overlay.locator(".ob-summary")).toContainText("Through a VPN: Germany");
  await expect(overlay.locator(".ob-summary")).toContainText("Connect at start");
  await overlay.locator('[data-action="ob-finish"]').click();
  await expect(overlay).toHaveCount(0);
  expect(await last(page, "onboarding.apply")).toEqual({
    completed: true,
    theme: "light",
    proxy_mode: "fixed",
    proxy_active_id: 12,
    proxy_failover_enabled: true,
    proxy_kill_switch: true,
    proxy_connect_on_start: false,
    notify_proxy_issues: true,
  });
  // A server was there: the Proxy Manager is not opened.
  expect(await count(page, "tabs.open")).toBe(0);

  // Done: the next start does not ask again.
  await open(page, "newtab");
  await expect(page.locator(".nt-search-box")).toBeVisible();
  await expect(page.locator(".ob-overlay")).toHaveCount(0);
  expect(await count(page, "onboarding.state")).toBe(0);
  expect(errors).toEqual([]);
});

test("new tab: with no server saved, the wizard offers what works now and opens the Proxy Manager after", async ({ page }) => {
  await open(page, "newtab", {
    overrides: {
      "page.init": { ...defaults["page.init"], onboarding_completed: false },
      "onboarding.state": { ...defaults["onboarding.state"], proxies: [] },
    },
  });
  const overlay = page.locator(".ob-overlay");
  await overlay.locator('[data-action="ob-start"]').click();
  await overlay.locator('[data-action="ob-next"]').click();
  const connection = overlay.locator("label.field").filter({ has: page.locator(".field-label", { hasText: /^Default connection$/ }) }).locator("select");
  await expect(connection.locator("option")).toHaveText(["Direct (no proxy)", "Windows system proxy"]);
  await expect(overlay.locator('[data-field="open-manager"]')).toBeChecked();
  await overlay.locator('[data-action="ob-next"]').click();
  await expect(overlay).toContainText("The Proxy Manager opens next");
  await overlay.locator('[data-action="ob-finish"]').click();
  await expect.poll(() => count(page, "tabs.open")).toBe(1);
  expect(await last(page, "tabs.open")).toEqual({ url: "velocity://proxy", disposition: "foreground" });
  expect(await last(page, "onboarding.apply")).toMatchObject({ completed: true, proxy_mode: "direct", proxy_active_id: null });
});

test("new tab: skipping the wizard keeps the theme, and finishing in another tab closes it here", async ({ page }) => {
  await open(page, "newtab", {
    overrides: { "page.init": { ...defaults["page.init"], onboarding_completed: false } },
  });
  const overlay = page.locator(".ob-overlay");
  await overlay.locator('[data-action="ob-start"]').click();
  await overlay.locator('[data-theme-option="light"]').click();
  await overlay.getByRole("button", { name: "Back" }).click();
  await overlay.locator('[data-action="ob-skip"]').click();
  await expect(overlay).toHaveCount(0);
  // Only "done" is saved; the theme tried on is put back.
  expect(await last(page, "onboarding.apply")).toEqual({ completed: true });
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");

  await open(page, "newtab", {
    overrides: { "page.init": { ...defaults["page.init"], onboarding_completed: false } },
  });
  await expect(page.locator(".ob-overlay")).toBeVisible();
  // The focus stays in the wizard.
  await page.keyboard.press("Tab");
  await page.keyboard.press("Tab");
  await page.keyboard.press("Tab");
  expect(await page.evaluate(() => !!document.activeElement.closest(".ob-card"))).toBe(true);
  await page.evaluate(() => window.__mock.emit("onboarding.completed", {}));
  await expect(page.locator(".ob-overlay")).toHaveCount(0);
});

test("new tab: the wizard can be opened again from Settings", async ({ page }) => {
  await open(page, "newtab", { query: { onboarding: "1" } });
  await expect(page.locator(".ob-overlay")).toBeVisible();
  await page.locator('[data-action="ob-skip"]').click();
  await expect(page.locator(".ob-overlay")).toHaveCount(0);
  expect(page.url()).not.toContain("onboarding=1");
});

test("new tab: a suggestion that switches tabs says so, and a search names its engine", async ({ page }) => {
  const errors = await open(page, "newtab", { lang: "ru" });
  await page.locator(".nt-input").fill("rust");
  const rows = page.locator(".nt-suggestion");
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(0).locator(".kind")).toHaveText("DuckDuckGo");
  await expect(rows.nth(3).locator(".kind")).toHaveText("Перейти на вкладку");
  // A page or a bookmark has nothing to add.
  await expect(rows.nth(1).locator(".kind")).toHaveCount(0);
  await expect(rows.nth(2).locator(".kind")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("new tab and the address bar name the search engine as the settings do", async ({ page }) => {
  // The host names the engine and says which it is (engine_id).
  const searching = (engine, engineId) => ({
    "omnibox.query": { items: [{ type: "search", title: "rust", query: "rust", engine, engine_id: engineId, detail: "" }], autocomplete: null },
  });
  for (const [lang, engine, id, shown] of [
    ["ru", "Yandex", "yandex", "Яндекс"],
    ["en", "Yandex", "yandex", "Yandex"],
    ["ru", "DuckDuckGo", "duckduckgo", "DuckDuckGo"],
    // A custom engine is named by its host.
    ["ru", "search.example", "custom", "search.example"],
  ]) {
    const errors = await open(page, "newtab", { lang, overrides: searching(engine, id) });
    await page.locator(".nt-input").fill("rust");
    await expect(page.locator(".nt-suggestion .kind"), `${lang} ${id}`).toHaveText(shown);
    expect(errors).toEqual([]);

    // The list under the address bar.
    await installMockHost(page, searching(engine, id));
    await page.goto(`/overlay.html?theme=dark&lang=${lang}`);
    await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
    await page.evaluate(() =>
      window.__mock.emit("overlay.show", { kind: "omnibox", data: { text: "" }, generation: 1, max_width: 900, max_height: 600, anchor_width: 640 })
    );
    await page.locator(".palette-input").pressSequentially("rust");
    await expect(page.locator(".suggestion .kind"), `${lang} ${id}`).toHaveText(shown);
  }
});

// ------------------------------------------------------------- dialogs --

test("dialog: a double click on Save while the host is slow adds one bookmark", async ({ page }) => {
  const errors = await open(page, "bookmarks", { overrides: { "bookmarks.add": { id: 99 } }, delays: { "bookmarks.add": 400 } });
  await page.locator('.page-header [data-action="add"]').click();
  const dialog = page.locator(".dialog");
  await dialog.locator('input[type="text"]').fill("Example");
  await dialog.locator('input[type="url"]').fill("https://example.com/");
  const save = dialog.getByRole("button", { name: "Save" });
  await save.dblclick();
  // While the host works, the buttons wait too.
  await expect(save).toBeDisabled();
  await expect(save).toHaveAttribute("aria-busy", "true");
  await expect(dialog.getByRole("button", { name: "Cancel" })).toBeDisabled();
  await expect(dialog).toHaveCount(0);
  expect(await count(page, "bookmarks.add")).toBe(1);
  expect(errors).toEqual([]);
});

test("dialog: a double click on Create makes one profile", async ({ page }) => {
  const errors = await open(page, "profiles", { overrides: { "profiles.create": null }, delays: { "profiles.create": 400 }, lang: "ru" });
  await page.locator(".page-header .btn.primary").click();
  await page.locator(".dialog input").fill("Работа");
  await page.locator(".dialog").getByRole("button", { name: "Создать" }).dblclick();
  await expect(page.locator(".dialog")).toHaveCount(0);
  expect(await count(page, "profiles.create")).toBe(1);
  expect(errors).toEqual([]);
});

test("dialog: after a failure the buttons work again and the dialog stays", async ({ page }) => {
  const errors = await open(page, "bookmarks", {
    overrides: { "bookmarks.add": { __error: { code: "url_not_allowed", message: "this kind of URL cannot be bookmarked" } } },
    delays: { "bookmarks.add": 200 },
  });
  await page.locator('.page-header [data-action="add"]').click();
  const dialog = page.locator(".dialog");
  await dialog.locator('input[type="text"]').fill("Script");
  await dialog.locator('input[type="url"]').fill("https://example.com/");
  const save = dialog.getByRole("button", { name: "Save" });
  await save.click();
  await expect(page.locator(".page-toast")).toHaveText("This kind of address can't be bookmarked.");
  await expect(save).toBeEnabled();
  await expect(save).not.toHaveAttribute("aria-busy", "true");
  await expect(dialog.getByRole("button", { name: "Cancel" })).toBeEnabled();
  // The focus is back on the button, to try again from the keyboard.
  await expect(save).toBeFocused();
  await save.click();
  await expect.poll(() => count(page, "bookmarks.add")).toBe(2);
  expect(errors.filter((line) => !line.includes("failed:"))).toEqual([]);
});

test("dialog: Enter in a one-line field runs the primary button", async ({ page }) => {
  const errors = await open(page, "bookmarks", { overrides: { "bookmarks.add": { id: 99 } } });
  await page.locator('.page-header [data-action="add"]').click();
  await page.locator('.dialog input[type="text"]').fill("Example");
  await page.locator('.dialog input[type="url"]').fill("https://example.com/");
  await page.locator('.dialog input[type="url"]').press("Enter");
  await expect(page.locator(".dialog")).toHaveCount(0);
  expect(await calls(page, "bookmarks.add")).toEqual([{ parent_id: 1, title: "Example", url: "https://example.com/" }]);
  expect(errors).toEqual([]);
});

test("dialog: Enter in the address of a store extension fetches it", async ({ page }) => {
  const errors = await open(page, "extensions");
  await page.locator('[data-action="from-store"]').click();
  await page.locator(".dialog input").fill("https://chromewebstore.google.com/detail/dark-reader/eimadpbcbfnmbkopoojfekhnkhdbieeh");
  await page.locator(".dialog input").press("Enter");
  await expect.poll(() => count(page, "extensions.fetch")).toBe(1);
  expect(errors).toEqual([]);
});

test("dialog: Enter in a list does not answer the dialog; in a text box it starts a new line", async ({ page }) => {
  // A list: Enter is the list's own key, as everywhere else (and in Edge).
  const errors = await open(page, "bookmarks", { overrides: { "bookmarks.add": { id: 99 } } });
  await page.locator('.page-header [data-action="add"]').click();
  await page.locator('.dialog input[type="text"]').fill("Example");
  await page.locator('.dialog input[type="url"]').fill("https://example.com/");
  await page.locator(".dialog select").focus();
  await page.keyboard.press("Enter");
  await page.waitForTimeout(150);
  await expect(page.locator(".dialog")).toHaveCount(1);
  expect(await count(page, "bookmarks.add")).toBe(0);
  expect(errors).toEqual([]);

  // The import of the proxy manager: a text box of many lines.
  await installMockHost(page);
  await page.goto("/pages/proxy.html?theme=dark&lang=en");
  await page.locator('.page-header [data-action="more"]').click();
  await page.locator('.page-menu [data-action="import"]').click();
  const text = page.locator(".dialog textarea");
  await text.fill("203.0.113.1:8080");
  await text.press("Enter");
  await text.pressSequentially("203.0.113.2:8080");
  await expect(text).toHaveValue("203.0.113.1:8080\n203.0.113.2:8080");
  await expect(page.locator(".dialog")).toHaveCount(1);
  expect(await count(page, "proxy.import")).toBe(0);
});

test("dialog: Enter in the range list of Clear history clears nothing", async ({ page }) => {
  const errors = await open(page, "history", { overrides: { "history.clear": { removed: 0 } } });
  const dialog = page.locator(".dialog");
  // A range picked, and Enter "to confirm it".
  await page.locator('.page-header [data-action="clear"]').click();
  await dialog.locator("select").selectOption("week");
  await dialog.locator("select").press("Enter");
  await page.waitForTimeout(150);
  await expect(dialog).toHaveCount(1);
  expect(await count(page, "history.clear")).toBe(0);
  // Only the button itself deletes.
  await dialog.getByRole("button", { name: "Clear history" }).click();
  await expect(dialog).toHaveCount(0);
  expect(await calls(page, "history.clear")).toEqual([{ range: "week" }]);
  expect(errors).toEqual([]);
});

test("dialog: Enter held down on Clear history opens the dialog and clears nothing", async ({ page }) => {
  const errors = await open(page, "history", { overrides: { "history.clear": { removed: 0 } } });
  await page.locator('.page-header [data-action="clear"]').focus();
  // The first press opens the dialog, on the list of ranges; the repeats of
  // the key still held down go to the list.
  await page.keyboard.down("Enter");
  await expect(page.locator(".dialog select")).toBeFocused();
  await page.keyboard.down("Enter");
  await page.keyboard.down("Enter");
  await page.keyboard.up("Enter");
  await page.waitForTimeout(150);
  await expect(page.locator(".dialog")).toHaveCount(1);
  expect(await count(page, "history.clear")).toBe(0);
  expect(errors).toEqual([]);
});

test("dialog: a field of a dialog that deletes does not delete on Enter; the button does, by Enter or Space", async ({ page }) => {
  // Deleting a profile: its name is typed to confirm.
  const errors = await open(page, "profiles", { overrides: { "profiles.delete": null } });
  await page.locator(".profile-card", { hasText: "Work" }).getByTitle("Delete").click();
  const dialog = page.locator(".dialog");
  const field = dialog.locator("input");
  await expect(field).toBeFocused();
  await field.fill("Work");
  await field.press("Enter");
  await page.waitForTimeout(150);
  await expect(dialog).toHaveCount(1);
  expect(await count(page, "profiles.delete")).toBe(0);
  // Tab to the button and press it: that is the answer.
  const button = dialog.getByRole("button", { name: "Delete profile" });
  while (!(await button.evaluate((node) => node === document.activeElement))) await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  await expect(dialog).toHaveCount(0);
  expect(await calls(page, "profiles.delete")).toEqual([{ id: "work-1a2b", confirm_name: "Work" }]);

  // Space on the danger button of Clear history.
  await open(page, "history", { overrides: { "history.clear": { removed: 0 } } });
  await page.locator('.page-header [data-action="clear"]').click();
  await page.keyboard.press("Tab");
  await page.keyboard.press("Tab");
  await expect(page.locator(".dialog").getByRole("button", { name: "Clear history" })).toBeFocused();
  await page.keyboard.press("Space");
  await expect(page.locator(".dialog")).toHaveCount(0);
  expect(await calls(page, "history.clear")).toEqual([{ range: "hour" }]);
  expect(errors).toEqual([]);
});

test("dialog: a question about deleting starts on Cancel, never on the button that deletes", async ({ page }) => {
  const errors = await open(page, "settings", { overrides: { "settings.set": { restart_required: false } } });
  await page.locator('.nav-item[data-section="advanced"]').click();
  await page.locator(".btn.danger", { hasText: "Reset" }).click();
  const dialog = page.locator(".dialog");
  await expect(dialog.getByRole("button", { name: "Cancel" })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(dialog).toHaveCount(0);
  expect(await count(page, "settings.reset")).toBe(0);
  expect(errors).toEqual([]);
});

test("dialog: Tab goes round inside, the page behind is out of reach, and the focus comes back", async ({ page }) => {
  const errors = await open(page, "history");
  const opener = page.locator('.page-header [data-action="clear"]');
  await opener.focus();
  await page.keyboard.press("Enter");
  const dialog = page.locator(".dialog");
  await expect(dialog.locator("select")).toBeFocused();
  await expect(dialog).toHaveAttribute("aria-modal", "true");
  const trail = [];
  for (let step = 0; step < 6; step++) {
    await page.keyboard.press("Tab");
    trail.push(
      await page.evaluate(() => {
        const at = document.activeElement;
        if (!at.closest(".dialog")) return "outside";
        return at.tagName === "BUTTON" ? at.textContent.trim() : at.tagName;
      })
    );
  }
  expect(trail).toEqual(["Cancel", "Clear history", "SELECT", "Cancel", "Clear history", "SELECT"]);
  // Backwards too: from the first, round to the last.
  await page.keyboard.press("Shift+Tab");
  await expect(dialog.getByRole("button", { name: "Clear history" })).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(opener).toBeFocused();
  expect(await count(page, "history.clear")).toBe(0);
  expect(errors).toEqual([]);
});

test("dialog: closing does not take the focus from where it has gone since", async ({ page }) => {
  const errors = await open(page, "bookmarks", { overrides: { "bookmarks.add": { id: 99 } }, delays: { "bookmarks.add": 300 } });
  await page.locator('.page-header [data-action="add"]').click();
  await page.locator('.dialog input[type="text"]').fill("Example");
  await page.locator('.dialog input[type="url"]').fill("https://example.com/");
  await page.locator(".dialog").getByRole("button", { name: "Save" }).click();
  // While the host answers, the search field of the page gets the focus.
  const search = page.locator('.search-box input[type="search"]');
  await search.evaluate((node) => node.focus());
  await expect(page.locator(".dialog")).toHaveCount(0);
  await expect(search).toBeFocused();
  expect(errors).toEqual([]);
});

// ------------------------------------------------------------- history --

test("history: the latest search wins over an earlier one still on its way", async ({ page }) => {
  const errors = await open(page, "history", {
    // Each search finds a page named after it; the answer to "ru" is slow,
    // the one to "rust" quick.
    init: () => {
      const original = window.ipc.postMessage.bind(window.ipc);
      window.ipc.postMessage = (text) => {
        const message = JSON.parse(text);
        if (message.cmd !== "history.query") return original(text);
        window.__mock.token = message.t;
        window.__mock.calls.push({ cmd: message.cmd, args: message.args });
        const words = message.args.text;
        const data = words
          ? [{ visit_id: 1, url_id: 1, url: `https://${words}.example/`, title: `Found by "${words}"`, host: `${words}.example`, visit_time: Date.now() - 60000, favicon: null }]
          : [];
        setTimeout(() => window["__vb_" + message.t]({ id: message.id, ok: true, data }), words === "ru" ? 600 : 20);
      };
    },
  });
  const search = page.locator('input[type="search"]');
  await search.pressSequentially("ru");
  await expect.poll(async () => (await calls(page, "history.query")).map((args) => args.text)).toContain("ru");
  await search.pressSequentially("st");
  await expect(page.locator(".history-list .title")).toHaveText('Found by "rust"');
  // The late answer to "ru" changes nothing.
  await page.waitForTimeout(800);
  await expect(page.locator(".history-list .title")).toHaveText('Found by "rust"');
  expect((await calls(page, "history.query")).map((args) => args.text)).toEqual(["", "ru", "rust"]);
  expect(errors).toEqual([]);
});

test("history: editing the input invalidates a reply even before debounce sends the next search", async ({ page }) => {
  const errors = await open(page, "history", {
    init: () => {
      const original = window.ipc.postMessage.bind(window.ipc);
      window.ipc.postMessage = (text) => {
        const message = JSON.parse(text);
        if (message.cmd !== "history.query" || message.args.text !== "old") return original(text);
        window.deliverOldHistory = () => window["__vb_" + message.t]({
          id: message.id,
          ok: true,
          data: [{ visit_id: 999, url_id: 999, url: "https://old.example/", title: "Stale search result", host: "old.example", visit_time: Date.now(), favicon: null }],
        });
      };
    },
  });
  const now = new Date();
  await page.clock.install({ time: now });
  await page.clock.pauseAt(new Date(now.getTime() + 1000));
  const search = page.locator('input[type="search"]');
  await search.fill("old");
  await page.clock.runFor(190);
  await expect.poll(() => page.evaluate(() => typeof window.deliverOldHistory)).toBe("function");
  await search.fill("new");
  await page.evaluate(() => window.deliverOldHistory());
  await expect(page.getByText("Stale search result", { exact: true })).toHaveCount(0);
  expect((await calls(page, "history.query")).map((args) => args.text)).not.toContain("new");
  await page.clock.runFor(190);
  await expect.poll(() => last(page, "history.query")).toMatchObject({ text: "new" });
  expect(errors).toEqual([]);
});

test("history: the next page begins after the last visit shown, by its time and id", async ({ page }) => {
  const visits = Array.from({ length: 150 }, (_, index) => ({ visit_id: 1000 - index, url_id: 1, url: "https://a.example/", title: "A", host: "a.example", visit_time: 1700000000000 - Math.floor(index / 2) * 1000, favicon: null }));
  const errors = await open(page, "history", { overrides: { "history.query": visits } });
  await page.getByRole("button", { name: "Show earlier" }).click();
  await expect.poll(() => count(page, "history.query")).toBe(2);
  expect(await last(page, "history.query")).toEqual({ text: "", before: visits[149].visit_time, before_id: 851, limit: 150, grouped_icons: true });
  expect(errors).toEqual([]);
});

// ---------------------------------------------------------- performance --

test("performance: a refresh keeps the focus and the button under it", async ({ page }) => {
  const errors = await open(page, "performance", { lang: "ru", overrides: { "tabs.discard": { discarded: true } } });
  const unload = page.locator(".perf-tabs").getByRole("button", { name: "Выгрузить" }).first();
  await unload.focus();
  await unload.evaluate((node) => (node.__mark = true));
  // The page refreshes every 3 seconds.
  await expect.poll(() => count(page, "perf.snapshot"), { timeout: 6000 }).toBeGreaterThan(1);
  await expect(unload).toBeFocused();
  expect(await page.evaluate(() => document.activeElement.__mark)).toBe(true);
  await page.keyboard.press("Enter");
  expect(await last(page, "tabs.discard")).toEqual({ id: 1 });
  // The column of process ids is named in Russian.
  await expect(page.locator(".table").first().locator("th").nth(1)).toHaveText("ИД процесса");
  expect(errors).toEqual([]);
});

test("performance: a press held through a refresh is still a click", async ({ page }) => {
  const errors = await open(page, "performance", { overrides: { "tabs.discard": { discarded: true } } });
  const unload = page.locator(".perf-tabs").getByRole("button", { name: "Unload" }).first();
  await unload.scrollIntoViewIfNeeded();
  const box = await unload.boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  const before = await count(page, "perf.snapshot");
  await page.mouse.down();
  await expect.poll(() => count(page, "perf.snapshot"), { timeout: 6000 }).toBeGreaterThan(before);
  await page.mouse.up();
  await expect.poll(() => last(page, "tabs.discard")).toEqual({ id: 1 });
  expect(errors).toEqual([]);
});

test("performance: the rows follow the measurements", async ({ page }) => {
  let snapshot = clone(defaults["perf.snapshot"]);
  const errors = await open(page, "performance", { overrides: { "perf.snapshot": snapshot } });
  await expect(page.locator(".table").first().locator("th").nth(1)).toHaveText("PID");
  await expect(page.locator(".table").first().locator("tbody tr")).toHaveCount(4);
  await expect(page.locator(".mark")).toHaveCount(5);
  // A process ends, another starts; the tabs change state.
  snapshot.engine_summary.working_set -= snapshot.engine_summary.roles.gpu.working_set;
  snapshot.engine_summary.private_bytes -= snapshot.engine_summary.roles.gpu.private_bytes;
  delete snapshot.engine_summary.roles.gpu;
  snapshot.engine_processes = snapshot.engine_processes.filter((process) => process.kind !== "gpu");
  snapshot.engine_summary.working_set += 2097152;
  snapshot.engine_summary.private_bytes += 1048576;
  snapshot.engine_summary.roles.utility = { count: 1, working_set: 2097152, private_bytes: 1048576 };
  snapshot.engine_processes.push({ pid: 4242, name: "msedgewebview2.exe", kind: "utility", cpu_ms: 5, private_bytes: 1048576, working_set: 2097152 });
  snapshot.tab_report.rows[0].state = "unloaded";
  snapshot.tab_report.rows[0].can_unload = false;
  snapshot.tab_report.live--;
  snapshot.tab_report.unloaded++;
  // A running download can also make a live tab unavailable for unloading.
  snapshot.tab_report.rows[2].can_unload = false;
  await page.evaluate((snapshot) => {
    window.__mock.fixtures["perf.snapshot"] = snapshot;
  }, snapshot);
  const rows = page.locator(".table").first().locator("tbody tr");
  await expect(rows.nth(3)).toContainText("4242", { timeout: 6000 });
  await expect(rows).toHaveCount(4);
  await expect(page.locator(".table").first()).not.toContainText("8984");
  // An unloaded tab offers no "Unload".
  await expect(page.locator(".perf-tabs tbody tr").first()).toContainText("Unloaded");
  await expect(page.locator(".perf-tabs tbody tr").first().getByRole("button")).toHaveCount(0);
  await expect(page.locator(".perf-tabs tbody tr").nth(2).getByRole("button")).toHaveCount(0);
  await expect(page.locator(".tile", { hasText: "2 active" })).toContainText("2 unloaded");
  expect(await count(page, "tabs.list")).toBe(0);
  expect(errors).toEqual([]);
});

test("performance: the graphics section shows the adapters and what the engine runs with", async ({ page }) => {
  const snapshot = clone(defaults["perf.snapshot"]);
  const errors = await open(page, "performance", { overrides: { "perf.snapshot": snapshot } });
  const graphics = page.locator("section", { has: page.getByRole("heading", { name: "Graphics" }) });
  const tiles = graphics.locator(".tile");
  await expect(tiles.nth(0).locator(".tile-value")).toHaveText("On");
  await expect(tiles.nth(0).locator(".tile-note")).toBeHidden();
  // The engine's graphics process, as the processes table lists it.
  await expect(tiles.nth(1).locator(".tile-value")).toHaveText("49\u00a0MB");
  await expect(tiles.nth(2).locator(".tile-value")).toHaveText("0");
  const rows = graphics.locator("tbody tr");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toHaveText(["Intel(R) UHD Graphics 770 · primary", "Intel", "128\u00a0MB"].join(""));
  await expect(rows.nth(1).locator("td")).toHaveText(["NVIDIA GeForce RTX 4060 Laptop GPU", "NVIDIA", "7.75\u00a0GB"]);
  // An adapter with no memory of its own shows what it borrows.
  await expect(rows.nth(2).locator("td")).toHaveText([
    "Microsoft Basic Render Driver · software, on the processor",
    "Microsoft",
    "shared 15.9\u00a0GB",
  ]);
  await expect(graphics.locator(".section-note").last()).toBeHidden();

  // Acceleration switched off in the settings: the engine runs as it was
  // started until the restart, and the tile says so. The graphics process
  // failed twice; a machine with no adapters says that instead of a table.
  snapshot.gpu = { acceleration: false, engine_accelerated: true, failures: 2, adapters: [] };
  snapshot.engine_summary.working_set -= snapshot.engine_summary.roles.gpu.working_set;
  snapshot.engine_summary.private_bytes -= snapshot.engine_summary.roles.gpu.private_bytes;
  delete snapshot.engine_summary.roles.gpu;
  snapshot.engine_processes = snapshot.engine_processes.filter((process) => process.kind !== "gpu");
  await page.evaluate((snapshot) => (window.__mock.fixtures["perf.snapshot"] = snapshot), snapshot);
  await expect(tiles.nth(0).locator(".tile-note")).toHaveText("off after a restart", { timeout: 6000 });
  await expect(tiles.nth(0).locator(".tile-value")).toHaveText("On");
  await expect(tiles.nth(1).locator(".tile-value")).toHaveText("–");
  await expect(tiles.nth(1).locator(".tile-note")).toHaveText("not running");
  await expect(tiles.nth(2).locator(".tile-value")).toHaveText("2");
  await expect(graphics.locator("table")).toBeHidden();
  await expect(graphics.getByText("Windows listed no graphics adapters.")).toBeVisible();
  expect(errors).toEqual([]);
});

test("performance: without graphics facts the section stays out of the way", async ({ page }) => {
  const snapshot = clone(defaults["perf.snapshot"]);
  delete snapshot.gpu;
  const errors = await open(page, "performance", { lang: "ru", overrides: { "perf.snapshot": snapshot } });
  await expect(page.locator(".table").first().locator("tbody tr")).toHaveCount(4);
  await expect(page.getByRole("heading", { name: "Графика" })).toBeHidden();
  // Once the host says what there is, the section shows it, in Russian.
  snapshot.gpu = clone(defaults["perf.snapshot"].gpu);
  await page.evaluate((snapshot) => (window.__mock.fixtures["perf.snapshot"] = snapshot), snapshot);
  await expect(page.getByRole("heading", { name: "Графика" })).toBeVisible({ timeout: 6000 });
  const graphics = page.locator("section", { has: page.getByRole("heading", { name: "Графика" }) });
  await expect(graphics.locator("th")).toHaveText(["Адаптер", "Производитель", "Видеопамять"]);
  await expect(graphics.locator(".tile-value").first()).toHaveText("Включено");
  await expect(graphics.locator("tbody tr").first()).toContainText("основной");
  expect(errors).toEqual([]);
});

// ------------------------------------------------------------ bookmarks --

const nestedTree = [
  { id: 1, parent_id: null, position: 0, is_folder: true, title: "Bookmarks bar", url: null, created_at: 1, children: [
    { id: 11, parent_id: 1, position: 0, is_folder: true, title: "Work", url: null, created_at: 1, children: [
      { id: 12, parent_id: 11, position: 0, is_folder: true, title: "Sub", url: null, created_at: 1, children: [
        { id: 13, parent_id: 12, position: 0, is_folder: true, title: "Deep", url: null, created_at: 1, children: [] },
      ] },
      { id: 20, parent_id: 11, position: 1, is_folder: false, title: "Tracker", url: "https://tracker.example/", created_at: 1, children: [] },
    ] },
    { id: 14, parent_id: 1, position: 1, is_folder: true, title: "Home", url: null, created_at: 1, children: [] },
  ] },
  { id: 2, parent_id: null, position: 1, is_folder: true, title: "Other bookmarks", url: null, created_at: 1, children: [] },
];

test("bookmarks: a folder is not offered a place inside itself", async ({ page }) => {
  const errors = await open(page, "bookmarks", { overrides: { "bookmarks.tree": nestedTree } });
  await page.locator(".list-item", { hasText: "Work" }).hover();
  await page.locator(".list-item", { hasText: "Work" }).getByTitle("Edit").click();
  await expect(page.locator(".dialog select option")).toHaveText(["Bookmarks bar", "Bookmarks bar › Home", "Other bookmarks"]);
  await expect(page.locator(".dialog select")).toHaveValue("1");
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();

  // A bookmark may go into any folder, the nested ones too.
  await page.getByRole("button", { name: "Work" }).click();
  await page.locator(".list-item", { hasText: "Tracker" }).hover();
  await page.locator(".list-item", { hasText: "Tracker" }).getByTitle("Edit").click();
  await expect(page.locator(".dialog select option")).toHaveText([
    "Bookmarks bar",
    "Bookmarks bar › Work",
    "Bookmarks bar › Work › Sub",
    "Bookmarks bar › Work › Sub › Deep",
    "Bookmarks bar › Home",
    "Other bookmarks",
  ]);
  expect(errors).toEqual([]);
});

test("bookmarks: a refused move says why, in Russian", async ({ page }) => {
  const errors = await open(page, "bookmarks", {
    lang: "ru",
    overrides: { "bookmarks.tree": nestedTree, "bookmarks.update": { __error: { code: "bookmark_cycle", message: "a folder cannot be moved into itself" } } },
  });
  await page.locator(".list-item", { hasText: "Work" }).hover();
  await page.locator(".list-item", { hasText: "Work" }).getByTitle("Изменить").click();
  await page.locator(".dialog").getByRole("button", { name: "Сохранить" }).click();
  await expect(page.locator(".page-toast")).toHaveText("Папку нельзя переместить в неё саму или во вложенную в неё папку.");
  expect(errors.filter((line) => !line.includes("failed:"))).toEqual([]);
});

// ----------------------------------------------------------- page menus --

test("menus and header buttons of the pages have icons", async ({ page }) => {
  const errors = await open(page, "bookmarks");
  await page.locator('.page-header [data-action="more"]').click();
  const items = page.locator(".page-menu-item");
  await expect(items).toHaveCount(3);
  for (const item of await items.all()) await expect(item.locator("svg.icon")).toHaveCount(1);
  expect(errors).toEqual([]);

  await open(page, "history");
  await page.locator(".list-item").first().hover();
  await page.locator('.list-item [data-action="more"]').first().click();
  await expect(page.locator(".page-menu-item")).toHaveCount(2);
  for (const item of await page.locator(".page-menu-item").all()) await expect(item.locator("svg.icon")).toHaveCount(1);

  await open(page, "downloads");
  for (const action of ["clear", "open-folder"]) {
    await expect(page.locator(`.page-header [data-action="${action}"] svg.icon`)).toHaveCount(1);
  }
  await expect(page.locator('.page-header [data-action="open-folder"]')).toHaveText("Open downloads folder");
});

// ----------------------------------------------------------- the fields --

for (const theme of ["light", "dark"]) {
  test(`fields: ${theme} theme`, async ({ page }) => {
    const errors = await open(page, "bookmarks", { theme, delays: { "bookmarks.folders": 75 } });
    await page.locator('.page-header [data-action="add"]').click();
    await expect(page.locator('.dialog input[type="url"]')).toBeVisible();
    const colours = await page.evaluate(() => {
      // A field that does not have the focus.
      const field = document.querySelector('.dialog input[type="url"]');
      const style = getComputedStyle(field);
      return {
        field: style.backgroundColor,
        border: style.borderTopColor,
        dialog: getComputedStyle(document.querySelector(".dialog")).backgroundColor,
        page: getComputedStyle(document.body).backgroundColor,
        search: getComputedStyle(document.querySelector('.search-box input')).backgroundColor,
      };
    });
    if (theme === "light") {
      // White, as in Edge, with a border that shows on white.
      expect(colours.field).toBe("rgb(255, 255, 255)");
      expect(colours.search).toBe("rgb(255, 255, 255)");
      expect(colours.border).not.toBe("rgba(0, 0, 0, 0)");
      expect(colours.border).not.toBe(colours.field);
    } else {
      // The recessed field matches the graphite canvas, not the dialog.
      expect(colours.field).not.toBe(colours.dialog);
      expect(colours.field).toBe("rgb(21, 21, 21)");
      expect(colours.field).toBe(colours.page);
    }
    expect(errors).toEqual([]);
  });
}

// ---------------------------------------------------------- error page --

async function openError(page, params, lang = "ru") {
  const errors = await open(page, "error", { lang, query: params });
  await expect(page.locator("main.err")).toBeVisible();
  return errors;
}

const statuses = [
  [404, "Не удаётся найти эту страницу", "На сайте site.example нет страницы по этому адресу."],
  [410, "Не удаётся найти эту страницу", "На сайте site.example нет страницы по этому адресу."],
  [401, "Доступ запрещён", "У вас нет прав на просмотр этой страницы сайта site.example."],
  [403, "Доступ запрещён", "У вас нет прав на просмотр этой страницы сайта site.example."],
  [429, "Слишком много запросов", "Сайт site.example временно ограничил число запросов. Подождите немного и повторите попытку."],
  [500, "Страница сейчас не работает", "Сайт site.example пока не может обработать этот запрос."],
  [503, "Страница сейчас не работает", "Сайт site.example пока не может обработать этот запрос."],
  [400, "Страница не работает", "Сайт site.example не принял этот запрос. Если ошибка повторяется, обратитесь к владельцу сайта."],
  [418, "Страница не работает", "Сайт site.example не принял этот запрос. Если ошибка повторяется, обратитесь к владельцу сайта."],
];

for (const [status, title, text] of statuses) {
  test(`error page: an empty answer with status ${status} is worded by what it means`, async ({ page }) => {
    const errors = await openError(page, { url: "https://site.example/page", code: "http_error", detail: `HTTP ${status}` });
    await expect(page.locator("h1")).toHaveText(title);
    await expect(page.locator(".err-text")).toHaveText(text);
    await page.locator("details summary").click();
    // The code stays, with the number.
    await expect(page.locator("dl")).toContainText("Код ошибки");
    await expect(page.locator("dl")).toContainText(`HTTP_ERROR (${status})`);
    expect(errors).toEqual([]);
  });
}

test("error page: without a number the answer keeps the general words, and the details are in Russian", async ({ page }) => {
  const errors = await openError(page, { url: "https://site.example/page", code: "http_error" });
  await expect(page.locator("h1")).toHaveText("Сайт ответил ошибкой");
  await page.locator("details summary").click();
  await expect(page.locator("dl dt")).toHaveText(["Маршрут", "Код ошибки", "Адрес"]);
  await expect(page.locator("dl dd.mono")).toHaveText("https://site.example/page");
  expect(errors).toEqual([]);
});

test("new tab: animated search suggestions stay above shortcut tiles", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  const errors = await open(page, "newtab");
  await page.locator(".nt-input").fill("rust");
  await expect(page.locator(".nt-suggestion")).toHaveCount(4);
  await page.evaluate(() => Promise.all(document.querySelector(".nt-search").getAnimations().map(a => a.finished)));
  const top = await page.evaluate(() => {
    const tile = document.querySelector(".nt-site").getBoundingClientRect();
    const list = document.querySelector(".nt-suggestions").getBoundingClientRect();
    const x = (Math.max(tile.left, list.left) + Math.min(tile.right, list.right)) / 2;
    const y = (Math.max(tile.top, list.top) + Math.min(tile.bottom, list.bottom)) / 2;
    return !!document.elementFromPoint(x, y)?.closest(".nt-suggestions");
  });
  expect(top).toBe(true);
  expect(errors).toEqual([]);
});

test("bookmarks: a late search cannot replace a folder opened while waiting", async ({ page }) => {
  const errors = await open(page, "bookmarks", {
    delays: { "bookmarks.view": 75 },
    init: () => {
      const post = window.ipc.postMessage.bind(window.ipc);
      window.ipc.postMessage = text => {
        const message = JSON.parse(text);
        if (message.cmd !== "bookmarks.search") return post(text);
        window.finishSearch = () => window["__vb_" + message.t]({ id: message.id, ok: true, data: [] });
      };
    },
  });
  const input = page.getByRole("searchbox", { name: "Search bookmarks" });
  await expect(page.getByRole("button", { name: "Work", exact: true })).toBeVisible();
  await input.fill("old");
  await page.waitForFunction(() => !!window.finishSearch);
  await page.getByRole("button", { name: "Work", exact: true }).click();
  await page.evaluate(() => window.finishSearch());
  await expect(input).toHaveValue("");
  await expect(page.locator(".list-item .title")).toHaveText(["Tracker"]);
  expect(errors).toEqual([]);
});

test("bookmarks: typing before the first folder arrives does not issue a second search", async ({ page }) => {
  const errors = await open(page, "bookmarks", {
    init: () => {
      const post = window.ipc.postMessage.bind(window.ipc);
      window.ipc.postMessage = text => {
        const message = JSON.parse(text);
        if (message.cmd === "bookmarks.view") window.releaseFolder = () => post(text);
        else if (message.cmd === "bookmarks.search") {
          window.searchCount = (window.searchCount || 0) + 1;
          window.releaseSearch = () => post(text);
        } else post(text);
      };
    },
  });
  await page.getByRole("searchbox", { name: "Search bookmarks" }).fill("Tracker");
  await page.waitForFunction(() => window.releaseFolder && window.releaseSearch);
  await page.evaluate(() => window.releaseFolder());
  const titles = page.locator(".list-item .title");
  await expect(titles).toHaveText(["Docs", "Work"]);
  expect(await page.evaluate(() => window.searchCount)).toBe(1);
  await page.evaluate(() => window.releaseSearch());
  await expect(titles).toHaveText(["Tracker"]);
  expect(errors).toEqual([]);
});

test("bookmarks: a pending folder cannot take a new bookmark or override a newer navigation", async ({ page }) => {
  const tree = clone(defaults["bookmarks.tree"]);
  tree[0].children.push({ id: 12, title: "Home", is_folder: true, children: [
    { id: 30, title: "Weather", url: "https://example.org/", is_folder: false },
  ] });
  const errors = await open(page, "bookmarks", {
    overrides: { "bookmarks.tree": tree },
    init: () => {
      const post = window.ipc.postMessage.bind(window.ipc);
      window.ipc.postMessage = text => {
        const message = JSON.parse(text);
        if (message.cmd !== "bookmarks.view" || message.args.id !== 11) return post(text);
        window.finishWork = () => window["__vb_" + message.t]({ id: message.id, ok: true, data: {
          path: [{ id: 1 }, { id: 11, title: "Work" }], items: [{ id: 20, title: "Tracker", url: "https://tracker.example/" }],
        } });
      };
    },
  });
  const work = page.getByRole("button", { name: "Work", exact: true });
  await work.click();
  await page.locator('.page-header [data-action="add"]').click();
  await expect(page.locator(".dialog select")).toHaveValue("1");
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  await page.getByRole("button", { name: "Home", exact: true }).click();
  const titles = page.locator(".list-item .title");
  await expect(titles).toHaveText(["Weather"]);
  await page.evaluate(() => window.finishWork());
  await expect(titles).toHaveText(["Weather"]);
  expect(errors).toEqual([]);
});

test("bookmarks: a favicon update preserves the focused row", async ({ page }) => {
  const errors = await open(page, "bookmarks");
  const row = page.locator('.list-item[data-id="10"]');
  await row.focus();
  await page.evaluate(() => window.__mock.emit("favicons.changed", {
    host: "www.docs.rs", data: "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='16' height='16'/%3E",
  }));
  await expect(row.locator("img.favicon")).toHaveCount(1);
  await expect(row).toBeFocused();
  expect(errors).toEqual([]);
});

test("dialog: Escape and backdrop cannot dismiss an unacknowledged save", async ({ page }) => {
  const errors = await open(page, "bookmarks", {
    init: () => {
      const post = window.ipc.postMessage.bind(window.ipc);
      window.ipc.postMessage = text => {
        const msg = JSON.parse(text);
        if (msg.cmd !== "bookmarks.add") return post(text);
        window.rejectSave = () => window["__vb_" + msg.t]({
          id: msg.id, ok: false, error: { code: "url_not_allowed", message: "Invalid URL" },
        });
      };
    },
  });
  await page.locator('.page-header [data-action="add"]').click();
  const dialog = page.getByRole("dialog");
  const name = dialog.locator('input[type="text"]');
  await name.fill("Keep my work");
  await dialog.getByRole("button", { name: "Save" }).click();
  await page.keyboard.press("Escape");
  await page.mouse.click(5, 5);
  await expect(dialog).toBeVisible();
  await page.evaluate(() => window.rejectSave());
  await expect(dialog.getByRole("button", { name: "Save" })).toBeEnabled();
  await expect(name).toHaveValue("Keep my work");
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  expect(errors.filter(line => !line.includes("failed:"))).toEqual([]);
});

test("history: a search begun before removal cannot resurrect the deleted visit", async ({ page }) => {
  const errors = await open(page, "history", {
    init: () => {
      const post = window.ipc.postMessage.bind(window.ipc);
      window.ipc.postMessage = text => {
        const msg = JSON.parse(text);
        if (msg.cmd !== "history.query" || !msg.args.text || window.oldHistory) return post(text);
        const data = window.__mock.fixtures["history.query"];
        window.oldHistory = () => window["__vb_" + msg.t]({ id: msg.id, ok: true, data });
      };
    },
  });
  await page.getByRole("searchbox").fill("rust");
  await page.waitForFunction(() => !!window.oldHistory);
  await page.evaluate(() => { window.__mock.fixtures["history.query"] = []; });
  const first = page.locator(".list-item").first();
  await first.hover();
  await first.getByTitle("More").click();
  await page.locator('[data-action="delete-visit"]').click();
  await expect(page.locator(".empty-state")).toBeVisible();
  await page.evaluate(() => window.oldHistory());
  await expect(page.locator(".list-item")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("new tab: Enter uses freshly typed text, not the previous selection", async ({ page }) => {
  const errors = await open(page, "newtab");
  const input = page.locator(".nt-input");
  await input.fill("rust");
  await expect(page.locator(".nt-suggestion")).toHaveCount(4);
  await input.press("ArrowUp");
  await expect(input).toHaveAttribute("aria-activedescendant", "nt-result-3");
  await input.evaluate(field => {
    field.value = "new search";
    field.dispatchEvent(new Event("input"));
    field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" }));
  });
  expect(await count(page, "tabs.activate")).toBe(0);
  expect(await last(page, "nav.go")).toMatchObject({ input: "new search" });
  expect(errors).toEqual([]);
});

test("new tab: late suggestions stay closed after Escape and the arrow submits", async ({ page }) => {
  const errors = await open(page, "newtab", { delays: { "omnibox.query": 300 } });
  const input = page.locator(".nt-input");
  await input.fill("velocity");
  await page.waitForTimeout(120);
  await input.press("Escape");
  await expect.poll(() => count(page, "omnibox.query")).toBe(1);
  await page.waitForTimeout(100);
  await expect(input).toHaveAttribute("aria-expanded", "false");
  await page.locator(".nt-submit").click();
  expect(await last(page, "nav.go")).toMatchObject({ input: "velocity" });
  expect(errors).toEqual([]);
});

test("new tab: a late shortcut response cannot undo a newer refresh or steal focus", async ({ page }) => {
  const errors = await open(page, "newtab");
  const tile = page.locator('[data-site-id="1"]');
  await tile.focus();
  await page.evaluate(() => {
    const mock = window.__mock;
    const first = mock.fixtures["newtab.sites"][0];
    const post = window.ipc.postMessage.bind(window.ipc);
    window.ipc.postMessage = text => {
      const msg = JSON.parse(text);
      if (msg.cmd !== "newtab.sites" || window.oldSites) return post(text);
      window.oldSites = () => window["__vb_" + msg.t]({ id: msg.id, ok: true, data: [first] });
    };
    mock.emit("newtab.changed", {});
    mock.fixtures["newtab.sites"] = [{ ...first, title: "Renamed" }];
    mock.emit("newtab.changed", {});
  });
  const label = tile.locator(".nt-site-label");
  await expect(label).toHaveText("Renamed");
  await page.evaluate(() => window.oldSites());
  expect(await label.textContent()).toBe("Renamed");
  await expect(tile).toBeFocused();
  expect(errors).toEqual([]);
});

test("new tab: a long custom search engine name leaves room for the query", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 480 });
  const errors = await open(page, "newtab", { overrides: {
    "omnibox.query": { items: [{ type: "search", title: "query", query: "query", engine: "example".repeat(12) + ".org", engine_id: "custom" }] },
  } });
  await page.locator(".nt-input").fill("query");
  const row = page.locator(".nt-suggestion");
  await expect(row).toBeVisible();
  expect(await row.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
  expect((await row.locator(".title").boundingBox()).width).toBeGreaterThan(30);
  expect(errors).toEqual([]);
});

test("manual shortcuts share a grouped host icon", async ({ page }) => {
  const items = [1, 2].map(id => ({ id, title: String(id), url: `https://example.org/${id}`, host: "example.org", position: id }));
  const icons = { "example.org": "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==" };
  const errors = await open(page, "newtab", { overrides: { "newtab.sites": { items, icons } } });
  await expect(page.locator(".nt-site img.favicon")).toHaveCount(2);
  expect(await last(page, "newtab.sites")).toEqual({ grouped_icons: true });
  expect(errors).toEqual([]);
});

test("privacy: clearing button disables when no data kinds are selected", async ({ page }) => {
  const errors = await open(page, "privacy", { query: {}, overrides: { "page.init": { ...defaults["page.init"], section: "data" } } });
  const clearBtn = page.getByRole("button", { name: "Clear selected data" });
  await expect(clearBtn).toBeEnabled();
  await page.locator(".check-row", { hasText: /^Cookies/ }).locator("input.check").uncheck();
  await page.locator(".check-row", { hasText: "Cached files" }).locator("input.check").uncheck();
  await page.locator(".check-row", { hasText: "removed entirely" }).locator("input.check").uncheck();
  await expect(clearBtn).toBeDisabled();
  await page.locator(".check-row", { hasText: /^Cookies/ }).locator("input.check").check();
  await expect(clearBtn).toBeEnabled();
  expect(errors).toEqual([]);
});

test("privacy: saving custom rules updates the domain count tile and keeps caret on background refresh", async ({ page }) => {
  const errors = await open(page, "privacy", {
    overrides: { "privacy.set_rules": { blocked: 2, allowed: 1, ignored: 0, total: 128 } },
  });
  const rules = page.locator("textarea");
  await expect(rules).toHaveAttribute("aria-label", "Your rules");
  await rules.focus();
  await rules.evaluate((el) => el.setSelectionRange(4, 10));
  await page.evaluate(() => window.__mock.emit("settings.changed", {}));
  await expect.poll(() => count(page, "privacy.state")).toBeGreaterThan(1);
  expect(await rules.evaluate((el) => [el.selectionStart, el.selectionEnd])).toEqual([4, 10]);
  await expect(rules).toBeFocused();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.locator(".tile", { hasText: "Domains on the list" }).locator(".tile-value")).toHaveText("128");
  expect(errors).toEqual([]);
});

test("privacy: filter list background refresh ignores failures without losing custom rules", async ({ page }) => {
  await page.clock.install();
  const errors = await open(page, "privacy");
  const rules = page.locator("textarea");
  await rules.fill("custom.example");
  await page.evaluate(() => {
    window.__mock.fixtures["privacy.lists"] = { __error: { code: "network" } };
  });
  await page.locator('[data-action="update-lists"]').click();
  await page.clock.runFor(4200);
  await expect(rules).toHaveValue("custom.example");
  expect(errors).toEqual([]);
});

test("privacy: concurrent browser address checks do not fire duplicate probes", async ({ page }) => {
  let hits = 0;
  await page.route(/^https:\/\/api(64)?\.ipify\.org\//, async (route) => {
    hits += 1;
    await new Promise((resolve) => setTimeout(resolve, 250));
    return route.fulfill({
      status: 200,
      contentType: "application/json",
      headers: { "Access-Control-Allow-Origin": "*" },
      body: JSON.stringify({ ip: "203.0.113.10" }),
    });
  });
  const errors = await open(page, "privacy", { overrides: { "page.init": { ...defaults["page.init"], section: "diagnostics" } } });
  const btn = page.getByRole("button", { name: "Check through the browser" });
  await btn.click();
  await btn.click();
  await expect(page.locator(".diag-box").first()).toContainText("203.0.113.10");
  expect(hits).toBe(2);
  expect(errors).toEqual([]);
});

test("new tab: ArrowDown and ArrowUp keep exactly one active suggestion and clear on Escape", async ({ page }) => {
  const errors = await open(page, "newtab");
  const input = page.locator(".nt-input");
  await input.fill("rust");
  await expect(page.locator(".nt-suggestion")).toHaveCount(4);
  await input.press("ArrowDown");
  await expect(input).toHaveAttribute("aria-activedescendant", "nt-result-0");
  await expect(page.locator(".nt-suggestion.selected")).toHaveCount(1);
  await input.press("ArrowDown");
  await expect(input).toHaveAttribute("aria-activedescendant", "nt-result-1");
  await expect(page.locator(".nt-suggestion.selected")).toHaveCount(1);
  await input.press("ArrowUp");
  await expect(input).toHaveAttribute("aria-activedescendant", "nt-result-0");
  await expect(page.locator(".nt-suggestion.selected")).toHaveCount(1);
  await input.press("Escape");
  await expect(input).not.toHaveAttribute("aria-activedescendant");
  await expect(page.locator(".nt-suggestion.selected")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("new tab: system widget skips redundant DOM rebuilds when stats are unchanged", async ({ page }) => {
  await page.clock.install();
  const errors = await open(page, "newtab", {
    overrides: {
      "newtab.widgets": { widgets: ["system"], city: "" },
      "newtab.system": { cpu_percent: 24, memory_used_mb: 4096, memory_total_mb: 16384 },
    },
  });
  const body = page.locator('[data-widget="system"] .nt-widget-body');
  await expect(body).toContainText("24%");
  await body.evaluate((el) => {
    window.__sysMutations = 0;
    new MutationObserver(() => { window.__sysMutations += 1; }).observe(el, { childList: true, subtree: true, characterData: true });
  });
  await page.clock.runFor(4500);
  expect(await page.evaluate(() => window.__mock.count("newtab.system"))).toBeGreaterThanOrEqual(2);
  expect(await page.evaluate(() => window.__sysMutations)).toBe(0);
  expect(errors).toEqual([]);
});

test("smart.js: sticky tokenizer handles symbols, exponents, implicit products and rejects bad input", async ({ page }) => {
  await open(page, "newtab");
  const result = await page.evaluate(async () => {
    const lib = await import("/js/lib/smart.js");
    return {
      evalOk: ["2×3+4÷2", "2**3", "15% от 200", "2π", "1.5e2+50", "2(3+4)", "  12  −  7  ="].map(lib.evaluate),
      evalBad: ["123-45-67", "foo(1)", "1++", ""].map(lib.evaluate),
      convLen: lib.convert("10 km", "en").map((row) => row.unit),
      convBad: lib.convert("bad", "en"),
      fmtInf: lib.formatNumber(Infinity, "en"),
    };
  });
  expect(result.evalOk[0]).toBeCloseTo(8, 9);
  expect(result.evalOk[1]).toBeCloseTo(8, 9);
  expect(result.evalOk[2]).toBeCloseTo(30, 9);
  expect(result.evalOk[3]).toBeCloseTo(2 * Math.PI, 9);
  expect(result.evalOk[4]).toBeCloseTo(200, 9);
  expect(result.evalOk[5]).toBeCloseTo(14, 9);
  expect(result.evalOk[6]).toBeCloseTo(5, 9);
  expect(result.evalBad).toEqual([null, null, null, null]);
  expect(result.convLen).toEqual(["mi"]);
  expect(result.convBad).toEqual([]);
  expect(result.fmtInf).toBe("");
});

test("format.js: non-finite timestamps and numbers return safe empty values", async ({ page }) => {
  await open(page, "newtab");
  const result = await page.evaluate(async () => {
    const fmt = await import("/js/lib/format.js");
    const bad = [NaN, Infinity, -Infinity, undefined];
    const now = Date.now();
    return {
      times: bad.map(fmt.formatTime),
      dates: bad.map(fmt.formatDate),
      dateTimes: bad.map(fmt.formatDateTime),
      days: bad.map(fmt.dayLabel),
      dayKeys: bad.map(fmt.dayKey),
      rel: bad.map(fmt.relativeTime),
      pct: bad.map(fmt.formatPercent),
      num: bad.map(fmt.formatNumber),
      today: fmt.dayLabel(now),
      yesterday: fmt.dayLabel(now - 86400000),
    };
  });
  for (const key of ["times", "dates", "dateTimes", "days", "rel", "pct", "num"]) {
    expect(result[key], key).toEqual(["", "", "", ""]);
  }
  expect(result.dayKeys).toEqual([0, 0, 0, 0]);
  expect(result.today).toBe("Today");
  expect(result.yesterday).toBe("Yesterday");
});

test("Velocity Core reuses shortcut IDs and replaces changed rows", async ({ page }) => {
  const items = [1, 2].map(id => ({ id, title: String(id), url: "https://example.org/" + id, host: "example.org", cache_key: "v" + id }));
  const errors = await open(page, "newtab", { overrides: { "newtab.sites": { items, icons: {} } } });
  await expect(page.locator(".nt-site[data-site-id]")).toHaveCount(2);
  await page.evaluate(() => {
    const mock = window.__mock;
    const second = mock.fixtures["newtab.sites"].items[1];
    mock.fixtures["newtab.sites"] = { items: [1, { ...second, title: "Revised", cache_key: "new" }], icons: {} };
    mock.emit("newtab.changed", {});
  });
  await expect(page.locator(".nt-site[data-site-id='2']")).toContainText("Revised");
  expect(await last(page, "newtab.sites")).toEqual({ grouped_icons: true, known: { 1: "v1", 2: "v2" } });
  await expect(page.locator(".nt-site[data-site-id='1']")).toContainText("1");
  expect(errors).toEqual([]);
});

test("Velocity Core renders the first history summary without a second call", async ({ page }) => {
  const errors = await open(page, "history", { overrides: {
    "history.query": { items: [], days: [], icons: {}, stats: { urls: 0, visits: 0 } },
  } });
  await expect.poll(() => count(page, "history.query")).toBe(1);
  await expect(page.locator(".empty-state")).toBeVisible();
  expect(await count(page, "history.stats")).toBe(0);
  expect(errors).toEqual([]);
});

test("Velocity Core settings registers visible labels once and uses the returned row plan", async ({ page }) => {
  const errors = await open(page, "settings", { overrides: {
    "settings.get": { ...defaults["settings.get"], search_index: 1 },
  }, init: () => {
    const post = window.ipc.postMessage.bind(window.ipc);
    window.ipc.postMessage = text => {
      const { cmd, args } = JSON.parse(text);
      if (cmd === "settings.search") {
        window.__mock.fixtures[cmd] = { revision: args.revision, terms: [{ word: args.query, stem: args.query }],
          sections: [[0, [[0, [0]]]]], links: [] };
      }
      return post(text);
    };
  } });
  const input = page.locator(".settings-search input");
  await input.fill("xyz");
  await expect(page.locator(".search-origin")).toHaveCount(1);
  const first = await last(page, "settings.search");
  expect(first.catalog[0].groups[0][1].length).toBeGreaterThan(0);
  await input.fill("xyzz");
  await expect.poll(() => last(page, "settings.search")).toEqual({ query: "xyzz", revision: first.revision });
  expect(errors).toEqual([]);
});

test("Velocity Core progress patches keep file details and use the latest byte count", async ({ page }) => {
  const item = { id: 8, path: "C:/Downloads/demo.zip", url: "https://example.org/demo.zip", state: "in_progress",
    received_bytes: 10, total_bytes: 1000, danger: "safe", started_at: 1700000000000, progress_key: "p1", badge: ["archive", "ZIP"] };
  const errors = await open(page, "downloads", { overrides: {
    "downloads.list": { items: [item], days: [[0, "2023-11-14"]], queue: { finished: 0 } },
  } });
  const row = page.locator(".list-item.download");
  await expect(row).toContainText("demo.zip");
  await page.evaluate(() => {
    window.__mock.fixtures["downloads.list"] = { items: [{ progress: [8, 900, 1000] }], days: [[0, "2023-11-14"]], queue: { finished: 0 } };
    window.__mock.emit("downloads.changed", {});
  });
  await expect(row).toContainText("900");
  await expect(row).toContainText("demo.zip");
  await expect(row.locator(".file-badge")).toHaveAttribute("data-kind", "archive");
  expect((await last(page, "downloads.list")).known).toEqual([[8, "p1"]]);
  expect(errors).toEqual([]);
});

test("shortcut revisions omit unchanged icons and recover missing references", async ({ page }) => {
  const tile = { id: 8, host: "example.org", title: "First", url: "https://example.org/" };
  const full = { revision: 17, items: [tile], icons: { "example.org": "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==" } };
  const errors = await open(page, "newtab", { overrides: { "newtab.sites": full } });
  const image = page.locator(".nt-site img.favicon");
  await expect(image).toHaveCount(1);
  await page.evaluate(site => {
    window.__mock.fixtures["newtab.sites"] = { revision: 18, items: [{ ...site, title: "Renamed", reuse_icon: true }], icons: {} };
    window.__mock.emit("newtab.changed", {});
  }, tile);
  await expect(page.locator(".nt-site[data-site-id='8']")).toContainText("Renamed");
  expect(await last(page, "newtab.sites")).toEqual({ grouped_icons: true, base: 17 });
  await expect(image).toHaveAttribute("src", full.icons["example.org"]);
  const before = await count(page, "newtab.sites");
  await page.evaluate(() => {
    window.__mock.fixtures["newtab.sites"] = { revision: 19, items: [999], icons: {} };
    window.__mock.emit("newtab.changed", {});
  });
  await expect.poll(() => count(page, "newtab.sites")).toBe(before + 2);
  expect(await last(page, "newtab.sites")).toEqual({ grouped_icons: true });
  await expect(image).toHaveCount(1);
  expect(errors).toEqual([]);
});

test("settings typing during registration shares the label upload", async ({ page }) => {
  const errors = await open(page, "settings", { overrides: {
    "settings.get": { ...defaults["settings.get"], search_index: 1 },
  }, init: () => {
    const post = window.ipc.postMessage.bind(window.ipc);
    window.uploads = 0;
    window.ipc.postMessage = text => {
      const { cmd, args } = JSON.parse(text);
      if (cmd === "settings.search") {
        window.__mock.fixtures[cmd] = { revision: args.revision, terms: [], sections: [], links: [] };
        if (args.catalog && ++window.uploads === 1) {
          window.releaseCatalog = () => post(text);
          return;
        }
      }
      return post(text);
    };
  } });
  const input = page.locator(".settings-search input");
  await input.fill("xyz");
  await page.waitForFunction(() => !!window.releaseCatalog);
  await input.fill("xyzz");
  await page.evaluate(() => window.releaseCatalog());
  await expect.poll(async () => (await last(page, "settings.search"))?.query).toBe("xyzz");
  expect(await page.evaluate(() => window.uploads)).toBe(1);
  expect(errors).toEqual([]);
});

test("history and bookmarks expand page-local URL owners without merging rows", async ({ page }) => {
  const url = "https://example.org/a/long/path?q=12345678";
  const items = [1, 2].map(id => ({
    id, visit_id: id, url_id: 1, title: "", host: "example.org",
    visit_time: Date.now() - 60000 * id, ...(id === 1 ? { url } : {}),
  }));
  const reply = { items, icons: {}, url_refs: [[1, 0]] };
  const errors = await open(page, "history", { overrides: {
    "history.query": { ...reply, days: [[0, "2026-12-29"]], stats: { urls: 1, visits: 2 } },
  } });
  await expect(page.locator(".title").filter({ hasText: url })).toHaveCount(2);
  expect(errors).toEqual([]);
  const bookmarkErrors = await open(page, "bookmarks", { overrides: {
    "bookmarks.view": { ...reply, path: [{ id: 1 }], more: false, site_groups: { "example.org": [0, 1] } },
  } });
  await expect(page.locator(".sub").filter({ hasText: url })).toHaveCount(2);
  expect(bookmarkErrors).toEqual([]);
});
