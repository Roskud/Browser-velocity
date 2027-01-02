// The look the user customizes (Settings - Appearance - Look): text size,
// corners, tinted chrome, tab close buttons, menu icons, scrollbars and the
// new tab backdrop. Each is read from the document's address before the
// first paint and follows `ui.config` afterwards.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults } = require("../mock-host");

const dataset = (page) => page.evaluate(() => ({ ...document.documentElement.dataset }));
const LOOK = "&font=large&corners=round&tint=1&tabclose=always&scroll=wide&menuicons=0&ntbg=aurora";

test("defaults apply when the address says nothing, and unknown values fall back", async ({ page }) => {
  await installMockHost(page, {});
  await page.goto("/chrome.html?theme=dark&lang=en&font=huge&corners=blob&ntbg=video");
  const data = await dataset(page);
  expect([data.fontSize, data.corners, data.tint, data.tabClose, data.scrollbars, data.menuIcons, data.ntBackground]).toEqual([
    "medium",
    "rounded",
    "off",
    "hover",
    "thin",
    "on",
    "glow",
  ]);
});

test("the address applies the look before first paint, and ui.config changes it live", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page, {});
  await page.goto(`/chrome.html?theme=dark&lang=en&frame=custom&platform=windows${LOOK}`);
  await page.locator(".tab").first().waitFor();
  let data = await dataset(page);
  expect([data.fontSize, data.corners, data.tint, data.tabClose, data.scrollbars, data.menuIcons, data.ntBackground]).toEqual([
    "large",
    "round",
    "on",
    "always",
    "wide",
    "off",
    "aurora",
  ]);
  // The tokens follow: larger text, rounder corners.
  const tokens = await page.evaluate(() => {
    const style = getComputedStyle(document.documentElement);
    return { font: style.getPropertyValue("--font-size").trim(), round: style.getPropertyValue("--round").trim() };
  });
  expect(tokens).toEqual({ font: "14px", round: "1.6" });

  await page.evaluate(() =>
    window.__mock.emit("ui.config", {
      ui_font_size: "small",
      corner_style: "square",
      tinted_chrome: false,
      tab_close_buttons: "hover",
      thin_scrollbars: true,
      menu_icons: true,
      newtab_background: "plain",
    })
  );
  data = await dataset(page);
  expect([data.fontSize, data.corners, data.tint, data.tabClose, data.scrollbars, data.menuIcons, data.ntBackground]).toEqual([
    "small",
    "square",
    "off",
    "hover",
    "thin",
    "on",
    "plain",
  ]);
  expect(errors).toEqual([]);
});

test("the tinted tab strip takes the accent colour", async ({ page }) => {
  await installMockHost(page, {});
  await page.goto("/chrome.html?theme=dark&accent=emerald&lang=en&frame=custom&platform=windows");
  await page.locator(".tab").first().waitFor();
  const strip = () => page.locator("#tabstrip").evaluate((el) => getComputedStyle(el).backgroundColor);
  const plain = await strip();
  await page.evaluate(() => window.__mock.emit("ui.config", { tinted_chrome: true }));
  const tinted = await strip();
  expect(tinted).not.toBe(plain);
  // Green dominates the tint of an emerald accent.
  const [r, g, b] = tinted.match(/[\d.]+/g).map(Number);
  expect(g).toBeGreaterThan(r);
  expect(g).toBeGreaterThan(b - 1);
});

test("every tab shows its close button when asked to", async ({ page }) => {
  await installMockHost(page, {});
  await page.goto("/chrome.html?theme=dark&lang=en&frame=custom&platform=windows");
  await page.locator(".tab").first().waitFor();
  const inactive = page.locator(".tab:not(.active) .tab-close").first();
  await page.mouse.move(5, 300);
  await expect.poll(() => inactive.evaluate((el) => getComputedStyle(el).opacity)).toBe("0");
  await page.evaluate(() => window.__mock.emit("ui.config", { tab_close_buttons: "always" }));
  await expect.poll(() => inactive.evaluate((el) => getComputedStyle(el).opacity)).toBe("1");
});

test("menus without icons keep the tick, at the row's end", async ({ page }) => {
  await installMockHost(page, {});
  await page.goto("/overlay.html?theme=dark&lang=en&menuicons=0");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() =>
    window.__mock.emit("overlay.show", { kind: "main_menu", data: {}, generation: 7, max_width: 900, max_height: 600, anchor_width: 640 })
  );
  const newTab = page.locator(".menu-item", { hasText: "New tab" });
  await expect(newTab).toBeVisible();
  await expect(newTab.locator(".icon").first()).toBeHidden();
  const label = await newTab.locator(".label").boundingBox();
  const row = await newTab.boundingBox();
  expect(label.x - row.x).toBeLessThan(16);
  // A ticked row keeps its tick, after the label.
  const ticked = page.locator(".menu-item.checkable", { has: page.locator(".check-mark") }).first();
  if (await ticked.count()) {
    const tick = await ticked.locator(".check-mark").boundingBox();
    const text = await ticked.locator(".label").boundingBox();
    expect(tick.x).toBeGreaterThan(text.x);
  }
});

test("the new tab backdrop follows the setting", async ({ page }) => {
  await installMockHost(page, {});
  await page.goto("/pages/newtab.html?theme=dark&lang=en&ntbg=plain");
  await page.locator(".nt").waitFor();
  const backdrop = () => page.locator(".nt").evaluate((el) => getComputedStyle(el, "::before").backgroundImage);
  expect(await backdrop()).toBe("none");
  await page.evaluate(() => window.__mock.emit("ui.config", { newtab_background: "glow" }));
  expect(await backdrop()).toContain("radial-gradient");
});

test.describe("aurora", () => {
  test.use({ reducedMotion: "no-preference" });
  test("drifts while animations are on, and stands still when they are off", async ({ page }) => {
    await installMockHost(page, {});
    await page.goto("/pages/newtab.html?theme=dark&lang=en&ntbg=aurora");
    await page.locator(".nt").waitFor();
    const animation = () => page.locator(".nt").evaluate((el) => getComputedStyle(el, "::before").animationName);
    expect(await animation()).toBe("nt-aurora");
    await page.evaluate(() => window.__mock.emit("ui.config", { ui_animations: false }));
    expect(await animation()).toBe("none");
  });
});

test.describe("settings", () => {
  async function openSettings(page, values = {}) {
    const base = defaults["settings.get"];
    await installMockHost(page, {
      "page.init": { ...defaults["page.init"], section: "appearance" },
      "settings.set": { restart_required: false },
      "settings.get": { ...base, values: { ...base.values, ...values } },
    });
    await page.goto("/pages/settings.html?theme=dark&lang=ru");
    await page.locator("h2", { hasText: "Оформление" }).waitFor();
  }
  const sets = (page) =>
    page.evaluate(() => window.__mock.calls.filter((c) => c.cmd === "settings.set").map((c) => [c.args.key, c.args.value]));

  test("each choice of the look saves its setting", async ({ page }) => {
    await openSettings(page);
    const choose = (rowText, option) =>
      page.locator(".row", { hasText: rowText }).locator('[role="radio"]', { hasText: option }).click();
    await choose("Размер текста интерфейса", "Крупный");
    await choose("Скругление углов", "Строгие");
    await choose("Кнопка закрытия на вкладках", "На всех");
    await choose("Фон новой вкладки", "Северное сияние");
    await page.locator(".row", { hasText: "Цветная панель вкладок" }).locator(".switch").click();
    await page.locator(".row", { hasText: "Значки в меню" }).locator(".switch").click();
    await page.locator(".row", { hasText: "Тонкие полосы прокрутки" }).locator(".switch").click();
    await expect.poll(() => sets(page)).toEqual([
      ["ui_font_size", "large"],
      ["corner_style", "square"],
      ["tab_close_buttons", "always"],
      ["newtab_background", "aurora"],
      ["tinted_chrome", true],
      ["menu_icons", false],
      ["thin_scrollbars", false],
    ]);
  });

  test("reset puts back only what differs", async ({ page }) => {
    await openSettings(page, { ui_font_size: "large", tinted_chrome: true, floating_tabs: false, newtab_background: "glow" });
    await page.locator('[data-action="look-reset"]').click();
    await expect
      .poll(() =>
        page.evaluate(() =>
          window.__mock.calls
            .filter((call) => call.cmd === "settings.set_many")
            .map((call) => call.args)
        )
      )
      .toEqual([
        {
          values: {
            floating_tabs: true,
            ui_font_size: "medium",
            tinted_chrome: false,
          },
        },
      ]);
  });
});

test("the new tab shows the time and a greeting, and hides them when asked", async ({ page }) => {
  await page.clock.install({ time: new Date(2026, 11, 3, 9, 41, 30) });
  await installMockHost(page, {});
  await page.goto("/pages/newtab.html?theme=dark&lang=ru");
  await expect(page.locator(".nt-time")).toHaveText("09:41");
  await expect(page.locator(".nt-date")).toHaveText("четверг, 3 декабря");
  await expect(page.locator(".nt-greeting")).toHaveText("Доброе утро");
  await expect(page.locator(".nt-logo")).toBeHidden();
  // The minute turns on time.
  await page.clock.runFor(31_000);
  await expect(page.locator(".nt-time")).toHaveText("09:42");
  await page.evaluate(() => window.__mock.emit("ui.config", { newtab_clock: false }));
  await expect(page.locator(".nt-clock")).toBeHidden();
  await expect(page.locator(".nt-logo")).toBeVisible();
});

test("the new tab clock pauses while hidden or disabled and catches up on return", async ({ page }) => {
  await page.clock.install({ time: new Date(2026, 11, 3, 11, 59, 30) });
  await installMockHost(page);
  await page.goto("/pages/newtab.html?theme=dark&lang=ru");
  const time = page.locator(".nt-time");
  await expect(time).toHaveText("11:59");
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, value: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.clock.fastForward(180_000);
  expect(await time.textContent()).toBe("11:59");
  await page.evaluate(() => {
    delete document.hidden;
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await expect(time).toHaveText("12:02");
  await expect(page.locator(".nt-greeting")).toHaveText("Добрый день");
  await page.evaluate(() => window.__mock.emit("ui.config", { newtab_clock: false }));
  await page.clock.fastForward(120_000);
  expect(await time.textContent()).toBe("12:02");
  await page.evaluate(() => window.__mock.emit("ui.config", { newtab_clock: true }));
  await expect(time).toHaveText("12:04");
  await page.clock.runFor(31_000);
  await expect(time).toHaveText("12:05");
});

// Every image of the browser's own documents loads - the logo in the first
// run's setup, on the new tab page, in About and the side menus - from the
// same paths the browser serves (ui-tests/server.js keeps to them).
test("every image of the browser's documents loads", async ({ page }) => {
  const broken = [];
  for (const document of ["pages/newtab.html?onboarding=1", "pages/settings.html", "pages/about.html", "pages/extensions.html", "pages/proxy.html", "pages/downloads.html"]) {
    await installMockHost(page, { "onboarding.state": { completed: false } });
    await page.goto("/" + document);
    await page.waitForLoadState("networkidle");
    const images = await page.$$eval("img", (nodes) => nodes.map((node) => ({ src: node.getAttribute("src"), ok: node.complete && node.naturalWidth > 0 })));
    for (const image of images) if (!image.ok) broken.push(`${document}: ${image.src}`);
    if (document.includes("onboarding")) {
      await expect(page.locator(".ob-brand img.brand-logo")).toHaveCount(1);
      expect(await page.locator(".ob-brand img.brand-logo").evaluate((node) => node.naturalWidth)).toBeGreaterThan(0);
    }
  }
  expect(broken).toEqual([]);
});

test("primary actions and muted labels meet AA in both themes and every accent", async ({ page }) => {
  await installMockHost(page, {});
  await page.goto("/chrome.html?theme=dark&lang=en");
  const samples = await page.evaluate(() => {
    const button = document.createElement("button");
    button.className = "btn primary";
    document.body.append(button);
    const root = document.documentElement;
    function luminance(rgb) {
      const [r, g, b] = rgb.match(/[0-9]+/g).map((value) => {
        const c = Number(value) / 255;
        return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
      });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    }
    function contrast() {
      const style = getComputedStyle(button);
      const a = luminance(style.backgroundColor);
      const b = luminance(style.color);
      return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
    }
    const results = [];
    for (const theme of ["light", "dark"]) {
      root.dataset.theme = theme;
      for (const accent of ["violet", "blue", "cyan", "emerald", "amber", "rose", "arctic"]) {
        root.dataset.accent = accent;
        button.removeAttribute("style");
        const primary = contrast();
        button.style.color = "var(--text-3)";
        button.style.background = "var(--bg-elevated)";
        results.push({ theme, accent, primary, muted: contrast() });
      }
    }
    return results;
  });
  for (const sample of samples) {
    expect(Math.min(sample.primary, sample.muted), JSON.stringify(sample)).toBeGreaterThanOrEqual(4.5);
  }
});

for (const lang of ["en", "ru", "uk"]) {
  test("the new tab date changes at midnight in " + lang, async ({ page }) => {
    await page.clock.install({ time: new Date(2026, 11, 31, 23, 59, 45) });
    await page.setViewportSize({ width: 360, height: 640 });
    await installMockHost(page, {});
    await page.goto("/pages/newtab.html?lang=" + lang);
    const date = page.locator(".nt-date");
    const format = new Intl.DateTimeFormat(lang, { weekday: "long", day: "numeric", month: "long" });
    await expect(date).toHaveText(format.format(new Date(2026, 11, 31)));
    await page.clock.runFor(16000);
    await expect(date).toHaveText(format.format(new Date(2027, 0, 1)));
    expect(await date.evaluate((node) => node.getBoundingClientRect().right <= innerWidth)).toBe(true);
  });
}

test("the Fjord backdrop loads locally, switches with the theme and respects opaque surfaces", async ({ page }) => {
  await installMockHost(page, {});
  const image = page.waitForResponse((response) => response.url().endsWith("/img/fjord.webp"));
  await page.goto("/pages/newtab.html?theme=dark&lang=en&ntbg=glow");
  expect((await image).headers()["content-type"]).toBe("image/webp");
  const backdrop = () => page.locator(".nt").evaluate((el) => getComputedStyle(el, "::before").backgroundImage);
  const dark = await backdrop();
  expect(dark).toContain("fjord.webp");
  await page.evaluate(() => window.__mock.emit("ui.config", { theme: "light", translucent_surfaces: false }));
  expect(await backdrop()).not.toBe(dark);
  expect(await backdrop()).toContain("fjord.webp");
  await expect(page.locator(".nt-search-box")).toHaveCSS("backdrop-filter", "none");
  await page.evaluate(() => window.__mock.emit("ui.config", { newtab_background: "plain" }));
  expect(await backdrop()).toBe("none");
});

test("in a narrow window the widget control scrolls clear of the page and the shortcuts fit", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 480 });
  await installMockHost(page, {
    "newtab.sites": Array.from({ length: 5 }, (_, id) => ({
      id: id + 1, title: "Long shortcut name", url: "https://example.com/", host: "example.com", position: id + 1,
    })),
  });
  await page.goto("/pages/newtab.html?theme=dark&lang=ru&font=large");
  await expect(page.locator(".nt-site")).toHaveCount(6);
  const button = page.locator(".nt-customize");
  const clock = await page.locator(".nt-clock").boundingBox();
  const box = await button.boundingBox();
  expect(box.y + box.height).toBeLessThanOrEqual(clock.y);
  const app = page.locator("#app");
  expect(await app.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  await app.evaluate((el) => { el.scrollTop = el.scrollHeight; });
  await expect(button).not.toBeInViewport();
  await expect(page.locator(".nt-site-add")).toBeInViewport();
});

test("Arctic can be chosen by name and applied to the live UI", async ({ page }) => {
  await installMockHost(page, {
    "page.init": { ...defaults["page.init"], section: "appearance" },
    "settings.set": { restart_required: false },
  });
  await page.goto("/pages/settings.html?lang=ru&theme=dark");
  const swatch = page.getByRole("button", { name: "Арктический", exact: true });
  await swatch.click();
  await expect.poll(() => page.evaluate(() => window.__mock.last("settings.set"))).toEqual({ key: "accent", value: "arctic" });
  await page.evaluate(() => window.__mock.emit("ui.config", { accent: "arctic" }));
  await expect(page.locator("html")).toHaveAttribute("data-accent", "arctic");
  await expect(swatch).toBeVisible();
  const accent = await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue("--accent-fill").trim());
  expect(accent).toBe("#94ddff");
});

for (const theme of ["dark", "light"]) {
  test(`internal pages keep large text and actions inside a narrow ${theme} viewport`, async ({ page }) => {
    await page.setViewportSize({ width: 360, height: 700 });
    await installMockHost(page, {
      "page.init": {
        ...defaults["page.init"],
        ui: { ...defaults["page.init"].ui, theme, accent: "arctic", ui_font_size: "large" },
      },
    });
    for (const [name, ready] of [
      ["downloads", ".download"], ["history", ".list-item"], ["bookmarks", ".list-item"],
      ["profiles", ".profile-card"], ["extensions", ".ext-card"], ["performance", ".perf-tabs tbody tr"],
      ["privacy", ".tile"], ["settings", ".group"],
    ]) {
      await page.goto(`/pages/${name}.html?theme=${theme}&lang=ru&font=large`);
      await expect(page.locator(ready).first()).toBeVisible();
      await page.evaluate(() => document.fonts.ready);
      const overflow = await page.locator(".main, .page-header, .ext-card, .tile, .profile-card").evaluateAll(nodes =>
        nodes.filter(el => el.scrollWidth > el.clientWidth + 1).map(el => el.className)
      );
      expect(overflow, name).toEqual([]);
    }
  });
}

for (const lang of ["en", "ru", "uk"]) {
  test(`every sidebar section keeps controls inside a 320px window in ${lang}`, async ({ page }) => {
    const errors = collectErrors(page);
    await page.setViewportSize({ width: 320, height: 680 });
    await installMockHost(page, {
      "page.init": {
        ...defaults["page.init"],
        ui: { ...defaults["page.init"].ui, lang, accent: "arctic", ui_font_size: "large" },
      },
    });
    for (const name of ["settings", "proxy", "privacy"]) {
      await page.goto(`/pages/${name}.html?theme=dark&lang=${lang}&font=large`);
      await expect(page.locator(".page-header h1").first()).toBeVisible();
      const sections = page.locator(".nav-item[data-section]");
      await expect(sections.first()).toBeVisible();
      for (const button of await sections.all()) {
        const section = await button.getAttribute("data-section");
        await button.click();
        await expect(button).toHaveAttribute("aria-current", "page");
        await page.evaluate(() => document.fonts.ready);
        const overflow = await page.locator(".main, .group, .row, .tools, .page-header, .btn, .notice, .content, .section, .check-row, .checklist, .segmented")
          .evaluateAll(nodes => nodes.filter(el => el.clientWidth && el.scrollWidth > el.clientWidth + 2)
            .map(el => [el.className, el.scrollWidth - el.clientWidth, el.textContent.slice(0, 40)]));
        expect(overflow, name + "/" + section).toEqual([]);
      }
    }
    expect(errors).toEqual([]);
  });
}
