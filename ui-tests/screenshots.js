// Takes screenshots of the browser's own interface against the mock host's
// fixture data, for documentation - the README, mainly. Not a test: nothing
// here is asserted.
//
//   npm run screenshots
//
// Writes docs/screenshot-*.png at the repository root.

const path = require("path");
const fs = require("fs");
const { chromium } = require("@playwright/test");
const server = require("./server");
const { installMockHost, defaults } = require("./mock-host");

const port = Number(process.env.PORT || 4175);
const outDir = path.resolve(__dirname, "..", "docs");
const accent = "arctic";
const demoTime = new Date("2026-12-15T14:17:00");
const viewport = { width: 1180, height: 760 };

// `ready` is a selector that appears once the page has its data; `page` holds
// the page.init fields a page needs (the settings page opens a section).
const PAGES = [
  { name: "proxy", file: "proxy.html", ready: ".proxy-table tbody tr" },
  { name: "rules", file: "proxy.html", ready: ".list-item.rule", section: "Правила для сайтов",
    fixtures: { "proxy.state": {
      ...defaults["proxy.state"],
      rules: [
        { id: 1, position: 1, pattern: "youtube.com", action: "proxy", proxy_id: 7, enabled: true, note: "" },
        { id: 2, position: 2, pattern: "mail.example", action: "direct", proxy_id: null, enabled: true, note: "" },
        { id: 3, position: 3, pattern: "tracker.example", action: "block", proxy_id: null, enabled: true, note: "" },
      ],
    } },
  },
  { name: "privacy", file: "privacy.html", ready: ".page-header h1" },
  { name: "extensions", file: "extensions.html", ready: ".ext-card",
    fixtures: { "extensions.list": { ...defaults["extensions.list"], stats: { total: 2, enabled: 1, disabled: 1, problem: 0 } } },
  },
  { name: "settings", file: "settings.html", init: { section: "appearance" }, ready: ".page-header h1" },
  { name: "newtab", file: "newtab.html", ready: ".nt-rate",
    fixtures: {
      "newtab.sites": ["YouTube", "GitHub", "Wikipedia", "Figma"].map((title, i) => {
        const host = title.toLowerCase() + (title === "Wikipedia" ? ".org" : ".com");
        return { id: i + 1, title, url: "https://" + host + "/", host, position: i + 1, favicon: null };
      }),
      "newtab.widgets": { widgets: ["weather", "rates"], city: "Москва", currency: "RUB", currencies: ["RUB", "USD", "EUR"] },
      "newtab.weather": { place: { name: "Москва", country: "Россия", latitude: 55.75, longitude: 37.62 },
        temperature: -3, feels_like: -6, wind: 10, code: 71, is_day: true },
      "newtab.rates": { base: "RUB", rates: [["USD", 80], ["EUR", 92.5], ["CNY", 11.1]], updated: "" },
    },
  },
  { name: "history", file: "history.html", ready: ".history-list .title",
    fixtures: { "history.query": {
      items: defaults["history.query"].map((visit, index) => ({
        ...visit, visit_time: demoTime.getTime() - [60_000, 3_600_000, 172_800_000][index],
      })),
      days: [[0, 1], [2, 2]],
    } },
  },
  { name: "bookmarks", file: "bookmarks.html", ready: ".list-item",
    fixtures: { "bookmarks.view": {
      path: [{ id: 1, title: "Панель закладок", depth: 0 }],
      items: defaults["bookmarks.tree"][0].children.map(({ children, ...row }) => ({ ...row, child_count: children.length })),
      more: false,
    } },
  },
  { name: "performance", file: "performance.html", ready: ".tile" },
];

async function settleLayout(page) {
  await page.evaluate(async () => {
    await document.fonts.ready;
    // Ambient backgrounds never finish. Only wait for finite entrances.
    const finite = document.getAnimations().filter((animation) =>
      Number.isFinite(animation.effect?.getComputedTiming().endTime)
    );
    await Promise.allSettled(finite.map((animation) => animation.finished));
  });
}

async function shootChrome(browser, theme = "dark") {
  const outFile = path.join(outDir, theme === "dark" ? "screenshot-chrome.png" : `screenshot-chrome-${theme}.png`);
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 }, colorScheme: theme });
  await installMockHost(page, {});
  await page.goto(
    `http://127.0.0.1:${port}/chrome.html?theme=${theme}&accent=${accent}&lang=ru&frame=custom&platform=windows`,
  );
  await page.locator(".tab").first().waitFor();
  await settleLayout(page);
  // This document is only the toolbar/tabstrip/bookmarks-bar strip; the page
  // content below it is a separate, native CEF surface this harness has
  // nothing to show in place of. Crop to the strip itself.
  const box = await page.locator("#chrome").boundingBox();
  await page.screenshot({
    animations: "disabled",
    path: outFile,
    clip: { x: 0, y: 0, width: 1280, height: Math.ceil(box.height) },
  });
  await page.close();
  console.log(`wrote ${outFile}`);
}

/** An internal page, cropped to where its content ends (not to the empty flex stretch). */
async function shootPage(browser, target) {
  const outFile = path.join(outDir, `screenshot-${target.name}.png`);
  const page = await browser.newPage({ viewport, colorScheme: "dark" });
  const init = defaults["page.init"];
  const settings = defaults["settings.get"];
  const pageInit = { ...init, ui: { ...init.ui, accent }, ...target.init };
  if (target.name === "newtab" || target.name === "history") await page.clock.setFixedTime(demoTime);
  await installMockHost(page, {
    "page.init": pageInit,
    "settings.get": { ...settings, values: { ...settings.values, accent } },
    ...target.fixtures,
  });
  await page.goto(`http://127.0.0.1:${port}/pages/${target.file}?theme=dark&accent=${accent}&lang=ru`);
  if (target.section) await page.locator(".nav-item", { hasText: target.section }).click();
  await page.locator(target.ready).first().waitFor();
  await settleLayout(page);
  // The page's own container stretches to fill the viewport with flex even
  // when its content is short, so measure what actually renders: controls,
  // media, and elements with text of their own - not the boxes around them.
  const bottom = await page.evaluate(() => {
    let max = 0;
    const consider = (el) => {
      const box = el.getBoundingClientRect();
      if (box.width > 0 && box.height > 0) max = Math.max(max, box.bottom);
    };
    document
      .querySelectorAll("#app button, #app input, #app select, #app textarea, #app svg, #app img")
      .forEach(consider);
    document.querySelectorAll("#app *").forEach((el) => {
      const ownText = Array.from(el.childNodes).some((node) => node.nodeType === 3 && node.textContent.trim());
      if (ownText) consider(el);
    });
    return max;
  });
  await page.screenshot({
    animations: "disabled",
    path: outFile,
    clip: { x: 0, y: 0, width: viewport.width, height: Math.ceil(Math.min(bottom + 24, viewport.height)) },
  });
  await page.close();
  console.log(`wrote ${outFile}`);
}

// Keep the three close-ups in USAGE and the site gallery reproducible.
// Only fixture IDs and .example hosts, never credentials or real profiles.
async function shootProxyDetails(browser) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 }, colorScheme: "dark" });
  const state = structuredClone(defaults["proxy.state"]);
  const codes = ["GB", "DE", "KZ", "NL", "US", "FR", "SE", "JP"];
  state.countries = codes.map((code, index) => {
    const id = 100 + index;
    state.proxies.push({ ...state.proxies[0], id, name: code, host: code.toLowerCase() + ".example",
      kind: "vless", subscription_id: 1, favorite: false, username: "", group: "", last_check: null });
    return { id, country: [1, code, 1], ids: [id], count: 1, ms: 23 + index * 6, selected: code === "DE" };
  });
  const ids = state.countries.map(region => region.id);
  state.active_id = state.current_id = ids[1];
  state.subscriptions = [{ id: 1, title: "My VPN", host: "vpn.example", auto_update: true, interval_hours: 1,
    updated_at: Date.now(), keys: ids.length, key_ids: ids, missing: 0, missing_ids: [] }];
  const init = defaults["page.init"];
  await installMockHost(page, { "page.init": { ...init, ui: { ...init.ui, accent } }, "proxy.state": state });
  await page.goto(`http://127.0.0.1:${port}/pages/proxy.html?theme=dark&accent=${accent}&lang=ru`);
  async function capture(name, selector) {
    await page.locator(selector).waitFor();
    await page.mouse.move(0, 0);
    await settleLayout(page);
    await page.locator(selector).screenshot({ animations: "disabled", path: path.join(outDir, `screenshot-${name}.png`) });
  }
  await capture("countries", ".country-picker");
  await page.locator('.page-header [data-action="more"]').click();
  await page.locator('.page-menu [data-action="export"]').click();
  for (const code of ["DE", "FR"]) await page.locator(`[data-source="1"] [data-region="${code}"]`).check();
  await capture("vpn-transfer", ".dialog");
  await page.keyboard.press("Escape");
  await page.locator('.nav-item[data-section="rules"]').click();
  await page.locator('[data-action="add-rule"]').click();
  await page.locator('[data-action="preset-insert"]').click();
  await page.locator(".rule-choice-option").first().waitFor();
  await capture("rule-templates", ".dialog");
  await page.close();
}

async function shootSearch(browser) {
  const page = await browser.newPage({ viewport, colorScheme: "dark", reducedMotion: "reduce" });
  await installMockHost(page, {
    "tabs.list": {
      active: 3,
      tabs: [
        { id: 1, title: "Rust — документация", url: "https://doc.rust-lang.org/" },
        { id: 2, title: "Rust для Windows", url: "https://learn.microsoft.com/ru-ru/windows/dev-environment/rust/" },
        { id: 3, title: "Rust и веб-технологии", url: "https://developer.mozilla.org/ru/docs/WebAssembly/Rust_to_Wasm" },
      ],
      closed: [{ closed_id: 1, title: "Знакомство с Rust", url: "https://www.rust-lang.org/learn" }],
    },
    "history.query": [
      { bookmark: true, title: "Rust на примерах", url: "https://doc.rust-lang.org/rust-by-example/" },
      { title: "Rust Playground", url: "https://play.rust-lang.org/" },
      { title: "Новости Rust", url: "https://blog.rust-lang.org/" },
    ],
  });
  await page.goto(`http://127.0.0.1:${port}/overlay.html?theme=dark&accent=${accent}&lang=ru`);
  await page.waitForFunction(() => window.__mock.count("overlay.ready"));
  await page.evaluate(() => window.__mock.emit("overlay.show", {
    kind: "tab_search", generation: 1, max_width: 640, max_height: 620, data: {},
  }));
  await page.getByRole("combobox").fill("rust");
  await page.getByText("Rust Playground").waitFor();
  await page.locator(".popup").screenshot({ animations: "disabled", path: path.join(outDir, "screenshot-search.png") });
  await page.close();
}

async function main() {
  fs.mkdirSync(outDir, { recursive: true });
  const srv = await server.start(port);
  const browser = await chromium.launch();
  try {
    await shootSearch(browser);
    if (process.argv.includes("--search-only")) return;
    await shootChrome(browser);
    await shootChrome(browser, "light");
    for (const target of PAGES) await shootPage(browser, target);
    await shootProxyDetails(browser);
  } finally {
    await browser.close();
    srv.close();
  }
}

main().catch((err) => {
  console.error(err);
  process.exitCode = 1;
});
