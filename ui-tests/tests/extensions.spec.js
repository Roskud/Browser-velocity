// velocity://extensions: the list of extensions and installing one.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults, extensionList, extensionOffer } = require("../mock-host");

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
 * `window.__answer(index, data)` answers the index-th held call, and
 * `window.__refuse(index, error)` answers it with an error.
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
    window.__refuse = (index, error) => {
      const message = window.__held[index];
      window["__vb_" + message.t]({ id: message.id, ok: false, error });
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

for (const theme of ["light", "dark"]) {
  test(`disabled-extension names and descriptions stay readable in ${theme}`, async ({ page }) => {
    const list = clone(extensionList);
    list.extensions[1].description = "Keeps short notes.";
    await installMockHost(page, {
      "extensions.list": list,
      "page.init": { ...defaults["page.init"], ui: { ...defaults["page.init"].ui, theme } },
    });
    await page.goto(`/pages/extensions.html?theme=${theme}&lang=en`);
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    const card = page.locator(".ext-card.off");
    await expect(card.locator(".ext-description")).toHaveText("Keeps short notes.");
    const ratios = await card.evaluate(node => {
      const channels = color => color.match(/[\d.]+/g).slice(0, 3).map(Number);
      const luminance = rgb => rgb.map(c => c / 255)
        .map(c => c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4)
        .reduce((sum, c, i) => sum + c * [0.2126, 0.7152, 0.0722][i], 0);
      const surface = channels(getComputedStyle(node).backgroundColor);
      return [".ext-name", ".ext-description"].map(selector => {
        const { color, opacity } = getComputedStyle(node.querySelector(selector));
        const blended = channels(color).map((c, i) => c * opacity + surface[i] * (1 - opacity));
        const [low, high] = [luminance(blended), luminance(surface)].sort((a, b) => a - b);
        return (high + 0.05) / (low + 0.05);
      });
    });
    for (const ratio of ratios) expect(ratio).toBeGreaterThanOrEqual(4.5);
  });
}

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

test("updates are asked of the store on request, and one is fetched and offered like any install", async ({ page }) => {
  const errors = await open(page, {
    "extensions.check_updates": { checked: 1, updates: [{ id: "ddkjiahejlhfcafbddmgiahcphecmpfh", version: "2026.1201.0900" }] },
  });
  // Nothing is asked of the store until the user asks.
  expect(await count(page, "extensions.check_updates")).toBe(0);
  await page.locator('[data-action="check-updates"]').click();
  await expect(page.locator(".page-toast")).toContainText("Updates: 1");
  const card = page.locator('.ext-card[data-id="ddkjiahejlhfcafbddmgiahcphecmpfh"]');
  await expect(card.locator(".ext-update")).toContainText("Version 2026.1201.0900 is available");
  // An extension from a file has none to offer.
  await expect(page.locator('.ext-card[data-id="aaaabbbbccccddddeeeeffffgggghhhh"] .ext-update')).toHaveCount(0);
  // Updating is fetching it again from its store: its permissions are shown first.
  await card.locator('[data-action="update"]').click();
  expect(await last(page, "extensions.fetch")).toEqual({ text: "ddkjiahejlhfcafbddmgiahcphecmpfh", store: "chrome_web_store" });
  await expect(page.locator(".dialog .ext-offer")).toBeVisible();
  expect(await count(page, "extensions.install")).toBe(0);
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
  // The engine's own English goes to the log, not to the page.
  await expect(problem.locator("[title]")).toHaveCount(0);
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

test("while a manual permission review is open, a store offer waits", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page);
  await holdAnswers(page, ["extensions.fetch"]);
  await page.goto("/pages/extensions.html?theme=dark&lang=en");
  await expect.poll(() => count(page, "extensions.take_offer")).toBe(1);
  await page.locator('[data-action="from-store"]').click();
  await page.locator(".dialog input").fill("eimadpbcbfnmbkopoojfekhnkhdbieeh");
  await page.locator('.dialog [data-action="fetch"]').click();
  await expect.poll(() => count(page, "extensions.fetch")).toBe(1);
  await page.evaluate(offer => window.__answer(0, offer), extensionOffer);
  await expect(page.locator(".dialog .ext-name")).toHaveText("Dark Reader");

  const id = "ddkjiahejlhfcafbddmgiahcphecmpfh";
  await storePageAsks(page, { id, store: "chrome_web_store" });
  expect(await count(page, "extensions.take_offer")).toBe(1);
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  await expect.poll(() => count(page, "extensions.take_offer")).toBe(2);
  await expect.poll(() => count(page, "extensions.fetch")).toBe(2);
  expect(await last(page, "extensions.fetch")).toEqual({ text: id, store: "chrome_web_store" });
  await page.evaluate(offer => window.__answer(1, offer), { ...extensionOffer, id, name: "Second extension" });
  await expect(page.locator(".dialog-backdrop")).toHaveCount(1);
  await expect(page.locator(".dialog .ext-name")).toHaveText("Second extension");
  expect(errors).toEqual([]);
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

// ---- The extensions of another browser, handed over by settings ----------------

/** What settings handed over from Edge (`extensions.take_import`). */
const BATCH = {
  browser: "Microsoft Edge",
  items: [
    { id: "odfafepnkmbhccpbejgmiehpchacaeak", name: "uBlock Origin", version: "1.68.0", store: "edge_addons", enabled: true, pinned: true },
    { id: "nngceckbapebfimnlniiiahkandclblb", name: "Bitwarden", version: "2026.10.1", store: "chrome_web_store", enabled: false, pinned: false },
    { id: "kbfnbcaeplbcioakkpcpgfkobkghlhen", name: "Gone from the store", version: "1.0", store: "chrome_web_store", enabled: true, pinned: false },
    { id: "defghijklmnopabcdefghijklmnopabc", name: "Proxy switcher", version: "5.1", store: "chrome_web_store", enabled: true, pinned: false },
    { id: "abcdefghijklmnopabcdefghijklmnop", name: "my-extension", version: "", store: "unpacked", enabled: true, pinned: false },
  ],
};

/** The offer the host would make of each extension of the batch. */
function batchOffers() {
  const offer = (id, name, extra) => ({ ...clone(extensionOffer), id, name, ticket: `${id.slice(0, 16)}${"0".repeat(16)}`, ...extra });
  const blocked = offer("defghijklmnopabcdefghijklmnopabc", "Proxy switcher", {});
  blocked.assessment.blockers = ["proxy_permission"];
  return {
    odfafepnkmbhccpbejgmiehpchacaeak: offer("odfafepnkmbhccpbejgmiehpchacaeak", "uBlock Origin", { source: "edge_addons", plain_http: true }),
    nngceckbapebfimnlniiiahkandclblb: offer("nngceckbapebfimnlniiiahkandclblb", "Bitwarden", {}),
    kbfnbcaeplbcioakkpcpgfkobkghlhen: { __error: { code: "extension_not_in_chrome_web_store", message: "the store has no such extension" } },
    defghijklmnopabcdefghijklmnopabc: blocked,
  };
}

/**
 * The host answers each `extensions.fetch` by the identifier asked for, and
 * holds the answers back while `window.__holdFetch` is set.
 */
async function fetchById(page, byId) {
  await page.addInitScript((byId) => {
    const post = window.ipc.postMessage;
    window.__fetchQueue = [];
    window.ipc.postMessage = (text) => {
      const message = JSON.parse(text);
      if (message.cmd !== "extensions.fetch") return post(text);
      window.__mock.token = message.t;
      window.__mock.calls.push({ cmd: message.cmd, args: message.args });
      const answer = () => {
        const reply = byId[message.args.text];
        const receive = window["__vb_" + message.t];
        if (reply && reply.__error) receive({ id: message.id, ok: false, error: reply.__error });
        else receive({ id: message.id, ok: true, data: reply || null });
      };
      if (window.__holdFetch) window.__fetchQueue.push(answer);
      else setTimeout(answer, 0);
    };
    window.__releaseFetch = () => {
      window.__holdFetch = false;
      for (const answer of window.__fetchQueue.splice(0)) answer();
    };
  }, byId);
}

async function openWithBatch(page, overrides = {}, lang = "ru") {
  const errors = collectErrors(page);
  await installMockHost(page, { "extensions.take_import": BATCH, ...overrides });
  await fetchById(page, batchOffers());
  await page.goto(`/pages/extensions.html?theme=dark&lang=${lang}`);
  return errors;
}

test("another browser's extensions are fetched one at a time, reviewed once, and installed as they were", async ({ page }) => {
  const installed = {
    ...clone(extensionList),
    installed: [
      { ticket: "odfafepnkmbhccpb0000000000000000", id: "odfafepnkmbhccpbejgmiehpchacaeak" },
      { ticket: "nngceckbapebfimn0000000000000000", id: "nngceckbapebfimnlniiiahkandclblb" },
    ],
    failed: [],
  };
  const errors = await openWithBatch(page, { "extensions.install_many": installed });
  // Taken once, and the stores' ones fetched in turn from their store.
  await expect.poll(() => count(page, "extensions.fetch")).toBe(4);
  const fetches = await page.evaluate(() => window.__mock.calls.filter((call) => call.cmd === "extensions.fetch").map((call) => call.args));
  expect(fetches).toEqual([
    { text: "odfafepnkmbhccpbejgmiehpchacaeak", store: "edge_addons" },
    { text: "nngceckbapebfimnlniiiahkandclblb", store: "chrome_web_store" },
    { text: "kbfnbcaeplbcioakkpcpgfkobkghlhen", store: "chrome_web_store" },
    { text: "defghijklmnopabcdefghijklmnopabc", store: "chrome_web_store" },
  ]);
  expect(await count(page, "extensions.take_import")).toBe(1);
  // Nothing is read from the unpacked one's folder unless asked.
  expect(await count(page, "extensions.import_folder")).toBe(0);

  // One review of all of them.
  const dialog = page.locator(".dialog");
  await expect(page.locator(".dialog-head")).toHaveText("Расширения из Microsoft Edge");
  await expect(dialog.locator(".ext-import-item")).toHaveCount(4);
  const item = (id) => dialog.locator(`.ext-import-item[data-id="${id}"]`);
  const ublock = item("odfafepnkmbhccpbejgmiehpchacaeak");
  await expect(ublock.locator(".ext-name")).toHaveText("uBlock Origin");
  await expect(ublock.locator("input")).toBeChecked();
  await expect(ublock.locator(".ext-access li").first()).toHaveText("Читает и изменяет данные на всех сайтах");
  await expect(ublock.locator(".ext-meta")).toContainText("Microsoft Edge Add-ons");
  // Off in Edge: it will be installed off.
  const bitwarden = item("nngceckbapebfimnlniiiahkandclblb");
  await expect(bitwarden.locator("input")).toBeChecked();
  await expect(bitwarden).toContainText("Выключено в Microsoft Edge — будет установлено выключенным.");
  // What cannot be installed is shown with why, and cannot be chosen.
  const proxy = item("defghijklmnopabcdefghijklmnopabc");
  await expect(proxy.locator("input")).not.toBeChecked();
  await expect(proxy.locator("input")).toBeDisabled();
  await expect(proxy.locator(".ext-access li.blocker")).toContainText("управлять настройками прокси");
  // The unpacked one: explained, not chosen.
  const folder = item("abcdefghijklmnopabcdefghijklmnop");
  await expect(folder.locator("input")).not.toBeChecked();
  await expect(folder).toContainText("Распакованное расширение (режим разработчика)");
  // What could not be fetched, and why, in the page's words.
  await expect(dialog.locator(".ext-import-failed")).toContainText("Gone from the store: В Chrome Web Store нет этого расширения или его версии для этого браузера.");
  await expect(dialog).not.toContainText("the store has no such extension");
  // Microsoft handed one out without encryption: said once.
  await expect(dialog.locator(".notice.info")).toHaveCount(1);
  expect(await count(page, "extensions.install")).toBe(0);
  expect(await count(page, "extensions.install_many")).toBe(0);

  await dialog.locator('[data-action="install-chosen"]').click();
  await expect.poll(() => count(page, "extensions.install_many")).toBe(1);
  expect(await last(page, "extensions.install_many")).toEqual({
    offers: [
      { ticket: "odfafepnkmbhccpb0000000000000000", enabled: true, pinned: true },
      { ticket: "nngceckbapebfimn0000000000000000", enabled: false, pinned: false },
    ],
  });
  // The offer that could not be installed is not kept waiting.
  expect(await last(page, "extensions.discard")).toEqual({ ticket: "defghijklmnopabc0000000000000000" });
  // The page says what came of it.
  const report = page.locator('[data-report="import"]');
  await expect(report).toContainText("Расширения из Microsoft Edge: установлено 2 из 5.");
  await expect(report).toContainText("Не установлено — Gone from the store: В Chrome Web Store нет этого расширения");
  await expect(report).toContainText("Установлены выключенными, как были в Microsoft Edge: Bitwarden.");
  await expect(report).toContainText("Не выбраны: Proxy switcher, my-extension.");
  expect(errors.filter((error) => !/extensions\.fetch/.test(error))).toEqual([]);
});

test("the progress names each extension, and the rest can be left", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page, { "extensions.take_import": BATCH });
  await fetchById(page, batchOffers());
  await page.addInitScript(() => (window.__holdFetch = true));
  await page.goto("/pages/extensions.html?theme=dark&lang=ru");
  const progress = page.locator(".ext-progress");
  await expect(progress).toContainText("Загрузка 1 из 4: uBlock Origin");
  // One package at a time: nothing else can be started meanwhile.
  await expect(page.locator('[data-action="from-store"]')).toBeDisabled();
  await expect(page.locator('[data-action="from-file"]')).toBeDisabled();
  await page.locator('[data-action="import-stop"]').click();
  await expect(page.locator('[data-action="import-stop"]')).toBeDisabled();
  await page.evaluate(() => window.__releaseFetch());
  // The one under way arrives; the rest are not fetched.
  await expect(page.locator(".dialog .ext-import-item")).toHaveCount(2);
  expect(await count(page, "extensions.fetch")).toBe(1);
  await expect(page.locator(".dialog .ext-import-failed")).toContainText("Bitwarden: загрузка остановлена");
  // No: everything fetched is let go, and nothing is installed.
  await page.locator(".dialog").getByRole("button", { name: "Отмена" }).click();
  expect(await count(page, "extensions.install_many")).toBe(0);
  const discarded = await page.evaluate(() => window.__mock.calls.filter((call) => call.cmd === "extensions.discard").map((call) => call.args.ticket));
  expect(discarded).toEqual(["odfafepnkmbhccpb0000000000000000"]);
  await expect(page.locator('[data-report="import"]')).toContainText("Расширения из Microsoft Edge не установлены.");
  expect(errors).toEqual([]);
});

test("an unpacked extension is read from its folder only when ticked, and installed unsigned", async ({ page }) => {
  const folderOffer = { ...clone(extensionOffer), id: "pponmlkjihgfedcbaponmlkjihgfedcb", name: "My extension", ticket: "f01de4f01de4f01de4f01de4f01de4ff", verified: false, origin: "folder", source: "" };
  const errors = await openWithBatch(page, {
    "extensions.take_import": { browser: "Google Chrome", items: [BATCH.items[4]] },
    "extensions.import_folder": folderOffer,
    "extensions.install_many": { ...clone(extensionList), installed: [{ ticket: folderOffer.ticket, id: folderOffer.id }], failed: [] },
  });
  const dialog = page.locator(".dialog");
  await expect(dialog.locator(".ext-import-item")).toHaveCount(1);
  expect(await count(page, "extensions.fetch")).toBe(0);
  // Nothing chosen: nothing to install.
  await expect(dialog.locator('[data-action="install-chosen"]')).toBeDisabled();
  await dialog.locator(".ext-import-item input").check();
  await expect.poll(() => last(page, "extensions.import_folder")).toEqual({ id: "abcdefghijklmnopabcdefghijklmnop" });
  // What the copy is and asks for, and that it has no signature.
  await expect(dialog.locator(".ext-import-item .ext-badge")).toHaveText("без подписи");
  await expect(dialog.locator(".ext-import-item .notice.warn")).toContainText("У пакета нет подписи");
  await expect(dialog.locator(".ext-import-item .ext-meta")).toContainText("из папки");
  await expect(dialog.locator(".ext-import-item input")).toBeChecked();
  await dialog.locator('[data-action="install-chosen"]').click();
  await expect.poll(() => last(page, "extensions.install_many")).toEqual({ offers: [{ ticket: folderOffer.ticket, enabled: true, pinned: false }] });
  await expect(page.locator('[data-report="import"]')).toContainText("Расширения из Google Chrome: установлено 1 из 1.");
  expect(errors).toEqual([]);
});

test("an unpacked extension ticked from the keyboard keeps the focus while its folder is read, and a read that failed can be tried again", async ({ page }) => {
  const folderOffer = { ...clone(extensionOffer), id: "pponmlkjihgfedcbaponmlkjihgfedcb", name: "My extension", ticket: "f01de4f01de4f01de4f01de4f01de4ff", verified: false, origin: "folder", source: "" };
  const errors = collectErrors(page);
  await installMockHost(page, {
    "extensions.take_import": { browser: "Google Chrome", items: [BATCH.items[4]] },
    "extensions.install_many": { ...clone(extensionList), installed: [{ ticket: folderOffer.ticket, id: folderOffer.id, replaced: false }], failed: [] },
  });
  await holdAnswers(page, ["extensions.import_folder"]);
  await page.goto("/pages/extensions.html?theme=dark&lang=en");
  const dialog = page.locator(".dialog");
  const box = dialog.locator(".ext-import-item input");
  await expect(box).toBeVisible();
  await box.focus();
  await page.keyboard.press("Space");
  await expect.poll(() => count(page, "extensions.import_folder")).toBe(1);
  // While the folder is read the box is busy, not disabled: a disabled box
  // would lose the focus to the page.
  await expect(dialog.locator(".ext-import-item .ext-progress")).toContainText("Reading the folder…");
  await expect(box).toBeEnabled();
  await expect(box).toHaveAttribute("aria-busy", "true");
  await expect(box).toBeFocused();
  // The read fails (the folder was moved meanwhile, say): the box is not
  // ticked, says why, and is still there to be ticked again.
  await page.evaluate(() => window.__refuse(0, { code: "extension_folder_missing", message: "the folder of the extension is not there any more" }));
  await expect(dialog.locator(".ext-import-item .notice.danger")).toHaveText("The extension's folder was not found: it was moved or deleted.");
  await expect(box).not.toBeChecked();
  await expect(box).toBeEnabled();
  await expect(box).not.toHaveAttribute("aria-busy", "true");
  await expect(box).toBeFocused();
  await expect(dialog.locator('[data-action="install-chosen"]')).toBeDisabled();
  // Ticked again, it is read again.
  await page.keyboard.press("Space");
  await expect.poll(() => count(page, "extensions.import_folder")).toBe(2);
  await expect(box).toBeFocused();
  await page.evaluate((offer) => window.__answer(1, offer), folderOffer);
  await expect(dialog.locator(".ext-import-item .ext-badge")).toHaveText("unsigned");
  await expect(box).toBeChecked();
  await expect(box).toBeEnabled();
  await expect(box).not.toHaveAttribute("aria-busy", "true");
  await expect(box).toBeFocused();
  // The keyboard goes on from the box, not from the top of the dialog.
  await page.keyboard.press("Tab");
  await expect(dialog.getByRole("button", { name: "Cancel" })).toBeFocused();
  await dialog.locator('[data-action="install-chosen"]').click();
  await expect.poll(() => last(page, "extensions.install_many")).toEqual({ offers: [{ ticket: folderOffer.ticket, enabled: true, pinned: false }] });
  expect(errors.filter((error) => !/extensions\.import_folder/.test(error))).toEqual([]);
});

test("an unpacked extension unticked while its folder is read stays unticked, and one that cannot be installed keeps the focus", async ({ page }) => {
  const folderOffer = { ...clone(extensionOffer), id: "pponmlkjihgfedcbaponmlkjihgfedcb", name: "My extension", ticket: "f01de4f01de4f01de4f01de4f01de4ff", verified: false, origin: "folder", source: "" };
  const blocked = { ...clone(folderOffer), id: "qqonmlkjihgfedcbaponmlkjihgfedcb", name: "My proxy", ticket: "b10cb10cb10cb10cb10cb10cb10cb10c" };
  blocked.assessment.blockers = ["proxy_permission"];
  const errors = collectErrors(page);
  await installMockHost(page, {
    "extensions.take_import": {
      browser: "Google Chrome",
      items: [BATCH.items[4], { id: "bcdefghijklmnopabcdefghijklmnopa", name: "my-proxy", version: "", store: "unpacked", enabled: true, pinned: false }],
    },
  });
  await holdAnswers(page, ["extensions.import_folder"]);
  await page.goto("/pages/extensions.html?theme=dark&lang=en");
  const dialog = page.locator(".dialog");
  const box = dialog.locator('.ext-import-item[data-id="abcdefghijklmnopabcdefghijklmnop"] input');
  await expect(box).toBeVisible();
  await box.focus();
  await page.keyboard.press("Space");
  await expect.poll(() => count(page, "extensions.import_folder")).toBe(1);
  // The user changes their mind while it is read: that is what counts.
  await page.keyboard.press("Space");
  await expect(box).not.toBeChecked();
  await expect(box).toBeFocused();
  await page.evaluate((offer) => window.__answer(0, offer), folderOffer);
  await expect(dialog.locator('.ext-import-item[data-id="abcdefghijklmnopabcdefghijklmnop"] .ext-badge')).toHaveText("unsigned");
  await expect(box).not.toBeChecked();
  await expect(box).not.toHaveAttribute("aria-busy", "true");
  await expect(dialog.locator('[data-action="install-chosen"]')).toBeDisabled();
  // Read once: ticking it now needs no second read.
  await page.keyboard.press("Space");
  await expect(box).toBeChecked();
  await expect(dialog.locator('[data-action="install-chosen"]')).toBeEnabled();
  expect(await count(page, "extensions.import_folder")).toBe(1);

  // One that turns out to be something Velocity does not install: unticked
  // for good, says why, and the focus stays where the user is.
  const other = dialog.locator('.ext-import-item[data-id="bcdefghijklmnopabcdefghijklmnopa"] input');
  await other.focus();
  await page.keyboard.press("Space");
  await expect.poll(() => count(page, "extensions.import_folder")).toBe(2);
  await page.evaluate((offer) => window.__answer(1, offer), blocked);
  await expect(dialog.locator('.ext-import-item[data-id="bcdefghijklmnopabcdefghijklmnopa"] .ext-access li.blocker')).toContainText("proxy");
  await expect(other).not.toBeChecked();
  await expect(other).toHaveAttribute("aria-disabled", "true");
  await expect(other).toBeFocused();
  await page.keyboard.press("Space");
  await expect(other).not.toBeChecked();
  expect(await count(page, "extensions.import_folder")).toBe(2);
  // Only the one that can be installed is.
  await dialog.locator('[data-action="install-chosen"]').click();
  await expect.poll(() => count(page, "extensions.install_many")).toBe(1);
  expect(await last(page, "extensions.install_many")).toEqual({ offers: [{ ticket: folderOffer.ticket, enabled: true, pinned: false }] });
  expect(await last(page, "extensions.discard")).toEqual({ ticket: blocked.ticket });
  expect(errors).toEqual([]);
});

test("a folder still being read when the review is closed is let go of once it is read", async ({ page }) => {
  const folderOffer = { ...clone(extensionOffer), id: "pponmlkjihgfedcbaponmlkjihgfedcb", name: "My extension", ticket: "f01de4f01de4f01de4f01de4f01de4ff", verified: false, origin: "folder", source: "" };
  const errors = collectErrors(page);
  await installMockHost(page, { "extensions.take_import": { browser: "Google Chrome", items: [BATCH.items[4]] } });
  await holdAnswers(page, ["extensions.import_folder"]);
  await page.goto("/pages/extensions.html?theme=dark&lang=en");
  const box = page.locator(".dialog .ext-import-item input");
  await box.check();
  await expect.poll(() => count(page, "extensions.import_folder")).toBe(1);
  // While it is read, the install button waits too.
  await expect(page.locator('.dialog [data-action="install-chosen"]')).toBeDisabled();
  await page.keyboard.press("Escape");
  await expect(page.locator(".dialog")).toHaveCount(0);
  await expect(page.locator('[data-report="import"]')).toContainText("The extensions from Google Chrome were not installed.");
  expect(await count(page, "extensions.discard")).toBe(0);
  await page.evaluate((offer) => window.__answer(0, offer), folderOffer);
  await expect.poll(() => last(page, "extensions.discard")).toEqual({ ticket: folderOffer.ticket });
  expect(await count(page, "extensions.install_many")).toBe(0);
  expect(errors).toEqual([]);
});

test("an extension Velocity already has stays on or off as it is in Velocity, and the review and the report say so", async ({ page }) => {
  // Velocity has Bitwarden turned on, and uBlock Origin turned off; Microsoft
  // Edge has them the other way round. A third one Velocity does not have.
  const list = clone(extensionList);
  const velocity = (id, name, version, enabled) => ({ ...clone(extensionList.extensions[0]), id, name, version, enabled, pinned: enabled });
  list.extensions = [
    velocity("nngceckbapebfimnlniiiahkandclblb", "Bitwarden", "2026.9.0", true),
    velocity("odfafepnkmbhccpbejgmiehpchacaeak", "uBlock Origin", "1.60.0", false),
  ];
  const batch = {
    browser: "Microsoft Edge",
    items: [
      { ...BATCH.items[0], enabled: true, pinned: true },
      { ...BATCH.items[1], enabled: false, pinned: false },
      { id: "eimadpbcbfnmbkopoojfekhnkhdbieeh", name: "Dark Reader", version: "4.9.135", store: "chrome_web_store", enabled: false, pinned: false },
    ],
  };
  const offers = batchOffers();
  offers.nngceckbapebfimnlniiiahkandclblb.replaces = { version: "2026.9.0", enabled: true };
  offers.odfafepnkmbhccpbejgmiehpchacaeak.replaces = { version: "1.60.0", enabled: false };
  offers.eimadpbcbfnmbkopoojfekhnkhdbieeh = { ...clone(extensionOffer), ticket: "eimadpbcbfnmbkop0000000000000000" };
  // The host keeps what the user chose in Velocity for the ones it has.
  const after = clone(list);
  after.extensions.push({ ...velocity("eimadpbcbfnmbkopoojfekhnkhdbieeh", "Dark Reader", "4.9.135", false), pinned: false });
  const answer = {
    ...after,
    installed: [
      { ticket: "odfafepnkmbhccpb0000000000000000", id: "odfafepnkmbhccpbejgmiehpchacaeak", replaced: true },
      { ticket: "nngceckbapebfimn0000000000000000", id: "nngceckbapebfimnlniiiahkandclblb", replaced: true },
      { ticket: "eimadpbcbfnmbkop0000000000000000", id: "eimadpbcbfnmbkopoojfekhnkhdbieeh", replaced: false },
    ],
    failed: [],
  };
  const errors = collectErrors(page);
  await installMockHost(page, { "extensions.list": list, "extensions.take_import": batch, "extensions.install_many": answer });
  await fetchById(page, offers);
  await page.goto("/pages/extensions.html?theme=dark&lang=en");
  const dialog = page.locator(".dialog");
  await expect(dialog.locator(".ext-import-item")).toHaveCount(3);
  const item = (id) => dialog.locator(`.ext-import-item[data-id="${id}"]`);
  const bitwarden = item("nngceckbapebfimnlniiiahkandclblb");
  await expect(bitwarden).toContainText("Version 2026.9.0 is installed — it will be replaced.");
  await expect(bitwarden).toContainText("Already installed in Velocity and turned on — it stays on.");
  await expect(bitwarden).not.toContainText("it will be installed turned off");
  const ublock = item("odfafepnkmbhccpbejgmiehpchacaeak");
  await expect(ublock).toContainText("Already installed in Velocity and turned off — it stays off.");
  // One Velocity does not have starts as it was in Edge.
  await expect(item("eimadpbcbfnmbkopoojfekhnkhdbieeh")).toContainText("Off in Microsoft Edge — it will be installed turned off.");
  await expect(item("eimadpbcbfnmbkopoojfekhnkhdbieeh")).not.toContainText("Already installed");
  await dialog.locator('[data-action="install-chosen"]').click();
  await expect.poll(() => count(page, "extensions.install_many")).toBe(1);
  const report = page.locator('[data-report="import"]');
  await expect(report.locator("b")).toHaveText("Extensions from Microsoft Edge: 3 of 3 installed.");
  await expect(report.locator("div")).toHaveText([
    "Installed turned off, as they were in Microsoft Edge: Dark Reader.",
    "Already installed, so left on or off as they were in Velocity: uBlock Origin, Bitwarden.",
  ]);
  // And the list shows them so.
  await expect(page.locator('.ext-card[data-id="nngceckbapebfimnlniiiahkandclblb"]')).not.toHaveClass(/\boff\b/);
  await expect(page.locator('.ext-card[data-id="odfafepnkmbhccpbejgmiehpchacaeak"]')).toHaveClass(/\boff\b/);

  // The same in Russian, the browser's own language.
  await page.goto("/pages/extensions.html?theme=dark&lang=ru");
  await expect(dialog.locator(".ext-import-item")).toHaveCount(3);
  await expect(item("nngceckbapebfimnlniiiahkandclblb")).toContainText("Уже установлено в Velocity и включено — останется включённым.");
  await expect(item("odfafepnkmbhccpbejgmiehpchacaeak")).toContainText("Уже установлено в Velocity и выключено — останется выключенным.");
  await expect(item("eimadpbcbfnmbkopoojfekhnkhdbieeh")).toContainText("Выключено в Microsoft Edge — будет установлено выключенным.");
  await dialog.locator('[data-action="install-chosen"]').click();
  await expect(report.locator("div")).toHaveText([
    "Установлены выключенными, как были в Microsoft Edge: Dark Reader.",
    "Уже были установлены и остались включёнными или выключенными, как в Velocity: uBlock Origin, Bitwarden.",
  ]);
  expect(errors.filter((error) => !/extensions\.fetch/.test(error))).toEqual([]);
});

test("a folder that is gone says so, and nothing is installed from it", async ({ page }) => {
  const errors = await openWithBatch(page, {
    "extensions.take_import": { browser: "Google Chrome", items: [BATCH.items[4]] },
    "extensions.import_folder": { __error: { code: "extension_folder_missing", message: "the folder of the extension is not there any more" } },
  });
  const dialog = page.locator(".dialog");
  await dialog.locator(".ext-import-item input").click();
  await expect(dialog.locator(".ext-import-item .notice.danger")).toHaveText("Папка расширения не найдена: её переместили или удалили.");
  await expect(dialog.locator(".ext-import-item input")).not.toBeChecked();
  await expect(dialog.locator('[data-action="install-chosen"]')).toBeDisabled();
  await expect(dialog).not.toContainText("not there any more");
  await dialog.getByRole("button", { name: "Отмена" }).click();
  expect(await count(page, "extensions.install_many")).toBe(0);
  expect(errors.filter((error) => !/extensions\.import_folder/.test(error))).toEqual([]);
});

test("installing that fails for some says which and why; the restart is offered", async ({ page }) => {
  const answer = {
    ...clone(extensionList),
    running: false,
    restart_needed: true,
    installed: [{ ticket: "odfafepnkmbhccpb0000000000000000", id: "odfafepnkmbhccpbejgmiehpchacaeak" }],
    failed: [{ ticket: "nngceckbapebfimn0000000000000000", code: "extension_write_failed" }],
  };
  const errors = await openWithBatch(page, { "extensions.install_many": answer });
  const dialog = page.locator(".dialog");
  await expect(dialog.locator(".ext-import-item")).toHaveCount(4);
  await dialog.locator('[data-action="install-chosen"]').click();
  const report = page.locator('[data-report="import"]');
  await expect(report).toContainText("Расширения из Microsoft Edge: установлено 1 из 5.");
  await expect(report).toContainText("Не установлено — Bitwarden:");
  await expect(page.locator(".notice.warn", { hasText: "Перезапустите браузер, чтобы расширения заработали." })).toBeVisible();
  await expect(page.locator(".notice.warn").getByRole("button", { name: "Перезапустить" })).toBeVisible();
  // Refused as a whole (extensions held back): each is said so.
  await page.evaluate((batch) => {
    window.__mock.fixtures["extensions.take_import"] = batch;
    window.__mock.fixtures["extensions.install_many"] = { __error: { code: "extension_held", message: "extensions are held back" } };
    window.__mock.emit("extensions.import", null);
  }, BATCH);
  await expect(dialog.locator(".ext-import-item")).toHaveCount(4);
  await dialog.locator('[data-action="install-chosen"]').click();
  await expect(report).toContainText("Расширения из Microsoft Edge: установлено 0 из 5.");
  await expect(report).toContainText("Не установлено — uBlock Origin: Пока расширения приостановлены");
  await expect(report).not.toContainText("held back");
  expect(errors.filter((error) => !/extensions\.(fetch|install_many)/.test(error))).toEqual([]);
});

test("while extensions are held back, what settings handed over waits with the host", async ({ page }) => {
  const errors = await openWithBatch(page, { "extensions.list": { ...clone(extensionList), held: true } });
  await expect(page.locator(".notice.warn")).toContainText("приостановлены");
  await page.waitForTimeout(300);
  expect(await count(page, "extensions.take_import")).toBe(0);
  // The host says it handed some over: still not taken.
  await page.evaluate(() => window.__mock.emit("extensions.import", null));
  await page.waitForTimeout(200);
  expect(await count(page, "extensions.take_import")).toBe(0);
  // Let go: taken now.
  await page.evaluate((list) => {
    window.__mock.fixtures["extensions.list"] = list;
    window.__mock.emit("extensions.changed", null);
  }, clone(extensionList));
  await expect.poll(() => count(page, "extensions.take_import")).toBe(1);
  await expect(page.locator(".dialog .ext-import-item")).toHaveCount(4);
  expect(errors.filter((error) => !/extensions\.fetch/.test(error))).toEqual([]);
});

test("with nothing handed over the page takes nothing and asks nothing", async ({ page }) => {
  const errors = await open(page, { "extensions.take_import": { browser: null, items: [] } });
  await expect.poll(() => count(page, "extensions.take_import")).toBe(1);
  expect(await count(page, "extensions.fetch")).toBe(0);
  await expect(page.locator(".dialog")).toHaveCount(0);
  await expect(page.locator('[data-report="import"]')).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("the toolbar box and its note speak Russian", async ({ page }) => {
  const errors = await open(page, {}, "ru");
  await expect(page.locator(".ext-card").first().locator(".ext-on-toolbar")).toHaveText("Показывать на панели");
  await expect(page.locator(".ext-footnote")).toContainText("Закреплённые расширения показываются на панели инструментов, остальные — в меню «Расширения» (значок пазла).");
  expect(errors).toEqual([]);
});

test("the box that shows an extension on the toolbar keeps the keyboard focus while the host answers and the page is redrawn", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page);
  await holdAnswers(page, ["extensions.pin"]);
  await page.goto("/pages/extensions.html?theme=dark&lang=en");
  await expect.poll(() => count(page, "extensions.list")).toBe(1);
  const box = page.locator('.ext-card[data-id="ddkjiahejlhfcafbddmgiahcphecmpfh"] [data-action="pin"]');
  await box.focus();
  await page.keyboard.press("Space");
  await expect.poll(() => count(page, "extensions.pin")).toBe(1);
  const focusedAction = () =>
    page.evaluate(() => {
      const element = document.activeElement;
      const card = element && element.closest(".ext-card");
      return card ? `${card.dataset.id}:${element.dataset.action}` : element && element.tagName;
    });
  // Waiting for the host, the box is busy but not disabled: a disabled box
  // would lose the focus.
  await expect(box).toBeEnabled();
  await expect(box).toHaveAttribute("aria-busy", "true");
  expect(await focusedAction()).toBe("ddkjiahejlhfcafbddmgiahcphecmpfh:pin");
  // The host tells every page of extensions that they changed before it
  // answers: the cards are drawn anew, and the focus goes to the new box.
  await page.evaluate(() => window.__mock.emit("extensions.changed", null));
  await expect.poll(() => count(page, "extensions.list")).toBe(2);
  await expect.poll(focusedAction).toBe("ddkjiahejlhfcafbddmgiahcphecmpfh:pin");
  await page.evaluate(() => window.__answer(0, { pinned: false }));
  await expect.poll(focusedAction).toBe("ddkjiahejlhfcafbddmgiahcphecmpfh:pin");
  expect(errors).toEqual([]);
});

test("in a private window the extension's window and options are not offered, and the page says why", async ({ page }) => {
  const errors = collectErrors(page);
  await installMockHost(page);
  await page.addInitScript(() => {
    window.__mock.fixtures["page.init"] = { ...window.__mock.fixtures["page.init"], private: true };
  });
  await page.goto("/pages/extensions.html?theme=dark&lang=en");
  await expect.poll(() => count(page, "extensions.list")).toBe(1);
  const blocker = page.locator('.ext-card[data-id="ddkjiahejlhfcafbddmgiahcphecmpfh"]');
  for (const action of ["options", "popup"]) {
    const button = blocker.locator(`[data-action="${action}"]`);
    await expect(button).toBeDisabled();
    await expect(button).toHaveAttribute("title", /private windows/);
  }
  await expect(page.locator(".notice", { hasText: "Extensions don't run in private windows" })).toHaveCount(1);
  expect(await count(page, "extensions.open")).toBe(0);
  expect(errors).toEqual([]);
});

test("an extension the engine could not start is said so in the page's words, and a name that begins with an emoji keeps it whole", async ({ page }) => {
  const errors = collectErrors(page);
  const list = clone(extensionList);
  list.extensions[0].problem = "Class not registered (0x80040154)";
  list.extensions[1].name = "📝 Notes helper";
  await open(page, { "extensions.list": list });
  const blocker = page.locator('.ext-card[data-id="ddkjiahejlhfcafbddmgiahcphecmpfh"]');
  const problem = blocker.locator(".notice");
  await expect(problem).toHaveText("This extension couldn't be started. Remove it and install it again.");
  // The engine's English never reaches the page, not even in a tooltip.
  expect(await blocker.evaluate((card) => card.innerHTML.includes("0x80040154"))).toBe(false);
  await expect(page.locator('.ext-card[data-id="aaaabbbbccccddddeeeeffffgggghhhh"] .ext-icon span')).toHaveText("📝");
  expect(errors).toEqual([]);
});

test("the details of each extension link to its pages, or say there are none", async ({ page }) => {
  const list = clone(extensionList);
  // Installed from a file, with a site of its own and no store.
  list.extensions.push({ ...clone(list.extensions[1]), id: "ppppoooonnnnmmmmllllkkkkjjjjiiii", name: "Site only", homepage_url: "https://example.org/tool" });
  const errors = await open(page, { "extensions.list": list });
  const card = (id) => page.locator(`.ext-card[data-id="${id}"]`);
  // From the store: its page there and its developer's site.
  const store = card("ddkjiahejlhfcafbddmgiahcphecmpfh");
  await store.locator('[data-action="details"]').click();
  await store.getByRole("button", { name: "Open the extension's page" }).click();
  expect(await last(page, "tabs.open")).toEqual({ url: "https://chromewebstore.google.com/detail/ddkjiahejlhfcafbddmgiahcphecmpfh", disposition: "foreground" });
  await store.getByRole("button", { name: "Developer's website" }).click();
  expect(await last(page, "tabs.open")).toEqual({ url: "https://github.com/uBlockOrigin/uBOL-home", disposition: "foreground" });
  // Only a site: that is the extension's page.
  const site = card("ppppoooonnnnmmmmllllkkkkjjjjiiii");
  await site.locator('[data-action="details"]').click();
  await site.getByRole("button", { name: "Open the extension's page" }).click();
  expect(await last(page, "tabs.open")).toEqual({ url: "https://example.org/tool", disposition: "foreground" });
  // Neither: said so, and no link is made up.
  const none = card("aaaabbbbccccddddeeeeffffgggghhhh");
  await none.locator('[data-action="details"]').click();
  await expect(none.locator(".ext-pages")).toHaveText("No page of the extension is known: it was installed from a file and names no website.");
  await expect(none.locator(".ext-pages button")).toHaveCount(0);
  // This page stays where it is.
  expect(page.url()).toContain("/pages/extensions.html");
  expect(errors).toEqual([]);
});

test("an extension is limited to the sites the user names, and given every site again", async ({ page }) => {
  const list = clone(extensionList);
  list.sites_supported = true;
  const errors = await open(page, { "extensions.list": list, "extensions.set_sites": list });
  const card = page.locator(".ext-card", { hasText: "uBlock Origin Lite" });
  await card.locator('[data-action="details"]').click();
  const where = card.locator(".ext-where");
  await expect(where).toBeVisible();
  await expect(where.locator(".ext-where-only")).toBeHidden();
  await where.locator("select").selectOption("only");
  await expect(where.locator(".ext-where-only")).toBeVisible();
  await where.locator("textarea").fill("mail.example.com\n*.example.org, news.example");
  await where.locator('[data-action="save-sites"]').click();
  expect(await last(page, "extensions.set_sites")).toEqual({
    id: "ddkjiahejlhfcafbddmgiahcphecmpfh",
    sites: ["mail.example.com", "*.example.org", "news.example"],
  });
  await where.locator("select").selectOption("all");
  expect(await last(page, "extensions.set_sites")).toEqual({ id: "ddkjiahejlhfcafbddmgiahcphecmpfh", sites: null });
  expect(errors).toEqual([]);
});

test("the choice of sites is not offered where the engine cannot limit an extension", async ({ page }) => {
  const errors = await open(page);
  const card = page.locator(".ext-card", { hasText: "uBlock Origin Lite" });
  await card.locator('[data-action="details"]').click();
  await expect(card.locator(".ext-where")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("missing extension files offer a reviewed restore from the original store", async ({ page }) => {
  const list = clone(extensionList);
  list.running = false;
  list.extensions = [{ ...list.extensions[0], files_missing: true }];
  const errors = await open(page, { "extensions.list": list, "extensions.fetch": extensionOffer }, "ru");
  await expect(page.locator(".ext-card .notice.danger")).toContainText("Файлы расширения недоступны");
  await expect(page.getByRole("button", { name: "Перезапустить" })).toHaveCount(0);
  await page.locator('[data-action="repair"]').click();
  await expect(page.locator(".dialog")).toBeVisible();
  expect(await last(page, "extensions.fetch")).toEqual({ text: list.extensions[0].id, store: "chrome_web_store" });
  expect(await count(page, "extensions.install")).toBe(0);
  expect(await count(page, "extensions.remove")).toBe(0);
  expect(errors).toEqual([]);
});

test("late extension list cannot bring back an obsolete restart prompt", async ({ page }) => {
  await installMockHost(page, {});
  await holdAnswers(page, ["extensions.list"]);
  await page.goto("/pages/extensions.html?theme=dark&lang=en");
  await page.waitForFunction(() => window.__held.length === 1);
  await page.evaluate(() => window.__mock.emit("extensions.changed", null));
  await page.waitForFunction(() => window.__held.length === 2);
  await page.evaluate(list => window.__answer(1, { ...list, restart_needed: false }), extensionList);
  await expect(page.locator(".ext-card").first()).toBeVisible();
  await page.evaluate(list => window.__answer(0, { ...list, restart_needed: true }), extensionList);
  expect(await page.locator(".ext-body").innerText()).not.toContain("Restart");
});

test("extension refresh preserves a site list draft, focus and selection", async ({ page }) => {
  const list = { ...clone(extensionList), sites_supported: true };
  const errors = await open(page, { "extensions.list": list });
  const card = page.locator(".ext-card", { hasText: "uBlock Origin Lite" });
  await card.locator('[data-action="details"]').click();
  await card.locator(".ext-where select").selectOption("only");
  const area = card.locator(".ext-where-list");
  await area.fill("one.example\ntwo.example");
  await area.evaluate(el => el.setSelectionRange(2, 6));
  await page.evaluate(() => {
    window.__mock.fixtures["extensions.list"].extensions[0].version = "9.0.123";
    window.__mock.emit("extensions.changed", null);
  });
  await expect(page.locator(".ext-version").first()).toHaveText("9.0.123");
  expect(await area.inputValue()).toBe("one.example\ntwo.example");
  await expect(area).toBeFocused();
  expect(await area.evaluate(el => [el.selectionStart, el.selectionEnd])).toEqual([2, 6]);
  expect(errors).toEqual([]);
});
