// Takes a screenshot of the browser's own chrome (toolbar, tabs, bookmarks
// bar) against the mock host's fixture data, for documentation - the README,
// mainly. Not a test: nothing here is asserted.
//
//   npm run screenshots
//
// Writes docs/screenshot-chrome.png at the repository root.

const path = require("path");
const fs = require("fs");
const { chromium } = require("@playwright/test");
const server = require("./server");
const { installMockHost } = require("./mock-host");

const port = Number(process.env.PORT || 4175);
const outDir = path.resolve(__dirname, "..", "docs");
const outFile = path.join(outDir, "screenshot-chrome.png");

async function main() {
  fs.mkdirSync(outDir, { recursive: true });
  const srv = await server.start(port);
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage({
      viewport: { width: 1280, height: 800 },
      colorScheme: "dark",
    });
    await installMockHost(page, {});
    await page.goto(
      `http://127.0.0.1:${port}/chrome.html?theme=dark&accent=violet&lang=en&frame=custom&platform=windows`,
    );
    await page.locator(".tab").first().waitFor();
    // Give the findbar/overlay their closed state a moment to settle.
    await page.waitForTimeout(150);
    // This document is only the toolbar/tabstrip/bookmarks-bar strip; the
    // page content below it is a separate, native WebView2 surface this
    // harness has nothing to show in place of. Crop to the strip itself
    // instead of a screenshot that is mostly an empty void.
    const chrome = page.locator("#chrome");
    const box = await chrome.boundingBox();
    await page.screenshot({
      path: outFile,
      clip: { x: 0, y: 0, width: 1280, height: Math.ceil(box.height) },
    });
    console.log(`wrote ${outFile}`);
  } finally {
    await browser.close();
    srv.close();
  }
}

main().catch((err) => {
  console.error(err);
  process.exitCode = 1;
});
