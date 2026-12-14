// The script the browser runs in an extension's window to learn how large
// its page is (MEASURE_SCRIPT in src/browser/window/extension_popup.rs). It
// runs in CEF, so it is checked here in Chromium,
// the way the browser measures: the view is made as wide as an extension's
// window may be (800 px) and as low (25 px), measured, given the width the
// page asked for - still 25 px high - and measured again; then it is shown
// at the size it was told, and measured again from time to time. The answer
// must be the size of the page, not of the view.
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");

// Desktop CEF draws scroll bars that take room, as Chromium does on a desktop:
// not the overlay ones of a headless run.
test.use({ launchOptions: { ignoreDefaultArgs: ["--hide-scrollbars"] } });

const source = fs.readFileSync(
  path.resolve(__dirname, "..", "..", "src", "browser", "window", "extension_popup.rs"),
  "utf8"
);
const script = /pub const MEASURE_SCRIPT: &str = r#"([\s\S]*?)"#;/.exec(source)[1];

const LEAST = 25;
const clamp = (value, most) => Math.max(LEAST, Math.min(most, value));

/** Measures like the browser, and once more as the window is shown. */
async function measure(page, html) {
  await page.setViewportSize({ width: 800, height: LEAST });
  await page.setContent(html);
  const first = await page.evaluate(script);
  await page.setViewportSize({ width: clamp(first[0], 800), height: LEAST });
  const second = await page.evaluate(script);
  await page.setViewportSize({ width: clamp(second[0], 800), height: clamp(second[1], 600) });
  const shown = await page.evaluate(script);
  return { first, second, shown };
}

test("an extension's window is as large as its page, not as the view it is measured in", async ({ page }) => {
  // The page of the self-test's extension.
  const fixture = await measure(
    page,
    `<!doctype html><html><body style="margin:0"><div style="width:300px;height:180px">x</div></body></html>`
  );
  expect(fixture.first).toEqual([300, 180]);
  expect(fixture.second).toEqual([300, 180]);
  expect(fixture.shown).toEqual([300, 180]);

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
  expect(tall.shown).toEqual([280, 900]);
});

test("a page as tall as its view is measured by what is in it", async ({ page }) => {
  // Usual in pages made with frameworks: the root, the body or the element
  // the page is drawn into take the height of the view. Measured in a view
  // at its largest they said 600; at the least height they say what they
  // hold - and keep saying it once shown.
  const content = `<div style="width:300px;height:180px">x</div>`;
  const pages = [
    `<!doctype html><html style="height:100%"><body style="margin:0;height:100%">${content}</body></html>`,
    `<!doctype html><html><body style="margin:0;min-height:100vh">${content}</body></html>`,
    `<!doctype html><html style="height:100%"><body style="margin:0;height:100%"><div id="root" style="height:100%">${content}</div></body></html>`,
  ];
  for (const html of pages) {
    const sizes = await measure(page, html);
    expect(sizes.second).toEqual([300, 180]);
    expect(sizes.shown).toEqual([300, 180]);
  }
});

test("the scroll bar of the low view it is measured in does not make a page wrap", async ({ page }) => {
  // Twelve boxes, four to a line at the width the page asks for (320 px and
  // the body's margins): three lines. A scroll bar would leave room for
  // three to a line - four lines - and the window would come out a line
  // too tall, with room to spare once shown.
  const html =
    `<!doctype html><html><body style="margin:8px"><div style="display:flex;flex-wrap:wrap;max-width:320px">` +
    `<div style="flex:none;width:80px;height:20px"></div>`.repeat(12) +
    `</div></body></html>`;
  const sizes = await measure(page, html);
  expect(sizes.second).toEqual([336, 76]);
  expect(sizes.shown).toEqual([336, 76]);
});

test("measuring leaves the page as it was: its own styles, and where it was scrolled to", async ({ page }) => {
  await page.setViewportSize({ width: 280, height: 300 });
  await page.setContent(
    `<!doctype html><html style="width:280px;scrollbar-width:thin"><body style="margin:0">` +
      `<div style="width:280px;height:900px"></div></body></html>`
  );
  await page.evaluate(() => window.scrollTo(0, 600));
  const seen = () => page.evaluate(() => [document.documentElement.style.cssText, scrollY]);
  const before = await seen();
  expect(before).toEqual(["width: 280px; scrollbar-width: thin;", 600]);
  expect(await page.evaluate(script)).toEqual([280, 900]);
  expect(await seen()).toEqual(before);
  // A page that styles nothing of its root is left without a style on it.
  await page.setContent(`<!doctype html><html><body><p>x</p></body></html>`);
  await page.evaluate(script);
  expect(await page.evaluate(() => document.documentElement.hasAttribute("style"))).toBe(false);
});

test("an empty page answers with nothing to go by, and with its size once it has content", async ({ page }) => {
  // The browser asks again until it gets a size it can use.
  await page.setViewportSize({ width: 800, height: LEAST });
  await page.setContent(`<!doctype html><html><body style="margin:0"><div id="root"></div></body></html>`);
  expect(await page.evaluate(script)).toEqual([0, 0]);
  await page.evaluate(() => {
    document.getElementById("root").innerHTML = '<div style="width:300px;height:150px">x</div>';
  });
  expect(await page.evaluate(script)).toEqual([300, 150]);
});

test("a hidden popup waiting for frames requests visibility before mounting", async ({ page }) => {
  await page.setViewportSize({ width: 800, height: LEAST });
  await page.setContent('<!doctype html><body style="margin:0"><div id="root"></div></body>');
  // Playwright's page stays foregrounded. Simulate only the hidden child view.
  await page.evaluate(() => Object.defineProperty(document, "hidden", { configurable: true, value: true }));
  expect(await page.evaluate(script)).toEqual({ needsFrame: true });
  await page.evaluate(async () => {
    delete document.hidden;
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    document.getElementById("root").style.cssText = "width:320px;height:210px";
  });
  expect(await page.evaluate(script)).toEqual([320, 210]);
  await page.evaluate(() => Object.defineProperty(document, "hidden", { value: true }));
  expect(await page.evaluate(script)).toEqual([320, 210]);
});
