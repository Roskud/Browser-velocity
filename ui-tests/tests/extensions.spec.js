// velocity://extensions: the list of extensions and installing one.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, extensionList, extensionOffer } = require("../mock-host");

async function open(page, overrides = {}, lang = "en") {
  const errors = collectErrors(page);
  await installMockHost(page, overrides);
  await page.goto(`/pages/extensions.html?theme=dark&lang=${lang}`);
  await expect.poll(() => page.evaluate(() => window.__mock.count("extensions.list"))).toBe(1);
  return errors;
}

const last = (page, cmd) => page.evaluate((cmd) => window.__mock.last(cmd), cmd);
const count = (page, cmd) => page.evaluate((cmd) => window.__mock.count(cmd), cmd);
const clone = (value) => JSON.parse(JSON.stringify(value));

/**
 * The host does not answer `cmds` until the test says so:
 * `window.__answer(index, data)` answers the index-th held call.
 */
async function holdAnswers(page, cmds) {
  await page.addInitScript((cmds) => {
    const post = window.ipc.postMessage;
    window.__held = [];
    window.ipc.postMessage = (text) => {
      const message = JSON.parse(text);
      if (!cmds.includes(message.cmd)) return post(text);
      window.__mock.token = message.t;
      window.__mock.calls.push({ cmd: message.cmd, args: message.args });
      window.__held.push(message);
    };
    window.__answer = (index, data) => {
      const message = window.__held[index];
      window["__vb_" + message.t]({ id: message.id, ok: true, data });
    };
  }, cmds);
}

/** A store's page asks for an extension, as the host tells the page. */
const storePageAsks = (page, offer) =>
  page.evaluate((offer) => {
    window.__mock.fixtures["extensions.take_offer"] = offer;
    window.__mock.emit("extensions.offer", null);
  }, offer);

test("the list says what each extension may do and offers what it can", async ({ page }) => {
  const errors = await open(page);
  const cards = page.locator(".ext-card");
  await expect(cards).toHaveCount(2);

  const blocker = cards.nth(0);
  await expect(blocker.locator(".ext-name")).toHaveText("uBlock Origin Lite");
  await expect(blocker.locator(".ext-version")).toHaveText("2026.1124.1811");
  await expect(blocker.locator(".ext-badge")).toHaveText("signature verified");
  // What it may do is shown on request, like the details of other browsers.
  await expect(blocker.locator(".ext-access")).toBeHidden();
  await blocker.locator('[data-action="details"]').click();
  await expect(blocker.locator(".ext-access")).toBeVisible();
  await expect(blocker.locator('[data-action="details"]')).toHaveAttribute("aria-expanded", "true");
  await expect(blocker.locator(".ext-access li").first()).toHaveText("Reads and changes data on all websites");
  await expect(blocker.locator(".ext-access")).toContainText("Can see, block and change network requests");
  // Permissions that need no warning are not listed by their API names.
  await expect(blocker.locator(".ext-access")).not.toContainText("alarms");
  await expect(blocker.locator(".ext-meta")).toContainText("Chrome Web Store");
  await expect(blocker.locator(".ext-meta .mono")).toHaveText("ddkjiahejlhfcafbddmgiahcphecmpfh");
  await blocker.locator('[data-action="options"]').click();
  expect(await last(page, "extensions.open")).toEqual({ id: "ddkjiahejlhfcafbddmgiahcphecmpfh", page: "options" });
  await blocker.locator('[data-action="popup"]').click();
  expect(await last(page, "extensions.open")).toEqual({ id: "ddkjiahejlhfcafbddmgiahcphecmpfh", page: "popup" });

  // An extension from an archive, switched off, with no pages of its own.
  const notes = cards.nth(1);
  await expect(notes).toHaveClass(/off/);
  await expect(notes.locator(".ext-badge")).toHaveText("unsigned");
  await notes.locator('[data-action="details"]').click();
  await expect(notes.locator(".ext-access li").first()).toHaveText("Reads and changes data on: *.example.com, mail.example");
  // What it may ask for later is said in words, not by its API name.
  await expect(notes.locator(".ext-access li.later")).toContainText("May ask for more later:");
  await expect(notes.locator(".ext-access li.later")).toContainText("Can read the browsing history the engine keeps");
  await expect(notes.locator(".ext-access")).not.toContainText("storage");
  await expect(notes.locator('[data-action="options"]')).toHaveCount(0);
  await notes.locator(".switch").click();
  expect(await last(page, "extensions.set_enabled")).toEqual({ id: "aaaabbbbccccddddeeeeffffgggghhhh", enabled: true });

  // Removing asks first.
  await expect(blocker.locator('[data-action="remove"]')).toHaveText("Remove");
  await expect(blocker.locator('[data-action="remove"]')).not.toHaveClass(/danger/);
  await blocker.locator('[data-action="remove"]').click();
  await expect(page.locator(".dialog-head")).toHaveText('Remove "uBlock Origin Lite"?');
  await expect(page.locator(".dialog-body")).toHaveText("The extension and its files will be deleted.");
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "extensions.remove")).toBe(0);
  await blocker.locator('[data-action="remove"]').click();
  await page.locator(".dialog").getByRole("button", { name: "Remove" }).click();
  expect(await last(page, "extensions.remove")).toEqual({ id: "ddkjiahejlhfcafbddmgiahcphecmpfh" });
  expect(errors).toEqual([]);
});

test("an extension from the store is shown before it is installed, and only a yes installs it", async ({ page }) => {
  const errors = await open(page);
  await page.locator('[data-action="from-store"]').click();
  // The address field is as tall as any other field.
  expect(await page.locator(".dialog input").evaluate((node) => node.offsetHeight)).toBe(32);
  await expect(page.locator('.dialog [data-action="fetch"]')).toHaveText("Next");
  const address = "https://chromewebstore.google.com/detail/dark-reader/eimadpbcbfnmbkopoojfekhnkhdbieeh";
  await page.locator(".dialog input").fill(`  ${address} `);
  await page.locator('.dialog [data-action="fetch"]').click();
  expect(await last(page, "extensions.fetch")).toEqual({ text: address });

  const offer = page.locator(".dialog .ext-offer");
  await expect(offer.locator(".ext-name")).toHaveText("Dark Reader");
  await expect(offer.locator(".ext-version")).toHaveText("4.9.135");
  await expect(offer.locator(".ext-badge")).toHaveText("signature verified");
  await expect(offer).toContainText("It will be able to:");
  await expect(offer.locator(".ext-access li").first()).toHaveText("Reads and changes data on all websites");
  await expect(offer).toContainText("Sees the addresses and titles of open pages");
  await expect(offer).toContainText("Files: 88");
  await expect(offer.locator(".mono")).toHaveText("eimadpbcbfnmbkopoojfekhnkhdbieeh");
  // Nothing was installed by looking.
  expect(await count(page, "extensions.install")).toBe(0);

  // No: the offer is dropped.
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  expect(await last(page, "extensions.discard")).toEqual({ ticket: "feedfacefeedfacefeedfacefeedface" });
  expect(await count(page, "extensions.install")).toBe(0);

  // Yes.
  await page.locator('[data-action="from-store"]').click();
  await page.locator(".dialog input").fill("eimadpbcbfnmbkopoojfekhnkhdbieeh");
  await page.locator('.dialog [data-action="fetch"]').click();
  await page.locator('.dialog [data-action="install"]').click();
  expect(await last(page, "extensions.install")).toEqual({ ticket: "feedfacefeedfacefeedfacefeedface" });
  await expect(page.locator(".page-toast")).toContainText('The extension "Dark Reader" is installed');
  expect(errors).toEqual([]);
});

test("an extension that asks to manage the proxy cannot be installed", async ({ page }) => {
  const offer = clone(extensionOffer);
  offer.assessment.blockers = ["proxy_permission"];
  offer.name = "Proxy switcher";
  const errors = await open(page, { "extensions.fetch": offer });
  await page.locator('[data-action="from-store"]').click();
  await page.locator(".dialog input").fill("eimadpbcbfnmbkopoojfekhnkhdbieeh");
  await page.locator('.dialog [data-action="fetch"]').click();
  const dialog = page.locator(".dialog");
  await expect(dialog).toContainText("This extension cannot be installed:");
  await expect(dialog.locator(".ext-access li.blocker")).toContainText("asks to manage the proxy settings");
  await expect(dialog.locator('[data-action="install"]')).toHaveCount(0);
  await dialog.getByRole("button", { name: "Close" }).click();
  expect(await count(page, "extensions.install")).toBe(0);
  expect(await count(page, "extensions.discard")).toBe(1);
  expect(errors).toEqual([]);
});

test("a package file is sent to the host in pieces, as it is", async ({ page }) => {
  // Bytes of every value, more than one piece of them.
  const bytes = Buffer.alloc(3 * 1024 + 7);
  for (let index = 0; index < bytes.length; index += 1) bytes[index] = (index * 31) % 256;
  const offer = clone(extensionOffer);
  offer.verified = false;
  offer.origin = "zip";
  offer.source = "";
  offer.replaces = { version: "4.9.100" };
  const errors = await open(page, {
    "extensions.upload_begin": { upload: "0123456789abcdef0123456789abcdef", piece_bytes: 1024 },
    "extensions.upload_end": offer,
  });
  await page.locator('input[type="file"]').setInputFiles({ name: "extension.zip", mimeType: "application/zip", buffer: bytes });

  const dialog = page.locator(".dialog");
  await expect(dialog).toContainText("Update the extension?");
  await expect(dialog).toContainText("Version 4.9.100 is installed — it will be replaced.");
  await expect(dialog.locator(".ext-badge")).toHaveText("unsigned");
  await expect(dialog.locator(".notice.warn")).toContainText("The package has no signature");

  const calls = await page.evaluate(() => window.__mock.calls.filter((call) => call.cmd.startsWith("extensions.upload")));
  expect(calls[0]).toEqual({ cmd: "extensions.upload_begin", args: { size: bytes.length } });
  const pieces = calls.filter((call) => call.cmd === "extensions.upload_piece");
  expect(pieces).toHaveLength(4);
  expect(pieces.every((piece) => piece.args.upload === "0123456789abcdef0123456789abcdef")).toBe(true);
  const sent = Buffer.concat(pieces.map((piece) => Buffer.from(piece.args.data, "base64")));
  expect(sent.equals(bytes)).toBe(true);
  expect(calls[calls.length - 1]).toEqual({ cmd: "extensions.upload_end", args: { upload: "0123456789abcdef0123456789abcdef" } });

  await dialog.locator('[data-action="install"]').click();
  expect(await last(page, "extensions.install")).toEqual({ ticket: "feedfacefeedfacefeedfacefeedface" });
  expect(errors).toEqual([]);
});

test("failures say what happened: the store, the package, the engine", async ({ page }) => {
  const list = clone(extensionList);
  list.extensions[0].problem = "Manifest is not valid (0x80004004)";
  list.restart_needed = true;
  list.running = false;
  const errors = await open(page, {
    "extensions.list": list,
    "extensions.fetch": { __error: { code: "extension_not_in_chrome_web_store", message: "x" } },
    "extensions.upload_end": { __error: { code: "extension_bad_signature", message: "x" } },
  });
  // A plain sentence about an extension the engine did not take; its own
  // words are only in the tooltip.
  const problem = page.locator(".ext-card").first().locator(".notice.danger");
  await expect(problem).toHaveText("This extension couldn't be started. Remove it and install it again.");
  await expect(problem.locator("[title]")).toHaveAttribute("title", "Manifest is not valid (0x80004004)");
  // Not running: its pages cannot be opened.
  await expect(page.locator(".ext-card").first().locator('[data-action="options"]')).toBeDisabled();
  // A restart is offered.
  await expect(page.locator(".notice.warn")).toContainText("Restart the browser to turn on extensions.");
  await page.locator(".notice.warn").getByRole("button", { name: "Restart now" }).click();
  expect(await count(page, "app.restart")).toBe(1);

  await page.locator('[data-action="from-store"]').click();
  await page.locator(".dialog input").fill("https://chromewebstore.google.com/detail/x/eimadpbcbfnmbkopoojfekhnkhdbieeh");
  await page.locator('.dialog [data-action="fetch"]').click();
  await expect(page.locator(".dialog .notice.danger")).toContainText("The Chrome Web Store has no such extension");
  // Still open: the address can be corrected, and fetched again.
  await expect(page.locator(".dialog input")).toBeEditable();
  await expect(page.locator('.dialog [data-action="fetch"]')).toBeEnabled();
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();

  await page.locator('input[type="file"]').setInputFiles({ name: "bad.crx", mimeType: "application/octet-stream", buffer: Buffer.from("Cr24 not really") });
  await expect(page.locator(".page-toast")).toContainText("The signature of the package does not verify");
  await expect(page.locator(".dialog")).toHaveCount(0);
  expect(errors.filter((error) => !/extensions\.(fetch|upload_end)/.test(error))).toEqual([]);
});

test("a failure the page has no words for says so plainly, not in the host's words", async ({ page }) => {
  const errors = await open(page, { "extensions.fetch": { __error: { code: "internal", message: "Gateway { port: 1 } failed: os error 10061" } } }, "ru");
  await page.locator('[data-action="from-store"]').click();
  await page.locator(".dialog input").fill("eimadpbcbfnmbkopoojfekhnkhdbieeh");
  await page.locator('.dialog [data-action="fetch"]').click();
  await expect(page.locator(".dialog .notice.danger")).toHaveText("Не удалось выполнить действие. Попробуйте ещё раз.");
  await expect(page.locator(".dialog")).not.toContainText("os error");
  expect(errors.filter((error) => !/extensions\.fetch/.test(error))).toEqual([]);
});

test("while a mandatory proxy waits for the restart, extensions are held back and the page says so", async ({ page }) => {
  const errors = await open(page);
  const blocker = page.locator(".ext-card").first();
  await expect(blocker.locator('[data-action="options"]')).toBeEnabled();
  await expect(page.locator('[data-action="from-store"]')).toBeEnabled();
  await expect(page.locator(".notice.warn")).toHaveCount(0);

  // The host lets the page know, and now answers that they are held back.
  const tell = (list) =>
    page.evaluate((list) => {
      window.__mock.fixtures["extensions.list"] = list;
      window.__mock.emit("extensions.changed", null);
    }, list);
  await tell({ ...clone(extensionList), held: true });
  await expect(page.locator(".notice.warn")).toContainText("Extensions are paused until you restart the browser");
  // Nothing new is given to the engine, and no page of an extension opens.
  await expect(page.locator('[data-action="from-store"]')).toBeDisabled();
  await expect(page.locator('[data-action="from-file"]')).toBeDisabled();
  await expect(page.locator('[data-action="from-store"]')).toHaveAttribute("title", /none can be added/);
  await expect(blocker.locator('[data-action="options"]')).toBeDisabled();
  await expect(blocker.locator('[data-action="popup"]')).toBeDisabled();
  // What the user chose is not changed by it: the switch still says "on".
  await expect(blocker.locator(".switch input")).toBeChecked();
  await expect(blocker).not.toHaveClass(/off/);
  await page.locator('[data-action="restart-held"]').click();
  expect(await count(page, "app.restart")).toBe(1);

  // Let go again.
  await tell(clone(extensionList));
  await expect(page.locator(".notice.warn")).toHaveCount(0);
  await expect(page.locator('[data-action="from-store"]')).toBeEnabled();
  await expect(page.locator('[data-action="from-store"]')).toHaveAttribute("title", "");
  await expect(blocker.locator('[data-action="options"]')).toBeEnabled();
  expect(errors).toEqual([]);
});

test("an install refused because extensions are held back says so", async ({ page }) => {
  const errors = await open(page, { "extensions.install": { __error: { code: "extension_held", message: "x" } } });
  await page.locator('[data-action="from-store"]').click();
  await page.locator(".dialog input").fill("eimadpbcbfnmbkopoojfekhnkhdbieeh");
  await page.locator('.dialog [data-action="fetch"]').click();
  await page.locator(".dialog").getByRole("button", { name: "Install" }).click();
  await expect(page.locator(".page-toast")).toContainText("While extensions are paused, none can be added");
  expect(errors.filter((error) => !/extensions\.install/.test(error))).toEqual([]);
});

test("a recommended extension installs from the store in one click", async ({ page }) => {
  const errors = await open(page);
  const vot = page.locator(".ext-recommended", { hasText: "Voice Over Translation" });
  await expect(vot).toBeVisible();
  // The privacy note is shown before anything is fetched.
  await expect(vot).toContainText("Yandex and VOT project servers");
  expect(await count(page, "extensions.fetch")).toBe(0);
  await vot.locator('[data-action="install-recommended"]').click();
  // From the store the recommended extensions are in.
  expect(await last(page, "extensions.fetch")).toEqual({ text: "dnioaagdjgpcokckfpokpndoblenmfcg", store: "chrome_web_store" });
  // The usual offer dialog opens; nothing is installed until the user agrees.
  await expect(page.locator(".dialog")).toContainText("Dark Reader");
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "extensions.install")).toBe(0);
  expect(errors).toEqual([]);
});

test("an extension a store page asked for is offered like any other", async ({ page }) => {
  // The page was opened for it: the offer is taken once, at the start, from
  // the store whose page asked.
  const errors = await open(page, { "extensions.take_offer": { id: "dnioaagdjgpcokckfpokpndoblenmfcg", store: "chrome_web_store" } });
  await expect.poll(() => last(page, "extensions.fetch")).toEqual({ text: "dnioaagdjgpcokckfpokpndoblenmfcg", store: "chrome_web_store" });
  await expect(page.locator(".dialog")).toContainText("Dark Reader");
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "extensions.install")).toBe(0);
  expect(await count(page, "extensions.take_offer")).toBe(1);

  // The page was already open: the host says there is an offer to take - a
  // page of Edge Add-ons this time.
  await storePageAsks(page, { id: "odfafepnkmbhccpbejgmiehpchacaeak", store: "edge_addons" });
  await expect.poll(() => last(page, "extensions.fetch")).toEqual({ text: "odfafepnkmbhccpbejgmiehpchacaeak", store: "edge_addons" });
  await expect(page.locator(".dialog")).toBeVisible();
  expect(errors).toEqual([]);
});

test("an extension of Edge Add-ons is fetched from its link and says where it came from", async ({ page }) => {
  const list = clone(extensionList);
  list.extensions[1].source = "edge_addons";
  list.extensions[1].origin = "crx";
  const offer = { ...clone(extensionOffer), id: "odfafepnkmbhccpbejgmiehpchacaeak", name: "uBlock Origin", source: "edge_addons", plain_http: true };
  const errors = await open(page, { "extensions.list": list, "extensions.fetch": offer }, "ru");
  // The list names the store of each.
  const cards = page.locator(".ext-card");
  await cards.nth(0).locator('[data-action="details"]').click();
  await cards.nth(1).locator('[data-action="details"]').click();
  await expect(cards.nth(0).locator(".ext-meta")).toContainText("Chrome Web Store · ");
  await expect(cards.nth(1).locator(".ext-meta")).toContainText("Microsoft Edge Add-ons · ");

  // The dialog takes a link to either store.
  await page.locator('[data-action="from-store"]').click();
  await expect(page.locator(".dialog-head")).toHaveText("Расширение из магазина");
  await expect(page.locator(".dialog .hint")).toContainText("Chrome Web Store или Microsoft Edge Add-ons");
  const link = "https://microsoftedge.microsoft.com/addons/detail/ublock-origin/odfafepnkmbhccpbejgmiehpchacaeak";
  await page.locator(".dialog input").fill(link);
  await page.locator('.dialog [data-action="fetch"]').click();
  expect(await last(page, "extensions.fetch")).toEqual({ text: link });
  // The offer says which store it was found in, and that Microsoft handed
  // the package out without encryption and how it was checked.
  const dialog = page.locator(".dialog");
  await expect(dialog.locator(".ext-meta")).toContainText("Microsoft Edge Add-ons · Файлов: 88");
  await expect(dialog.locator(".notice.info")).toHaveText(
    "Microsoft раздаёт этот пакет без шифрования, поэтому сеть или прокси по пути могут видеть, что загружается. Velocity проверил пакет: его контрольная сумма совпала с той, что магазин сообщил по защищённому соединению, а подпись подтверждает, что это то самое расширение."
  );
  await dialog.locator('[data-action="install"]').click();
  expect(await last(page, "extensions.install")).toEqual({ ticket: "feedfacefeedfacefeedfacefeedface" });
  expect(errors).toEqual([]);
});

test("a package that came over a secure connection, or from a file, says nothing about encryption", async ({ page }) => {
  const fromFile = { ...clone(extensionOffer), source: "", origin: "zip", verified: false, plain_http: false };
  const errors = await open(page, { "extensions.upload_end": fromFile });
  await page.locator('[data-action="from-store"]').click();
  await page.locator(".dialog input").fill("eimadpbcbfnmbkopoojfekhnkhdbieeh");
  await page.locator('.dialog [data-action="fetch"]').click();
  await expect(page.locator(".dialog .ext-meta")).toContainText("Chrome Web Store · Files: 88");
  await expect(page.locator(".dialog .notice")).toHaveCount(0);
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  await page.locator('input[type="file"]').setInputFiles({ name: "notes.zip", mimeType: "application/zip", buffer: Buffer.from("PK zip") });
  await expect(page.locator(".dialog .ext-meta")).toContainText("from a file · Files: 88");
  await expect(page.locator(".dialog .notice.info")).toHaveCount(0);
  await expect(page.locator(".dialog .notice.warn")).toContainText("The package has no signature");
  expect(errors).toEqual([]);
});

test("what the stores do not have, and what cannot be fetched, is said in words that fit", async ({ page }) => {
  const errors = await open(page, {}, "ru");
  const cases = [
    ["extension_other_store", "Расширения загружаются только из Chrome Web Store и Microsoft Edge Add-ons. Найдите это расширение там."],
    ["extension_not_in_stores", "Расширения с таким идентификатором нет ни в Chrome Web Store, ни в Microsoft Edge Add-ons."],
    ["extension_not_in_edge_addons", "В Microsoft Edge Add-ons нет этого расширения или его версии для этого браузера."],
    ["extension_not_in_chrome_web_store", "В Chrome Web Store нет этого расширения или его версии для этого браузера."],
    ["extension_bad_reference", "Это не адрес страницы расширения в Chrome Web Store или Microsoft Edge Add-ons и не идентификатор расширения."],
    ["extension_store_answer", "Магазин ответил не так, как ожидалось, и пакет не загружен. Попробуйте позже."],
    ["download_mismatch", "Загруженный пакет не совпал с контрольной суммой, которую сообщил магазин: он повреждён или подменён по пути. Расширение не установлено."],
    ["download_not_secure", "Магазин направил загрузку на адрес без защищённого соединения. Такой адрес не используется, пакет не загружен."],
  ];
  await page.locator('[data-action="from-store"]').click();
  for (const [code, text] of cases) {
    await page.evaluate((code) => (window.__mock.fixtures["extensions.fetch"] = { __error: { code, message: "the host's own words" } }), code);
    await page.locator(".dialog input").fill("odfafepnkmbhccpbejgmiehpchacaeak");
    await page.locator('.dialog [data-action="fetch"]').click();
    await expect(page.locator(".dialog .notice.danger")).toHaveText(text);
  }
  await expect(page.locator(".dialog")).not.toContainText("the host's own words");
  expect(errors.filter((error) => !/extensions\.fetch/.test(error))).toEqual([]);
});

test("while the dialog fetches a package, a store page's offer waits and is taken after", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page);
  await holdAnswers(page, ["extensions.fetch"]);
  await page.goto("/pages/extensions.html?theme=dark&lang=en");
  await expect.poll(() => count(page, "extensions.take_offer")).toBe(1);
  await page.locator('[data-action="from-store"]').click();
  await page.locator(".dialog input").fill("https://chromewebstore.google.com/detail/dark-reader/eimadpbcbfnmbkopoojfekhnkhdbieeh");
  await page.locator('.dialog [data-action="fetch"]').click();
  await expect.poll(() => count(page, "extensions.fetch")).toBe(1);
  // One package at a time: the buttons wait, the dialog shows the progress.
  await expect(page.locator('[data-action="from-store"]')).toBeDisabled();
  await expect(page.locator('[data-action="from-file"]')).toBeDisabled();
  await expect(page.locator(".content > .ext-body > .ext-progress")).toHaveCount(0);
  await expect(page.locator(".dialog .ext-progress")).toContainText("Fetching the package…");
  // Nothing to press again meanwhile.
  await expect(page.locator('.dialog [data-action="fetch"]')).toBeDisabled();
  await expect(page.locator(".dialog input")).toBeDisabled();
  // A store's page asks meanwhile: its offer is not taken (taking it would
  // hand it over), and nothing else is fetched.
  await storePageAsks(page, { id: "ddkjiahejlhfcafbddmgiahcphecmpfh", store: "chrome_web_store" });
  await page.waitForTimeout(300);
  expect(await count(page, "extensions.take_offer")).toBe(1);
  expect(await count(page, "extensions.fetch")).toBe(1);

  // The first one arrives and is decided; then the waiting one is taken.
  await page.evaluate((offer) => window.__answer(0, offer), extensionOffer);
  await expect(page.locator(".dialog-backdrop")).toHaveCount(1);
  await expect(page.locator(".dialog .ext-name")).toHaveText("Dark Reader");
  expect(await count(page, "extensions.take_offer")).toBe(1);
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  await expect.poll(() => count(page, "extensions.take_offer")).toBe(2);
  await expect.poll(() => count(page, "extensions.fetch")).toBe(2);
  expect(await last(page, "extensions.fetch")).toEqual({ text: "ddkjiahejlhfcafbddmgiahcphecmpfh", store: "chrome_web_store" });
  await page.evaluate((offer) => window.__answer(1, { ...offer, ticket: "0123456789abcdef0123456789abcdef", name: "uBlock Origin Lite" }), extensionOffer);
  await expect(page.locator(".dialog .ext-name")).toHaveText("uBlock Origin Lite");
  await expect(page.locator(".dialog-backdrop")).toHaveCount(1);
  await page.locator('.dialog [data-action="install"]').click();
  expect(await last(page, "extensions.install")).toEqual({ ticket: "0123456789abcdef0123456789abcdef" });
  expect(errors).toEqual([]);
});

test("while a file is read, a store page's offer is not consumed but taken after", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page);
  await holdAnswers(page, ["extensions.upload_end"]);
  await page.goto("/pages/extensions.html?theme=dark&lang=en");
  await expect.poll(() => count(page, "extensions.take_offer")).toBe(1);
  await page.locator('input[type="file"]').setInputFiles({ name: "a.crx", mimeType: "application/octet-stream", buffer: Buffer.from("Cr24 bytes") });
  await expect.poll(() => count(page, "extensions.upload_end")).toBe(1);
  await storePageAsks(page, { id: "ddkjiahejlhfcafbddmgiahcphecmpfh", store: "chrome_web_store" });
  await page.waitForTimeout(300);
  expect(await count(page, "extensions.take_offer")).toBe(1);
  // The list changed meanwhile too: it is read again once the work is done.
  await page.evaluate(() => window.__mock.emit("extensions.changed", null));
  await page.waitForTimeout(100);
  expect(await count(page, "extensions.list")).toBe(1);

  await page.evaluate((offer) => window.__answer(0, offer), extensionOffer);
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  await expect.poll(() => count(page, "extensions.take_offer")).toBe(2);
  await expect.poll(() => last(page, "extensions.fetch")).toEqual({ text: "ddkjiahejlhfcafbddmgiahcphecmpfh", store: "chrome_web_store" });
  await expect.poll(() => count(page, "extensions.list")).toBe(2);
  await expect(page.locator(".dialog")).toContainText("Dark Reader");
  expect(errors).toEqual([]);
});

test("a read the host could not start says so and lets the page go on", async ({ page }) => {
  // What the host answers when no thread can be started for the work.
  const errors = await open(page, { "extensions.upload_end": { __error: { code: "internal", message: "no thread could be started for the work" } } }, "ru");
  await page.locator('input[type="file"]').setInputFiles({ name: "a.crx", mimeType: "application/octet-stream", buffer: Buffer.from("Cr24 bytes") });
  await expect(page.locator(".page-toast")).toContainText("Не удалось выполнить действие. Попробуйте ещё раз.");
  await expect(page.locator(".ext-progress")).toHaveCount(0);
  await expect(page.locator('[data-action="from-file"]')).toBeEnabled();
  await expect(page.locator('[data-action="from-store"]')).toBeEnabled();
  await expect(page.locator(".page-toast")).not.toContainText("thread");
  expect(errors.filter((error) => !/extensions\.upload_end/.test(error))).toEqual([]);
});

test("with no offer waiting, opening the page fetches nothing", async ({ page }) => {
  const errors = await open(page);
  await expect.poll(() => count(page, "extensions.take_offer")).toBe(1);
  expect(await count(page, "extensions.fetch")).toBe(0);
  await expect(page.locator(".dialog")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("a recommended extension being fetched says so on its own button", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page);
  // The store does not answer yet.
  await page.addInitScript(() => {
    const post = window.ipc.postMessage;
    window.ipc.postMessage = (text) => {
      const message = JSON.parse(text);
      if (message.cmd === "extensions.fetch") {
        window.__mock.token = message.t;
        window.__mock.calls.push({ cmd: message.cmd, args: message.args });
        return;
      }
      post(text);
    };
  });
  await page.goto("/pages/extensions.html?theme=dark&lang=en");
  const install = page.locator('[data-action="install-recommended"]');
  await install.click();
  await expect(install).toBeDisabled();
  await expect(install).toHaveText("Downloading…");
  await expect(install.locator(".spinner")).toBeVisible();
  // Nothing else is started meanwhile, and no line of progress elsewhere.
  await expect(page.locator('[data-action="from-store"]')).toBeDisabled();
  await expect(page.locator('[data-action="from-file"]')).toBeDisabled();
  await expect(page.locator(".ext-progress")).toHaveCount(0);
  expect(await count(page, "extensions.fetch")).toBe(1);
  expect(errors).toEqual([]);
});

test("a recommended extension that is already installed is not offered again", async ({ page }) => {
  const list = clone(extensionList);
  list.extensions[0].id = "dnioaagdjgpcokckfpokpndoblenmfcg";
  const errors = await open(page, { "extensions.list": list });
  await expect(page.locator(".ext-recommended")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("what an extension says about itself is shown as text", async ({ page }) => {
  const list = clone(extensionList);
  list.extensions[0].name = '<img src=x onerror="window.__owned = 1">';
  list.extensions[0].description = "<script>window.__owned = 1</script>";
  list.extensions[0].assessment.sites = { kind: "listed", hosts: ["<b>bold</b>"] };
  list.extensions[0].assessment.optional = ["constructor", "<i>x</i>"];
  list.extensions[0].assessment.warnings = ["something_new"];
  const errors = await open(page, { "extensions.list": list });
  const card = page.locator(".ext-card").first();
  await card.locator('[data-action="details"]').click();
  await expect(card.locator(".ext-name")).toHaveText('<img src=x onerror="window.__owned = 1">');
  await expect(card.locator(".ext-description")).toHaveText("<script>window.__owned = 1</script>");
  await expect(card.locator(".ext-access")).toContainText("<b>bold</b>");
  // Optional permissions this page has no words for are summed up in words.
  await expect(card.locator(".ext-access")).toContainText("May ask for more permissions later");
  // A warning this page has no words for is named by its code.
  await expect(card.locator(".ext-access")).toContainText("something_new");
  expect(await page.evaluate(() => window.__owned)).toBeUndefined();
  expect(await card.locator("img, script, b").count()).toBe(0);
  expect(errors).toEqual([]);
});

test("with nothing installed the page says how to add one, in Russian too", async ({ page }) => {
  const empty = { ...clone(extensionList), extensions: [], supported: false };
  const errors = await open(page, { "extensions.list": empty }, "ru");
  await expect(page.locator(".empty-state")).toContainText("Расширений нет");
  await expect(page.locator(".notice")).toContainText("Расширения работают только в Windows.");
  await expect(page.locator(".ext-footnote")).toContainText("Расширения, которые управляют прокси, не устанавливаются.");
  await expect(page.locator('[data-action="from-store"]')).toContainText("Из магазина");
  await expect(page.locator(".empty-state")).toContainText("из Chrome Web Store или Microsoft Edge Add-ons");
  expect(errors).toEqual([]);
});

test("an extension is shown on the toolbar or not from its card, which stays as it is", async ({ page }) => {
  const errors = await open(page, { "extensions.pin": { pinned: false } });
  const cards = page.locator(".ext-card");
  const blocker = cards.nth(0);
  const box = blocker.locator('[data-action="pin"]');
  await expect(blocker.locator(".ext-on-toolbar")).toHaveText("Show on toolbar");
  await expect(box).toBeChecked();
  await expect(box).toBeEnabled();
  // One that is switched off has nothing to show.
  const off = cards.nth(1).locator('[data-action="pin"]');
  await expect(off).not.toBeChecked();
  await expect(off).toBeDisabled();

  // The card is not drawn anew: its details stay open.
  await blocker.locator('[data-action="details"]').click();
  await box.click();
  expect(await last(page, "extensions.pin")).toEqual({ id: "ddkjiahejlhfcafbddmgiahcphecmpfh", pinned: false });
  await expect(box).not.toBeChecked();
  await expect(box).toBeEnabled();
  await expect(blocker.locator(".ext-access")).toBeVisible();
  expect(await count(page, "extensions.list")).toBe(1);
  // The box says what the host answered.
  await page.evaluate(() => (window.__mock.fixtures["extensions.pin"] = { pinned: false }));
  await box.click();
  expect(await last(page, "extensions.pin")).toEqual({ id: "ddkjiahejlhfcafbddmgiahcphecmpfh", pinned: true });
  await expect(box).not.toBeChecked();
  // A refusal leaves it as it was, and says so.
  await page.evaluate(() => (window.__mock.fixtures["extensions.pin"] = { __error: { code: "internal", message: "x" } }));
  await box.click();
  await expect(page.locator(".page-toast")).toContainText("Something went wrong. Try again.");
  await expect(box).not.toBeChecked();
  expect(await count(page, "extensions.pin")).toBe(3);

  // Switched on, it can be shown again (the page reloads its list).
  await page.evaluate(() => {
    const list = JSON.parse(JSON.stringify(window.__mock.fixtures["extensions.list"]));
    list.extensions[1].enabled = true;
    window.__mock.fixtures["extensions.list"] = list;
    window.__mock.emit("extensions.changed", null);
  });
  await expect(off).toBeEnabled();
  // The footnote says where extensions are now.
  await expect(page.locator(".ext-footnote")).toContainText("Pinned extensions are shown on the toolbar; the rest are in the Extensions menu (the puzzle icon).");
  expect(errors).toEqual([]);
});

test("the toolbar box and its note speak Russian", async ({ page }) => {
  const errors = await open(page, {}, "ru");
  await expect(page.locator(".ext-card").first().locator(".ext-on-toolbar")).toHaveText("Показывать на панели");
  await expect(page.locator(".ext-footnote")).toContainText("Закреплённые расширения показываются на панели инструментов, остальные — в меню «Расширения» (значок пазла).");
  expect(errors).toEqual([]);
});
