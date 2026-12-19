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
  { name: "extensions", file: "extensions.html", ready: ".ext-card" },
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
  { name: "history", file: "history.html", ready: ".history-list .title" },
  { name: "bookmarks", file: "bookmarks.html", ready: ".list-item" },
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
    `http://127.0.0.1:${port}/chrome.html?theme=${theme}&accent=violet&lang=ru&frame=custom&platform=windows`,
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
  const pageInit = { ...defaults["page.init"], ...(target.init || {}) };
  if (target.name === "newtab") await page.clock.setFixedTime(new Date("2026-12-15T14:17:00"));
  await installMockHost(page, { "page.init": pageInit, ...target.fixtures });
  await page.goto(`http://127.0.0.1:${port}/pages/${target.file}?theme=dark&accent=violet&lang=ru`);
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
  await page.goto(`http://127.0.0.1:${port}/overlay.html?theme=dark&accent=violet&lang=ru`);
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
  } finally {
    await browser.close();
    srv.close();
  }
}

main().catch((err) => {
  console.error(err);
  process.exitCode = 1;
});
