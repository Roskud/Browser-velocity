// Settings › saved passwords: the import card on the import page, and the
// list on the privacy page. A password is shown or copied when asked for,
// shown for a while only, and never sent anywhere but the screen or the
// clipboard.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults } = require("../mock-host");

/** Opens the settings page with the mock host. `clock` makes the page's timers controllable. */
async function open(page, overrides = {}, { lang = "ru", section = "", clock = false } = {}) {
  if (clock) await page.clock.install();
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
const card = (page, title) => page.locator(".section", { has: page.locator("h2", { hasText: title }) });
const privacyCard = (page) => card(page, "Сохранённые пароли");
const importCard = (page) => card(page, "Пароли из файла");
const entries = (page) => page.locator(".saved-password");
const choose = (page, text, name = "passwords.csv") =>
  page.locator('[data-action="passwords-file"]').setInputFiles({ name, mimeType: "text/csv", buffer: Buffer.from(text) });

const CSV = "name,url,username,password,note\nA,https://a.example,alice,pw-alice,\n";

test.describe("import", () => {
  test("the file is sent as it is, and the report says what came of it", async ({ page }) => {
    const errors = await open(page, {}, { section: "import" });
    const run = page.locator('[data-action="passwords-import"]');
    await expect(run).toBeDisabled();
    await choose(page, CSV);
    await expect(run).toBeEnabled();
    expect(await count(page, "passwords.import")).toBe(0);
    await run.click();
    await expect.poll(() => count(page, "passwords.import")).toBe(1);
    expect(await last(page, "passwords.import")).toEqual({ text: CSV });
    const report = importCard(page).locator(".import-report");
    await expect(report.locator("b")).toHaveText("Импортировано 2, уже были 1, пропущено 2.");
    await expect(report.locator("div").nth(0)).toHaveText("Строка 4: адрес сайта не распознан.");
    await expect(report.locator("div").nth(1)).toHaveText("Строка 9: пароль пустой.");
    // After an import the list is read again, so what was stored shows there.
    await expect.poll(() => count(page, "passwords.list")).toBeGreaterThan(0);
    expect(errors).toEqual([]);
  });

  test("a file too large for one message is warned about and not read", async ({ page }) => {
    const errors = await open(page, {}, { section: "import" });
    await page.locator('[data-action="passwords-file"]').setInputFiles({
      name: "big.csv",
      mimeType: "text/csv",
      buffer: Buffer.alloc(2 * 1024 * 1024 + 1, "a"),
    });
    await expect(importCard(page).locator(".notice.warn")).toContainText("Файл больше 2 МБ");
    await expect(page.locator('[data-action="passwords-import"]')).toBeDisabled();
    expect(await count(page, "passwords.import")).toBe(0);
    expect(errors).toEqual([]);
  });

  test("a file the host refuses says why, in words", async ({ page }) => {
    const errors = await open(page, { "passwords.import": { __error: { code: "no_header", message: "no header" } } }, { section: "import" });
    await choose(page, CSV);
    await page.locator('[data-action="passwords-import"]').click();
    await expect(importCard(page).locator(".notice.danger")).toContainText("В файле нет строки с названиями столбцов.");
    expect(errors).toEqual([]);
  });

  test("a file the browser cannot read says so, in words", async ({ page }) => {
    // The read of the chosen file fails the way a moved or locked file does.
    await page.addInitScript(() => {
      Blob.prototype.text = () => Promise.reject(new DOMException("The file could not be read.", "NotReadableError"));
    });
    const errors = await open(page, {}, { section: "import" });
    await choose(page, CSV);
    await page.locator('[data-action="passwords-import"]').click();
    await expect(importCard(page).locator(".notice.danger")).toContainText("Не удалось прочитать выбранный файл.");
    expect(await count(page, "passwords.import")).toBe(0);
    expect(errors).toEqual([]);
  });

  test("rows past the row limit are said to be not read", async ({ page }) => {
    const errors = await open(page, { "passwords.import": { imported: 20000, duplicates: 0, skipped: [], not_read: 5 } }, { section: "import" });
    await choose(page, CSV);
    await page.locator('[data-action="passwords-import"]').click();
    await expect(importCard(page).locator(".import-report div").first()).toHaveText(
      "Прочитаны только первые 20000 строк, ещё 5 не прочитаны."
    );
    expect(errors).toEqual([]);
  });
});

test.describe("list", () => {
  test("the sites and user names are listed, and no password is on the page until asked for", async ({ page }) => {
    const errors = await open(page, {}, { section: "privacy" });
    await expect(privacyCard(page).locator("h2")).toHaveText("Сохранённые пароли");
    await expect(privacyCard(page).locator(".row .label")).toHaveText("Паролей: 3");
    await expect(entries(page)).toHaveCount(3);
    await expect(entries(page).first().locator(".saved-password-site")).toHaveText("https://forum.example:8443");
    await expect(entries(page).first().locator(".saved-password-user")).toHaveText("—");
    expect(await page.content()).not.toContain("hunter2");
    expect(errors).toEqual([]);
  });

  test("show reveals one password, and it is hidden again after ten seconds", async ({ page }) => {
    const errors = await open(page, {}, { section: "privacy", clock: true });
    const alice = entries(page).nth(2);
    await alice.locator('[data-action="show"]').click();
    await expect(alice.locator("code.mono")).toHaveText("hunter2");
    expect(await last(page, "passwords.reveal")).toEqual({ id: 3 });
    await expect(alice.locator('[data-action="show"]')).toHaveText("Скрыть");
    // Only this one: the others stay as they were.
    await expect(entries(page).nth(0).locator("code.mono")).toHaveCount(0);
    await page.clock.fastForward(10_000);
    await expect(alice.locator("code.mono")).toHaveCount(0);
    await expect(alice.locator('[data-action="show"]')).toHaveText("Показать");
    expect(errors).toEqual([]);
  });

  test("hide takes the password off the page at once", async ({ page }) => {
    const errors = await open(page, {}, { section: "privacy" });
    const alice = entries(page).nth(2);
    await alice.locator('[data-action="show"]').click();
    await expect(alice.locator("code.mono")).toHaveText("hunter2");
    await alice.locator('[data-action="show"]').click();
    await expect(alice.locator("code.mono")).toHaveCount(0);
    expect(errors).toEqual([]);
  });

  test("a password the vault cannot read says why", async ({ page }) => {
    const errors = await open(page, { "passwords.reveal": { __error: { code: "password_unreadable", message: "x" } } }, { section: "privacy" });
    await entries(page).nth(2).locator('[data-action="show"]').click();
    await expect(page.locator(".page-toast")).toHaveText(
      "Этот пароль сохранён в прошлом сеансе и на этом компьютере не читается. Импортируйте файл заново."
    );
    await expect(entries(page).nth(2).locator("code.mono")).toHaveCount(0);
    expect(errors).toEqual([]);
  });

  test("copy puts the password on the clipboard and does not show it", async ({ page }) => {
    await page.addInitScript(() => {
      window.__clip = [];
      Object.defineProperty(navigator, "clipboard", {
        configurable: true,
        value: { writeText: async (text) => void window.__clip.push(text) },
      });
    });
    const errors = await open(page, {}, { section: "privacy" });
    await entries(page).nth(1).locator('[data-action="copy"]').click();
    await expect.poll(() => page.evaluate(() => window.__clip)).toEqual(["hunter2"]);
    await expect(page.locator(".page-toast")).toHaveText("Скопировано");
    expect(await last(page, "passwords.reveal")).toEqual({ id: 2 });
    await expect(entries(page).nth(1).locator("code.mono")).toHaveCount(0);
    expect(errors).toEqual([]);
  });

  test("delete removes one password and reads the list again", async ({ page }) => {
    const errors = await open(page, {}, { section: "privacy" });
    const before = await count(page, "passwords.list");
    await entries(page).nth(1).locator('[data-action="delete"]').click();
    await expect.poll(() => last(page, "passwords.delete")).toEqual({ id: 2 });
    await expect.poll(() => count(page, "passwords.list")).toBeGreaterThan(before);
    await expect(page.locator(".page-toast")).toHaveText("Пароль удалён.");
    expect(errors).toEqual([]);
  });

  test("delete all asks first, and only then clears", async ({ page }) => {
    const errors = await open(page, {}, { section: "privacy" });
    const clear = page.locator('[data-action="passwords-clear"]');
    await clear.click();
    const dialog = page.locator(".dialog");
    await expect(dialog.locator(".dialog-head")).toHaveText("Удалить все сохранённые пароли?");
    await dialog.locator(".dialog-foot button", { hasText: "Отмена" }).click();
    await expect(dialog).toHaveCount(0);
    expect(await count(page, "passwords.clear")).toBe(0);
    await clear.click();
    await page.locator(".dialog .dialog-foot button.danger").click();
    await expect.poll(() => count(page, "passwords.clear")).toBe(1);
    await expect(page.locator(".page-toast")).toHaveText("Удалено паролей: 3.");
    expect(errors).toEqual([]);
  });

  test("the search finds by site or user name, and says when nothing matches", async ({ page }) => {
    const errors = await open(page, {}, { section: "privacy" });
    const search = page.locator('[data-action="passwords-search"]');
    await search.fill("carol");
    await expect(entries(page)).toHaveCount(1);
    await expect(entries(page).locator(".saved-password-user")).toHaveText("carol");
    await search.fill("ZZZ-nothing");
    await expect(entries(page)).toHaveCount(0);
    await expect(page.locator(".saved-password-note")).toHaveText("По этому запросу ничего не нашлось.");
    await search.fill("");
    await expect(entries(page)).toHaveCount(3);
    expect(errors).toEqual([]);
  });

  test("with nothing saved, the card says so and delete all is off", async ({ page }) => {
    const errors = await open(page, { "passwords.list": { passwords: [], persistent: true } }, { section: "privacy" });
    await expect(privacyCard(page).locator(".row .label")).toHaveText("Паролей: 0");
    await expect(page.locator(".saved-password-note")).toHaveText(
      "Сохранённых паролей пока нет. Добавьте пароль кнопкой «Добавить» или импортируйте файл ниже."
    );
    await expect(page.locator('[data-action="passwords-clear"]')).toBeDisabled();
    await expect(page.locator('[data-action="passwords-export"]')).toBeDisabled();
    await expect(page.locator('[data-action="passwords-add"]')).toBeEnabled();
    expect(errors).toEqual([]);
  });

  test("passwords that last only the session are said so, and not said to be encrypted", async ({ page }) => {
    const errors = await open(page, { "passwords.list": { ...defaults["passwords.list"], persistent: false } }, { section: "privacy" });
    await expect(privacyCard(page).locator(".notice.warn")).toContainText(
      "Пароли сохраняются только до конца сеанса на этом компьютере."
    );
    await expect(privacyCard(page).locator(".row .desc")).toHaveCount(0);
    await expect(privacyCard(page)).not.toContainText("зашифрован");
    expect(errors).toEqual([]);
  });

  test("passwords that survive a restart are said to be kept encrypted", async ({ page }) => {
    const errors = await open(page, {}, { section: "privacy" });
    await expect(privacyCard(page).locator(".row .desc")).toContainText("Хранятся в этом профиле в зашифрованном виде.");
    await expect(privacyCard(page).locator(".notice.warn")).toHaveCount(0);
    expect(errors).toEqual([]);
  });

  test("a delete that removed nothing says so, and does not show success", async ({ page }) => {
    const errors = await open(page, { "passwords.delete": { deleted: false } }, { section: "privacy" });
    await entries(page).nth(1).locator('[data-action="delete"]').click();
    await expect.poll(() => last(page, "passwords.delete")).toEqual({ id: 2 });
    await expect(page.locator(".page-toast")).toHaveText("Не найдено — возможно, это уже удалено.");
    expect(errors).toEqual([]);
  });

  test("a clipboard that refuses the password says so, and does not claim a copy", async ({ page }) => {
    await page.addInitScript(() => {
      Object.defineProperty(navigator, "clipboard", {
        configurable: true,
        value: { writeText: () => Promise.reject(new DOMException("denied", "NotAllowedError")) },
      });
    });
    const errors = await open(page, {}, { section: "privacy" });
    await entries(page).nth(1).locator('[data-action="copy"]').click();
    await expect(page.locator(".page-toast")).toHaveText("Не удалось скопировать в буфер обмена. Попробуйте ещё раз.");
    await expect(page.locator(".page-toast")).not.toContainText("Скопировано");
    expect(errors).toEqual([]);
  });

  test("a list the host cannot give is said so, with a way to try again", async ({ page }) => {
    const errors = await open(page, { "passwords.list": { __error: { code: "storage", message: "x" } } }, { section: "privacy" });
    await expect(privacyCard(page).locator(".notice.danger")).toContainText("Не удалось прочитать или сохранить данные.");
    await expect(privacyCard(page).locator(".notice.danger button")).toHaveText("Повторить");
    expect(errors).toEqual([]);
  });

  test("in a narrow window the buttons go under each password, with no sideways scroll", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 800 });
    const errors = await open(page, {}, { section: "privacy" });
    const first = entries(page).first();
    const text = await first.locator(".saved-password-text").boundingBox();
    const actions = await first.locator(".saved-password-actions").boundingBox();
    expect(actions.y).toBeGreaterThanOrEqual(text.y + text.height);
    const sideways = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    expect(sideways).toBeLessThanOrEqual(0);
    expect(errors).toEqual([]);
  });
});

test.describe("manage", () => {
  test("a password is added by hand, and a refusal of the host keeps the dialog open", async ({ page }) => {
    const errors = await open(
      page,
      { "passwords.add": { __error: { code: "password_exists", message: "exists" } } },
      { section: "privacy" }
    );
    await page.locator('[data-action="passwords-add"]').click();
    const box = page.locator(".dialog");
    await expect(box).toContainText("Новый пароль");
    await box.locator('[data-field="password-site"]').fill("example.com");
    await box.locator('[data-field="password-user"]').fill("bob");
    await box.locator('[data-field="password-value"]').fill("s3cret");
    await box.getByRole("button", { name: "Сохранить" }).click();
    await expect(page.locator(".page-toast")).toContainText("Для этого сайта и логина пароль уже сохранён.");
    await expect(box).toBeVisible();
    expect(await last(page, "passwords.add")).toEqual({ site: "example.com", username: "bob", password: "s3cret" });
    expect(errors.filter((e) => !/exists/.test(e))).toEqual([]);
  });

  test("an entry is edited; an empty password keeps the saved one", async ({ page }) => {
    const errors = await open(page, { "passwords.update": { id: 1, site: "https://a.example" } }, { section: "privacy" });
    await expect(entries(page)).not.toHaveCount(0);
    const first = entries(page).first();
    await first.locator('[data-action="edit"]').click();
    const box = page.locator(".dialog");
    await expect(box).toContainText("Изменить пароль");
    await expect(box.locator('[data-field="password-value"]')).toHaveAttribute("placeholder", "Оставьте пустым, чтобы не менять");
    await box.locator('[data-field="password-user"]').fill("renamed");
    await box.getByRole("button", { name: "Сохранить" }).click();
    await expect(box).toHaveCount(0);
    const sent = await last(page, "passwords.update");
    expect(sent.username).toBe("renamed");
    expect(sent.password).toBe("");
    expect(typeof sent.id).toBe("number");
    await expect(page.locator(".page-toast")).toContainText("Пароль сохранён.");
    expect(errors).toEqual([]);
  });

  test("an export is asked about first and says where the file went", async ({ page }) => {
    const errors = await open(
      page,
      { "passwords.export": { count: 3, unreadable: 0, file: "velocity-passwords-1.csv", path: "C:\\x\\velocity-passwords-1.csv" } },
      { section: "privacy" }
    );
    await page.locator('[data-action="passwords-export"]').click();
    const box = page.locator(".dialog");
    await expect(box).toContainText("открытым текстом");
    await box.getByRole("button", { name: "Отмена" }).click();
    expect(await count(page, "passwords.export")).toBe(0);
    await page.locator('[data-action="passwords-export"]').click();
    await page.locator(".dialog").getByRole("button", { name: "Сохранить в файл" }).click();
    await expect(page.locator(".page-toast")).toContainText("Сохранено паролей: 3 — velocity-passwords-1.csv");
    expect(errors).toEqual([]);
  });
});

test("search sends the query to the host and keeps focus for a bounded page", async ({ page }) => {
  const data = { ...defaults["passwords.list"], total: 501, matched: 501 };
  const errors = await open(page, { "passwords.list": data }, { section: "privacy" });
  const input = page.locator('[data-action="passwords-search"]');
  await expect(entries(page).first()).toBeVisible();
  await page.evaluate(() => {
    const data = window.__mock.fixtures["passwords.list"];
    data.matched = 1;
    data.passwords = data.passwords.slice(0, 1);
  });
  await input.fill("host query");
  await expect(entries(page)).toHaveCount(1);
  expect(await last(page, "passwords.list")).toEqual({ query: "host query" });
  await expect(input).toBeFocused();
  expect(errors).toEqual([]);
});
