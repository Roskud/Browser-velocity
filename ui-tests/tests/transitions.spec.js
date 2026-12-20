// Fade-ins that mark a change and nothing else: the description of a
// connection mode (velocity://proxy) and the report of a saved-passwords
// import (velocity://settings). Each fades once, when it changes or appears;
// a redraw that leaves it as it was does not fade it again.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults } = require("../mock-host");

const count = (page, cmd) => page.evaluate((cmd) => window.__mock.count(cmd), cmd);
/** Lets two frames pass, so an animation that began in them has been reported. */
const frames = (page) => page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));

// ------------------------------------------------------------ proxy modes --

/**
 * Opens the proxy page. The mock host keeps the mode as the host would: a
 * `proxy.set_mode` changes what the next `proxy.state` reports.
 */
async function openProxy(page) {
  const errors = collectErrors(page);
  await installMockHost(page, {});
  await page.addInitScript(() => {
    const post = window.ipc.postMessage;
    window.ipc.postMessage = (text) => {
      const message = JSON.parse(text);
      if (message.cmd === "proxy.set_mode") window.__mock.fixtures["proxy.state"].mode = message.args.mode;
      post(text);
    };
  });
  await page.goto("/pages/proxy.html?theme=dark&lang=en");
  await expect.poll(() => count(page, "proxy.state")).toBeGreaterThan(0);
  await expect(page.locator(".page-header h1")).toBeVisible();
  return errors;
}

/** Counts the fades of the mode's description from now on. */
async function watchModeFades(page) {
  await page.evaluate(() => {
    window.__fades = 0;
    document.addEventListener("animationstart", (event) => {
      if (event.animationName === "fade-in" && event.target.matches(".mode-desc")) window.__fades++;
    });
  });
}
const modeFades = (page) => page.evaluate(() => window.__fades);

test.describe("picking a connection mode fades its description in", () => {
  test("a change of mode fades the description in, once", async ({ page }) => {
    const errors = await openProxy(page);
    await watchModeFades(page);
    await expect(page.locator(".mode-desc")).toHaveText(/Everything goes through the proxy/);
    await page.locator('[data-action="mode-options"]').click();
    await page.locator(".mode-card .segmented button", { hasText: "Rotation" }).click();
    await expect(page.locator(".mode-desc")).toHaveText(/automatically among a pool/);
    await expect.poll(() => modeFades(page)).toBe(1);
    await frames(page);
    expect(await modeFades(page)).toBe(1);
    expect(errors).toEqual([]);
  });

  test("a redraw in the same mode does not fade the description again", async ({ page }) => {
    const errors = await openProxy(page);
    await watchModeFades(page);
    // The host reports a change (a check finishing): the page is drawn again in the same mode.
    const before = await count(page, "proxy.state");
    await page.evaluate(() => window.__mock.emit("proxy.changed", null));
    await expect.poll(() => count(page, "proxy.state")).toBeGreaterThan(before);
    // Leaving the proxies and coming back draws the card again too.
    await page.locator("button.nav-item", { hasText: "Site rules" }).click();
    await page.locator("button.nav-item", { hasText: "Proxies" }).click();
    await expect(page.locator(".mode-desc")).toBeVisible();
    await frames(page);
    expect(await modeFades(page)).toBe(0);
    // After a change, a redraw in the new mode does not fade it again.
    await page.locator('[data-action="mode-options"]').click();
    await page.locator(".mode-card .segmented button", { hasText: "Rotation" }).click();
    await expect.poll(() => modeFades(page)).toBe(1);
    const after = await count(page, "proxy.state");
    await page.evaluate(() => window.__mock.emit("proxy.changed", null));
    await expect.poll(() => count(page, "proxy.state")).toBeGreaterThan(after);
    await frames(page);
    expect(await modeFades(page)).toBe(1);
    expect(errors).toEqual([]);
  });
});

// --------------------------------------------------- passwords import report --

const CSV = "name,url,username,password,note\nA,https://a.example,alice,pw-alice,\n";

/** Opens the settings page with the mock host, on `section`. */
async function openSettings(page, section) {
  const errors = collectErrors(page);
  const init = { ...defaults["page.init"], section };
  await installMockHost(page, { "page.init": init, "settings.set": { restart_required: false } });
  await page.goto("/pages/settings.html?theme=dark&lang=ru");
  await expect.poll(() => count(page, "settings.get")).toBeGreaterThan(0);
  await expect(page.locator(".page-header h1")).not.toBeEmpty();
  return errors;
}

const importCard = (page) => page.locator(".section", { has: page.locator("h2", { hasText: "Пароли из файла" }) });
const report = (page) => importCard(page).locator(".import-report");

/** Counts the fades of an import report from now on. */
async function watchReportFades(page) {
  await page.evaluate(() => {
    window.__reportFades = 0;
    document.addEventListener("animationstart", (event) => {
      if (event.animationName === "fade-in" && event.target.matches(".import-report")) window.__reportFades++;
    });
  });
}
const reportFades = (page) => page.evaluate(() => window.__reportFades);

test.describe("the report of a passwords import fades in", () => {
  test("once, when the import finishes and the report appears", async ({ page }) => {
    const errors = await openSettings(page, "import");
    await watchReportFades(page);
    await page.locator('[data-action="passwords-file"]').setInputFiles({ name: "passwords.csv", mimeType: "text/csv", buffer: Buffer.from(CSV) });
    await page.locator('[data-action="passwords-import"]').click();
    await expect(report(page).locator("b")).toHaveText("Импортировано 2, уже были 1, пропущено 2.");
    await expect.poll(() => reportFades(page)).toBe(1);
    await frames(page);
    expect(await reportFades(page)).toBe(1);
    expect(errors).toEqual([]);
  });

  test("not again when the saved list is read again or a password is shown", async ({ page }) => {
    const errors = await openSettings(page, "import");
    await watchReportFades(page);
    await page.locator('[data-action="passwords-file"]').setInputFiles({ name: "passwords.csv", mimeType: "text/csv", buffer: Buffer.from(CSV) });
    await page.locator('[data-action="passwords-import"]').click();
    await expect(report(page).locator("b")).toBeVisible();
    await expect.poll(() => reportFades(page)).toBe(1);
    // The privacy page reads the list and shows it: a password is shown, and
    // one is deleted, which reads the list again.
    await page.locator("button.nav-item", { hasText: "Конфиденциальность" }).click();
    const entries = page.locator(".saved-password");
    await entries.nth(2).locator('[data-action="show"]').click();
    await expect(entries.nth(2).locator("code.mono")).toHaveText("hunter2");
    const reads = await count(page, "passwords.list");
    await entries.nth(1).locator('[data-action="delete"]').click();
    await expect.poll(() => count(page, "passwords.list")).toBeGreaterThan(reads);
    // Back on the import page the report is drawn again, and it is not faded again.
    await page.locator("button.nav-item", { hasText: "Перенос данных" }).click();
    await expect(report(page).locator("b")).toBeVisible();
    await frames(page);
    expect(await reportFades(page)).toBe(1);
    expect(errors).toEqual([]);
  });
});
