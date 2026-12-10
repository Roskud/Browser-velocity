// Reader view (src/browser/reader.js), run in Chromium as the browser runs it.
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");
const { installMockHost, collectErrors } = require("../mock-host");

const source = fs.readFileSync(path.resolve(__dirname, "..", "..", "src", "browser", "reader.js"), "utf8");
const STRINGS = { title: "Reader view", smaller: "Smaller", larger: "Larger", light: "Light", sepia: "Sepia", dark: "Dark", close: "Close (Esc)", minutes: "{n} min read" };
const script = source.replace("__READER_STRINGS__", JSON.stringify(STRINGS));

const paragraph = (n) =>
  `<p>Paragraph ${n} of the story, with enough words in it, commas, clauses, and details to read like a real article written by a person who cares about the subject at hand.</p>`;

const ARTICLE = `<!doctype html><html><head><title>The page title</title>
<meta property="og:title" content="A long story about readers">
<meta name="author" content="Ada Writer">
</head><body>
<nav class="menu"><a href="/">Home</a> <a href="/news">News</a> <a href="/about">About</a></nav>
<div class="layout">
  <div class="sidebar"><a href="/a">Popular one</a><a href="/b">Popular two</a><p>Subscribe to the newsletter now, now, now, please.</p></div>
  <div class="post-content" id="story">
    <h1>A long story about readers</h1>
    ${Array.from({ length: 8 }, (_, i) => paragraph(i + 1)).join("\n")}
    <figure><img src="/pic.png" width="400" height="200" alt="A picture"><figcaption>The caption</figcaption></figure>
    <p>Read <a href="/more" onclick="alert(1)">more here</a> and <a href="javascript:alert(2)">not this</a>.</p>
    <script>window.__ran = (window.__ran || 0) + 1;</script>
    <div class="ad-banner">BUY NOW BUY NOW</div>
    <div class="comments"><a href="/u1">User one</a> said hi. <a href="/u2">User two</a> said hello.</div>
  </div>
</div>
<footer>Footer text with links</footer>
</body></html>`;

async function page_(page, html = ARTICLE) {
  // The view's root is closed to the page; the test opens it to look in.
  await page.addInitScript(() => {
    const attach = Element.prototype.attachShadow;
    Element.prototype.attachShadow = function (options) {
      return attach.call(this, { ...options, mode: "open" });
    };
  });
  await page.route("**/article.html", (route) => route.fulfill({ contentType: "text/html", body: html }));
  await page.route("**/pic.png", (route) => route.fulfill({ contentType: "image/png", body: Buffer.alloc(0) }));
  await page.goto("/article.html");
}

/** The reader's shadow root is closed: its text is read through the composed tree. */
const readerText = (page) =>
  page.evaluate(() => {
    const host = document.querySelector("velocity-reader");
    if (!host) return null;
    // A closed root is not reachable from the page; the test reads what is drawn.
    return document.querySelector("velocity-reader") ? document.body.innerText : null;
  });

test("the article opens over the page, without the menus, ads and comments around it", async ({ page }) => {
  await page_(page);
  expect(await page.evaluate(script)).toBe("opened");
  await expect(page.locator("velocity-reader")).toHaveCount(1);
  // Playwright pierces closed roots: what the user sees.
  const reader = page.locator("velocity-reader");
  await expect(reader.locator("h1.title")).toHaveText("A long story about readers");
  await expect(reader.locator(".meta")).toContainText("Ada Writer");
  await expect(reader.locator(".meta")).toContainText("min read");
  await expect(reader.locator("article p")).toHaveCount(9);
  const text = await reader.locator("article").innerText();
  expect(text).toContain("Paragraph 8 of the story");
  expect(text).not.toContain("Popular one");
  expect(text).not.toContain("BUY NOW");
  expect(text).not.toContain("User two");
  expect(text).not.toContain("Footer text");
  // The title is not repeated by the page's own heading.
  await expect(reader.locator("article h1")).toHaveCount(1);
  // The picture and its caption stay; links are absolute and inert.
  await expect(reader.locator("article img")).toHaveAttribute("src", /\/pic\.png$/);
  await expect(reader.locator("figcaption")).toHaveText("The caption");
  const links = await reader.locator("article a").evaluateAll((nodes) => nodes.map((a) => [a.getAttribute("href"), a.getAttribute("onclick"), a.target]));
  expect(links).toContainEqual([new URL("/more", page.url()).href, null, "_blank"]);
  expect(links.some(([href]) => href && href.startsWith("javascript:"))).toBe(false);
  // Nothing of the page ran again, and the page under it does not scroll.
  expect(await page.evaluate(() => window.__ran)).toBe(1);
  expect(await page.evaluate(() => document.documentElement.style.overflow)).toBe("hidden");
});

test("Escape, the close button, or the command again close it and give the page back", async ({ page }) => {
  await page_(page);
  await page.evaluate(script);
  await page.keyboard.press("Escape");
  await expect(page.locator("velocity-reader")).toHaveCount(0);
  expect(await page.evaluate(() => document.documentElement.style.overflow)).toBe("");

  await page.evaluate(script);
  await page.locator("velocity-reader button[aria-label='Close (Esc)']").click();
  await expect(page.locator("velocity-reader")).toHaveCount(0);

  expect(await page.evaluate(script)).toBe("opened");
  expect(await page.evaluate(script)).toBe("closed");
  await expect(page.locator("velocity-reader")).toHaveCount(0);
});

test("the size and the theme are chosen and kept for the next article", async ({ page }) => {
  await page_(page);
  await page.evaluate(script);
  const reader = page.locator("velocity-reader");
  await reader.locator("button[aria-label='Larger']").click();
  await reader.locator("button[aria-label='Sepia']").click();
  await expect(reader.locator(".scroll")).toHaveClass(/sepia/);
  expect(await reader.locator(".scroll").evaluate((el) => el.style.getPropertyValue("--size"))).toBe("20px");
  await page.keyboard.press("Escape");
  await page.evaluate(script);
  await expect(page.locator("velocity-reader .scroll")).toHaveClass(/sepia/);
  expect(await page.locator("velocity-reader .scroll").evaluate((el) => el.style.getPropertyValue("--size"))).toBe("20px");
});

test("a page with no article says so and opens nothing", async ({ page }) => {
  await page_(page, "<!doctype html><html><body><nav><a href='/a'>A</a><a href='/b'>B</a></nav><p>Short.</p></body></html>");
  expect(await page.evaluate(script)).toBe("none");
  await expect(page.locator("velocity-reader")).toHaveCount(0);
});

test("an <article> of the page is taken when it holds the text", async ({ page }) => {
  const html = `<!doctype html><html><body><div class="wrap"><article>${Array.from({ length: 6 }, (_, i) => paragraph(i)).join("")}</article><aside>${Array.from({ length: 4 }, (_, i) => paragraph(100 + i)).join("")}</aside></div></body></html>`;
  await page_(page, html);
  expect(await page.evaluate(script)).toBe("opened");
  const text = await page.locator("velocity-reader article").innerText();
  expect(text).toContain("Paragraph 5 of the story");
  expect(text).not.toContain("Paragraph 100");
});

test("the main menu offers the reader view next to the translation, for web pages only", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page);
  await page.goto("/overlay.html?theme=dark&lang=en");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(() => window.__mock.emit("overlay.show", { kind: "main_menu", data: { zoom: 1, web_page: true }, generation: 1, max_width: 900, max_height: 700, anchor_width: 0 }));
  await page.locator('[data-action="reader"]').click();
  expect(await page.evaluate(() => window.__mock.last("command.run"))).toEqual({ name: "reader_mode" });
  await page.evaluate(() => window.__mock.emit("overlay.show", { kind: "main_menu", data: { zoom: 1, web_page: false }, generation: 2, max_width: 900, max_height: 700, anchor_width: 0 }));
  await expect(page.locator('[data-action="reader"]')).toBeDisabled();
  expect(errors).toEqual([]);
});

void readerText;
