const { test, expect } = require("@playwright/test");
const fs = require("node:fs");
const path = require("node:path");
const source = fs.readFileSync(path.resolve(__dirname, "../../src/webview/cef/find.js"), "utf8");
async function find(page, text, backwards = false) {
  return page.evaluate(`${source}(${JSON.stringify({ text, next: true, backwards, stop: !text })})`);
}
function highlighted(page) {
  return page.evaluate(() => Array.from(CSS.highlights.get("velocity-find-active") || [], r => r.toString()));
}

test("find spans inline formatting, skips hidden elements and respects block boundaries", async ({ page }) => {
  await page.setContent('<p>Find <strong>this</strong> phrase</p><p style="visibility:hidden">Find this phrase</p><p>Find </p><p>this phrase</p><p>Find <br>this phrase</p>');
  expect(await find(page, "find this phrase")).toEqual({ matches: 1, active: 1 });
  expect(await highlighted(page)).toEqual(["Find this phrase"]);
  expect(await find(page, "find")).toEqual({ matches: 3, active: 1 });
  await find(page, "");
  expect(await highlighted(page)).toEqual([]);
});

test("case folding cannot move a highlight after a dotted I", async ({ page }) => {
  await page.setContent("<p>İ NOTE and note</p>");
  expect(await find(page, "note")).toEqual({ matches: 2, active: 1 });
  expect(await highlighted(page)).toEqual(["NOTE"]);
});

test("find detects late results, removed matches and visible shadow text", async ({ page }) => {
  await page.setContent('<main></main><aside></aside>');
  expect(await find(page, "beta")).toEqual({ matches: 0, active: 0 });
  await page.locator("main").evaluate(el => el.innerHTML = "<b>Be</b>ta beta");
  expect(await find(page, "beta")).toEqual({ matches: 2, active: 1 });
  expect(await find(page, "beta", true)).toEqual({ matches: 2, active: 2 });
  await page.locator("main").evaluate(el => el.textContent = "changed");
  await page.locator("aside").evaluate(el => el.attachShadow({ mode: "open" }).innerHTML = "<i>Be</i>ta");
  expect(await find(page, "beta")).toEqual({ matches: 1, active: 1 });
  expect(await highlighted(page)).toEqual(["Beta"]);
  await page.locator("aside").evaluate(el => el.shadowRoot.querySelector("i").textContent = "x");
  expect(await find(page, "beta")).toEqual({ matches: 0, active: 0 });
});

test("dynamic counters don't reset Next and regex characters are literal", async ({ page }) => {
  await page.setContent('<p>A+B</p><p>A+B</p><p>AAAB</p><span>1</span>');
  expect(await find(page, "a+b")).toEqual({ matches: 2, active: 1 });
  await page.locator("span").evaluate(el => el.textContent = "2");
  expect(await find(page, "a+b")).toEqual({ matches: 2, active: 2 });
});
