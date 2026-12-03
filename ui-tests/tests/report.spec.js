// The error report on the Settings page: the question after a crash can be
// turned off and on, the report is shown whole before it goes, the user's
// words go with it, and the browser's question after a crash opens it at
// once.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults } = require("../mock-host");

async function open(page, { lang = "en", section = "about", overrides = {} } = {}) {
  const errors = collectErrors(page);
  const init = { ...defaults["page.init"], section };
  await installMockHost(page, { "page.init": init, "settings.set": { restart_required: false }, ...overrides });
  await page.goto(`/pages/settings.html?theme=dark&lang=${lang}`);
  await expect.poll(() => page.evaluate(() => window.__mock.count("settings.get"))).toBeGreaterThan(0);
  await expect(page.locator(".page-header h1")).not.toBeEmpty();
  return errors;
}
const last = (page, cmd) => page.evaluate((cmd) => window.__mock.last(cmd), cmd);
const count = (page, cmd) => page.evaluate((cmd) => window.__mock.count(cmd), cmd);

test("the report is shown whole, and goes with the user's words only when sent", async ({ page }) => {
  const errors = await open(page);
  const row = page.locator(".row", { hasText: "Offer to send a report after a crash" });
  await expect(row.getByRole("switch")).toBeChecked();
  await page.locator('[data-action="send-report"]').click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Error report");
  await expect(dialog).toContainText("public repository on GitHub");
  await expect(dialog.locator(".report-preview")).toContainText("PANIC thread=main at src/browser/window.rs:1234:5");
  expect(await last(page, "report.preview")).toEqual({ kind: "manual" });
  // Nothing goes before the user says so.
  expect(await count(page, "report.send")).toBe(0);
  await dialog.locator("textarea").fill("Opened the proxy page and pressed Check");
  await dialog.getByRole("button", { name: "Send" }).click();
  await expect(dialog).toBeHidden();
  expect(await last(page, "report.send")).toEqual({ kind: "manual", comment: "Opened the proxy page and pressed Check" });
  await expect(page.locator(".page-toast")).toContainText("Report sent");
  expect(errors).toEqual([]);
});

test("cancelling sends nothing; a failure keeps the dialog for another try", async ({ page }) => {
  const errors = await open(page, { overrides: { "report.send": { __error: { code: "download_unreachable", message: "no route" } } } });
  await page.locator('[data-action="send-report"]').click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Send" }).click();
  await expect(dialog).toBeVisible();
  await expect.poll(() => count(page, "report.send")).toBe(1);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toBeHidden();
  expect(await count(page, "report.send")).toBe(1);
  expect(errors.filter((error) => !/no route/.test(error))).toEqual([]);
});

test("a build without a relay opens GitHub's form instead", async ({ page }) => {
  const errors = await open(page, {
    overrides: {
      "report.preview": { title: "Отчёт Velocity 0.1.53", text: "Отчёт об ошибке из Velocity Browser.", relay: false },
      "report.send": { sent: false, opened: true },
    },
  });
  await page.locator('[data-action="send-report"]').click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("submit it from your GitHub account");
  await dialog.getByRole("button", { name: "Open on GitHub" }).click();
  await expect(dialog).toBeHidden();
  await expect(page.locator(".page-toast")).toContainText("open on GitHub");
  expect(errors).toEqual([]);
});

test("the browser's question after a crash opens the report of the crash, in Russian too", async ({ page }) => {
  const errors = await open(page, { lang: "ru", section: "report" });
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Отчёт об ошибке");
  await expect(dialog.getByRole("button", { name: "Отправить" })).toBeVisible();
  expect(await last(page, "report.preview")).toEqual({ kind: "crash" });
  // The address names the section shown behind the dialog.
  expect(await page.evaluate(() => location.hash)).toBe("#about");
  await dialog.getByRole("button", { name: "Отмена" }).click();
  await expect(page.locator(".row", { hasText: "Предлагать отправить отчёт после сбоя" })).toBeVisible();
  expect(errors).toEqual([]);
});

test("the question after a crash can be turned back on", async ({ page }) => {
  const base = defaults["settings.get"];
  const settings = { ...base, values: { ...base.values, crash_reports_ask: false } };
  const errors = await open(page, { overrides: { "settings.get": settings } });
  const toggle = page.locator(".row", { hasText: "Offer to send a report after a crash" }).getByRole("switch");
  await expect(toggle).not.toBeChecked();
  await toggle.click();
  await expect.poll(() => last(page, "settings.set")).toEqual({ key: "crash_reports_ask", value: true });
  expect(errors).toEqual([]);
});
