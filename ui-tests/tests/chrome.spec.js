// Toolbar / tab strip document.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, snapshot } = require("../mock-host");

async function open(page, overrides, query = "theme=dark&accent=violet&lang=en&frame=custom&platform=windows") {
  const errors = collectErrors(page);
  await installMockHost(page, overrides);
  await page.goto(`/chrome.html?${query}`);
  await expect(page.locator(".tab")).toHaveCount(snapshot.tabs.length);
  return errors;
}

test("renders tabs, toolbar and route chip from the host snapshot", async ({ page }) => {
  const errors = await open(page);

  await expect(page.locator(".tab.active .tab-title")).toHaveText("Rust Programming Language");
  await expect(page.locator(".tab.pinned")).toHaveCount(1);
  await expect(page.locator(".tab.unloaded")).toHaveCount(1);
  // Loading tab shows a spinner; tab in a proxy container shows the marker.
  await expect(page.locator(".tab").nth(2).locator(".spinner")).toBeVisible();
  await expect(page.locator(".tab").nth(2).locator(".tab-proxy-dot")).toBeVisible();
  // Audible tab gets a mute button.
  await expect(page.locator(".tab.active .tab-audio")).toBeVisible();

  // Address bar: host emphasized, scheme elided, lock for HTTPS.
  await expect(page.locator("#url")).toHaveText("www.rust-lang.org/learn");
  await expect(page.locator("#url .host")).toHaveText("www.rust-lang.org");
  await expect(page.locator("#site-info")).toHaveClass(/secure/);

  await expect(page.locator("#btn-back")).toBeEnabled();
  await expect(page.locator("#btn-forward")).toBeDisabled();
  await expect(page.locator("#proxy-chip")).toContainText("Frankfurt 1");
  await expect(page.locator("#proxy-chip .cc")).toHaveText("DE");
  await expect(page.locator("#btn-shield .count")).toHaveText("3");
  await expect(page.locator("#bookmarks-bar .bm-list .bm-item")).toHaveCount(2);

  // The document reports its height so the host can lay out the page below it.
  const layout = await page.evaluate(() => window.__mock.last("chrome.layout"));
  expect(layout.height).toBeGreaterThan(100);
  expect(errors).toEqual([]);
});

test("user actions are sent to the host as commands", async ({ page }) => {
  await open(page);

  await page.locator("#new-tab").click();
  await page.locator("#btn-back").click();
  await page.locator("#btn-reload").click();
  await page.locator(".tab").nth(3).locator(".tab-title").click({ force: true });
  await page.locator(".tab").nth(1).hover();
  await page.locator(".tab").nth(1).locator(".tab-close").click();

  const calls = await page.evaluate(() => window.__mock.calls);
  const names = calls.filter((c) => c.cmd === "command.run").map((c) => c.args.name);
  expect(names).toEqual(expect.arrayContaining(["new_tab", "back", "reload"]));
  expect(calls).toContainEqual({ cmd: "tabs.activate", args: { id: 4 } });
  expect(calls).toContainEqual({ cmd: "tabs.close", args: { id: 2 } });
});

test("toolbar buttons open their popups with an anchor rectangle", async ({ page }) => {
  await open(page);
  for (const [selector, kind] of [
    ["#btn-menu", "main_menu"],
    ["#proxy-chip", "proxy"],
    ["#btn-downloads", "downloads"],
    ["#btn-shield", "shield"],
    ["#btn-profile", "profile"],
    ["#btn-star", "bookmark"],
  ]) {
    await page.locator(selector).click();
    const args = await page.evaluate(() => window.__mock.last("overlay.open"));
    expect(args.kind).toBe(kind);
    expect(args.anchor.width).toBeGreaterThan(0);
    expect(args.anchor.y).toBeGreaterThan(0);
  }
  await page.locator("#omnibox").click({ position: { x: 200, y: 10 } });
  const omnibox = await page.evaluate(() => window.__mock.last("overlay.open"));
  expect(omnibox.kind).toBe("omnibox");
  expect(omnibox.align).toBe("cover");
  expect(omnibox.data.text).toBe("https://www.rust-lang.org/learn");
});

test("page titles and URLs are rendered as text, never as markup", async ({ page }) => {
  const hostile = '<img src=x onerror="window.__pwned = 1"><script>window.__pwned = 2</script>';
  const state = JSON.parse(JSON.stringify(snapshot));
  state.tabs[1].title = hostile;
  state.nav.display = { full: hostile, short: hostile, host_start: 0, host_end: 10, security: "insecure" };
  state.bookmarks_bar[0].title = hostile;
  state.proxy.label = hostile;
  state.profile.name = hostile;
  state.infobars = [{ id: 1, kind: "warn", text: hostile, params: {}, actions: [{ id: "x", label: hostile }] }];
  const errors = await open(page, { "chrome.ready": state });

  await expect(page.locator(".tab.active .tab-title")).toHaveText(hostile);
  await expect(page.locator("#url")).toHaveText(hostile);
  await expect(page.locator(".infobar .text")).toHaveText(hostile);
  await page.evaluate((text) => window.__mock.emit("toast", { text }), hostile);
  await expect(page.locator("#toast")).toHaveText(hostile);

  expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
  expect(await page.locator("img[src='x']").count()).toBe(0);
  expect(await page.locator("#chrome script").count()).toBe(0);
  expect(errors).toEqual([]);
});

test("the bookmarks bar shows what fits and keeps the rest behind a chevron", async ({ page }) => {
  const errors = await open(page);
  const bar = page.locator("#bookmarks-bar");
  const shown = () => bar.locator(".bm-list .bm-item:not(.hidden)").count();
  const lastOpened = () => page.evaluate(() => window.__mock.last("overlay.open"));

  // Two bookmarks fit: no chevron, and no folder for bookmarks kept elsewhere.
  await expect(bar).toBeVisible();
  expect(await shown()).toBe(2);
  await expect(bar.locator(".bm-more")).toBeHidden();
  await expect(bar.locator(".bm-other")).toHaveCount(0);

  // Forty do not. Whole bookmarks are shown, none is cut in half, and the
  // chevron stands for exactly the ones that are not.
  const next = JSON.parse(JSON.stringify(snapshot));
  next.bookmarks_bar = Array.from({ length: 40 }, (_, index) => ({
    id: 100 + index,
    title: `Bookmark number ${index}`,
    url: `https://site${index}.example/`,
    is_folder: false,
    favicon: null,
  }));
  next.bookmarks_other = true;
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  await expect(bar.locator(".bm-more")).toBeVisible();
  const wide = await shown();
  expect(wide).toBeGreaterThan(2);
  expect(wide).toBeLessThan(40);
  const uncut = () =>
    page.evaluate(() => {
      const list = document.querySelector(".bm-list");
      const visible = Array.from(list.children).filter((node) => !node.classList.contains("hidden"));
      const last = visible[visible.length - 1].getBoundingClientRect();
      const more = document.querySelector(".bm-more").getBoundingClientRect();
      const other = document.querySelector(".bm-other").getBoundingClientRect();
      return last.right <= list.getBoundingClientRect().right + 0.5 && last.right <= more.left + 0.5 && more.right <= other.left + 0.5 && other.right <= window.innerWidth;
    });
  expect(await uncut()).toBe(true);

  await bar.locator(".bm-more").click();
  expect(await lastOpened()).toMatchObject({ kind: "bookmark_folder", align: "end", data: { id: 1, skip: wide } });
  await bar.locator(".bm-other").click();
  expect(await lastOpened()).toMatchObject({ kind: "bookmark_folder", align: "end", data: { id: 2 } });

  // A narrower window fits fewer, a wider one more.
  await page.setViewportSize({ width: 720, height: 400 });
  await expect.poll(shown).toBeLessThan(wide);
  const narrow = await shown();
  expect(narrow).toBeGreaterThan(0);
  expect(await uncut()).toBe(true);
  await bar.locator(".bm-more").click();
  expect((await lastOpened()).data).toEqual({ id: 1, skip: narrow });
  await page.setViewportSize({ width: 1600, height: 400 });
  await expect.poll(shown).toBeGreaterThan(wide);

  // A click opens the bookmark here, the middle button in the background,
  // the right button asks for its menu.
  const first = bar.locator(".bm-list .bm-item").first();
  await first.click();
  expect(await page.evaluate(() => window.__mock.last("tabs.open"))).toEqual({ url: "https://site0.example/", disposition: "current" });
  await first.click({ button: "middle" });
  expect(await page.evaluate(() => window.__mock.last("tabs.open"))).toEqual({ url: "https://site0.example/", disposition: "background" });
  await first.click({ button: "right" });
  expect(await lastOpened()).toMatchObject({ kind: "bookmark_menu", data: { id: 100 } });

  // Nothing on the bar, something elsewhere: the folder is still offered.
  next.bookmarks_bar = [];
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  await expect(bar.locator(".bm-other")).toBeVisible();
  await expect(bar.locator(".bm-empty")).toHaveCount(0);
  // Nothing anywhere: the bar says how a bookmark gets there.
  next.bookmarks_other = false;
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  await expect(bar.locator(".bm-empty")).toContainText("Ctrl+D");
  expect(errors).toEqual([]);
});

test("the route chip says what happens, not what is selected", async ({ page }) => {
  const errors = await open(page);
  const chip = page.locator("#proxy-chip");
  const show = async (proxy) => {
    const next = JSON.parse(JSON.stringify(snapshot));
    next.proxy = Object.assign({ label: "", mode: "fixed", proxied: false, status: "ok", kill_switch: false, paused: false, country: null, tooltip: null }, proxy);
    await page.evaluate((state) => window.__mock.emit("state", state), next);
  };

  // A proxy that works: its name, its country, the shield of the kill switch.
  await expect(chip).toHaveClass(/proxied/);
  await expect(chip).toHaveAttribute("data-status", "ok");

  // Chosen during this run, not in force before a restart: no name, no
  // country, no "proxied" look.
  await show({ status: "restart" });
  await expect(chip).toHaveAttribute("data-status", "restart");
  await expect(chip).toHaveClass(/warn/);
  await expect(chip).not.toHaveClass(/proxied/);
  await expect(chip.locator(".label")).toHaveText("Restart needed");
  await expect(chip.locator(".cc")).toHaveCount(0);
  await expect(chip).toHaveAttribute("title", /not in use yet/);

  // The same with direct connections forbidden: ordinary tabs are held back.
  await show({ status: "restart", paused: true });
  await expect(chip.locator(".label")).toHaveText("Paused until restart");
  await expect(chip).toHaveAttribute("title", /ordinary tabs are not loaded/);

  // No proxy available and the kill switch on.
  await show({ status: "blocked", label: "Blocked", proxied: true, kill_switch: true });
  await expect(chip).toHaveClass(/error/);
  await expect(chip.locator(".label")).toHaveText("Blocked");
  await expect(chip).toHaveAttribute("title", /connections are blocked/);

  // No proxy available and the kill switch off: traffic goes out directly,
  // and the chip must not look like a proxy.
  await show({ status: "fallback", label: "Direct", proxied: true });
  await expect(chip).toHaveClass(/error/);
  await expect(chip).not.toHaveClass(/proxied/);
  await expect(chip.locator(".label")).toHaveText("Direct");
  await expect(chip).toHaveAttribute("title", /connecting directly/);

  // A backup took over.
  await show({ status: "failover", label: "Backup 2", proxied: true, kill_switch: true, country: "NL" });
  await expect(chip).toHaveClass(/warn/);
  await expect(chip.locator(".label")).toHaveText("Backup 2");
  await expect(chip.locator(".cc")).toHaveText("NL");

  // The proxy of this tab is down.
  await show({ status: "down", label: "Tab proxy", proxied: true, kill_switch: true });
  await expect(chip).toHaveClass(/error/);
  await expect(chip.locator(".label")).toHaveText("Tab proxy");
  await expect(chip).toHaveAttribute("title", /does not connect any other way/);
  expect(errors).toEqual([]);
});

test("the route chip follows the rule for the site of the open page", async ({ page }) => {
  const errors = await open(page);
  const chip = page.locator("#proxy-chip");
  const show = async (proxy) => {
    const next = JSON.parse(JSON.stringify(snapshot));
    next.proxy = Object.assign({ label: "", mode: "direct", proxied: false, status: "ok", kill_switch: false, paused: false, country: null, via: null }, proxy);
    await page.evaluate((state) => window.__mock.emit("state", state), next);
  };

  // Direct by default, and no rule for this page.
  await show({});
  await expect(chip.locator(".label")).toHaveText("Direct");
  await expect(chip).not.toHaveClass(/proxied/);
  await expect(chip).toHaveAttribute("data-via", "");
  await expect(chip).toHaveAttribute("title", "Network route");

  // The same default, but a rule sends this site through a proxy: the chip
  // names the proxy and says why.
  await show({ label: "dc01.example:3071", proxied: true, country: "DE", via: "rule" });
  await expect(chip).toHaveClass(/proxied/);
  await expect(chip.locator(".label")).toHaveText("dc01.example:3071");
  await expect(chip.locator(".cc")).toHaveText("DE");
  await expect(chip).toHaveAttribute("data-via", "rule");
  await expect(chip).toHaveAttribute("title", /through the proxy “dc01.example:3071” - a site rule says so/);

  // A proxy by default, and a rule that opens this site directly.
  await show({ mode: "fixed", via: "rule" });
  await expect(chip).not.toHaveClass(/proxied/);
  await expect(chip.locator(".label")).toHaveText("Direct");
  await expect(chip).toHaveAttribute("title", /reached directly - a site rule says so/);

  // A rule that blocks the site, a rule whose proxy is gone or down.
  await show({ status: "blocked", via: "rule" });
  await expect(chip).toHaveClass(/error/);
  await expect(chip.locator(".label")).toHaveText("Blocked");
  await expect(chip).toHaveAttribute("title", /blocked by a site rule/);
  await show({ status: "blocked", via: "rule_proxy_missing" });
  await expect(chip).toHaveAttribute("title", /proxy from the rule for this site is not available/);
  await show({ status: "down", label: "Rule proxy", proxied: true, via: "rule" });
  await expect(chip).toHaveClass(/error/);
  await expect(chip.locator(".label")).toHaveText("Rule proxy");
  await expect(chip).toHaveAttribute("title", /“Rule proxy” from the rule for this site is not responding/);

  // A local address next to a proxy, and the proxy of one site in a rotation.
  await show({ mode: "fixed", via: "local" });
  await expect(chip.locator(".label")).toHaveText("Direct");
  await expect(chip).toHaveAttribute("title", /Local addresses are reached directly/);
  await show({ mode: "rotation", label: "Pool 2", proxied: true, via: "site" });
  await expect(chip.locator(".label")).toHaveText("Pool 2");
  await expect(chip).toHaveAttribute("title", /every site has a proxy of its own/);
  expect(errors).toEqual([]);
});

test("notices the host raises by itself: a blocked pop-up, an export with passwords, a pause until the restart", async ({ page }) => {
  const errors = await open(page);
  const hostile = '<img src=x onerror="window.__pwned = 1">.example';
  const next = JSON.parse(JSON.stringify(snapshot));
  next.infobars = [
    { id: 11, kind: "info", text_key: "infobar.popup_blocked", params: { site: hostile, count: 3 }, actions: [{ id: "open", label_key: "infobar.popup_open", primary: false }] },
    { id: 12, kind: "danger", text_key: "infobar.export_passwords", params: { count: 7, folder: "C:\\Users\\me\\Downloads" }, actions: [{ id: "export", label_key: "infobar.export_save", primary: true }] },
    { id: 13, kind: "warn", text_key: "infobar.restart_paused", params: {}, actions: [{ id: "restart", label_key: "common.restart_now", primary: true }] },
  ];
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  const bars = page.locator(".infobar");
  await expect(bars).toHaveCount(3);

  // The site's name is the page's own choice: shown as text.
  await expect(bars.nth(0)).toContainText(`Pop-up windows blocked on ${hostile}: 3.`);
  expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
  await bars.nth(0).getByRole("button", { name: "Open the last one" }).click();
  expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({ id: 11, action: "open" });

  // The export is confirmed here, in the browser's own bar - with the
  // number of proxies and the folder named - and dismissing is a "no".
  await expect(bars.nth(1)).toHaveClass(/danger/);
  await expect(bars.nth(1)).toContainText("Save 7 proxies together with their passwords");
  await expect(bars.nth(1)).toContainText("C:\\Users\\me\\Downloads");
  await bars.nth(1).locator(".icon-btn").click();
  expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({ id: 12, action: "dismiss" });
  await bars.nth(1).getByRole("button", { name: "Save with passwords" }).click();
  expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({ id: 12, action: "export" });

  await expect(bars.nth(2)).toContainText("Ordinary tabs stay empty until Velocity is restarted");
  await bars.nth(2).getByRole("button", { name: "Restart now" }).click();
  expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({ id: 13, action: "restart" });
  expect(errors).toEqual([]);
});

test("state pushed by the host updates the view", async ({ page }) => {
  await open(page);
  const next = JSON.parse(JSON.stringify(snapshot));
  next.tabs = next.tabs.slice(0, 2);
  next.active = 1;
  next.nav.loading = true;
  next.nav.zoom = 1.25;
  next.nav.bookmarked = true;
  next.find = { open: true, text: "rust", matches: 12, active: 3, counted: true };
  next.infobars = [
    { id: 5, kind: "info", text_key: "infobar.restore_session", params: {}, actions: [{ id: "restore", label_key: "infobar.restore", primary: true }] },
  ];
  await page.evaluate((state) => window.__mock.emit("state", state), next);

  await expect(page.locator(".tab")).toHaveCount(2);
  await expect(page.locator(".tab.active")).toHaveAttribute("data-id", "1");
  await expect(page.locator("#progress")).toHaveClass(/loading/);
  await expect(page.locator("#zoom-badge")).toHaveText("125%");
  await expect(page.locator("#btn-star")).toHaveClass(/on/);
  await expect(page.locator("#findbar")).toBeVisible();
  await expect(page.locator("#find-count")).toHaveText("3/12");
  await expect(page.locator(".infobar")).toContainText("Restore the previous tabs?");

  await page.locator(".infobar .btn.primary").click();
  expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({ id: 5, action: "restore" });

  await page.locator("#find-input").fill("webview");
  await expect.poll(() => page.evaluate(() => window.__mock.last("find.start"))).toEqual({ text: "webview" });
});

test("favicons arrive separately and are shown as data images only", async ({ page }) => {
  await open(page);
  const pixel =
    "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
  await page.evaluate((data) => window.__mock.emit("favicon", { id: 2, data }), pixel);
  await expect(page.locator(".tab.active img.favicon")).toHaveAttribute("src", pixel);
  // A remote favicon URL must never be loaded by the toolbar.
  await page.evaluate(() => window.__mock.emit("favicon", { id: 2, data: "https://tracker.example/favicon.ico" }));
  await expect(page.locator(".tab.active img.favicon")).toHaveCount(0);
  await expect(page.locator(".tab.active .favicon.letter")).toBeVisible();
});

test("dragging a tab reorders it", async ({ page }) => {
  await open(page);
  const second = page.locator(".tab").nth(1);
  const fourth = page.locator(".tab").nth(3);
  const from = await second.boundingBox();
  const to = await fourth.boundingBox();
  await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
  await page.mouse.down();
  await page.mouse.move(to.x + to.width / 2, to.y + to.height / 2, { steps: 8 });
  await page.mouse.up();
  const move = await page.evaluate(() => window.__mock.last("tabs.move"));
  expect(move).toEqual({ id: 2, index: 3 });
});

test("Russian localization and light theme apply from the URL", async ({ page }) => {
  await open(page, {}, "theme=light&accent=blue&lang=ru&frame=native&platform=windows");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await expect(page.locator("html")).toHaveAttribute("data-accent", "blue");
  await expect(page.locator("#new-tab")).toHaveAttribute("title", "Новая вкладка");
  // With the native frame the custom window buttons are hidden.
  await expect(page.locator("#window-controls")).toBeHidden();
});

test("keyboard shortcuts are forwarded to the host", async ({ page }) => {
  await open(page);
  await page.keyboard.press("Control+t");
  await page.keyboard.press("F5");
  const keys = await page.evaluate(() => window.__mock.calls.filter((c) => c.cmd === "chrome.key").map((c) => c.args));
  expect(keys).toContainEqual({ vk: 84, ctrl: true, shift: false, alt: false });
  expect(keys).toContainEqual({ vk: 116, ctrl: false, shift: false, alt: false });
});

// ------------------------------------------------------------------ theme --

test("the toolbar repaints at once when the theme is changed", async ({ page }) => {
  const errors = await open(page);
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  const darkBackground = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);

  await page.evaluate(() => window.__mock.emit("ui.config", { theme: "light", accent: "blue", density: "compact", lang: "en" }));
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await expect(page.locator("html")).toHaveAttribute("data-accent", "blue");
  await expect(page.locator("html")).toHaveAttribute("data-density", "compact");
  expect(await page.evaluate(() => getComputedStyle(document.body).backgroundColor)).not.toBe(darkBackground);
  // The host is told which theme the toolbar shows now.
  await expect.poll(() => page.evaluate(() => window.__mock.last("chrome.layout").theme)).toBe("light");

  await page.evaluate(() => window.__mock.emit("ui.config", { theme: "dark", accent: "violet", density: "comfortable", lang: "en" }));
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await expect.poll(() => page.evaluate(() => window.__mock.last("chrome.layout").theme)).toBe("dark");
  expect(errors).toEqual([]);
});

test("the system theme follows the system, also while the toolbar is open", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "light" });
  const errors = await open(page, undefined, "theme=system&accent=violet&lang=en&frame=custom&platform=windows");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");

  await page.emulateMedia({ colorScheme: "dark" });
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await expect.poll(() => page.evaluate(() => window.__mock.last("chrome.layout").theme)).toBe("dark");

  // An explicit choice stops following the system...
  await page.evaluate(() => window.__mock.emit("ui.config", { theme: "light", accent: "violet", density: "comfortable", lang: "en" }));
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await page.emulateMedia({ colorScheme: "dark" });
  await page.emulateMedia({ colorScheme: "light" });
  await page.emulateMedia({ colorScheme: "dark" });
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  // ...and choosing "system" again picks it up where it is.
  await page.evaluate(() => window.__mock.emit("ui.config", { theme: "system", accent: "violet", density: "comfortable", lang: "en" }));
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  expect(errors).toEqual([]);
});

test("a page in another language: the bar offers a translation, naming the languages", async ({ page }) => {
  for (const [lang, offer, never, done] of [
    ["en", "This page is in German. Translate it into Russian?", "Never translate German", "This page was translated by Google Translate."],
    ["ru", "Язык страницы: немецкий. Перевести на русский?", "Никогда не переводить: немецкий", "Страница переведена Google Переводчиком."],
  ]) {
    const errors = await open(page, {}, `theme=dark&accent=violet&lang=${lang}&frame=custom&platform=windows`);
    const next = JSON.parse(JSON.stringify(snapshot));
    next.infobars = [
      {
        id: 21, kind: "info", text_key: "infobar.translate", params: { from_lang: "de", to_lang: "ru" },
        actions: [{ id: "translate", label_key: "infobar.translate_do", primary: true }, { id: "never", label_key: "infobar.translate_never", primary: false }],
      },
    ];
    await page.evaluate((state) => window.__mock.emit("state", state), next);
    const bar = page.locator(".infobar");
    await expect(bar).toContainText(offer);
    await expect(bar.getByRole("button", { name: never })).toBeVisible();
    await bar.locator(".btn.primary").click();
    expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({ id: 21, action: "translate" });
    next.infobars = [{ id: 22, kind: "info", text_key: "infobar.translated", params: {}, actions: [{ id: "original", label_key: "infobar.translate_original", primary: false }] }];
    await page.evaluate((state) => window.__mock.emit("state", state), next);
    await expect(page.locator(".infobar")).toContainText(done);
    expect(errors).toEqual([]);
  }
});
