// The new tab page's widgets: none at first, added in "Widgets", the
// weather of a named place and the computer's load.

const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults } = require("../mock-host");

const done = { "onboarding.state": { completed: true } };

async function open(page, overrides = {}) {
  const errors = collectErrors(page);
  await installMockHost(page, { ...done, ...overrides });
  await page.goto("/pages/newtab.html?theme=dark&lang=en");
  await expect(page.locator(".nt-input")).toBeVisible();
  return errors;
}

test("no widget is on the page until one is added", async ({ page }) => {
  const errors = await open(page);
  await expect(page.locator(".nt-customize")).toBeVisible();
  await expect(page.locator(".nt-widget")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("widgets are added in their dialog, the weather with its place", async ({ page }) => {
  const errors = await open(page);
  await page.locator(".nt-customize").click();
  const dialog = page.locator(".dialog");
  await expect(dialog.locator(".nt-widget-option")).toHaveCount(4);
  // The place is asked for only with the weather chosen.
  await expect(dialog.locator('[data-field="city"]')).toBeHidden();
  await dialog.locator('[data-widget-option="weather"] .switch').click();
  await dialog.locator('[data-widget-option="system"] .switch').click();
  await dialog.locator('[data-field="city"]').fill("  Oslo ");
  await page.evaluate(() => {
    window.__mock.fixtures["newtab.widgets"] = { widgets: ["weather", "system"], city: "Oslo" };
  });
  await dialog.locator('[data-action="save-widgets"]').click();
  expect(await page.evaluate(() => window.__mock.last("newtab.set_widgets"))).toEqual({ widgets: ["weather", "system"], city: "Oslo" });
  await expect(page.locator(".nt-widget")).toHaveCount(2);
  expect(errors).toEqual([]);
});

test("the weather shows the place, the temperature and the sky in words", async ({ page }) => {
  const errors = await open(page, {
    "newtab.widgets": { widgets: ["weather"], city: "Oslo" },
    "newtab.weather": {
      place: { name: "Oslo", country: "Norway", latitude: 59.9, longitude: 10.7 },
      temperature: -3.4,
      feels_like: -8.1,
      wind: 14.2,
      code: 71,
      is_day: true,
    },
  });
  const card = page.locator('.nt-widget[data-widget="weather"]');
  await expect(card.locator(".nt-weather-temp")).toHaveText("−3°");
  await expect(card.locator(".nt-weather-kind")).toHaveText("Snow");
  await expect(card.locator(".nt-widget-head")).toContainText("Oslo");
  await expect(card.locator(".nt-widget-foot")).toHaveText("feels like −8° · wind 14 km/h");
  expect(errors).toEqual([]);
});

test("a weather that cannot be had says why and offers what helps", async ({ page }) => {
  await open(page, {
    "newtab.widgets": { widgets: ["weather"], city: "Atlantis" },
    "newtab.weather": { __error: { code: "place_not_found", message: "no such place" } },
  });
  const card = page.locator('.nt-widget[data-widget="weather"]');
  await expect(card).toContainText("No place called “Atlantis” was found.");
  await card.getByRole("button", { name: "Choose a place" }).click();
  await expect(page.locator(".dialog [data-field='city']")).toHaveValue("Atlantis");
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();

  await open(page, {
    "newtab.widgets": { widgets: ["weather"], city: "Oslo" },
    "newtab.weather": { __error: { code: "unreachable", message: "down" } },
  });
  await expect(page.locator('.nt-widget[data-widget="weather"]')).toContainText("The weather service could not be reached.");
  await expect(page.locator('.nt-widget[data-widget="weather"]').getByRole("button", { name: "Try again" })).toBeVisible();
});

test("the system load shows the processor and the memory and is read again while shown", async ({ page }) => {
  const errors = await open(page, {
    "newtab.widgets": { widgets: ["system"], city: "" },
    "newtab.system": { cpu_percent: 37, memory_total_mb: 16384, memory_used_mb: 14336 },
  });
  const card = page.locator('.nt-widget[data-widget="system"]');
  const meters = card.locator(".nt-meter");
  await expect(meters).toHaveCount(2);
  await expect(meters.nth(0)).toContainText("37%");
  await expect(meters.nth(1)).toContainText("14.0 of 16.0 GB");
  // Nearly all the memory taken is marked so.
  await expect(meters.nth(1)).toHaveClass(/high/);
  const asked = await page.evaluate(() => window.__mock.count("newtab.system"));
  await expect.poll(() => page.evaluate(() => window.__mock.count("newtab.system")), { timeout: 5000 }).toBeGreaterThan(asked);
  expect(errors).toEqual([]);
});

test("a private window has no widgets and no button for them", async ({ page }) => {
  await installMockHost(page, {
    ...done,
    "page.init": { ...defaults["page.init"], private: true },
    "newtab.widgets": { widgets: ["system"], city: "" },
  });
  await page.goto("/pages/newtab.html?theme=dark&lang=en");
  await expect(page.locator(".nt-private")).toBeVisible();
  await expect(page.locator(".nt-customize")).toHaveCount(0);
  await expect(page.locator(".nt-widget")).toHaveCount(0);
  expect(await page.evaluate(() => window.__mock.count("newtab.widgets"))).toBe(0);
});

test("the note keeps what is written in it, a moment after the last key", async ({ page }) => {
  const errors = await open(page, { "newtab.widgets": { widgets: ["note"], city: "", note: "milk" } });
  const area = page.locator(".nt-note-text");
  await expect(area).toHaveValue("milk");
  await area.fill("milk, bread");
  await expect.poll(() => page.evaluate(() => window.__mock.last("newtab.set_note"))).toEqual({ text: "milk, bread", expected: "milk" });
  await expect(page.locator(".nt-note-state")).toHaveText("Saved");
  // Typed quickly: kept once, not at every key.
  expect(await page.evaluate(() => window.__mock.count("newtab.set_note"))).toBe(1);
  expect(errors).toEqual([]);
});

test("the exchange rates show what a dollar, a euro and a yuan cost in the chosen currency", async ({ page }) => {
  const errors = await open(page, {
    "newtab.widgets": { widgets: ["rates"], city: "", note: "", currency: "RUB", currencies: ["RUB", "USD", "EUR"] },
    "newtab.rates": { base: "RUB", rates: [["USD", 80], ["EUR", 92.5], ["CNY", 11.1]], updated: "" },
  });
  const rows = page.locator('.nt-widget[data-widget="rates"] .nt-rate');
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0).locator(".nt-rate-code")).toHaveText("USD");
  await expect(rows.nth(0).locator("strong")).toContainText("80");
  await expect(rows.nth(0).locator("strong")).toContainText("RUB");
  // Another currency is chosen in the dialog.
  await page.locator(".nt-customize").click();
  await page.locator(".dialog select").selectOption("EUR");
  await page.locator('.dialog [data-action="save-widgets"]').click();
  await expect.poll(() => page.evaluate(() => window.__mock.last("newtab.set_currency"))).toEqual({ currency: "EUR" });
  expect(errors).toEqual([]);
});

test("leaving a note flushes the last keystrokes without a second delayed save", async ({ page }) => {
  await open(page, { "newtab.widgets": { widgets: ["note"], note: "" } });
  const area = page.locator(".nt-note-text");
  await area.fill("Train at 18:40");
  const saved = await area.evaluate(el => {
    el.blur();
    return window.__mock.last("newtab.set_note");
  });
  expect(saved).toEqual({ text: "Train at 18:40", expected: "" });
  await expect(page.locator(".nt-note-state")).toHaveText("Saved");
  await page.waitForTimeout(700);
  expect(await page.evaluate(() => window.__mock.count("newtab.set_note"))).toBe(1);
});

test("changing widgets in another tab preserves a note being edited", async ({ page }) => {
  await open(page, { "newtab.widgets": { widgets: ["note"], note: "old" } });
  const area = page.locator(".nt-note-text");
  await area.fill("current draft");
  await page.evaluate(() => {
    window.__mock.fixtures["newtab.widgets"] = { widgets: ["system", "note"], note: "old" };
    window.__mock.emit("newtab.widgets_changed", {});
  });
  await expect(page.locator(".nt-system")).toBeVisible();
  expect(await area.inputValue()).toBe("current draft");
  await expect(area).toBeFocused();
  await expect(page.locator(".nt-note-state")).toHaveText("Saved");
});

test("a newer note reaches idle tabs without rebuilding widgets or overwriting a draft", async ({ page }) => {
  const errors = await open(page, { "newtab.widgets": { widgets: ["note", "rates"], note: "old" } });
  const area = page.locator(".nt-note-text");
  await expect(area).toHaveValue("old");
  const notify = text => page.evaluate(text => {
    window.__mock.fixtures["newtab.widgets"].note = text;
    window.__mock.emit("newtab.note_changed", {});
  }, text);
  await notify("remote");
  await expect(area).toHaveValue("remote");
  expect(await page.evaluate(() => window.__mock.count("newtab.rates"))).toBe(1);
  await area.fill("local");
  await notify("from a second window");
  await expect(area).toHaveValue("local");
  await expect(area).toBeFocused();
  expect(errors).toEqual([]);
});

test("note conflict keeps both versions until the user resolves it", async ({ page }) => {
  const errors = await open(page, {
    "newtab.widgets": { widgets: ["note"], note: "first" },
    "newtab.set_note": { conflict: "from another tab" },
  });
  const area = page.locator(".nt-note-text");
  await area.fill("my draft");
  await area.blur();
  await expect(page.locator(".nt-note-state")).not.toHaveText("Saved");
  await expect(page.locator(".nt-note-conflict")).toContainText("from another tab");
  await expect(area).toHaveValue("my draft");
  await page.evaluate(() => {window.__mock.fixtures["newtab.set_note"] = null;});
  await page.locator('[data-action="keep-draft"]').click();
  await expect(page.locator(".nt-note-state")).toHaveText("Saved");
  expect(await page.evaluate(() => window.__mock.last("newtab.set_note"))).toEqual({text:"my draft", expected:"from another tab"});
  expect(errors).toEqual([]);
});

test("a failed note save keeps the draft with a retry instead of claiming success", async ({ page }) => {
  await open(page, {
    "newtab.widgets": { widgets: ["note"], note: "first" },
    "newtab.set_note": { __error: {code: "storage"} },
  });
  const area = page.locator(".nt-note-text");
  await area.fill("draft");
  await area.blur();
  const retry = page.locator('[data-action="retry-note"]');
  await expect(retry).toBeVisible();
  await expect(area).toHaveValue("draft");
  await page.evaluate(() => {window.__mock.fixtures["newtab.set_note"] = null;});
  await retry.click();
  await expect(page.locator(".nt-note-state")).toHaveText("Saved");
  await expect(retry).toBeHidden();
});

test("rapid note edits serialize against the last committed version", async ({page}) => {
  await open(page, {
    "newtab.widgets": { widgets: ["note"], note:"old" },
    "newtab.set_note": { __delay: 450, __data: null },
  });
  const area = page.locator(".nt-note-text");
  await area.fill("one");
  await area.blur();
  await area.fill("two");
  await area.blur();
  await expect(page.locator(".nt-note-state")).toHaveText("Saved");
  expect(await page.evaluate(() => window.__mock.last("newtab.set_note"))).toEqual({text:"two", expected:"one"});
  expect(await page.evaluate(() => window.__mock.count("newtab.set_note"))).toBe(2);
});

test("note conflict with an empty remote version allows taking it without another write", async ({page}) => {
  await open(page, {
    "newtab.widgets": { widgets: ["note"], note:"old" },
    "newtab.set_note": { conflict: "" },
  });
  const area = page.locator(".nt-note-text");
  await area.fill("pending");
  await area.blur();
  await page.locator('[data-action="use-saved"]').click();
  await expect(area).toHaveValue("");
  await expect(area).toBeFocused();
  await area.blur();
  expect(await page.evaluate(() => window.__mock.count("newtab.set_note"))).toBe(1);
});
