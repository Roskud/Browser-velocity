// The script the browser runs in an extension's window to learn how large
// its page is (MEASURE_SCRIPT in src/browser/window/extension_popup.rs). It
// runs in WebView2, which is Chromium, so it is checked here in Chromium:
// the view is still at its largest size (800x600) when the page is first
// measured, and the answer must be the size of the page, not of the view.
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");

const source = fs.readFileSync(
  path.resolve(__dirname, "..", "..", "src", "browser", "window", "extension_popup.rs"),
  "utf8"
);
const script = /pub const MEASURE_SCRIPT: &str = r#"([\s\S]*?)"#;/.exec(source)[1];

/** Measures like the browser: once at the largest size, again at the size given. */
async function measure(page, html) {
  await page.setViewportSize({ width: 800, height: 600 });
  await page.setContent(html);
  const first = await page.evaluate(script);
  await page.setViewportSize({
    width: Math.max(25, Math.min(800, first[0])),
    height: Math.max(25, Math.min(600, first[1])),
  });
  const second = await page.evaluate(script);
  return { first, second };
}

test("an extension's window is as large as its page, not as the view it is measured in", async ({ page }) => {
  // The page of the self-test's extension.
  const fixture = await measure(
    page,
    `<!doctype html><html><body style="margin:0"><div style="width:300px;height:180px">x</div></body></html>`
  );
  expect(fixture.first).toEqual([300, 180]);
  expect(fixture.second).toEqual([300, 180]);

  // The body's own margins count.
  const margins = await measure(page, `<!doctype html><html><body><div style="width:320px;height:200px">x</div></body></html>`);
  expect(margins.second).toEqual([336, 216]);

  // Something placed absolutely below the rest of the page counts too.
  const placed = await measure(
    page,
    `<!doctype html><html><body style="margin:0"><div style="width:200px;height:50px"></div>` +
      `<div style="position:absolute;top:0;left:0;width:150px;height:400px"></div></body></html>`
  );
  expect(placed.second).toEqual([200, 400]);

  // A page that grows taller than the largest window says so; the browser
  // keeps the window at its limit and the page scrolls.
  const tall = await measure(page, `<!doctype html><html><body style="margin:0"><div style="width:280px;height:900px"></div></body></html>`);
  expect(tall.second).toEqual([280, 900]);
});
