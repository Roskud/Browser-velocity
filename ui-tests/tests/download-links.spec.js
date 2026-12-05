// Links with `download` on an engine that does not mark them
// (src/downloads/download_links.js): which links the browser is told of,
// over a stand-in bridge, before the navigation they make.
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");

const script = fs.readFileSync(path.join(__dirname, "..", "..", "src", "downloads", "download_links.js"), "utf8");

const PAGE = `<!doctype html>
<a id="own" href="/files/report.pdf" download="my report.pdf">own</a>
<a id="nameless" href="/files/data.csv" download>nameless</a>
<a id="other" href="https://cdn.other.test/x.zip" download="x.zip">other site</a>
<a id="blank" href="/files/a.txt" download target="_blank">new tab</a>
<a id="plain" href="/files/b.txt">plain link</a>
<a id="cancelled" href="/files/c.txt" download>cancelled</a>
<a id="nested" href="/files/d.txt" download><span id="inner">nested</span></a>
<script>
  document.getElementById("cancelled").addEventListener("click", (e) => e.preventDefault());
  for (const a of document.querySelectorAll("a")) a.addEventListener("click", (e) => e.preventDefault());
</script>`;

async function open(page) {
  await page.addInitScript(() => {
    window.told = [];
    window.__velocityDownloadTransport = { request: (kind, payload) => window.told.push({ kind, payload }) };
  });
  await page.addInitScript(script);
  await page.route("https://site.test/", (route) => route.fulfill({ contentType: "text/html", body: PAGE }));
  await page.goto("https://site.test/");
}

test("a link to the page's own site is told before it navigates, and only such a link", async ({ page }) => {
  await open(page);
  for (const id of ["own", "nameless", "other", "blank", "plain", "inner"]) {
    await page.click(`#${id}`);
  }
  await page.click("#own", { modifiers: ["Control"] });
  const told = await page.evaluate(() => window.told);
  expect(told).toEqual([
    { kind: "download", payload: { url: "https://site.test/files/report.pdf", name: "my report.pdf" } },
    { kind: "download", payload: { url: "https://site.test/files/data.csv", name: null } },
    { kind: "download", payload: { url: "https://site.test/files/d.txt", name: null } },
  ]);
});

test("a link the page clicks itself is told too; the page's own listeners still run after", async ({ page }) => {
  await open(page);
  const seen = await page.evaluate(() => {
    const order = [];
    const link = document.getElementById("own");
    link.addEventListener("click", () => order.push(["page", window.told.length]));
    link.click();
    return order;
  });
  // The browser was told (1) before the page's listener ran.
  expect(seen).toEqual([["page", 1]]);
});
