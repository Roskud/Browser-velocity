// The password page script (src/passwords/page_script.js) over the bridge
// of an engine without WebView2's channel (Servo: `window.ipc`): what it
// tells the browser about a sign-in page.
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");

const source = fs.readFileSync(path.join(__dirname, "..", "..", "src", "passwords", "page_script.js"), "utf8");

const SIGN_IN = `<!doctype html><form action="/done" onsubmit="event.preventDefault()">
  <input id="user" type="email" autocomplete="username">
  <input id="pass" type="password" autocomplete="current-password">
  <button id="go">Sign in</button>
</form><iframe src="https://login.test/frame"></iframe>`;

/** A sign-in page whose bridge keeps what it is sent in `window.sent`. */
async function open(page, capture) {
  await page.addInitScript(() => {
    if (window !== window.top) {
      // A frame's own channel, to see that the script stays silent there.
      window.ipc = { postMessage: (m) => window.top.postMessage({ fromFrame: m }, "*") };
      return;
    }
    window.sent = [];
    Object.defineProperty(window, "ipc", {
      value: Object.freeze({ postMessage: (m) => window.sent.push(JSON.parse(m)) }),
      writable: false,
      configurable: false,
    });
    window.addEventListener("message", (e) => e.data && e.data.fromFrame && window.sent.push({ frame: e.data.fromFrame }));
  });
  await page.addInitScript(source.replace("__CAPTURE__", capture ? "true" : "false"));
  await page.route("https://login.test/", (route) => route.fulfill({ contentType: "text/html", body: SIGN_IN }));
  await page.route("https://login.test/frame", (route) =>
    route.fulfill({ contentType: "text/html", body: '<input type="password">' }));
  await page.goto("https://login.test/");
}

test("a page with a password field is announced once, through window.ipc", async ({ page }) => {
  await open(page, true);
  await expect.poll(() => page.evaluate(() => window.sent)).toEqual([{ velocity_login: { kind: "form" } }]);
  await page.focus("#pass");
  await page.waitForTimeout(300);
  expect(await page.evaluate(() => window.sent)).toEqual([{ velocity_login: { kind: "form" } }]);
});

test("signing in sends the user name and the password", async ({ page }) => {
  await open(page, true);
  await page.fill("#user", "ann@example.com");
  await page.fill("#pass", "correct horse");
  await page.click("#go");
  await expect
    .poll(() => page.evaluate(() => window.sent.filter((m) => m.velocity_login && m.velocity_login.kind === "submit")))
    .toEqual([{ velocity_login: { kind: "submit", username: "ann@example.com", password: "correct horse" } }]);
});

test("without capture, nothing typed leaves the page", async ({ page }) => {
  await open(page, false);
  await page.fill("#user", "ann@example.com");
  await page.fill("#pass", "correct horse");
  await page.click("#go");
  await page.waitForTimeout(500);
  const sent = await page.evaluate(() => window.sent);
  expect(sent).toEqual([{ velocity_login: { kind: "form" } }]);
  expect(JSON.stringify(sent)).not.toContain("correct horse");
});

test("a frame's password field says nothing", async ({ page }) => {
  await open(page, true);
  await page.waitForTimeout(800);
  const sent = await page.evaluate(() => window.sent);
  expect(sent.filter((m) => m.frame)).toEqual([]);
});
