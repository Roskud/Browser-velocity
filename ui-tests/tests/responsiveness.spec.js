const { test, expect } = require("@playwright/test");
const fs = require("node:fs");
const path = require("node:path");
const { installMockHost } = require("../mock-host");
const rust = fs.readFileSync(path.resolve(__dirname, "../../src/passwords/assist.rs"), "utf8");
const script = rust.split('const PAGE_SCRIPT: &str = r#"')[1].split('"#;')[0].replace("__CAPTURE__", "true");

async function setup(page) {
  await page.route("**/large-list", route => route.fulfill({
    contentType: "text/html",
    body: '<input id="chat"><button>Next</button><main>' + "<span>item</span>".repeat(25000) + "</main>",
  }));
  await page.addInitScript(() => {
    window.events = [];
    window.ipc = { postMessage: raw => window.events.push(JSON.parse(raw).velocity_login.kind) };
    const query = Document.prototype.querySelectorAll;
    window.scans = 0;
    Document.prototype.querySelectorAll = function (sel) {
      if (sel === "*") window.scans++;
      return query.call(this, sel);
    };
  });
  await page.addInitScript({ content: script });
  await page.goto("/large-list");
}

test("changing focus and editing chat on a large page does not walk every element", async ({ page }) => {
  await setup(page);
  const result = await page.evaluate(() => {
    const input = document.querySelector("input"), button = document.querySelector("button");
    const start = performance.now();
    window.scans = 0;
    for (let i = 0; i < 10; i++) {
      input.focus();
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
      button.focus();
    }
    return { scans: window.scans, ms: performance.now() - start };
  });
  console.log("25000 elements, 20 focus changes and 10 Enter presses", result);
  expect(result.scans).toBe(0);
  expect(await page.evaluate(() => window.events)).toEqual([]);
});

test("dynamically inserted open shadow login is detected and still submits once", async ({ page }) => {
  await setup(page);
  await page.evaluate(() => {
    const host = document.createElement("div");
    host.attachShadow({ mode: "open" }).innerHTML = '<form><input autocomplete="username" value="demo"><input type="password" value="example"></form>';
    document.body.append(host);
  });
  await expect.poll(() => page.evaluate(() => window.events)).toEqual(["form"]);
  await page.evaluate(() => {
    const input = document.querySelector("div").shadowRoot.querySelector("input[type=password]");
    input.focus();
    for (let i = 0; i < 2; i++) input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, composed: true }));
  });
  expect(await page.evaluate(() => window.events)).toEqual(["form", "submit"]);
});

test("a burst of proxy checks shares a snapshot", async ({page}) => {
  await installMockHost(page);
  await page.goto("/pages/proxy.html?lang=en");
  await expect(page.locator(".mode-card")).toBeVisible();
  const calls = await page.evaluate(async () => {
    const before = window.__mock.count("proxy.state");
    for (let i = 0; i < 25; i++) {
      window.__mock.emit("proxy.checked", {id: 7, result:{ok:true, status:"ok", checked_at:Date.now()}});
      await new Promise(resolve => setTimeout(resolve, 2));
    }
    await new Promise(resolve => setTimeout(resolve, 350));
    return window.__mock.count("proxy.state") - before;
  });
  console.log("snapshots for 25 checks", calls);
  expect(calls).toBeGreaterThan(0);
  expect(calls).toBeLessThan(10);
});
