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
  { name: "privacy", file: "privacy.html", ready: ".page-header h1" },
  { name: "extensions", file: "extensions.html", ready: ".ext-card" },
  { name: "settings", file: "settings.html", init: { section: "appearance" }, ready: ".page-header h1" },
  { name: "newtab", file: "newtab.html", ready: ".nt-search-box" },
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
  await installMockHost(page, { "page.init": pageInit });
  await page.goto(`http://127.0.0.1:${port}/pages/${target.file}?theme=dark&accent=violet&lang=ru`);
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

async function main() {
  fs.mkdirSync(outDir, { recursive: true });
  const srv = await server.start(port);
  const browser = await chromium.launch();
  try {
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
