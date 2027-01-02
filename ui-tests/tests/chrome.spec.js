// Toolbar / tab strip document.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, snapshot, defaults, extensionIcon } = require("../mock-host");

async function open(page, overrides, query = "theme=dark&accent=violet&lang=en&frame=custom&platform=windows") {
  const errors = collectErrors(page);
  await installMockHost(page, overrides);
  await page.goto(`/chrome.html?${query}`);
  await expect(page.locator(".tab")).toHaveCount(snapshot.tabs.length);
  return errors;
}

test("the bookmarks bar is kept between states that do not carry it, and takes its icons by site", async ({ page }) => {
  const errors = await open(page);
  const icon = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
  const next = JSON.parse(JSON.stringify(snapshot));
  next.bookmarks_bar = [
    { id: 30, title: "Rust docs", url: "https://docs.rs/serde", is_folder: false },
    { id: 31, title: "Elsewhere", url: "https://elsewhere.example/", is_folder: false },
  ];
  next.bookmark_icons = { "docs.rs": icon };
  next.bookmarks_rev = 7;
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  const docs = page.locator("#bookmarks-bar .bm-item", { hasText: "Rust docs" });
  await expect(docs).toBeVisible();
  await expect(docs.locator("img")).toHaveAttribute("src", icon);
  // No icon for the other site: its letter.
  await expect(page.locator("#bookmarks-bar .bm-item", { hasText: "Elsewhere" }).locator("img")).toHaveCount(0);

  // States that do not carry the bar leave it as it is.
  const lighter = JSON.parse(JSON.stringify(next));
  delete lighter.bookmarks_bar;
  delete lighter.bookmarks_other;
  delete lighter.bookmark_icons;
  delete lighter.bookmarks_rev;
  lighter.tabs[0].title = "Another title";
  await page.evaluate((state) => window.__mock.emit("state", state), lighter);
  await expect(page.locator(".tab").first()).toContainText("Another title");
  await expect(docs).toBeVisible();

  // A new bar replaces it.
  const empty = JSON.parse(JSON.stringify(next));
  empty.bookmarks_bar = [];
  empty.bookmarks_rev = 8;
  await page.evaluate((state) => window.__mock.emit("state", state), empty);
  await expect(page.locator("#bookmarks-bar .bm-empty")).toBeVisible();
  expect(errors).toEqual([]);
});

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

test("the tab strip is reachable and navigable by keyboard, with a roving tabindex", async ({ page }) => {
  await open(page);
  const tabs = page.locator(".tab");
  // Only the active tab (snapshot.active = 2, the second tab) is in the Tab
  // order - a screen reader announcing role="tab"/aria-selected sets the
  // same arrow-key expectation segmented() already meets elsewhere.
  await expect(tabs.nth(0)).toHaveAttribute("tabindex", "-1");
  await expect(tabs.nth(1)).toHaveAttribute("tabindex", "0");
  await expect(tabs.nth(2)).toHaveAttribute("tabindex", "-1");

  await tabs.nth(1).focus();
  await page.keyboard.press("ArrowRight");
  expect(await page.evaluate(() => window.__mock.last("tabs.activate"))).toEqual({ id: 3 });
  await expect(tabs.nth(2)).toBeFocused();

  await page.keyboard.press("ArrowLeft");
  await page.keyboard.press("ArrowLeft");
  expect(await page.evaluate(() => window.__mock.last("tabs.activate"))).toEqual({ id: 1 });
  await expect(tabs.nth(0)).toBeFocused();

  // Wraps around at either end.
  await page.keyboard.press("ArrowLeft");
  expect(await page.evaluate(() => window.__mock.last("tabs.activate"))).toEqual({ id: 4 });
  await expect(tabs.nth(3)).toBeFocused();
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

test("address-bar buttons open only their own popup by keyboard", async ({ page }) => {
  await open(page);
  const next = structuredClone(snapshot);
  next.nav.zoom = 1.25;
  await page.evaluate(value => window.__mock.emit("state", value), next);
  await expect(page.locator("#zoom-badge")).toBeVisible();
  await page.locator("#site-info").press("Enter");
  await page.locator("#zoom-badge").press("Space");
  await page.locator("#btn-star").press("Enter");
  await page.locator("#omnibox").press("Space");
  expect(await page.evaluate(() => window.__mock.calls.filter(x => x.cmd === "overlay.open").map(x => x.args.kind)))
    .toEqual(["site_info", "zoom", "bookmark", "omnibox"]);
});

/** The paths of an icon of the set, and those drawn in `locator`. */
const iconPaths = (page, name) =>
  page.evaluate(async (glyph) => {
    const { ICONS } = await import("/js/lib/icons.js");
    const data = ICONS[glyph];
    return Array.isArray(data) ? data : [data];
  }, name);
const drawnIcon = (locator) => locator.locator("svg.icon").first().locator("path").evaluateAll((nodes) => nodes.map((node) => node.getAttribute("d")));

test("the shield follows whether the page in the tab is protected", async ({ page }) => {
  const errors = await open(page);
  const shield = page.locator("#btn-shield");
  expect(await drawnIcon(shield)).toEqual(await iconPaths(page, "shield-check"));
  // Switched off for the site (the host sends it per tab): the plain shield.
  const next = JSON.parse(JSON.stringify(snapshot));
  next.privacy = { protection: false };
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  await expect.poll(() => drawnIcon(shield)).toEqual(await iconPaths(page, "shield"));
  await expect(shield.locator(".count")).toHaveText("3");
  expect(errors).toEqual([]);
});

test("the extensions page has the puzzle in its tab, as on the toolbar's button", async ({ page }) => {
  const errors = await open(page);
  const next = JSON.parse(JSON.stringify(snapshot));
  next.tabs[3] = { ...next.tabs[3], title: "Extensions", url: "velocity://extensions", state: "live" };
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  const tab = page.locator('.tab[data-id="4"] .tab-icon');
  await expect.poll(() => drawnIcon(tab)).toEqual(await iconPaths(page, "puzzle"));
  expect(errors).toEqual([]);
});

test("a bookmarked page has the filled star in the accent colour, as in its bubble", async ({ page }) => {
  const errors = await open(page);
  const next = JSON.parse(JSON.stringify(snapshot));
  next.nav.bookmarked = true;
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  const star = page.locator("#btn-star");
  await expect(star).toHaveClass(/on/);
  await expect(star.locator("svg.icon")).toHaveClass(/filled/);
  const accent = await page.evaluate(() => {
    const probe = document.createElement("span");
    probe.style.color = "var(--accent-text)";
    document.body.appendChild(probe);
    const colour = getComputedStyle(probe).color;
    probe.remove();
    return colour;
  });
  // (The button's colour changes with a short transition.)
  await expect(star).toHaveCSS("color", accent);
  expect(errors).toEqual([]);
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
  }));
  next.bookmarks_other = true;
  // The host numbers every bar it sends anew.
  next.bookmarks_rev += 1;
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
  next.bookmarks_rev += 1;
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  await expect(bar.locator(".bm-other")).toBeVisible();
  await expect(bar.locator(".bm-empty")).toHaveCount(0);
  // Nothing anywhere: the bar says how a bookmark gets there.
  next.bookmarks_other = false;
  next.bookmarks_rev += 1;
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  await expect(bar.locator(".bm-empty")).toContainText("Ctrl+D");
  expect(errors).toEqual([]);
});

test("the route chip says what happens, not what is selected", async ({ page }) => {
  const errors = await open(page);
  const chip = page.locator("#proxy-chip");
  const show = async (proxy) => {
    const next = JSON.parse(JSON.stringify(snapshot));
    next.proxy = Object.assign({ label: "", label_kind: "proxy", pool_size: 0, mode: "fixed", proxied: false, status: "ok", kill_switch: false, paused: false, country: null, tooltip: null }, proxy);
    await page.evaluate((state) => window.__mock.emit("state", state), next);
  };

  // A proxy that works: its name, its country, the shield of the kill switch.
  await expect(chip).toHaveClass(/proxied/);
  await expect(chip).toHaveAttribute("data-status", "ok");

  // Chosen during this run, not in force before a restart: no name, no
  // country, no "proxied" look.
  await show({ status: "restart", label_kind: "" });
  await expect(chip).toHaveAttribute("data-status", "restart");
  await expect(chip).toHaveClass(/warn/);
  await expect(chip).not.toHaveClass(/proxied/);
  await expect(chip.locator(".label")).toHaveText("Restart needed");
  await expect(chip.locator(".cc")).toHaveCount(0);
  await expect(chip).toHaveAttribute("title", /takes effect after Velocity restarts/);

  // The same with direct connections forbidden: ordinary tabs are held back.
  await show({ status: "restart", label_kind: "", paused: true });
  await expect(chip.locator(".label")).toHaveText("Paused until restart");
  await expect(chip).toHaveAttribute("title", /ordinary tabs don't load, so nothing goes out directly/);

  // No proxy available and the kill switch on.
  await show({ status: "blocked", label_kind: "blocked", proxied: true, kill_switch: true });
  await expect(chip).toHaveClass(/error/);
  await expect(chip.locator(".label")).toHaveText("Blocked");
  await expect(chip).toHaveAttribute("title", /connections are blocked/);

  // No proxy available and the kill switch off: traffic goes out directly,
  // and the chip must not look like a proxy.
  await show({ status: "fallback", label_kind: "direct", proxied: true });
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

  // The host names the route by a code; the words are the interface's.
  await show({ mode: "system", label_kind: "system" });
  await expect(chip.locator(".label")).toHaveText("System proxy");
  await show({ mode: "pac", label_kind: "pac", proxied: true });
  await expect(chip.locator(".label")).toHaveText("PAC script");
  await show({ mode: "rotation", label_kind: "pool", pool_size: 3, proxied: true });
  await expect(chip.locator(".label")).toHaveText("3 proxies");
  expect(errors).toEqual([]);
});

test("the route chip speaks Russian whatever the host's mode", async ({ page }) => {
  const errors = await open(page, {}, "theme=dark&accent=violet&lang=ru&frame=custom&platform=windows");
  const chip = page.locator("#proxy-chip");
  for (const [proxy, label] of [
    [{ mode: "system", label_kind: "system", proxied: false }, "Системный прокси"],
    [{ mode: "pac", label_kind: "pac", proxied: true }, "PAC-скрипт"],
    [{ mode: "rotation", label_kind: "pool", pool_size: 3, proxied: true }, "3 прокси"],
    [{ mode: "fixed", label_kind: "blocked", status: "blocked", proxied: true, kill_switch: true }, "Заблокировано"],
    [{ mode: "direct", label_kind: "direct" }, "Напрямую"],
  ]) {
    const next = JSON.parse(JSON.stringify(snapshot));
    next.proxy = Object.assign({ label: "", pool_size: 0, status: "ok", kill_switch: false, paused: false, country: null, via: null }, proxy);
    await page.evaluate((state) => window.__mock.emit("state", state), next);
    await expect(chip.locator(".label")).toHaveText(label);
  }
  expect(errors).toEqual([]);
});

test("the route chip follows the rule for the site of the open page", async ({ page }) => {
  const errors = await open(page);
  const chip = page.locator("#proxy-chip");
  const show = async (proxy) => {
    const next = JSON.parse(JSON.stringify(snapshot));
    next.proxy = Object.assign({ label: "", label_kind: "direct", pool_size: 0, mode: "direct", proxied: false, status: "ok", kill_switch: false, paused: false, country: null, via: null }, proxy);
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
  await show({ label: "dc01.example:3071", label_kind: "proxy", proxied: true, country: "DE", via: "rule" });
  await expect(chip).toHaveClass(/proxied/);
  await expect(chip.locator(".label")).toHaveText("dc01.example:3071");
  await expect(chip.locator(".cc")).toHaveText("DE");
  await expect(chip).toHaveAttribute("data-via", "rule");
  await expect(chip).toHaveAttribute("title", /opens through the proxy “dc01.example:3071” by a site rule/);

  // A proxy by default, and a rule that opens this site directly.
  await show({ mode: "fixed", via: "rule" });
  await expect(chip).not.toHaveClass(/proxied/);
  await expect(chip.locator(".label")).toHaveText("Direct");
  await expect(chip).toHaveAttribute("title", /opens directly by a site rule/);

  // A rule that blocks the site, a rule whose proxy is gone or down.
  await show({ status: "blocked", label_kind: "blocked", via: "rule" });
  await expect(chip).toHaveClass(/error/);
  await expect(chip.locator(".label")).toHaveText("Blocked");
  await expect(chip).toHaveAttribute("title", /blocked by a site rule/);
  await show({ status: "blocked", label_kind: "blocked", via: "rule_proxy_missing" });
  await expect(chip).toHaveAttribute("title", /proxy from the site rule is unavailable/);
  await show({ status: "down", label: "Rule proxy", label_kind: "proxy", proxied: true, via: "rule" });
  await expect(chip).toHaveClass(/error/);
  await expect(chip.locator(".label")).toHaveText("Rule proxy");
  await expect(chip).toHaveAttribute("title", /“Rule proxy” from the site rule is not responding/);

  // A local address next to a proxy, and the proxy of one site in a rotation.
  await show({ mode: "fixed", via: "local" });
  await expect(chip.locator(".label")).toHaveText("Direct");
  await expect(chip).toHaveAttribute("title", /Local addresses are reached directly/);
  await show({ mode: "rotation", label: "Pool 2", label_kind: "proxy", proxied: true, via: "site" });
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
  await expect(bars.nth(0)).toContainText(`Pop-ups blocked on ${hostile} (3)`);
  expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
  await bars.nth(0).getByRole("button", { name: "Open the last one" }).click();
  expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({ id: 11, action: "open" });

  // The export is confirmed here, in the browser's own bar - with the
  // number of proxies and the folder named - and dismissing is a "no".
  await expect(bars.nth(1)).toHaveClass(/danger/);
  await expect(bars.nth(1)).toContainText("Save 7 proxies with passwords in plain text?");
  await expect(bars.nth(1)).toContainText("C:\\Users\\me\\Downloads");
  await bars.nth(1).locator(".icon-btn").click();
  expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({ id: 12, action: "dismiss" });
  await bars.nth(1).getByRole("button", { name: "Save with passwords" }).click();
  expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({ id: 12, action: "export" });

  await expect(bars.nth(2)).toContainText("ordinary tabs don't load, so nothing goes out directly");
  await bars.nth(2).getByRole("button", { name: "Restart now" }).click();
  expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({ id: 13, action: "restart" });
  expect(errors).toEqual([]);
});

test("saved passwords: the accounts of the site are buttons named by user, and a sign-in can be saved", async ({ page }) => {
  const errors = await open(page);
  const hostile = '<img src=x onerror="window.__pwned = 1">';
  const next = JSON.parse(JSON.stringify(snapshot));
  next.infobars = [
    {
      id: 31,
      kind: "info",
      text_key: "infobar.password_fill",
      params: { site: "example.com", count: 2, user_0: "alice@example.com", user_1: hostile },
      actions: [
        { id: "fill:4", label_key: "@user_0", primary: true },
        { id: "fill:9", label_key: "@user_1", primary: false },
        { id: "fill:12", label_key: "infobar.password_no_user", primary: false },
        { id: "not_here", label_key: "infobar.password_not_here", primary: false },
      ],
    },
    {
      id: 32,
      kind: "info",
      text_key: "infobar.password_update",
      params: { site: "example.com", user: "alice@example.com" },
      actions: [
        { id: "save", label_key: "infobar.password_update_do", primary: true },
        { id: "never", label_key: "infobar.password_never", primary: false },
      ],
    },
  ];
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  const bars = page.locator(".infobar");
  await expect(bars).toHaveCount(2);
  await expect(bars.nth(0)).toContainText("Saved password for example.com. Sign in as:");
  // A user name is the user's own text: shown as text, never as markup.
  await expect(bars.nth(0).locator(".actions button")).toHaveText(["alice@example.com", hostile, "No username", "Not on this site"]);
  expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
  await bars.nth(0).getByRole("button", { name: "alice@example.com" }).click();
  expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({ id: 31, action: "fill:4" });

  await expect(bars.nth(1)).toContainText("Update the saved password for example.com (alice@example.com)?");
  await bars.nth(1).getByRole("button", { name: "Update" }).click();
  expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({ id: 32, action: "save" });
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
  await expect(page.locator(".infobar")).toContainText("Restore tabs?");

  await page.locator(".infobar .btn.primary").click();
  expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({ id: 5, action: "restore" });

  await page.locator("#find-input").fill("webview");
  await expect.poll(() => page.evaluate(() => window.__mock.last("find.start"))).toEqual({ text: "webview" });
});

test("external protocol infobar shows app name, always-allow checkbox, and sends checked state", async ({ page }) => {
  await open(page);
  const next = JSON.parse(JSON.stringify(snapshot));
  next.infobars = [
    {
      id: 42,
      kind: "info",
      text_key: "infobar.external_open",
      params: { site: "github.com", app: "Antigravity" },
      checkbox: { id: "always", label_key: "infobar.external_always", checked: false },
      actions: [
        { id: "open", label_key: "infobar.external_btn_open", primary: true },
        { id: "cancel", label_key: "infobar.external_btn_cancel", primary: false },
      ],
    },
  ];
  await page.evaluate((state) => window.__mock.emit("state", state), next);

  const bar = page.locator(".infobar");
  await expect(bar).toContainText("github.com");
  await expect(bar).toContainText("Antigravity");
  const check = bar.locator(".infobar-check input[type='checkbox']");
  await expect(check).toBeVisible();
  await expect(check).not.toBeChecked();

  await check.check();
  await bar.locator(".btn.primary").click();
  expect(await page.evaluate(() => window.__mock.last("infobar.action"))).toEqual({
    id: 42,
    action: "open",
    checked: true,
  });
});

test("the find bar's prev/next/close buttons, and their keyboard equivalents, act on the current search text", async ({ page }) => {
  await open(page);
  const next = JSON.parse(JSON.stringify(snapshot));
  next.find = { open: true, text: "rust", matches: 12, active: 3, counted: true };
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  await expect(page.locator("#findbar")).toBeVisible();

  await page.locator("#find-next").click();
  expect(await page.evaluate(() => window.__mock.last("find.next"))).toEqual({ text: "rust" });
  await page.locator("#find-prev").click();
  expect(await page.evaluate(() => window.__mock.last("find.prev"))).toEqual({ text: "rust" });
  await page.locator("#find-close").click();
  expect(await page.evaluate(() => window.__mock.count("find.stop"))).toBe(1);

  // Enter and Shift+Enter in the field do the same as the buttons; Escape
  // closes the bar, none of the three needing a click of their own.
  await page.locator("#find-input").press("Enter");
  expect(await page.evaluate(() => window.__mock.count("find.next"))).toBe(2);
  await page.locator("#find-input").press("Shift+Enter");
  expect(await page.evaluate(() => window.__mock.count("find.prev"))).toBe(2);
  await page.locator("#find-input").press("Escape");
  expect(await page.evaluate(() => window.__mock.count("find.stop"))).toBe(2);
});

for (const [action, expected] of [
  ["Escape", "find.stop"], ["#find-close", "find.stop"],
  ["Enter", "find.next"], ["Shift+Enter", "find.prev"],
  ["#find-next", "find.next"], ["#find-prev", "find.prev"],
  ["host-close", null], ["idle", "find.start"],
]) {
  test(`find timer: ${action} never sends a stale search`, async ({ page }) => {
    await open(page);
    await page.clock.install();
    const shown = { ...snapshot, find: { ...snapshot.find, open: true } };
    await page.evaluate(({ shown, closed, action }) => {
      window.__mock.emit("state", shown);
      const input = document.querySelector("#find-input");
      input.value = "renewed query";
      input.dispatchEvent(new Event("input", { bubbles: true }));
      if (action.startsWith("#")) document.querySelector(action).click();
      else if (action === "host-close") window.__mock.emit("state", closed);
      else if (action !== "idle") input.dispatchEvent(new KeyboardEvent("keydown", {
        key: action.endsWith("Enter") ? "Enter" : action,
        shiftKey: action.startsWith("Shift+"), bubbles: true, cancelable: true,
      }));
    }, { shown, closed: snapshot, action });
    await page.clock.runFor(100);
    const calls = await page.evaluate(() => window.__mock.calls.filter(({ cmd }) => cmd.startsWith("find.")));
    expect(calls).toEqual(expected ? [{ cmd: expected, args: expected === "find.stop" ? {} : { text: "renewed query" } }] : []);
  });
}

test("the window control buttons send minimize, maximize and close", async ({ page }) => {
  const errors = await open(page);
  await page.locator("#wc-min").click();
  expect(await page.evaluate(() => window.__mock.count("window.minimize"))).toBe(1);
  await page.locator("#wc-max").click();
  expect(await page.evaluate(() => window.__mock.count("window.maximize"))).toBe(1);
  await page.locator("#wc-close").click();
  expect(await page.evaluate(() => window.__mock.count("window.close"))).toBe(1);
  expect(errors).toEqual([]);
});

test("empty tab-strip space drags the window, and a double click there maximizes it instead", async ({ page }) => {
  const errors = await open(page);
  // Past the end of the (short, four-tab) strip and before the window
  // buttons: bare #tabstrip background, not a tab or any other control.
  const tabsBox = await page.locator("#tabs").boundingBox();
  const newTabBox = await page.locator("#new-tab").boundingBox();
  const x = (tabsBox.x + tabsBox.width + newTabBox.x) / 2;
  const y = tabsBox.y + tabsBox.height / 2;

  await page.mouse.click(x, y);
  expect(await page.evaluate(() => window.__mock.count("window.drag"))).toBe(1);
  expect(await page.evaluate(() => window.__mock.count("window.maximize"))).toBe(0);

  await page.mouse.dblclick(x, y);
  expect(await page.evaluate(() => window.__mock.count("window.maximize"))).toBe(1);
  expect(errors).toEqual([]);
});

for (const floating of ["1", "0"]) {
  test(`the new-tab button is centred on the tabs (floating tabs ${floating === "1" ? "on" : "off"})`, async ({ page }) => {
    const errors = await open(page, {}, `theme=dark&accent=violet&lang=en&frame=custom&platform=windows&floating_tabs=${floating}`);
    const middle = (box) => box.y + box.height / 2;
    const tab = await page.locator(".tab.active").boundingBox();
    const plus = await page.locator("#new-tab").boundingBox();
    expect(Math.abs(middle(tab) - middle(plus))).toBeLessThanOrEqual(1);
    const strip = await page.locator("#tabstrip").boundingBox();
    if (floating === "1") {
      // A pill with room above and below it, as in Firefox.
      expect(tab.y - strip.y).toBeGreaterThanOrEqual(3);
      expect(strip.y + strip.height - (tab.y + tab.height)).toBeGreaterThanOrEqual(3);
    } else {
      // A tab that joins the toolbar below it.
      expect(Math.round(strip.y + strip.height - (tab.y + tab.height))).toBe(0);
    }
    expect(errors).toEqual([]);
  });
}

test("with a native window frame, that same empty space is left to the OS: no drag, no maximize", async ({ page }) => {
  const errors = await open(page, {}, "theme=dark&accent=violet&lang=en&frame=native&platform=windows");
  const tabsBox = await page.locator("#tabs").boundingBox();
  const newTabBox = await page.locator("#new-tab").boundingBox();
  const x = (tabsBox.x + tabsBox.width + newTabBox.x) / 2;
  const y = tabsBox.y + tabsBox.height / 2;

  await page.mouse.dblclick(x, y);
  expect(await page.evaluate(() => window.__mock.count("window.drag"))).toBe(0);
  expect(await page.evaluate(() => window.__mock.count("window.maximize"))).toBe(0);
  expect(errors).toEqual([]);
});

test("restored and newly inserted tabs share cached icons and ignore stale revisions", async ({ page }) => {
  const data = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
  const errors = await open(page, { "chrome.ready": { ...snapshot, rev: 1, tab_icons: [{ ids: [1, 2], data }] } });
  const image = i => page.locator(".tab").nth(i).locator("img.favicon");
  await expect(image(0)).toHaveAttribute("src", data);
  await expect(image(1)).toHaveAttribute("src", data);
  const { tabs, ...base } = snapshot;
  const push = change => page.evaluate(s => window.__mock.emit("state", s), { ...base, ...change });
  await push({ rev: 2, tab_changes: [{ ...tabs[1], id: 8 }], tab_order: [8, 1, 2, 3, 4], tab_icons: [{ ids: [8], data }] });
  await expect(image(0)).toHaveAttribute("src", data);
  await push({ rev: 2, tabs, tab_icons: [{ ids: [8], data: "wrong" }] });
  await push({ rev: 3, tab_changes: [{ ...tabs[1], id: 8, title: "Changed" }] });
  await expect(image(0)).toHaveAttribute("src", data);
  await push({ rev: 4, tabs, tab_icons: [{ ids: [1], data: "https://tracker.example/icon" }] });
  await expect(image(0)).toHaveCount(0);
  expect(errors).toEqual([]);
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

test("cancelling a tab drag restores its position without changing order", async ({ page }) => {
  const errors = await open(page);
  const second = page.locator(".tab").nth(1);
  const fourth = page.locator(".tab").nth(3);
  const from = await second.boundingBox();
  const to = await fourth.boundingBox();
  await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
  await page.mouse.down();
  await page.mouse.move(to.x + to.width / 2, to.y + to.height / 2, { steps: 8 });
  await expect(second).toHaveClass(/dragging/);
  await second.dispatchEvent("pointercancel");
  await page.mouse.up();
  await expect(second).not.toHaveClass(/dragging/);
  await expect(second).not.toHaveAttribute("style", /translate/);
  expect(await page.evaluate(() => window.__mock.count("tabs.move"))).toBe(0);
  expect(errors).toEqual([]);
});

test("a tab dragged from another window shows where it will be inserted", async ({ page }) => {
  await open(page);
  const second = await page.locator(".tab").nth(1).boundingBox();
  await page.evaluate(() => window.__mock.emit("tabs.drop_hint", { index: 1 }));
  const marker = page.locator(".tab-drop-mark");
  await expect(marker).toBeVisible();
  const position = await marker.boundingBox();
  expect(Math.abs(position.x + position.width / 2 - second.x)).toBeLessThan(2);

  await page.evaluate(() => window.__mock.emit("tabs.drop_hint", { index: null }));
  await expect(marker).toHaveCount(0);
});

test.describe("on a Windows host with a non-Windows user agent", () => {
  test.use({ userAgent: "Mozilla/5.0 (X11; Linux x86_64)" });

  test("a tab pulled off the strip is torn off at once, with the button still down", async ({ page }) => {
    await open(page);
    const second = page.locator(".tab").nth(1);
    const from = await second.boundingBox();
    const strip = await page.locator("#tabs").boundingBox();
    await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
    await page.mouse.down();
    await page.mouse.move(from.x + from.width / 2, strip.y + strip.height + 160, { steps: 10 });
    // Before the button is let go: the host makes its window follow the pointer.
    await expect.poll(() => page.evaluate(() => window.__mock.count("tabs.tear_off"))).toBe(1);
    const torn = await page.evaluate(() => window.__mock.last("tabs.tear_off"));
    expect(torn.id).toBe(2);
    await expect(page.locator(".tab.detaching")).toHaveCount(0);
    await page.mouse.up();
    expect(await page.evaluate(() => window.__mock.count("tabs.detach"))).toBe(0);
    expect(await page.evaluate(() => window.__mock.count("tabs.move"))).toBe(0);
  });
});

test("a tab dragged off the strip goes to where it is let go; brought back, it is only moved", async ({ page }) => {
  await open(page, {}, "theme=dark&accent=violet&lang=en&frame=custom&platform=other");
  const second = page.locator(".tab").nth(1);
  const from = await second.boundingBox();
  const strip = await page.locator("#tabs").boundingBox();
  await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
  await page.mouse.down();
  // Well below the strip: it comes off it, and shows so.
  await page.mouse.move(from.x + from.width / 2 + 40, strip.y + strip.height + 160, { steps: 10 });
  await expect(second).toHaveClass(/detaching/);
  // A copy of it follows the pointer over the toolbar, and the tabs after
  // it close up.
  const ghost = page.locator(".tab-ghost");
  await expect(ghost).toHaveCount(1);
  await expect(ghost).toHaveAttribute("aria-hidden", "true");
  await expect(page.locator('[role="tab"]')).toHaveCount(4);
  // Held by the spot it was taken by (its middle, give or take its tilt).
  const held = await ghost.boundingBox();
  const pointer = { x: from.x + from.width / 2 + 40, y: strip.y + strip.height + 160 };
  expect(Math.abs(held.x + held.width / 2 - pointer.x)).toBeLessThan(3);
  expect(Math.abs(held.y + held.height / 2 - pointer.y)).toBeLessThan(3);
  // The viewport can start below a native title bar. Capture both coordinate
  // systems from the release itself, before the tab handler processes it.
  await page.evaluate(() => {
    window.addEventListener("pointerup", (event) => {
      window.releasePoint = {
        x: event.screenX, y: event.screenY, clientX: event.clientX, clientY: event.clientY,
      };
    }, { once: true, capture: true });
  });
  await page.mouse.up();
  const release = await page.evaluate(() => window.releasePoint);
  expect(Math.round(release.clientX)).toBe(Math.round(pointer.x));
  expect(Math.round(release.clientY)).toBe(Math.round(pointer.y));
  const detach = await page.evaluate(() => window.__mock.last("tabs.detach"));
  expect(detach.id).toBe(2);
  // Where it was let go, on the screen.
  expect(detach.x).toBe(release.x);
  expect(detach.y).toBe(release.y);
  expect(await page.evaluate(() => window.__mock.count("tabs.move"))).toBe(0);
  await expect(page.locator(".tab.detaching")).toHaveCount(0);
  await expect(ghost).toHaveCount(0);
  // Off the strip the host showed a card of it over the whole screen, and
  // takes it away when the tab is let go.
  expect(await page.evaluate(() => window.__mock.count("tabs.drag_card"))).toBeGreaterThan(1);
  expect(await page.evaluate(() => window.__mock.last("tabs.drag_card"))).toEqual({ id: null });
  // It melts away while its window opens; left in this window after all
  // (the host here moves nothing), it comes back.
  await expect(second).toHaveClass(/torn-off/);
  await expect(second).not.toHaveClass(/torn-off/, { timeout: 3000 });
  await expect(second).not.toHaveAttribute("style", /translate/);
  // Off the strip and back onto it before letting go: no new window.
  const fourth = await page.locator(".tab").nth(3).boundingBox();
  await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
  await page.mouse.down();
  await page.mouse.move(from.x + from.width / 2, strip.y + strip.height + 160, { steps: 6 });
  await page.mouse.move(fourth.x + fourth.width / 2, fourth.y + fourth.height / 2, { steps: 6 });
  await page.mouse.up();
  expect(await page.evaluate(() => window.__mock.count("tabs.detach"))).toBe(1);
  expect(await page.evaluate(() => window.__mock.last("tabs.move"))).toEqual({ id: 2, index: 3 });
});

test("the toolbar tells the host where each tab stands, so a tab dropped from another window lands between the right two", async ({ page }) => {
  await open(page);
  await expect.poll(() => page.evaluate(() => window.__mock.count("tabs.bounds"))).toBeGreaterThan(0);
  const told = await page.evaluate(() => window.__mock.last("tabs.bounds"));
  const tabs = page.locator(".tab");
  const count = await tabs.count();
  expect(told.tabs.length).toBe(count);
  for (let index = 0; index < count; index++) {
    const box = await tabs.nth(index).boundingBox();
    const [id, middle] = told.tabs[index];
    expect(String(id)).toBe(await tabs.nth(index).getAttribute("data-id"));
    expect(Math.abs(middle - (box.x + box.width / 2))).toBeLessThanOrEqual(1);
  }
  // Nothing moved: nothing told again.
  const before = await page.evaluate(() => window.__mock.count("tabs.bounds"));
  await page.waitForTimeout(200);
  expect(await page.evaluate(() => window.__mock.count("tabs.bounds"))).toBe(before);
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

// ----------------------------------------------------------------- height --

// The real host answers `chrome.ready` once it is done with what it was
// doing when the toolbar asked - at start-up and for every new window, that
// is creating the first tab's view - so the toolbar has rendered and
// measured itself well before it has a state. The mock answers at once
// unless it is held back like this.
async function openWithSlowHost(page, state, query, delay = 150) {
  const errors = collectErrors(page);
  await installMockHost(page, { "chrome.ready": state });
  await page.addInitScript((wait) => {
    const post = window.ipc.postMessage;
    window.ipc.postMessage = (text) => {
      if (JSON.parse(text).cmd === "chrome.ready") setTimeout(() => post(text), wait);
      else post(text);
    };
  }, delay);
  await page.goto(`/chrome.html?${query}`);
  await expect(page.locator(".tab")).toHaveCount(state.tabs.length);
  return errors;
}

const heightReports = (page) => page.evaluate(() => window.__mock.calls.filter((c) => c.cmd === "chrome.layout").map((c) => c.args));
const toolbarHeight = (page) => page.evaluate(() => Math.ceil(document.getElementById("chrome").getBoundingClientRect().height));

test("the toolbar reports its height for its first state, also when the state leaves the height as it was", async ({ page }) => {
  // Compact, without the bookmarks bar: the toolbar is as tall with its
  // first state as without one, and shorter than the host's first guess.
  const state = { ...JSON.parse(JSON.stringify(snapshot)), rev: 1 };
  state.settings.show_bookmarks_bar = false;
  const errors = await openWithSlowHost(page, state, "theme=dark&accent=violet&lang=en&frame=custom&platform=windows&density=compact");
  const height = await toolbarHeight(page);
  expect(height).toBeLessThan(84);
  await expect.poll(() => heightReports(page)).toContainEqual(expect.objectContaining({ height, rev: 1 }));
  // Every report says which state it was measured with: none is made
  // before there is one.
  for (const report of await heightReports(page)) expect(report.rev).toBeGreaterThan(0);
  expect(errors).toEqual([]);
});

test("the toolbar's first height report already counts the bookmarks bar of its first state", async ({ page }) => {
  // A height measured before the state, without the bar, would move the
  // page up and at once down again.
  const state = { ...JSON.parse(JSON.stringify(snapshot)), rev: 1 };
  const errors = await openWithSlowHost(page, state, "theme=dark&accent=violet&lang=en&frame=custom&platform=windows");
  await expect(page.locator("#bookmarks-bar")).toBeVisible();
  const height = await toolbarHeight(page);
  await expect.poll(async () => (await heightReports(page)).length).toBeGreaterThan(0);
  const reports = await heightReports(page);
  expect(reports[0]).toEqual(expect.objectContaining({ height, rev: 1 }));
  expect(reports.map((report) => report.height)).toEqual(reports.map(() => height));
  expect(errors).toEqual([]);
});

test("a state that changes the toolbar's height is reported with its number", async ({ page }) => {
  const state = { ...JSON.parse(JSON.stringify(snapshot)), rev: 1 };
  await openWithSlowHost(page, state, "theme=dark&accent=violet&lang=en&frame=custom&platform=windows", 0);
  await expect.poll(() => heightReports(page)).toContainEqual(expect.objectContaining({ rev: 1 }));
  const before = await toolbarHeight(page);
  // The find bar opens with state 2; state 3 leaves the height alone.
  const find = { ...JSON.parse(JSON.stringify(state)), rev: 2, find: { open: true, text: "", matches: 0, active: 0, counted: false } };
  await page.evaluate((next) => window.__mock.emit("state", next), find);
  await expect(page.locator("#findbar")).toBeVisible();
  const taller = await toolbarHeight(page);
  expect(taller).toBeGreaterThan(before);
  await expect.poll(() => heightReports(page)).toContainEqual(expect.objectContaining({ height: taller, rev: 2 }));
  const sent = (await heightReports(page)).length;
  const same = { ...JSON.parse(JSON.stringify(find)), rev: 3 };
  same.tabs[0].title = "Another title";
  await page.evaluate((next) => window.__mock.emit("state", next), same);
  await expect(page.locator(".tab").first()).toContainText("Another title");
  // Nothing new to say: no report (a state goes out many times a second).
  await page.waitForTimeout(100);
  expect((await heightReports(page)).length).toBe(sent);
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

// ------------------------------------------------------------ crowding --

test("many tabs never cover the new-tab button or the window buttons, and the active one stays in view", async ({ page }) => {
  const errors = await open(page);
  for (const [width, count] of [[1280, 24], [1280, 48], [640, 16]]) {
    await page.setViewportSize({ width, height: 400 });
    const next = JSON.parse(JSON.stringify(snapshot));
    next.tabs = Array.from({ length: count }, (_, i) => ({
      id: 100 + i, title: `Tab with a long title ${i}`, url: `https://s${i}.example/`, loading: false,
      pinned: i < 2, audible: i % 5 === 0, muted: false, state: "live", context: "default",
    }));
    next.active = 100 + count - 3;
    await page.evaluate((state) => window.__mock.emit("state", state), next);
    await expect(page.locator(".tab")).toHaveCount(count);
    const layout = await page.evaluate(() => {
      const box = (node) => node.getBoundingClientRect();
      const strip = box(document.getElementById("tabs"));
      const parts = [];
      for (const tab of document.querySelectorAll(".tab")) {
        const t = box(tab);
        for (const part of tab.querySelectorAll(".tab-icon, .tab-audio, .tab-close")) {
          if (getComputedStyle(part).display === "none") continue;
          const p = box(part);
          if (p.left < t.left - 0.5 || p.right > t.right + 0.5) parts.push(part.className);
        }
      }
      return {
        strip: [strip.left, strip.right],
        plus: box(document.getElementById("new-tab")).left,
        controls: box(document.getElementById("window-controls")).left,
        active: [box(document.querySelector(".tab.active")).left, box(document.querySelector(".tab.active")).right],
        parts,
      };
    });
    // Nothing reaches the new-tab button; there is room to drag the window.
    expect(layout.strip[1]).toBeLessThanOrEqual(layout.plus);
    expect(layout.controls - layout.plus).toBeGreaterThanOrEqual(28 + 24);
    // The active tab is in view, and no tab's icon or buttons spill over.
    expect(layout.active[0]).toBeGreaterThanOrEqual(layout.strip[0] - 0.5);
    expect(layout.active[1]).toBeLessThanOrEqual(layout.strip[1] + 0.5);
    expect(layout.parts).toEqual([]);
  }
  expect(errors).toEqual([]);
});

/** A state with `count` tabs, the first two pinned. */
function manyTabs(count, active) {
  const next = JSON.parse(JSON.stringify(snapshot));
  next.tabs = Array.from({ length: count }, (_, i) => ({
    id: 100 + i, title: `Tab number ${i + 1}`, url: `https://s${i}.example/`, loading: false,
    pinned: i < 2, audible: false, muted: false, state: "live", context: "default",
  }));
  next.active = 100 + active;
  return next;
}

/** Which tabs are in view, and the state of the scroll buttons. */
function stripView(page) {
  return page.evaluate(() => {
    const tabs = document.getElementById("tabs");
    const box = tabs.getBoundingClientRect();
    const ids = Array.from(document.querySelectorAll(".tab"))
      .filter((tab) => {
        const r = tab.getBoundingClientRect();
        return r.right > box.left + 1 && r.left < box.right - 1;
      })
      .map((tab) => Number(tab.dataset.id));
    const button = (id) => {
      const node = document.getElementById(id);
      return node && node.getClientRects().length ? (node.disabled ? "disabled" : "on") : "none";
    };
    const active = document.querySelector(".tab.active").getBoundingClientRect();
    return {
      ids,
      scroll: tabs.scrollLeft,
      overflows: tabs.scrollWidth > tabs.clientWidth + 1,
      left: button("tabs-left"),
      right: button("tabs-right"),
      activeInView: active.left >= box.left - 0.5 && active.right <= box.right + 0.5,
      strip: [box.left, box.right],
      plus: document.getElementById("new-tab").getBoundingClientRect().left,
    };
  });
}

test("with more tabs than fit, the strip scrolls with buttons at its ends and the wheel, as in Edge", async ({ page }) => {
  const errors = await open(page);
  const commands = () => page.evaluate(() => window.__mock.calls.filter((c) => c.cmd === "command.run").map((c) => c.args.name));

  // A few tabs: no buttons, and the wheel does nothing (it switches no tab).
  const box = await page.locator("#tabs").boundingBox();
  await page.mouse.move(box.x + 40, box.y + box.height / 2);
  await page.mouse.wheel(0, 300);
  expect((await stripView(page)).left).toBe("none");
  expect((await stripView(page)).right).toBe("none");
  expect(await commands()).toEqual([]);

  for (const [width, count, active] of [[1366, 60, 50], [900, 40, 39]]) {
    await page.setViewportSize({ width, height: 400 });
    await page.evaluate((state) => window.__mock.emit("state", state), manyTabs(count, active));
    await expect(page.locator(".tab")).toHaveCount(count);
    let view = await stripView(page);
    const where = `${count} tabs at ${width} px`;
    // Both buttons are there; the active tab is in view; nothing reaches
    // the new-tab button.
    expect(view.overflows, where).toBe(true);
    expect([view.left === "none", view.right === "none"], where).toEqual([false, false]);
    expect(view.activeInView, where).toBe(true);
    expect(view.strip[1], where).toBeLessThanOrEqual(view.plus);

    // The wheel scrolls the strip back, and switches no tab.
    const strip = await page.locator("#tabs").boundingBox();
    await page.mouse.move(strip.x + strip.width / 2, strip.y + strip.height / 2);
    await page.mouse.wheel(0, -400);
    await expect.poll(async () => (await stripView(page)).scroll).toBeLessThan(view.scroll);
    expect(await commands(), where).toEqual([]);
    // A state that changes nothing about the tabs leaves the strip where
    // the user put it.
    const scrolled = (await stripView(page)).scroll;
    const same = manyTabs(count, active);
    same.tabs[active].title = "A new title";
    await page.evaluate((state) => window.__mock.emit("state", state), same);
    await expect(page.locator(".tab.active .tab-title")).toHaveText("A new title");
    expect((await stripView(page)).scroll).toBe(scrolled);

    // The left button pages to the start, where it is disabled.
    for (let i = 0; i < 40; i += 1) {
      const before = (await stripView(page)).scroll;
      if (before <= 0) break;
      await page.locator("#tabs-left").click({ force: true });
      await expect.poll(async () => (await stripView(page)).scroll).toBeLessThan(before);
    }
    await expect.poll(async () => [(await stripView(page)).left, (await stripView(page)).right]).toEqual(["disabled", "on"]);
    view = await stripView(page);
    expect(view.ids[0]).toBe(100);
    // The right one pages on (a page, or to the end), and a state that
    // arrives meanwhile does not stop it.
    await page.locator("#tabs-right").click();
    await page.evaluate((state) => window.__mock.emit("state", state), same);
    await expect.poll(async () => (await stripView(page)).scroll).toBeGreaterThan(400);

    // Another tab made active (Ctrl+Tab, a new tab) is brought into view.
    await page.evaluate((state) => window.__mock.emit("state", state), manyTabs(count, count - 2));
    await expect.poll(async () => (await stripView(page)).activeInView).toBe(true);
    await page.evaluate((state) => window.__mock.emit("state", state), manyTabs(count, 0));
    await expect.poll(async () => (await stripView(page)).activeInView).toBe(true);
    expect((await stripView(page)).scroll).toBe(0);
  }
  expect(errors).toEqual([]);
});

test("a toolbar that grows or shrinks leaves the tab strip where the user scrolled it; a narrower window still shows the active tab", async ({ page }) => {
  const errors = await open(page);
  await page.setViewportSize({ width: 1000, height: 500 });
  await page.evaluate((state) => window.__mock.emit("state", state), manyTabs(50, 45));
  await expect(page.locator(".tab")).toHaveCount(50);
  await expect.poll(async () => (await stripView(page)).activeInView).toBe(true);
  expect((await stripView(page)).scroll).toBeGreaterThan(0);
  const toStart = async () => {
    const strip = await page.locator("#tabs").boundingBox();
    await page.mouse.move(strip.x + strip.width / 2, strip.y + strip.height / 2);
    for (let turns = 0; turns < 20 && (await stripView(page)).scroll > 0; turns += 1) await page.mouse.wheel(0, -400);
    await expect.poll(async () => (await stripView(page)).scroll).toBe(0);
  };
  const height = () => page.evaluate(() => document.getElementById("chrome").getBoundingClientRect().height);
  await toStart();
  // The page in the active tab offers a translation meanwhile: the toolbar
  // grows by a bar, and the strip stays at the start.
  const before = await height();
  const barred = manyTabs(50, 45);
  barred.infobars = [{ id: 1, kind: "info", text: "Translate this page?", actions: [{ id: "translate", label: "Translate", primary: true }] }];
  await page.evaluate((state) => window.__mock.emit("state", state), barred);
  await expect(page.locator(".infobar")).toHaveCount(1);
  await expect.poll(height).toBeGreaterThan(before);
  await settle(page);
  expect((await stripView(page)).scroll).toBe(0);
  // The find bar opens, then the bars go: the toolbar changes height
  // twice more, and the strip stays.
  const finding = JSON.parse(JSON.stringify(barred));
  finding.find = { open: true, text: "", matches: 0, active: 0, counted: false };
  await page.evaluate((state) => window.__mock.emit("state", state), finding);
  await expect(page.locator("#findbar")).toBeVisible();
  await settle(page);
  expect((await stripView(page)).scroll).toBe(0);
  await page.evaluate((state) => window.__mock.emit("state", state), manyTabs(50, 45));
  await expect(page.locator(".infobar")).toHaveCount(0);
  await expect.poll(height).toBe(before);
  await settle(page);
  expect((await stripView(page)).scroll).toBe(0);
  // A narrower window brings the active tab into view.
  await page.setViewportSize({ width: 800, height: 500 });
  await expect.poll(async () => (await stripView(page)).activeInView).toBe(true);
  expect(errors).toEqual([]);
});

test("a tab is dragged into place in a strip that scrolls, also past its visible end", async ({ page }) => {
  const errors = await open(page);
  await page.setViewportSize({ width: 900, height: 400 });
  await page.evaluate((state) => window.__mock.emit("state", state), manyTabs(40, 20));
  await expect(page.locator(".tab")).toHaveCount(40);
  await expect.poll(async () => (await stripView(page)).activeInView).toBe(true);
  const tabBox = (id) => page.locator(`.tab[data-id="${id}"]`).boundingBox();
  const lastMove = () => page.evaluate(() => window.__mock.last("tabs.move"));

  // One place to the right, in the middle of a scrolled strip.
  const view = await stripView(page);
  expect(view.scroll).toBeGreaterThan(0);
  const from = await tabBox(view.ids[3]);
  const to = await tabBox(view.ids[4]);
  await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
  await page.mouse.down();
  await page.mouse.move(to.x + to.width * 0.75, to.y + to.height / 2, { steps: 8 });
  await page.mouse.up();
  await expect.poll(lastMove).toEqual({ id: view.ids[3], index: view.ids[3] - 100 + 1 });

  // Held at the left end of the strip, the strip scrolls on to its start,
  // and the tab goes first after the pinned ones.
  const grab = await tabBox(view.ids[5]);
  const strip = await page.locator("#tabs").boundingBox();
  await page.mouse.move(grab.x + grab.width / 2, grab.y + grab.height / 2);
  await page.mouse.down();
  await page.mouse.move(strip.x + 4, grab.y + grab.height / 2, { steps: 10 });
  await expect.poll(async () => (await stripView(page)).scroll, { timeout: 5000 }).toBe(0);
  await page.mouse.up();
  await expect.poll(lastMove).toEqual({ id: view.ids[5], index: 2 });

  // A tab cut by the strip's end, clicked: the host makes it active while
  // the button is still down, and it comes into view once released.
  const cut = await page.evaluate(() => {
    const box = document.getElementById("tabs").getBoundingClientRect();
    const tab = Array.from(document.querySelectorAll(".tab")).find((node) => {
      const r = node.getBoundingClientRect();
      return r.left < box.right - 4 && r.right > box.right + 4;
    });
    return tab ? Number(tab.dataset.id) : null;
  });
  expect(cut).not.toBeNull();
  const edge = await page.locator("#tabs").boundingBox();
  const cutBox = await tabBox(cut);
  await page.mouse.move((cutBox.x + edge.x + edge.width) / 2, cutBox.y + cutBox.height / 2);
  await page.mouse.down();
  await page.evaluate((state) => window.__mock.emit("state", state), manyTabs(40, cut - 100));
  await page.mouse.up();
  await expect.poll(async () => (await stripView(page)).activeInView).toBe(true);
  expect(errors).toEqual([]);
});

test("toolbar details: grey close buttons on bars, a ring for downloads, one-line toasts, a compact private badge", async ({ page }) => {
  const errors = await open(page, {}, "theme=dark&accent=violet&lang=ru&frame=custom&platform=windows");
  const next = JSON.parse(JSON.stringify(snapshot));
  next.infobars = [{ id: 1, kind: "danger", text_key: "infobar.proxy_down", params: { name: "Frankfurt 1" }, actions: [] }];
  next.downloads = { active: 1, progress: 0.25 };
  next.window.private = true;
  await page.evaluate((state) => window.__mock.emit("state", state), next);

  // Only the leading icon takes the colour of the bar.
  const colors = await page.locator(".infobar").evaluate((bar) => ({
    lead: getComputedStyle(bar.querySelector(":scope > .icon")).color,
    close: getComputedStyle(bar.querySelector(":scope > .icon-btn")).color,
  }));
  expect(colors.close).not.toBe(colors.lead);

  // Progress is a variable for the ring, not a painted button.
  const downloads = page.locator("#btn-downloads");
  await expect(downloads).toHaveClass(/busy/);
  expect(await downloads.evaluate((node) => [node.style.getPropertyValue("--dl"), node.style.background])).toEqual(["0.25", ""]);

  // A long toast stays on one line and ends in an ellipsis; a failed
  // download names its file.
  await page.evaluate(() => window.__mock.emit("toast", { kind: "danger", text_key: "toast.download_failed", params: { name: "VirtualBox-7.1.4-165100-Win.exe" } }));
  await expect(page.locator("#toast")).toHaveText("Не удалось скачать «VirtualBox-7.1.4-165100-Win.exe»");
  await page.evaluate(() => window.__mock.emit("toast", { kind: "ok", text_key: "toast.export_saved", params: { count: 3, file: "velocity-proxies-2026-11-29-with-a-very-long-name-that-does-not-fit-anywhere-at-all.json" } }));
  const toast = await page.locator("#toast > span").evaluate((node) => ({ height: node.getBoundingClientRect().height, wraps: node.scrollWidth > node.clientWidth }));
  expect(toast.height).toBeLessThan(24);
  expect(toast.wraps).toBe(true);

  // The private badge never wraps; in a narrow window it is its icon.
  const badge = page.locator("#private-badge");
  await expect(badge).toHaveAttribute("title", "Приватное окно");
  expect(await badge.evaluate((node) => node.getBoundingClientRect().height)).toBeLessThanOrEqual(34);
  await page.setViewportSize({ width: 800, height: 400 });
  await expect(badge.locator("span")).toBeHidden();
  expect(errors).toEqual([]);
});

// ------------------------------------------------------------- extensions --

const UBLOCK = "ddkjiahejlhfcafbddmgiahcphecmpfh";
const DARK_READER = "eimadpbcbfnmbkopoojfekhnkhdbieeh";
const OTHER_PIXEL = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/** The snapshot with these extensions, for a "state" event. */
function withExtensions(extensions) {
  const next = JSON.parse(JSON.stringify(snapshot));
  next.extensions = Object.assign({}, next.extensions, extensions);
  return next;
}

test("pinned extensions sit before the puzzle button, which opens the menu of them all", async ({ page }) => {
  const errors = await open(page);
  const last = (cmd) => page.evaluate((name) => window.__mock.last(name), cmd);
  const opened = () => page.evaluate(() => window.__mock.count("overlay.open"));
  const puzzle = page.locator("#btn-extensions");
  await expect(puzzle).toBeVisible();
  await expect(puzzle).toHaveAttribute("title", "Extensions");
  await expect(puzzle.locator("svg.icon")).toHaveCount(1);

  // Only the pinned one has a button of its own, with its picture and name.
  const pins = page.locator("#ext-pins .ext-pin");
  await expect(pins).toHaveCount(1);
  const pin = pins.first();
  await expect(pin).toHaveAttribute("data-extension", UBLOCK);
  await expect(pin).toHaveAttribute("title", "uBlock Origin Lite");
  await expect(pin).toHaveAttribute("aria-label", "uBlock Origin Lite");
  await expect(pin.locator("img.favicon")).toHaveAttribute("src", extensionIcon);
  await expect(pin).not.toHaveClass(/dim/);
  // As in Edge: the pins, the puzzle button, then the rest of the toolbar.
  const lefts = await page.evaluate(() =>
    ["#ext-pins", "#btn-extensions", "#proxy-chip"].map((selector) => document.querySelector(selector).getBoundingClientRect().left)
  );
  expect(lefts[0]).toBeLessThan(lefts[1]);
  expect(lefts[1]).toBeLessThan(lefts[2]);

  // A click opens the extension's own window under its button.
  await pin.click();
  const popup = await last("extensions.popup");
  expect(popup.id).toBe(UBLOCK);
  expect(popup.anchor.width).toBeGreaterThan(0);
  expect(popup.anchor.y).toBeGreaterThan(0);
  expect(await opened()).toBe(0);
  // When it cannot (no window, not running), its menu opens instead.
  await page.evaluate(() => (window.__mock.fixtures["extensions.popup"] = { __error: { code: "extension_unavailable", message: "x" } }));
  await pin.click();
  await expect.poll(opened).toBe(1);
  expect(await last("overlay.open")).toMatchObject({ kind: "extension_menu", align: "end", data: { id: UBLOCK } });
  // The right button opens its menu.
  await pin.click({ button: "right" });
  await expect.poll(opened).toBe(2);
  const menu = await last("overlay.open");
  expect(menu).toMatchObject({ kind: "extension_menu", align: "end", data: { id: UBLOCK } });
  expect(menu.anchor).toEqual(popup.anchor);

  // The puzzle button opens the menu of all of them.
  await puzzle.click();
  const all = await last("overlay.open");
  expect(all).toMatchObject({ kind: "extensions_menu", align: "end" });
  expect(all.anchor.width).toBeGreaterThan(0);
  expect(all.anchor.x).toBeGreaterThan(menu.anchor.x);
  // So does the host (a shortcut, the self-test), under the same button.
  await page.evaluate(() => window.__mock.emit("ui.popup", { kind: "extensions_menu" }));
  await expect.poll(opened).toBe(4);
  expect(await last("overlay.open")).toEqual(all);
  expect(errors).toEqual([]);
});

test("the toolbar's extensions follow the host: hidden where there are none, dimmed while they cannot run", async ({ page }) => {
  const errors = await open(page);
  const pins = page.locator("#ext-pins .ext-pin");
  const show = (extensions) => page.evaluate((state) => window.__mock.emit("state", state), withExtensions(extensions));
  await expect(pins).toHaveCount(1);
  await pins.first().evaluate((node) => (node.__kept = true));

  // Two pinned, in the host's order (by name). The button that was there is
  // kept, not drawn anew.
  const both = [
    { id: DARK_READER, name: "Dark Reader", pinned: true, popup: true, options: true, problem: false },
    { id: UBLOCK, name: "uBlock Origin Lite", pinned: true, popup: true, options: true, problem: false },
  ];
  await show({ items: both });
  await expect(pins).toHaveCount(2);
  await expect(pins.nth(0)).toHaveAttribute("data-extension", DARK_READER);
  expect(await pins.nth(1).evaluate((node) => node.__kept === true)).toBe(true);
  // No picture known: its first letter.
  await expect(pins.nth(0).locator(".favicon.letter")).toHaveText("D");
  await expect(pins.nth(1).locator("img.favicon")).toHaveAttribute("src", extensionIcon);

  // The pictures come separately, the whole map at a time.
  await page.evaluate((icon) => window.__mock.emit("extension_icons", { icons: { eimadpbcbfnmbkopoojfekhnkhdbieeh: icon } }), OTHER_PIXEL);
  await expect(pins.nth(0).locator("img.favicon")).toHaveAttribute("src", OTHER_PIXEL);
  await expect(pins.nth(1).locator(".favicon.letter")).toHaveText("u");
  // Nothing but a data: image is ever shown (a remote one would be loaded).
  await page.evaluate(() => window.__mock.emit("extension_icons", { icons: { eimadpbcbfnmbkopoojfekhnkhdbieeh: "https://tracker.example/icon.png" } }));
  await expect(pins.locator("img")).toHaveCount(0);
  await expect(pins.nth(0).locator(".favicon.letter")).toHaveText("D");

  // Not running (a restart, a mandatory proxy waiting for one): dimmed, and
  // still a button.
  await show({ items: both, running: false });
  await expect(pins.nth(0)).toHaveClass(/dim/);
  await expect(pins.nth(1)).toHaveClass(/dim/);
  await pins.nth(1).click();
  expect((await page.evaluate(() => window.__mock.last("extensions.popup"))).id).toBe(UBLOCK);
  await show({ items: both, held: true });
  await expect(pins.nth(0)).toHaveClass(/dim/);
  // One that did not start is dimmed alone.
  await show({ items: [both[0], { ...both[1], problem: true }] });
  await expect(pins.nth(0)).not.toHaveClass(/dim/);
  await expect(pins.nth(1)).toHaveClass(/dim/);

  // Unpinned elsewhere: its button goes, the puzzle button stays.
  await show({ items: [{ ...both[0], pinned: false }, both[1]] });
  await expect(pins).toHaveCount(1);
  await expect(pins.first()).toHaveAttribute("data-extension", UBLOCK);

  // None installed, or a private window: no puzzle button and no pins.
  await show({ shown: false, items: both });
  await expect(page.locator("#btn-extensions")).toBeHidden();
  await expect(page.locator("#ext-pins")).toBeHidden();
  await expect(pins).toHaveCount(0);
  // Asked for the menu all the same, it opens under the main menu's button.
  await page.evaluate(() => window.__mock.emit("ui.popup", { kind: "extensions_menu" }));
  const asked = await page.evaluate(() => window.__mock.last("overlay.open"));
  const menuButton = await page.locator("#btn-menu").boundingBox();
  expect(asked.kind).toBe("extensions_menu");
  expect(asked.anchor.x).toBeCloseTo(menuButton.x, 0);

  // A name is text, never markup.
  const hostile = '<img src=x onerror="window.__pwned = 1">';
  await show({ shown: true, items: [{ ...both[1], name: hostile }] });
  await expect(pins.first()).toHaveAttribute("title", hostile);
  expect(await page.evaluate(() => window.__pwned)).toBeUndefined();
  expect(await page.locator("img[src='x']").count()).toBe(0);
  expect(errors).toEqual([]);
});

test("the toolbar shows no extensions before the host says there are some, nor in a private window", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page);
  // The host has not answered yet.
  await page.addInitScript(() => {
    const post = window.ipc.postMessage;
    window.ipc.postMessage = (text) => {
      const message = JSON.parse(text);
      if (message.cmd === "chrome.ready") {
        window.__mock.token = message.t;
        window.__mock.calls.push({ cmd: message.cmd, args: message.args });
        return;
      }
      post(text);
    };
  });
  await page.goto("/chrome.html?theme=dark&accent=violet&lang=ru&frame=custom&platform=windows&private=1");
  await expect.poll(() => page.evaluate(() => window.__mock.count("chrome.ready"))).toBe(1);
  await expect(page.locator("#btn-extensions")).toBeHidden();
  await expect(page.locator("#ext-pins")).toBeHidden();

  // A private window: the host has none to show there.
  const state = withExtensions({ shown: false });
  state.window.private = true;
  await page.evaluate((next) => window.__mock.emit("state", next), state);
  await expect(page.locator("#private-badge")).toBeVisible();
  await expect(page.locator(".tab")).toHaveCount(snapshot.tabs.length);
  await expect(page.locator("#btn-extensions")).toBeHidden();
  await expect(page.locator("#ext-pins")).toBeHidden();
  await expect(page.locator(".ext-pin")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("pinned extensions never squeeze the address bar below 280 px: the last ones give way", async ({ page }) => {
  const errors = await open(page);
  const many = Array.from({ length: 8 }, (_, index) => ({
    id: String.fromCharCode(97 + index).repeat(32),
    name: `Extension ${index + 1}`,
    pinned: true,
    popup: true,
    options: false,
    problem: false,
  }));
  await page.evaluate((state) => window.__mock.emit("state", state), withExtensions({ items: many }));
  await expect(page.locator(".ext-pin")).toHaveCount(8);
  const layout = () =>
    page.evaluate(() => ({
      omnibox: document.getElementById("omnibox").getBoundingClientRect().width,
      shown: Array.from(document.querySelectorAll(".ext-pin")).map((pin) => !pin.hidden),
    }));
  const visible = async () => (await layout()).shown.filter(Boolean).length;
  // The shown ones come first; only the last ones are hidden.
  const inOrder = (shown) => shown.indexOf(false) === -1 || shown.slice(shown.indexOf(false)).every((on) => !on);

  // A wide window has room for all of them.
  let now = await layout();
  expect(now.shown.every(Boolean)).toBe(true);
  expect(now.omnibox).toBeGreaterThanOrEqual(280);

  // Narrower: some give way, and the address bar keeps its 280 px.
  await page.setViewportSize({ width: 900, height: 400 });
  await expect.poll(visible).toBeLessThan(8);
  now = await layout();
  expect(now.shown.filter(Boolean).length).toBeGreaterThan(0);
  expect(inOrder(now.shown)).toBe(true);
  expect(now.omnibox).toBeGreaterThanOrEqual(280);
  const at900 = now.shown.filter(Boolean).length;
  // One more pin would have taken the address bar below its minimum.
  const tight = await page.evaluate((count) => {
    const pins = document.querySelectorAll(".ext-pin");
    pins[count].hidden = false;
    const width = document.getElementById("omnibox").getBoundingClientRect().width;
    pins[count].hidden = true;
    return width;
  }, at900);
  expect(tight).toBeLessThan(280);

  await page.setViewportSize({ width: 760, height: 400 });
  await expect.poll(visible).toBeLessThan(at900);
  now = await layout();
  expect(inOrder(now.shown)).toBe(true);
  expect(now.omnibox).toBeGreaterThanOrEqual(280);

  // So narrow that none fits: all of them give way, the puzzle button stays.
  await page.setViewportSize({ width: 600, height: 400 });
  await expect.poll(visible).toBe(0);
  await expect(page.locator("#btn-extensions")).toBeVisible();

  // Wider again: they come back. Each keeps its size meanwhile.
  await page.setViewportSize({ width: 1280, height: 400 });
  await expect.poll(visible).toBe(8);
  expect(await page.locator(".ext-pin").first().evaluate((node) => [getComputedStyle(node).flexShrink, node.getBoundingClientRect().width])).toEqual(["0", 32]);

  // A route chip that grows (to its widest here) takes its room from the
  // pins, not from the address bar.
  await page.setViewportSize({ width: 900, height: 400 });
  await expect.poll(visible).toBe(at900);
  const wide = withExtensions({ items: many });
  wide.proxy = Object.assign({}, wide.proxy, { label: "A proxy with a very long name indeed, in Frankfurt" });
  await page.evaluate((state) => window.__mock.emit("state", state), wide);
  await expect.poll(visible).toBeLessThan(at900);
  expect((await layout()).omnibox).toBeGreaterThanOrEqual(280);
  expect(errors).toEqual([]);
});

// ----------------------------------------------------------- narrow window --

// Lets the toolbar react to a new window size: its resize observer runs
// before the next frame is drawn.
function settle(page) {
  return page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
}

// What the toolbar shows and what gave way, measured in the page.
function toolbarFit(page) {
  return page.evaluate(() => {
    const box = (selector) => document.querySelector(selector).getBoundingClientRect();
    const gone = (selector) => document.querySelector(selector).getClientRects().length === 0;
    const toolbar = document.getElementById("toolbar");
    const pins = Array.from(document.querySelectorAll(".ext-pin"));
    return {
      width: innerWidth,
      overflow: toolbar.scrollWidth - toolbar.clientWidth,
      menu: [box("#btn-menu").left, box("#btn-menu").right],
      profile: [box("#btn-profile").left, box("#btn-profile").right],
      nav: ["#btn-back", "#btn-forward", "#btn-reload"].every((selector) => !gone(selector) && box(selector).right <= innerWidth),
      omnibox: box("#omnibox").width,
      // The room the address itself has, inside the address bar.
      url: box("#url").width,
      // The words of a warning in the address bar ("Not secure"), on a page
      // that has them; its picture; its tooltip.
      siteWords: document.querySelector("#site-info span") ? !gone("#site-info span") : null,
      siteIcon: !gone("#site-info .icon"),
      siteTitle: document.getElementById("site-info").title,
      // In the order they give way.
      given: {
        pins: pins.every((pin) => pin.getClientRects().length === 0),
        chip: gone("#proxy-chip .label") && gone("#proxy-chip .cc"),
        home: gone("#btn-home"),
        puzzle: gone("#btn-extensions"),
        downloads: gone("#btn-downloads"),
        shield: gone("#btn-shield"),
      },
      chipShown: !gone("#proxy-chip .icon"),
      chipTitle: document.getElementById("proxy-chip").title,
    };
  });
}

test("in a narrow window the menu, the profile and a usable address bar stay; the rest gives way in order", async ({ page }) => {
  const errors = await open(page, {}, "theme=dark&accent=violet&lang=ru&frame=custom&platform=windows");
  const many = Array.from({ length: 3 }, (_, index) => ({
    id: String.fromCharCode(97 + index).repeat(32), name: `Extension ${index + 1}`, pinned: true, popup: true, options: false, problem: false,
  }));
  for (const home of [true, false]) {
    const state = withExtensions({ items: many });
    state.settings.show_home_button = home;
    state.proxy = { ...state.proxy, label: "Нидерланды — Амстердам 2", country: "NL" };
    await page.setViewportSize({ width: 1366, height: 400 });
    await page.evaluate((next) => window.__mock.emit("state", next), state);
    await settle(page);
    let fit = await toolbarFit(page);
    expect(Object.values(fit.given).filter(Boolean)).toEqual(home ? [] : [true]);

    for (const width of [683, 600, 520, 480]) {
      await page.setViewportSize({ width, height: 400 });
      await settle(page);
      fit = await toolbarFit(page);
      const where = `${width} px, home button ${home ? "on" : "off"}`;
      expect(fit.overflow, where).toBeLessThanOrEqual(0);
      // The main menu and the profile are whole and inside the window,
      // back, forward and reload too, and the address bar keeps room for a
      // site's name.
      expect(fit.menu[0], where).toBeGreaterThanOrEqual(0);
      expect(fit.menu[1], where).toBeLessThanOrEqual(width);
      expect(fit.profile[1], where).toBeLessThanOrEqual(fit.menu[0]);
      expect(fit.nav, where).toBe(true);
      expect(fit.url, where).toBeGreaterThanOrEqual(120);
      // Things give way in order: nothing goes while one before it is there.
      const order = home ? ["pins", "chip", "home", "puzzle", "downloads", "shield"] : ["pins", "chip", "puzzle", "downloads", "shield"];
      const given = order.map((name) => fit.given[name]);
      expect(given.indexOf(false) === -1 || given.slice(given.indexOf(false)).every((on) => !on), `${where}: ${JSON.stringify(fit.given)}`).toBe(true);
      // The route chip keeps its picture, and names the route in its tooltip.
      expect(fit.chipShown, where).toBe(true);
      if (fit.given.chip) expect(fit.chipTitle, where).toContain("Нидерланды — Амстердам 2");
    }
    // At the least width, the route chip is its picture and at least the
    // home button and the puzzle button have given way.
    expect(fit.given.chip).toBe(true);
    expect(fit.given.puzzle).toBe(true);
    if (home) expect(fit.given.home).toBe(true);

    // What gave way is still there: a popup the host asks for opens under
    // the main menu's button, and the chip still opens its own.
    const menuButton = await page.locator("#btn-menu").boundingBox();
    for (const kind of ["downloads", "extensions_menu"].filter((kind) => (kind === "downloads" ? fit.given.downloads : fit.given.puzzle))) {
      await page.evaluate((name) => window.__mock.emit("ui.popup", { kind: name }), kind);
      const opened = await page.evaluate(() => window.__mock.last("overlay.open"));
      expect(opened.kind).toBe(kind);
      expect(opened.anchor.x).toBeCloseTo(menuButton.x, 0);
    }
    await page.locator("#proxy-chip").click();
    expect((await page.evaluate(() => window.__mock.last("overlay.open"))).kind).toBe("proxy");

    // Wider again: everything comes back.
    await page.setViewportSize({ width: 1366, height: 400 });
    await expect.poll(async () => Object.values((await toolbarFit(page)).given).filter(Boolean).length).toBe(home ? 0 : 1);
  }
  expect(errors).toEqual([]);
});

test("in a narrow window the address keeps room for the site's name, also next to a warning and a zoom level", async ({ page }) => {
  // Where the host is what tells a real site from a lookalike: a page
  // without encryption, or with a certificate that was not accepted.
  const short = "news.example.org/world/2026/11/30/story";
  for (const lang of ["ru", "en"]) {
    const errors = await open(page, {}, `theme=dark&accent=violet&lang=${lang}&frame=custom&platform=windows`);
    const dictionary = await page.evaluate(async (code) => (await import(`/i18n/${code}.js`)).default, lang);
    for (const [security, zoom] of [["insecure", 1], ["insecure", 1.25], ["certificate_error", 1], ["certificate_error", 1.25], ["secure", 1.25]]) {
      const state = JSON.parse(JSON.stringify(snapshot));
      state.settings.show_home_button = true;
      state.nav.display = { full: `https://${short}`, short, host_start: 0, host_end: 16, security };
      state.nav.zoom = zoom;
      state.proxy = { ...state.proxy, label: "Нидерланды — Амстердам 2", country: "NL" };
      const words = { insecure: "security.not_secure", certificate_error: "security.cert_error" }[security];
      const tooltip = dictionary[{ insecure: "security.insecure", certificate_error: "security.cert_error_long", secure: "security.secure" }[security]];
      await page.setViewportSize({ width: 1366, height: 400 });
      await page.evaluate((next) => window.__mock.emit("state", next), state);
      await settle(page);
      // A wide window: the warning has its words.
      let fit = await toolbarFit(page);
      if (words) {
        await expect(page.locator("#site-info span")).toHaveText(dictionary[words]);
        expect(fit.siteWords).toBe(true);
      }
      for (const width of [683, 600, 520, 480]) {
        await page.setViewportSize({ width, height: 400 });
        await settle(page);
        fit = await toolbarFit(page);
        const where = `${lang}, ${security}, zoom ${zoom * 100}%, ${width} px`;
        expect(fit.overflow, where).toBeLessThanOrEqual(0);
        expect(fit.menu[1], where).toBeLessThanOrEqual(width);
        expect(fit.profile[1], where).toBeLessThanOrEqual(fit.menu[0]);
        expect(fit.nav, where).toBe(true);
        // The address has its room, whatever sits next to it.
        expect(fit.url, where).toBeGreaterThanOrEqual(120);
        // The warning keeps its picture, and its tooltip says what it is.
        expect(fit.siteIcon, where).toBe(true);
        expect(fit.siteTitle, where).toBe(tooltip);
        // Things give way in order: the pins, the route chip's words, the
        // warning's words, then the buttons.
        const order = ["pins", "chip", ...(words ? ["words"] : []), "home", "puzzle", "downloads", "shield"];
        const given = order.map((name) => (name === "words" ? !fit.siteWords : fit.given[name]));
        expect(given.indexOf(false) === -1 || given.slice(given.indexOf(false)).every((on) => !on), `${where}: ${JSON.stringify(order)} ${JSON.stringify(given)}`).toBe(true);
      }
      // Wider again: the words are back.
      await page.setViewportSize({ width: 1366, height: 400 });
      await settle(page);
      if (words) expect((await toolbarFit(page)).siteWords).toBe(true);
    }
    expect(errors).toEqual([]);
  }
});

test("what gives way in a narrow window stays in the main menu", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page);
  await page.goto("/overlay.html?theme=dark&lang=ru");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() =>
    window.__mock.emit("overlay.show", { kind: "main_menu", data: { zoom: 1, show_bookmarks_bar: true, devtools: true, web_page: true }, generation: 2, max_width: 900, max_height: 700, anchor_width: 0 })
  );
  for (const label of ["Загрузки", "Расширения", "Конфиденциальность", "Менеджер прокси", "Профили"]) {
    await expect(page.locator(".menu-item", { hasText: label })).toHaveCount(1);
  }
  expect(errors).toEqual([]);
});

// ----------------------------------------------------------------- toasts --

const LONG_URL = "https://www.rust-lang.org/learn/get-started/installation/windows/visual-studio-build-tools?lang=ru&from=search#msvc-prerequisites";
const DOWNLOAD_TOAST = { kind: "info", text_key: "toast.download_started", params: { name: "VirtualBox-7.1.4-165100-Win.exe" } };
const ZOOM_TOAST = { kind: "info", text_key: "toast.zoom", params: { percent: 110 } };

/** Where the toast is, against the address's own text and the toolbar. */
function toastPlace(page) {
  return page.evaluate(() => {
    const toast = document.getElementById("toast");
    const range = document.createRange();
    range.selectNodeContents(document.getElementById("url"));
    const url = document.getElementById("url").getBoundingClientRect();
    const text = range.getBoundingClientRect();
    const box = toast.getBoundingClientRect();
    const crosses = (other) => !(box.right <= other.left || box.left >= other.right || box.bottom <= other.top || box.top >= other.bottom);
    // The text as far as it is shown (the address bar cuts a long one).
    const shownText = { left: text.left, top: text.top, bottom: text.bottom, right: Math.min(text.right, url.right) };
    const buttons = Array.from(document.querySelectorAll("#toolbar button")).filter((node) => node.getClientRects().length > 0);
    return {
      visible: !toast.classList.contains("hidden") && toast.getClientRects().length > 0,
      pointerEvents: getComputedStyle(toast).pointerEvents,
      overAddress: crosses(shownText),
      overHost: crosses(document.querySelector("#url .host").getBoundingClientRect()),
      overButtons: buttons.filter((node) => crosses(node.getBoundingClientRect())).map((node) => node.id || node.className),
      overTabs: Array.from(document.querySelectorAll("#tabs .tab")).filter((node) => crosses(node.getBoundingClientRect())).length,
      // The strip's own buttons: a new tab, and the window's.
      overStripButtons: Array.from(document.querySelectorAll("#new-tab, #window-controls button"))
        .filter((node) => node.getClientRects().length > 0 && crosses(node.getBoundingClientRect()))
        .map((node) => node.id),
      inWindow: box.left >= 0 && box.right <= innerWidth && box.top >= 0,
    };
  });
}

test("a toast never takes a click meant for the toolbar, and goes at the first click or key", async ({ page }) => {
  const state = JSON.parse(JSON.stringify(snapshot));
  state.nav.display = { full: LONG_URL, short: LONG_URL.slice(8), host_start: 0, host_end: 17, security: "secure" };
  const errors = await open(page, { "chrome.ready": state }, "theme=dark&accent=violet&lang=ru&frame=custom&platform=windows");
  const toast = page.locator("#toast");
  const opened = () => page.evaluate(() => window.__mock.count("overlay.open"));

  // Each way ends the notice at once, long before its own time is up.
  const atOnce = { timeout: 500 };

  // A click in the middle of the address bar opens the address bar, though
  // a notice was just shown, and the notice goes.
  await page.evaluate((t) => window.__mock.emit("toast", t), DOWNLOAD_TOAST);
  await expect(toast).toBeVisible();
  expect((await toastPlace(page)).pointerEvents).toBe("none");
  const omnibox = await page.locator("#omnibox").boundingBox();
  await page.mouse.click(omnibox.x + omnibox.width / 2, omnibox.y + omnibox.height / 2);
  await expect.poll(opened).toBe(1);
  expect((await page.evaluate(() => window.__mock.last("overlay.open"))).kind).toBe("omnibox");
  await expect(toast).toBeHidden(atOnce);

  // A button under a notice still works; any button press ends the notice.
  await page.evaluate((t) => window.__mock.emit("toast", t), DOWNLOAD_TOAST);
  await expect(toast).toBeVisible();
  await page.mouse.down({ button: "right" });
  await page.mouse.up({ button: "right" });
  await expect(toast).toBeHidden(atOnce);

  // So does a key pressed in the toolbar, the address bar taking focus,
  // and the address bar opened by the host (Ctrl+L on the page).
  await page.evaluate((t) => window.__mock.emit("toast", t), ZOOM_TOAST);
  await expect(toast).toBeVisible();
  await page.keyboard.press("Shift");
  await expect(toast).toBeHidden(atOnce);
  await page.evaluate(() => document.activeElement && document.activeElement.blur());
  await page.evaluate((t) => window.__mock.emit("toast", t), ZOOM_TOAST);
  await expect(toast).toBeVisible();
  await page.evaluate(() => document.getElementById("omnibox").focus());
  await expect(toast).toBeHidden(atOnce);
  await page.evaluate((t) => window.__mock.emit("toast", t), ZOOM_TOAST);
  await expect(toast).toBeVisible();
  await page.evaluate(() => window.__mock.emit("ui.popup", { kind: "omnibox" }));
  await expect(toast).toBeHidden(atOnce);
  expect(errors).toEqual([]);
});

test("a toast sits where it covers neither the address nor the toolbar's buttons", async ({ page }) => {
  for (const [width, height] of [[1366, 768], [900, 700], [480, 500]]) {
    await page.setViewportSize({ width, height });
    for (const [url, bar, notice] of [
      [null, true, ZOOM_TOAST],
      [null, true, DOWNLOAD_TOAST],
      [LONG_URL, true, DOWNLOAD_TOAST],
      [LONG_URL, false, DOWNLOAD_TOAST],
      [LONG_URL, false, ZOOM_TOAST],
    ]) {
      const state = JSON.parse(JSON.stringify(snapshot));
      if (url) state.nav.display = { full: url, short: url.slice(8), host_start: 0, host_end: 17, security: "secure" };
      state.settings.show_bookmarks_bar = bar;
      const errors = await open(page, { "chrome.ready": state }, "theme=dark&accent=violet&lang=ru&frame=custom&platform=windows");
      await page.evaluate((t) => window.__mock.emit("toast", t), notice);
      const where = `${width} px, ${url ? "a long address" : "a short address"}, ${bar ? "with" : "without"} the bookmarks bar, ${notice.text_key}`;
      const place = await toastPlace(page);
      expect(place.visible, where).toBe(true);
      expect(place.inWindow, where).toBe(true);
      expect(place.overAddress, where).toBe(false);
      expect(place.overHost, where).toBe(false);
      expect(place.overButtons, where).toEqual([]);
      // Over the tabs, it ends before the new-tab button.
      expect(place.overStripButtons, where).toEqual([]);
      // Only with no free stretch anywhere (a narrow window, a long
      // address and no bookmarks bar) does it sit over tabs.
      if (width > 480 && !(width === 900 && url && !bar)) expect(place.overTabs, where).toBe(0);
      expect(errors).toEqual([]);
    }
  }
});

test("a zoom notice lasts two seconds", async ({ page }) => {
  const errors = await open(page);
  // The page's time stands still but for the steps below.
  await page.clock.install();
  await page.clock.pauseAt(new Date(Date.now() + 1000));
  await page.evaluate((t) => window.__mock.emit("toast", t), ZOOM_TOAST);
  await expect(page.locator("#toast")).toHaveText("Zoom: 110%");
  await page.clock.runFor(1800);
  await expect(page.locator("#toast")).toBeVisible();
  // Gone at two seconds, after a short fade.
  await page.clock.runFor(400);
  await expect(page.locator("#toast")).toBeHidden({ timeout: 500 });
  expect(errors).toEqual([]);
});

// ---------------------------------------------------------- address bar --

test("a host in Unicode letters is emphasized up to its end, never into the path", async ({ page }) => {
  const errors = await open(page, {}, "theme=dark&accent=violet&lang=ru&frame=custom&platform=windows");
  const show = async (display) => {
    const next = JSON.parse(JSON.stringify(snapshot));
    next.nav.display = display;
    await page.evaluate((state) => window.__mock.emit("state", state), next);
  };
  const full = "https://xn--e1afmkfd.xn--p1ai/catalog";
  // What the host sends: the range in UTF-16 units, as the script counts.
  await show({ full, short: "пример.рф/catalog", host_start: 0, host_end: 9, security: "secure" });
  await expect(page.locator("#url")).toHaveText("пример.рф/catalog");
  await expect(page.locator("#url .host")).toHaveText("пример.рф");
  // A range that runs past the host (UTF-8 bytes, as an older host sent)
  // still stops where the path begins.
  await show({ full, short: "пример.рф/catalog", host_start: 0, host_end: 17, security: "secure" });
  await expect(page.locator("#url")).toHaveText("пример.рф/catalog");
  await expect(page.locator("#url .host")).toHaveText("пример.рф");
  // The same for a port and a query, and for the browser's own pages.
  await show({ full: "https://xn--e1afmkfd.xn--p1ai:8443/?q=1", short: "пример.рф:8443/?q=1", host_start: 0, host_end: 99, security: "secure" });
  await expect(page.locator("#url .host")).toHaveText("пример.рф:8443");
  await show({ full: "velocity://settings/privacy", short: "velocity://settings/privacy", host_start: 0, host_end: 19, security: "internal" });
  await expect(page.locator("#url .host")).toHaveText("velocity://settings");
  expect(errors).toEqual([]);
});

// ------------------------------------------------------------- route chip --

test("the route chip draws routes of its own; shields stay with the protection button", async ({ page }) => {
  const errors = await open(page);
  const glyphs = (selector) => page.locator(`${selector} svg path`).evaluateAll((paths) => paths.map((path) => path.getAttribute("d")));
  const show = async (proxy) => {
    const next = JSON.parse(JSON.stringify(snapshot));
    next.proxy = Object.assign({ label: "Frankfurt 1", label_kind: "proxy", pool_size: 0, mode: "fixed", proxied: true, status: "ok", kill_switch: false, paused: false, country: "DE", via: null }, proxy);
    for (const protection of [true, false]) {
      next.privacy = { protection };
      await page.evaluate((state) => window.__mock.emit("state", state), next);
      await expect(page.locator("#btn-shield svg")).toHaveCount(1);
      shields.push(...(await glyphs("#btn-shield")));
    }
    return glyphs("#proxy-chip");
  };
  const shields = [];
  const locked = await show({ kill_switch: true });
  const open_ = await show({});
  const blocked = await show({ status: "blocked", label_kind: "blocked", kill_switch: true });
  const down = await show({ status: "down", kill_switch: true });
  const backup = await show({ status: "failover", label: "Backup 2", kill_switch: true });
  for (const chip of [locked, open_, blocked, down, backup]) {
    expect(chip.length).toBeGreaterThan(0);
    expect(chip.filter((d) => shields.includes(d))).toEqual([]);
  }
  // No direct connections, a proxy that may fall back, a route that does
  // not work: three different pictures. A backup that took over is still
  // a locked route.
  expect(locked).not.toEqual(open_);
  expect(blocked).not.toEqual(locked);
  expect(blocked).not.toEqual(open_);
  expect(down).toEqual(blocked);
  expect(backup).toEqual(locked);
  expect(errors).toEqual([]);
});

// ----------------------------------------------------------------- shield --

test("the count of blocked requests sits above the shield's corner and never covers the shield", async ({ page }) => {
  const errors = await open(page);
  for (const [blocked, protection, text] of [[3, true, "3"], [42, true, "42"], [150, true, "99+"], [150, false, "99+"]]) {
    const next = JSON.parse(JSON.stringify(snapshot));
    next.nav.blocked = blocked;
    next.privacy = { protection };
    await page.evaluate((state) => window.__mock.emit("state", state), next);
    await expect(page.locator("#btn-shield .count")).toHaveText(text);
    const geometry = await page.evaluate(() => {
      const button = document.getElementById("btn-shield");
      const svg = button.querySelector("svg");
      const matrix = svg.getScreenCTM();
      // The shield's outline as drawn: its box, widened by half the stroke.
      const outline = svg.querySelector("path").getBBox();
      const half = (parseFloat(getComputedStyle(svg).strokeWidth) / 2) * matrix.a;
      const topLeft = new DOMPoint(outline.x, outline.y).matrixTransform(matrix);
      const bottomRight = new DOMPoint(outline.x + outline.width, outline.y + outline.height).matrixTransform(matrix);
      const count = button.querySelector(".count");
      const ring = parseFloat(getComputedStyle(count).boxShadow.split(" ").pop());
      const badge = count.getBoundingClientRect();
      return {
        glyph: { left: topLeft.x - half, top: topLeft.y - half, right: bottomRight.x + half, bottom: bottomRight.y + half },
        badge: { left: badge.left - ring, top: badge.top - ring, right: badge.right + ring, bottom: badge.bottom + ring },
        button: button.getBoundingClientRect().toJSON(),
      };
    });
    // Above the shield, with its ring, and in the button's upper right part.
    expect(geometry.badge.bottom).toBeLessThanOrEqual(geometry.glyph.top + 0.01);
    expect((geometry.badge.left + geometry.badge.right) / 2).toBeGreaterThan((geometry.glyph.left + geometry.glyph.right) / 2);
    expect(geometry.badge.right).toBeLessThanOrEqual(geometry.button.right + 1.6);
  }
  expect(errors).toEqual([]);
});

// --------------------------------------------------------------- initials --

// Names that begin with an emoji, a flag, a family of emoji joined into one
// picture, or a letter with an accent added to it.
const EMOJI_NAMES = [
  ["📚 Документация", "📚"],
  ["👩‍💻 Работа", "👩‍💻"],
  ["🇷🇺 Новости", "🇷🇺"],
  ["école", "é"],
];

test("a letter tile and the profile button show the first character whole, an emoji too", async ({ page }) => {
  const state = JSON.parse(JSON.stringify(snapshot));
  state.bookmarks_bar = EMOJI_NAMES.map(([title], index) => ({ id: 40 + index, title, url: `https://e${index}.example/`, is_folder: false }));
  state.tabs[1].title = "🔥 Скидки недели";
  state.profile = { name: "😀 Дом", color: "#10b981" };
  const errors = await open(page, { "chrome.ready": state });
  const tiles = page.locator("#bookmarks-bar .favicon.letter");
  await expect(tiles).toHaveCount(EMOJI_NAMES.length);
  expect(await tiles.allTextContents()).toEqual(EMOJI_NAMES.map(([, first]) => first));
  await expect(page.locator(".tab.active .favicon.letter")).toHaveText("🔥");
  await expect(page.locator("#btn-profile")).toHaveText("😀");
  // A name that starts with spaces is not drawn as a blank.
  state.profile = { name: "  Мария", color: "#10b981" };
  await page.evaluate((next) => window.__mock.emit("state", next), state);
  await expect(page.locator("#btn-profile")).toHaveText("М");
  expect(errors).toEqual([]);
});

test("the profile popup and the profiles page show the first character whole", async ({ page }) => {
  const profiles = {
    profiles: [
      { id: "default", name: "😀 Дом", color: "#7c5cff", running: true },
      { id: "work-1a2b", name: "👩‍💻 Работа", color: "#3b82f6", running: false },
    ],
    current: "default",
    colors: ["#7c5cff", "#3b82f6"],
  };
  const errors = collectErrors(page);
  await installMockHost(page, { "profiles.list": profiles });
  await page.goto("/overlay.html?theme=dark&lang=ru");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() =>
    window.__mock.emit("overlay.show", { kind: "profile", data: {}, generation: 3, max_width: 600, max_height: 600, anchor_width: 0 })
  );
  await expect(page.locator(".proxy-option .avatar")).toHaveCount(2);
  expect(await page.locator(".proxy-option .avatar").allTextContents()).toEqual(["😀", "👩‍💻"]);

  await page.goto("/pages/profiles.html?theme=dark&lang=ru");
  await expect(page.locator(".profile-card .avatar")).toHaveCount(2);
  expect(await page.locator(".profile-card .avatar").allTextContents()).toEqual(["😀", "👩‍💻"]);
  expect(errors).toEqual([]);
});

// ---------------------------------------------------------------- profile --

// The host keeps the first profile's name empty until the user names it.
const UNNAMED = {
  profiles: [
    { id: "default", name: "", color: "#7c5cff", running: false },
    { id: "work-1a2b", name: "Work", color: "#3b82f6", running: true },
  ],
  current: "work-1a2b",
  colors: ["#7c5cff", "#3b82f6"],
};

test("a profile never named is called by the interface's default name; a typed name is shown as typed", async ({ page }) => {
  for (const [lang, name, letter, title] of [
    ["ru", "Профиль 1", "П", "Профиль: Профиль 1"],
    ["en", "Profile 1", "P", "Profile: Profile 1"],
  ]) {
    const state = JSON.parse(JSON.stringify(snapshot));
    state.profile = { name: "", color: "#7c5cff" };
    const errors = await open(page, { "chrome.ready": state }, `theme=dark&accent=violet&lang=${lang}&frame=custom&platform=windows`);
    await expect(page.locator("#btn-profile")).toHaveText(letter);
    await expect(page.locator("#btn-profile")).toHaveAttribute("title", title);
    // "Personal" is now a name like any other: the user's.
    state.profile = { name: "Personal", color: "#7c5cff" };
    await page.evaluate((next) => window.__mock.emit("state", next), state);
    await expect(page.locator("#btn-profile")).toHaveText("P");
    await expect(page.locator("#btn-profile")).toHaveAttribute("title", lang === "ru" ? "Профиль: Personal" : "Profile: Personal");

    // The profile popup.
    await installMockHost(page, { "profiles.list": { ...UNNAMED, current: "default" } });
    await page.goto(`/overlay.html?theme=dark&lang=${lang}`);
    await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
    await page.evaluate(() =>
      window.__mock.emit("overlay.show", { kind: "profile", data: {}, generation: 3, max_width: 600, max_height: 600, anchor_width: 0 })
    );
    const row = page.locator(".proxy-option.active");
    await expect(row.locator(".name")).toHaveText(name);
    await expect(row.locator(".avatar")).toHaveText(letter);

    // The About section of the settings.
    await installMockHost(page, {
      "page.init": { ...defaults["page.init"], section: "about" },
      "app.info": { ...defaults["app.info"], profile: { id: "default", name: "" } },
    });
    await page.goto(`/pages/settings.html?theme=dark&lang=${lang}`);
    const label = page.locator(".label", { hasText: lang === "ru" ? /^Профиль$/ : /^Profile$/ });
    await expect(page.locator(".row.detail").filter({ has: label }).locator(".fact-value")).toHaveText(name);
    expect(errors).toEqual([]);
  }
});

test("the profiles page names an unnamed profile, renames it only when changed, and deletes it by its shown name", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page, { "profiles.list": UNNAMED, "profiles.delete": null, "profiles.update": null, "profiles.set_color": null, "profiles.rename": null });
  await page.goto("/pages/profiles.html?theme=dark&lang=ru");
  const card = page.locator(".profile-card").first();
  await expect(card.locator(".name")).toHaveText("Профиль 1");
  await expect(card.locator(".avatar")).toHaveText("П");

  // Its default name is offered; saved as it is, nothing is renamed and
  // the profile keeps following the interface's language.
  await card.getByTitle("Изменить").click();
  const dialog = page.locator(".dialog");
  await expect(dialog.locator("input")).toHaveValue("Профиль 1");
  await dialog.locator(".swatch").nth(1).click();
  await dialog.getByRole("button", { name: "Сохранить" }).click();
  await expect(dialog).toHaveCount(0);
  expect(await page.evaluate(() => window.__mock.count("profiles.rename"))).toBe(0);
  expect(await page.evaluate(() => window.__mock.last("profiles.update"))).toEqual({ id: "default", color: "#3b82f6" });

  // Deleting it asks for the name shown; the host is sent the one it keeps.
  await card.getByTitle("Удалить").click();
  await expect(dialog).toContainText("Удалить «Профиль 1»?");
  await dialog.locator("input").fill("Personal");
  await dialog.getByRole("button", { name: "Удалить профиль" }).click();
  expect(await page.evaluate(() => window.__mock.count("profiles.delete"))).toBe(0);
  await dialog.locator("input").fill("Профиль 1");
  await dialog.getByRole("button", { name: "Удалить профиль" }).click();
  await expect.poll(() => page.evaluate(() => window.__mock.last("profiles.delete"))).toEqual({ id: "default", confirm_name: "" });
  expect(errors).toEqual([]);
});

test("the shield keeps its glyph while the state comes again, so a click with a state between press and release still opens it", async ({ page }) => {
  const errors = await open(page);
  const shield = page.locator("#btn-shield");
  await expect(shield.locator(".count")).toHaveText("3");
  await page.evaluate(() => (window.__glyph = document.querySelector("#btn-shield svg")));
  const box = await shield.boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.down();
  // A page loads and blocks one more request between press and release.
  const next = JSON.parse(JSON.stringify(snapshot));
  next.nav.blocked = 4;
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  await expect(shield.locator(".count")).toHaveText("4");
  expect(await page.evaluate(() => window.__glyph.isConnected && window.__glyph === document.querySelector("#btn-shield svg"))).toBe(true);
  await page.mouse.up();
  await expect.poll(() => page.evaluate(() => (window.__mock.last("overlay.open") || {}).kind)).toBe("shield");
  // Nothing blocked: no count; protection off: the plain shield.
  next.nav.blocked = 0;
  next.privacy.protection = false;
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  await expect(shield.locator(".count")).toHaveCount(0);
  await expect(shield).toHaveAttribute("data-icon", "shield");
  expect(errors).toEqual([]);
});

test.describe("tab animations", () => {
  test.use({ reducedMotion: "no-preference" });

  test("a dropped tab glides from where it was let go into its new place, and tabs moved otherwise glide too", async ({ page }) => {
    const errors = await open(page);
    const second = page.locator('.tab[data-id="2"]');
    const fourth = page.locator('.tab[data-id="4"]');
    const from = await second.boundingBox();
    const to = await fourth.boundingBox();
    await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
    await page.mouse.down();
    // Let go off the middle of its new place: it has a way to go.
    await page.mouse.move(to.x + to.width * 0.25, to.y + to.height / 2, { steps: 8 });
    await page.mouse.up();
    // Until the host's new order comes, it stays where it was let go.
    expect(await second.getAttribute("style")).toMatch(/translateX/);
    const next = JSON.parse(JSON.stringify(snapshot));
    const [moved] = next.tabs.splice(1, 1);
    next.tabs.splice(3, 0, moved);
    const expectGlide = async state => {
      const started = await second.evaluate(async (node, update) => {
        window.__mock.emit("state", update);
        await new Promise(resolve => requestAnimationFrame(resolve));
        return node.classList.contains("settling") &&
          node.getAnimations().some(animation => animation.transitionProperty === "transform");
      }, state);
      expect(started).toBe(true);
      await expect(second).not.toHaveClass(/settling/);
    };
    await expectGlide(next);
    expect(await second.getAttribute("style") || "").not.toMatch(/translate/);
    // A move told by the host alone (a menu, the keyboard): it glides too.
    await expectGlide(snapshot);
    expect(errors).toEqual([]);
  });

  test("a tab opened later opens out; the tabs of the start and a strip with the animation off do not", async ({ page }) => {
    const errors = await open(page);
    expect(await page.locator(".tab[data-opening]").count()).toBe(0);
    const next = JSON.parse(JSON.stringify(snapshot));
    next.tabs.push({ ...next.tabs[0], id: 99, title: "Opened later", url: "https://example.com/" });
    await page.evaluate((state) => window.__mock.emit("state", state), next);
    const opened = page.locator('.tab[data-id="99"]');
    await expect(opened).toHaveAttribute("data-opening", "");
    // Once open, it is a tab like the others.
    await expect(opened).not.toHaveAttribute("data-opening", /.*/);

    await page.evaluate(() => window.__mock.emit("ui.config", { tab_animations: false }));
    next.tabs.push({ ...next.tabs[0], id: 100, title: "Quietly", url: "https://example.org/" });
    await page.evaluate((state) => window.__mock.emit("state", state), next);
    await expect(page.locator('.tab[data-id="100"]')).toHaveCount(1);
    expect(await page.locator('.tab[data-id="100"]').getAttribute("data-opening")).toBeNull();
    expect(errors).toEqual([]);
  });

  test("a tab that opens out into a full strip makes the tabs scroll, and is brought into view", async ({ page }) => {
    const errors = await open(page);
    // Just as many tabs as fit at their narrowest: nothing scrolls yet.
    // (Counted without the animation, so that each tab has its width.)
    await page.evaluate(() => window.__mock.emit("ui.config", { tab_animations: false }));
    let count = 2;
    for (;;) {
      await page.evaluate((state) => window.__mock.emit("state", state), manyTabs(count + 1, 0));
      if ((await stripView(page)).overflows) break;
      count += 1;
    }
    await page.evaluate((state) => window.__mock.emit("state", state), manyTabs(count, 0));
    expect((await stripView(page)).overflows).toBe(false);
    // One more, opened in front: it opens out from nothing.
    await page.evaluate(() => window.__mock.emit("ui.config", { tab_animations: true }));
    await page.evaluate((state) => window.__mock.emit("state", state), manyTabs(count + 1, count));
    await expect(page.locator(".tab[data-opening]")).toHaveCount(1);
    await expect(page.locator(".tab[data-opening]")).toHaveCount(0);
    const view = await stripView(page);
    expect(view.overflows).toBe(true);
    expect(view.left).not.toBe("none");
    expect(view.activeInView).toBe(true);
    expect(errors).toEqual([]);
  });
});


test("a rest of the pointer on a tab shows its card, the next tab's at once, and leaving takes only the card away", async ({ page }) => {
  const errors = await open(page);
  const cards = () =>
    page.evaluate(() => window.__mock.calls.filter((c) => c.cmd === "overlay.open" && c.args.kind === "tab_card").map((c) => c.args.data.id));
  const closes = () => page.evaluate(() => window.__mock.calls.filter((c) => c.cmd === "overlay.close").map((c) => c.args));
  const tabs = page.locator(".tab");
  await expect(tabs.nth(1)).not.toHaveAttribute("title", /./);
  await expect(tabs.nth(1)).toHaveAttribute("aria-label", "Rust Programming Language");

  await tabs.nth(1).hover();
  expect(await cards()).toEqual([]);
  await expect.poll(cards).toEqual([2]);
  await tabs.nth(2).hover();
  await expect.poll(cards).toEqual([2, 3]);

  await page.mouse.move(640, 200);
  await expect.poll(closes).toEqual([{ kind: "tab_card", reason: "the pointer left the tab" }]);

  // A press on a tab takes the card away before anything else.
  await tabs.nth(3).hover();
  await expect.poll(cards).toEqual([2, 3, 4]);
  await tabs.nth(3).click();
  await expect.poll(async () => (await closes()).length).toBe(2);

  // The card of a tab closed under it (from the keyboard, say) goes with it.
  await tabs.nth(2).hover();
  await expect.poll(cards).toEqual([2, 3, 4, 3]);
  const next = JSON.parse(JSON.stringify(snapshot));
  next.tabs = next.tabs.filter((tab) => tab.id !== 3);
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  await expect.poll(async () => (await closes()).length).toBe(3);
  expect(errors).toEqual([]);
});

test("reduced motion removes a closed tab without animating its neighbours", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  const errors = await open(page);
  const next = { ...snapshot, tabs: snapshot.tabs.filter((tab) => tab.id !== 3) };
  const count = await page.evaluate(async (state) => {
    window.__mock.emit("state", state);
    await new Promise((resolve) => requestAnimationFrame(resolve));
    return document.querySelectorAll(".tab.leaving, .tab.settling, .tab[data-opening]").length;
  }, next);
  expect(count).toBe(0);
  await expect(page.locator(".tab")).toHaveCount(3);
  expect(errors).toEqual([]);
});

test("a closed tab folds away where it was, and the tabs after it keep their order", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  const errors = await open(page);
  const next = JSON.parse(JSON.stringify(snapshot));
  next.tabs = next.tabs.filter((tab) => tab.id !== 3);
  // Looked at in the same turn the state comes in: the fold is short.
  const rightAfter = await page.evaluate(async (state) => {
    window.__mock.emit("state", state);
    await new Promise((resolve) => requestAnimationFrame(resolve));
    const node = document.querySelector('.tab[data-id="3"]');
    return { leaving: node && node.classList.contains("leaving"), hidden: node && node.getAttribute("aria-hidden"), tabs: document.querySelectorAll('[role="tab"]').length };
  }, next);
  expect(rightAfter).toEqual({ leaving: true, hidden: "true", tabs: 3 });
  const leaving = page.locator('.tab.leaving[data-id="3"]');
  await expect(leaving).toHaveCount(0);
  await expect(page.locator(".tab")).toHaveCount(3);
  expect(await page.locator(".tab").evaluateAll((tabs) => tabs.map((tab) => tab.dataset.id))).toEqual(["1", "2", "4"]);

  // With the animations off it goes at once.
  await page.evaluate(() => (document.documentElement.dataset.animations = "off"));
  next.tabs = next.tabs.filter((tab) => tab.id !== 4);
  await page.evaluate((state) => window.__mock.emit("state", state), next);
  expect(await page.locator(".tab").count()).toBe(2);
  expect(errors).toEqual([]);
});

test("an extension's badge set for a tab is shown while its page is in front, the badge for every page elsewhere", async ({ page }) => {
  const errors = await open(page);
  const both = [{ id: UBLOCK, name: "uBlock Origin Lite", pinned: true, popup: true, options: true, problem: false }];
  const state = withExtensions({ items: both });
  await page.evaluate((next) => window.__mock.emit("state", next), state);
  const pin = page.locator(`#ext-pins .ext-pin[data-extension="${UBLOCK}"]`);
  const front = state.tabs.find((tab) => tab.id === state.active);
  const behind = state.tabs.find((tab) => tab.id !== state.active);
  await page.evaluate(
    ({ id, here, there }) =>
      window.__mock.emit("extension_actions", { context: "default", actions: {
        [id]: { badge: "", color: null, title: null, pages: { [here]: { badge: "12", color: "#d00000", title: null }, [there]: { badge: "3", color: null, title: null } } },
      }}),
    { id: UBLOCK, here: front.url, there: behind.url },
  );
  await expect(pin.locator(".ext-badge")).toHaveText("12");
  // The very same URL in another network context has its own badge.
  front.context = "proxy:7";
  await page.evaluate((next) => window.__mock.emit("state", next), state);
  await expect(pin.locator(".ext-badge")).toHaveCount(0);
  await page.evaluate((id) => window.__mock.emit("extension_actions", {
    context: "proxy:7", actions: { [id]: { badge: "7" } },
  }), UBLOCK);
  await expect(pin.locator(".ext-badge")).toHaveText("7");
  front.context = "default";
  await page.evaluate((next) => window.__mock.emit("state", next), state);
  await expect(pin.locator(".ext-badge")).toHaveText("12");
  // The other tab in front: its own count.
  await page.evaluate(
    ({ next, id }) => {
      next.active = id;
      window.__mock.emit("state", next);
    },
    { next: state, id: behind.id },
  );
  await expect(pin.locator(".ext-badge")).toHaveText("3");
  // A page with nothing of its own: the badge for every page (none).
  await page.evaluate(
    ({ next, id, url }) => {
      next.active = id;
      next.tabs.find((tab) => tab.id === id).url = url;
      window.__mock.emit("state", next);
    },
    { next: state, id: behind.id, url: "https://elsewhere.example/" },
  );
  await expect(pin.locator(".ext-badge")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("new tab motion keeps the button still and follows reduced motion", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  const errors = await open(page);
  const button = page.locator("#new-tab");
  const glyph = button.locator(".icon");
  const before = await button.boundingBox();
  await button.hover();
  await expect(glyph).not.toHaveCSS("transform", "none");
  await expect(button).toHaveCSS("transform", "none");
  expect(await button.boundingBox()).toEqual(before);
  await page.emulateMedia({ reducedMotion: "reduce" });
  await expect(glyph).toHaveCSS("transform", "none");
  expect(errors).toEqual([]);
});

test("toolbar follows popup changes from the host, including dismissal", async ({ page }) => {
  const errors = await open(page);
  const show = (overlay) => page.evaluate((next) => window.__mock.emit("state", next), { ...snapshot, overlay });
  const menu = page.locator("#btn-menu");
  const box = page.locator("#omnibox");
  await show("main_menu");
  await expect(menu).toHaveAttribute("aria-expanded", "true");
  await show("omnibox");
  await expect(menu).toHaveAttribute("aria-expanded", "false");
  await expect(box).toHaveAttribute("aria-expanded", "true");
  await show(null);
  await expect(box).toHaveAttribute("aria-expanded", "false");
  await show("tab_card");
  await expect(page.locator('[aria-expanded="true"]')).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("rapid closes start at painted tab bounds and glide the new-tab button", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  const errors = await open(page);
  const delta = await page.evaluate((state) => {
    // The host updates synchronously. Measure before the animation clock advances.
    const tab = id => document.querySelector(`.tab[data-id="${id}"]`);
    const plus = document.querySelector("#new-tab");
    const x = node => node.getBoundingClientRect().left;
    const old = [x(tab(2)), x(tab(3)), x(plus)];
    state.tabs = state.tabs.filter(t => t.id !== 2);
    state.active = 3;
    window.__mock.emit("state", state);
    const first = [x(tab(2)), x(tab(3)), x(plus)];
    for (const node of [tab(3), tab(4), plus]) {
      const motion = node.getAnimations().find(a => a.effect.getKeyframes().some(k => k.transform));
      motion.pause();
      motion.currentTime = 90;
    }
    const mid = [x(tab(3)), x(tab(4)), x(plus)];
    state.tabs = state.tabs.filter(t => t.id !== 3);
    state.active = 4;
    window.__mock.emit("state", state);
    const second = [x(tab(3)), x(tab(4)), x(plus)];
    return { old, first, mid, second };
  }, structuredClone(snapshot));
  for (let i = 0; i < 3; i++) {
    expect(Math.abs(delta.first[i] - delta.old[i])).toBeLessThan(1);
    expect(Math.abs(delta.second[i] - delta.mid[i])).toBeLessThan(1);
  }
  expect(delta.mid[0]).toBeGreaterThan(delta.old[0]);
  expect(delta.mid[0]).toBeLessThan(delta.old[1]);
  await expect(page.locator(".leaving, .close-glide")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("crowded tabs grow smoothly after a close and stay aligned on state refresh", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  const errors = await open(page);
  const widths = await page.evaluate(async state => {
    const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
    window.__mock.emit("ui.config", { tab_animations: false });
    window.__mock.emit("state", state);
    await frame();
    window.__mock.emit("ui.config", { tab_animations: true });
    const tab = document.querySelector('.tab[data-id="102"]');
    const width = () => tab.getBoundingClientRect().width;
    const before = width();
    state.tabs.splice(5, 1);
    window.__mock.emit("state", state);
    await frame();
    const animation = tab.getAnimations().find(a => a.effect.getKeyframes().some(k => k.transform));
    animation.pause();
    // A busy runner may have advanced the timeline before this frame.
    // Sample the actual start, just as we sample the midpoint below.
    animation.currentTime = 0;
    const start = width();
    animation.currentTime = animation.effect.getTiming().duration / 2;
    const mid = width();
    state.tabs[2].title = "Updated";
    window.__mock.emit("state", state);
    await frame();
    const refreshed = width();
    animation.finish();
    return { before, start, mid, refreshed, final: width() };
  }, manyTabs(12, 2));
  expect(Math.abs(widths.start - widths.before)).toBeLessThan(0.5);
  expect(widths.mid).toBeGreaterThan(widths.before);
  expect(widths.mid).toBeLessThan(widths.final);
  expect(widths.refreshed).toBeCloseTo(widths.mid, 1);
  await expect(page.locator(".close-glide, .leaving")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("toolbar updates leave unchanged tabs alone and refresh fallback letters", async ({ page }) => {
  const errors = await open(page);
  const changes = await page.evaluate((model) => {
    const observer = new MutationObserver(() => {});
    observer.observe(document.querySelector("#tabs"), { attributes: true, childList: true, subtree: true });
    model.nav.blocked++;
    window.__mock.emit("state", model);
    const count = observer.takeRecords().length;
    observer.disconnect();
    model.tabs[0].title = "Example";
    model.active = 1;
    window.__mock.emit("state", model);
    return count;
  }, snapshot);
  expect.soft(changes).toBe(0);
  const first = page.locator(".tab").first();
  await expect(first).toHaveAttribute("aria-selected", "true");
  await expect(first).toHaveAttribute("tabindex", "0");
  await expect(first.locator(".letter")).toHaveText("E");
  expect(errors).toEqual([]);
});

test("the toolbar applies incremental tab updates, selection and order without replacing live nodes", async ({ page }) => {
  const errors = await open(page, { "chrome.ready": { ...snapshot, rev: 1 } });
  const first = await page.locator(".tab").first().elementHandle();
  const { tabs, ...base } = snapshot;
  const push = (change) => page.evaluate(s => window.__mock.emit("state", s), { ...base, ...change });
  await push({ rev: 2, tab_changes: [{ ...tabs[0], title: "New title" }] });
  await expect(page.locator(".tab").first()).toHaveAttribute("aria-label", "New title");
  await push({ rev: 3, active: 1, tab_changes: [] });
  await expect(page.locator(".tab").first()).toHaveAttribute("aria-selected", "true");
  await push({ rev: 4, active: 1, tab_changes: [{ ...tabs[1], id: 8, title: "Added" }], tab_order: [8, 1, 3, 4] });
  await expect(page.locator(".tab")).toHaveCount(4);
  await expect(page.locator(".tab").first()).toHaveAttribute("aria-label", "Added");
  expect(await first.evaluate(el => el === document.querySelectorAll(".tab")[1])).toBe(true);
  await push({ rev: 5, active: 1, tab_changes: [], tab_order: [4, 3, 1] });
  await expect(page.locator(".tab")).toHaveCount(3);
  await expect(page.locator(".tab").last()).toHaveAttribute("aria-label", "New title");
  expect(await page.evaluate(() => window.__mock.count("chrome.ready"))).toBe(1);
  expect(errors).toEqual([]);
});

test("compact toolbar flags preserve titles and identity across reorder and resume", async ({ page }) => {
  const errors = await open(page, { "chrome.ready": { ...snapshot, rev: 1 } });
  const { tabs, ...base } = snapshot;
  const flags = { loading: true, audible: true, muted: false, state: "live", pinned: false };
  const push = (change) => page.evaluate(s => window.__mock.emit("state", s), { ...base, ...change });
  await push({ rev: 2, tab_changes: [{ id: 1, at: 0, flags }], tab_order: [2, 1, 3, 4] });
  const second = page.locator(".tab").nth(1);
  await expect(second).toHaveAttribute("aria-label", tabs[0].title);
  await expect(second.locator(".spinner")).toHaveCount(1);
  await expect(second.locator(".tab-audio")).toBeVisible();
  await push({ rev: 3, tab_changes: [{ id: 1, at: 1, flags: { ...flags, loading: false, state: "sleeping" } }] });
  await expect(second).toHaveClass(/sleeping/);
  await expect(second.locator(".spinner")).toHaveCount(0);
  await expect(second).toHaveAttribute("aria-label", tabs[0].title);
  expect(await page.evaluate(() => window.__mock.count("chrome.ready"))).toBe(1);
  await push({ rev: 4, tab_changes: [{ id: 1, at: 0, flags }] });
  expect(await page.evaluate(() => window.__mock.count("chrome.ready"))).toBe(2);
  expect(errors).toEqual([]);
});

test("metadata-only deltas do not read 128 tab bounds, but pin changes still do", async ({ page }) => {
  const errors = collectErrors(page);
  await page.emulateMedia({ reducedMotion: "reduce" });
  const tabs = Array.from({ length: 128 }, (_, i) => ({
    ...snapshot.tabs[0],
    id: i + 1,
    title: "Tab " + (i + 1),
    pinned: false,
  }));
  const { tabs: _old, ...base } = snapshot;
  await installMockHost(page, { "chrome.ready": { ...base, tabs, active: 1, rev: 1 } });
  await page.goto("/chrome.html");
  await expect(page.locator(".tab")).toHaveCount(tabs.length);
  await expect.poll(() => page.evaluate(() => window.__mock.count("tabs.bounds"))).toBeGreaterThan(0);

  const readings = await page.evaluate(async ({ base, tab }) => {
    const nextFrame = () => new Promise(resolve => requestAnimationFrame(resolve));
    await nextFrame();
    await nextFrame();
    const readRect = Element.prototype.getBoundingClientRect;
    let reads = 0;
    Element.prototype.getBoundingClientRect = function () {
      if (this.matches("#tabs > .tab")) reads++;
      return readRect.call(this);
    };
    try {
      const notify = (rev, change) => window.__mock.emit("state", {
        ...base, active: 1, rev, tab_changes: [{ ...tab, ...change }],
      });
      notify(2, { title: "Заголовок изменён", loading: true });
      await nextFrame();
      await nextFrame();
      const metadata = reads;
      const label = document.querySelector(".tab").getAttribute("aria-label");
      const spinner = !!document.querySelector(".tab:first-child .spinner");
      const first = document.querySelector(".tab");
      first.querySelector(".tab-icon").dispatchEvent(new TransitionEvent("transitionend", {
        bubbles: true, propertyName: "transform",
      }));
      first.dispatchEvent(new AnimationEvent("animationend", {
        bubbles: true, animationName: "tab-accent-in", pseudoElement: "::after",
      }));
      await nextFrame();
      await nextFrame();
      const cosmetic = reads - metadata;
      notify(3, { title: "Заголовок изменён", loading: true, pinned: true });
      await nextFrame();
      await nextFrame();
      return { metadata, cosmetic, label, spinner, pin: reads - metadata - cosmetic };
    } finally {
      Element.prototype.getBoundingClientRect = readRect;
    }
  }, { base, tab: tabs[0] });
  expect(readings.metadata).toBe(0);
  expect(readings.cosmetic).toBe(0);
  expect(readings.label).toBe("Заголовок изменён");
  expect(readings.spinner).toBe(true);
  expect(readings.pin).toBeGreaterThanOrEqual(tabs.length);
  const first = page.locator(".tab").first();
  await expect(first).toHaveAttribute("aria-label", "Заголовок изменён");
  await expect(first).toHaveClass(/pinned/);
  await expect(first.locator(".spinner")).toBeVisible();
  expect(errors).toEqual([]);
});

test("a missing tab revision requests one fresh toolbar snapshot and ignores late replies", async ({ page }) => {
  const errors = await open(page, { "chrome.ready": { ...snapshot, rev: 1 } });
  await page.evaluate(model => {
    const recovered = { ...model, rev: 5, tabs: [{ ...model.tabs[1], title: "Recovered" }] };
    window.__mock.fixtures["chrome.ready"] = { __delay: 100, __data: recovered };
    const { tabs, ...base } = model;
    for (const rev of [3, 4]) window.__mock.emit("state", { ...base, rev, tab_changes: [] });
  }, snapshot);
  await expect(page.locator(".tab")).toHaveCount(1);
  await page.evaluate(model => window.__mock.emit("state", { ...model, rev: 2 }), snapshot);
  await expect(page.locator(".tab")).toHaveAttribute("aria-label", "Recovered");
  expect(await page.evaluate(() => window.__mock.count("chrome.ready"))).toBe(2);
  expect(errors).toEqual([]);
});

test("the toolbar applies a newer tab edit arriving before the initial snapshot reply", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page, { "chrome.ready": { __delay: 200, __data: { ...snapshot, rev: 1 } } });
  await page.addInitScript(model => {
    const post = window.ipc.postMessage;
    window.ipc.postMessage = text => {
      post(text);
      if (JSON.parse(text).cmd !== "chrome.ready") return;
      const { tabs, ...rest } = model;
      window.__mock.emit("state", { ...rest, rev: 2, tab_changes: [{ ...tabs[0], title: "During start" }] });
    };
  }, snapshot);
  await page.goto("/chrome.html?theme=dark&lang=en&frame=custom&platform=windows");
  await expect(page.locator(".tab").first()).toHaveAttribute("aria-label", "During start");
  expect(await page.evaluate(() => window.__mock.count("chrome.ready"))).toBe(1);
  expect(errors).toEqual([]);
});

test("a full snapshot reads no accessibility attributes of unchanged tab buttons", async ({ page }) => {
  const errors = await open(page, { "chrome.ready": { ...snapshot, rev: 1 } });
  const reads = await page.evaluate((model) => {
    const original = Element.prototype.getAttribute;
    let reads = 0;
    Element.prototype.getAttribute = function (name) {
      if (name === "aria-label" && this.classList.contains("tab") && this.dataset.id !== "1") reads++;
      return original.call(this, name);
    };
    try {
      model.tabs[0].title = "Renamed";
      window.__mock.emit("state", { ...model, rev: 2 });
      return reads;
    } finally {
      Element.prototype.getAttribute = original;
    }
  }, snapshot);
  await expect(page.locator(".tab").first()).toHaveAttribute("aria-label", "Renamed");
  expect(reads).toBe(0);
  expect(errors).toEqual([]);
});

test("route chip distinguishes a server change from a cookie store change", async ({ page }) => {
  const errors = await open(page);
  const chip = page.locator("#proxy-chip");
  const push = (id, context = "default", active = 2) => page.evaluate(({ model, id, context, active }) => {
    model.active = active;
    model.tabs.find(tab => tab.id === active).context = context;
    model.proxy = { ...model.proxy, status: "ok", proxied: true, mode: "fixed", label: "Same label",
      route_id: id, tab_proxy: context !== "default" };
    window.__mock.emit("state", model);
  }, { model: snapshot, id, context, active });
  await push(7);
  await expect(chip).not.toHaveAttribute("title", /Server changed/);
  await push(8);
  await expect(chip).toHaveAttribute("title", /Server changed/);
  await push(8, "proxy:8");
  await expect(chip).toHaveAttribute("title", /Cookie store changed/);
  await push(7, "default", 1);
  await expect(chip).not.toHaveAttribute("title", /changed/);
  expect(errors).toEqual([]);
});

test("the bounded toolbar snapshot keeps unseen bookmarks accessible", async ({ page }) => {
  const errors = await open(page);
  const state = structuredClone(snapshot);
  state.bookmarks_bar = [{ id: 11, title: "First", url: "https://first.example/", host: "first.example", is_folder: false }];
  state.bookmarks_rev = 812;
  state.bookmarks_more = true;
  await page.evaluate((value) => window.__mock.emit("state", value), state);
  const more = page.locator("#bookmarks-bar .bm-more");
  await expect(more).toBeVisible();
  await more.click();
  expect(await page.evaluate(() => window.__mock.last("overlay.open"))).toMatchObject({
    kind: "bookmark_folder", data: { id: 1, skip: 1 }
  });
  expect(errors).toEqual([]);
});

test("Rust toolbar pin snapshots survive incremental updates and react to engine holds", async ({ page }) => {
  const { extensions, tabs, ...base } = snapshot;
  const pins = extensions.items.filter(item => item.pinned);
  const projection = { shown: true, running: true, held: false, pins };
  const errors = await open(page, { "chrome.ready": { ...base, tabs, rev: 1, extensions: projection } });
  const button = page.locator("#ext-pins .ext-pin");
  await expect(button).toHaveAttribute("title", "uBlock Origin Lite");
  const original = await button.elementHandle();
  const push = change => page.evaluate(s => window.__mock.emit("state", s), { ...base, tab_changes: [], ...change });
  await push({ rev: 2, tab_changes: [{ ...tabs[0], title: "updated" }] });
  await expect(button).toBeVisible();
  expect(await original.evaluate(node => node.isConnected)).toBe(true);
  await push({ rev: 3, extensions: { ...projection, held: true } });
  await expect(button).toHaveClass(/dim/);
  await push({ rev: 4, extensions: { ...projection, pins: [] } });
  await expect(button).toHaveCount(0);
  await expect(page.locator("#btn-extensions")).toBeVisible();
  expect(errors).toEqual([]);
});

test("rapid extension clicks produce one pending action and recover with the menu on failure", async ({ page }) => {
  const errors = await open(page);
  const pin = page.locator("#ext-pins .ext-pin").first();
  await page.evaluate(() => {
    const post = window.ipc.postMessage.bind(window.ipc);
    window.actionRequests = [];
    window.ipc.postMessage = text => {
      const msg = JSON.parse(text);
      if (msg.cmd !== "extensions.popup") return post(text);
      window.actionRequests.push(msg);
      window.rejectAction = () => window["__vb_" + msg.t]({
        id: msg.id, ok: false, error: { code: "extension_unavailable", message: "no bridge" },
      });
    };
  });
  await pin.evaluate(node => { node.click(); node.click(); });
  expect(await page.evaluate(() => window.actionRequests.length)).toBe(1);
  await page.evaluate(() => window.rejectAction());
  await expect.poll(() => page.evaluate(() => window.__mock.last("overlay.open")?.kind)).toBe("extension_menu");
  await pin.evaluate(node => node.click());
  expect(await page.evaluate(() => window.actionRequests.length)).toBe(2);
  await page.evaluate(next => {
    window.__mock.emit("state", next);
    window.rejectAction();
  }, { ...snapshot, active: 1 });
  expect(await page.evaluate(() => window.__mock.count("overlay.open"))).toBe(1);
  expect(errors).toEqual([]);
});

test("find hides obsolete counts and ignores IME confirmation keys", async ({ page }) => {
  await open(page);
  const old = { ...snapshot, find: { open: true, text: "rust", matches: 4, active: 3, counted: true } };
  await page.evaluate(state => window.__mock.emit("state", state), old);
  const input = page.locator("#find-input");
  await expect(page.locator("#find-count")).toHaveText("3/4");
  await input.fill("new");
  await page.evaluate(state => window.__mock.emit("state", state), old);
  await input.dispatchEvent("keydown", { key: "Enter", isComposing: true });
  await input.dispatchEvent("keydown", { key: "Escape", isComposing: true });
  expect(await page.evaluate(() => window.__mock.count("find.next") + window.__mock.count("find.stop"))).toBe(0);
  expect(await page.locator("#find-count").textContent()).toBe("");
});

test("find.focus with non-empty text immediately shows the clear button", async ({ page }) => {
  const errors = await open(page);
  await page.evaluate(state => window.__mock.emit("state", state), {
    ...snapshot,
    find: { open: true, text: "", matches: 0, active: 0, counted: false },
  });
  const input = page.locator("#find-input");
  const clear = page.locator(".find-clear");
  await expect(clear).toHaveClass(/hidden/);
  await page.evaluate(() => window.__mock.emit("find.focus", { text: "hello", recent: ["hello"] }));
  await expect(input).toHaveValue("hello");
  await expect(clear).not.toHaveClass(/hidden/);
  expect(errors).toEqual([]);
});

test("capture remains distinct from playback mute on pinned and background tabs", async ({ page }) => {
  const errors = await open(page);
  const state = structuredClone(snapshot);
  const pinned = state.tabs.find(tab => tab.pinned);
  const node = page.locator(".tab.pinned");
  for (const [capture, label] of [[1, "Capturing audio"], [3, "Capturing audio and video"], [2, "Capturing video"], [0, ""]]) {
    Object.assign(pinned, { capture, muted: true });
    await page.evaluate(s => window.__mock.emit("state", s), state);
    if (capture) {
      await expect(node.locator(".tab-capture")).toBeVisible();
      await expect(node).toHaveAccessibleName(new RegExp("^" + label + " · "));
    } else {
      await expect(node.locator(".tab-capture")).toBeHidden();
      await expect(node).not.toHaveAccessibleName(/^Capturing/);
    }
    await expect(node.locator(".tab-audio")).toHaveAttribute("aria-label", "Unmute tab");
  }
  expect(errors).toEqual([]);
});

test("the sound cue runs once and respects both motion settings", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  const errors = await open(page, {}, "theme=dark&lang=en&accent=arctic&frame=custom&platform=windows");
  const sound = page.locator(".tab.active .tab-audio");
  await expect(sound).toHaveCSS("animation-name", "audio-on");
  await expect(sound).toHaveCSS("animation-iteration-count", "1");
  await page.emulateMedia({ reducedMotion: "reduce" });
  await expect(sound).toHaveCSS("animation-name", "none");
  await page.evaluate(() => window.__mock.emit("ui.config", { tab_animations: false }));
  await page.emulateMedia({ reducedMotion: "no-preference" });
  await expect(sound).toHaveCSS("animation-name", "none");
  await expect(sound).toBeVisible();
  expect(errors).toEqual([]);
});
