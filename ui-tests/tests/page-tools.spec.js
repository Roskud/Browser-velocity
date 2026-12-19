// Link Peek and Smart Selection: the page script every web page gets
// (src/browser/page_tools.js), run in Chromium, and the popups that follow
// (the preview's header, the selection's bar, the notes).
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");
const { installMockHost, collectErrors } = require("../mock-host");

const source = fs.readFileSync(path.resolve(__dirname, "..", "..", "src", "browser", "page_tools.js"), "utf8");
/** The script as the browser puts it in (see page_tools.rs). */
const script = ({ peek = true, key = "shift", select = true } = {}) =>
  source.replace("__PEEK__", String(peek)).replace("__PEEK_KEY__", JSON.stringify(key)).replace("__SELECT__", String(select));

const PAGE = `<!doctype html><html><body style="margin:0;font:16px sans-serif">
<p id="text">The <b id="word">total</b> is 125 * 4 + 10 and the trip is 5 km long.</p>
<p><a id="link" href="/next.html?a=1">A link to the next page</a> and <a id="js" href="javascript:void 0">a script link</a></p>
<input id="field" value="typed text in a field">
<div style="height:3000px"></div>
</body></html>`;

/** A web page (http) with the page script, whose messages are kept in `window.__sent`. */
async function webPage(page, options) {
  await page.route("**/tools-test.html", (route) => route.fulfill({ contentType: "text/html", body: PAGE }));
  await page.addInitScript(() => {
    window.__sent = [];
    window.ipc = { postMessage: (message) => window.__sent.push(JSON.parse(message)) };
  });
  await page.addInitScript(script(options));
  await page.goto("/tools-test.html");
}

const sent = (page) => page.evaluate(() => window.__sent.map((message) => message.velocity_tools));

test.describe("Link Peek in the page", () => {
  test("a link held under the pointer with Shift is reported once, with its full address", async ({ page }) => {
    await webPage(page);
    await page.hover("#link");
    await page.keyboard.down("Shift");
    await expect.poll(() => sent(page)).toEqual([{ kind: "peek", url: new URL("/next.html?a=1", page.url()).href }]);
    // Held on: not reported again.
    await page.waitForTimeout(500);
    expect((await sent(page)).length).toBe(1);
    await page.keyboard.up("Shift");
  });

  test("a link only crossed, Shift pressed elsewhere, or another key is not previewed", async ({ page }) => {
    await webPage(page);
    // Shift pressed over the text, not a link.
    await page.hover("#text");
    await page.keyboard.down("Shift");
    await page.waitForTimeout(450);
    await page.keyboard.up("Shift");
    // Over the link, but let go at once.
    await page.hover("#link");
    await page.keyboard.down("Shift");
    await page.keyboard.up("Shift");
    await page.waitForTimeout(450);
    // Alt is not the key chosen.
    await page.keyboard.down("Alt");
    await page.waitForTimeout(450);
    await page.keyboard.up("Alt");
    // A link that is not a web address.
    await page.hover("#js");
    await page.keyboard.down("Shift");
    await page.waitForTimeout(450);
    await page.keyboard.up("Shift");
    expect(await sent(page)).toEqual([]);
  });

  test("Shift+click on a link is a click, not a preview", async ({ page }) => {
    await webPage(page);
    await page.route("**/next.html*", (route) => route.fulfill({ contentType: "text/html", body: "next" }));
    await page.hover("#link");
    await page.keyboard.down("Shift");
    await page.mouse.down();
    await page.waitForTimeout(450);
    await page.mouse.up();
    await page.keyboard.up("Shift");
    expect(await sent(page)).toEqual([]);
  });

  test("with Alt chosen, Alt previews and Shift does not; turned off, nothing does", async ({ page }) => {
    await webPage(page, { key: "alt" });
    await page.hover("#link");
    await page.keyboard.down("Shift");
    await page.waitForTimeout(450);
    await page.keyboard.up("Shift");
    expect(await sent(page)).toEqual([]);
    await page.keyboard.down("Alt");
    await expect.poll(() => sent(page)).toHaveLength(1);
    await page.keyboard.up("Alt");

    const other = await page.context().newPage();
    await webPage(other, { peek: false });
    await other.hover("#link");
    await other.keyboard.down("Shift");
    await other.waitForTimeout(450);
    expect(await sent(other)).toEqual([]);
  });
});

test.describe("Smart Selection in the page", () => {
  test("selected text is reported with where it is; a click elsewhere takes the bar away", async ({ page }) => {
    await webPage(page);
    await page.locator("#word").dblclick();
    await expect.poll(() => sent(page)).toHaveLength(1);
    const [selected] = await sent(page);
    expect(selected.kind).toBe("select");
    expect(selected.text).toBe("total");
    const box = await page.locator("#word").boundingBox();
    const [x, y, width, height] = selected.rect;
    expect(width).toBeGreaterThan(0);
    expect(height).toBeGreaterThan(0);
    expect(Math.abs(x - box.x)).toBeLessThan(2);
    expect(Math.abs(y - box.y)).toBeLessThan(4);
    expect(Math.abs(width - box.width)).toBeLessThan(2);
    // A click elsewhere: gone.
    await page.mouse.click(5, 600);
    await expect.poll(async () => (await sent(page)).at(-1)).toEqual({ kind: "unselect" });
  });

  test("selection geometry excludes surrounding spaces without changing the selection", async ({ page }) => {
    await webPage(page);
    await page.evaluate(() => {
      const word = document.getElementById("word");
      const before = word.previousSibling;
      const after = word.nextSibling;
      getSelection().setBaseAndExtent(before, before.length - 1, after, 1);
      document.dispatchEvent(new MouseEvent("mouseup", { button: 0 }));
    });
    await expect.poll(() => sent(page)).toHaveLength(1);
    const [selected] = await sent(page);
    const word = await page.locator("#word").boundingBox();
    expect(selected.text).toBe("total");
    expect(Math.abs(selected.rect[0] - word.x)).toBeLessThan(2);
    expect(Math.abs(selected.rect[2] - word.width)).toBeLessThan(2);
    expect(await page.evaluate(() => String(getSelection()))).toBe(" total ");
  });

  test("the whole sentence selected by dragging is the text reported", async ({ page }) => {
    await webPage(page);
    const box = await page.locator("#text").boundingBox();
    await page.mouse.move(box.x + 1, box.y + box.height / 2);
    await page.mouse.down();
    await page.mouse.move(box.x + box.width - 1, box.y + box.height / 2, { steps: 5 });
    await page.mouse.up();
    await expect.poll(async () => ((await sent(page)).at(-1) || {}).text).toContain("125 * 4 + 10");
  });

  test("scrolling and Escape take the bar away", async ({ page }) => {
    await webPage(page);
    await page.locator("#word").dblclick();
    await expect.poll(() => sent(page)).toHaveLength(1);
    await page.mouse.wheel(0, 300);
    await expect.poll(async () => (await sent(page)).at(-1)).toEqual({ kind: "unselect" });
    await page.locator("#word").dblclick();
    await expect.poll(async () => (await sent(page)).at(-1).kind).toBe("select");
    await page.keyboard.press("Escape");
    await expect.poll(async () => (await sent(page)).at(-1)).toEqual({ kind: "unselect" });
  });

  test("text selected in a field the user types in is not reported; turned off, nothing is", async ({ page }) => {
    await webPage(page);
    await page.locator("#field").dblclick();
    await page.waitForTimeout(200);
    expect(await sent(page)).toEqual([]);

    const other = await page.context().newPage();
    await webPage(other, { select: false });
    await other.locator("#word").dblclick();
    await other.waitForTimeout(200);
    expect(await sent(other)).toEqual([]);
  });

  test("the script runs once, in the top frame only", async ({ page }) => {
    await webPage(page);
    // Running it again (another document script, a page that copies it)
    // adds no second set of listeners.
    await page.evaluate(script());
    await page.locator("#word").dblclick();
    await expect.poll(() => sent(page)).toHaveLength(1);
    await page.waitForTimeout(200);
    expect(await sent(page)).toHaveLength(1);
    const framed = await page.evaluate(() => {
      const frame = document.createElement("iframe");
      document.body.append(frame);
      return new Promise((resolve) => setTimeout(() => resolve(frame.contentWindow.__velocityPageTools === undefined), 50));
    });
    expect(framed).toBe(true);
  });
});

// ------------------------------------------------------------- the popups --

async function openPopup(page, kind, data = {}, overrides = {}) {
  const errors = collectErrors(page);
  await installMockHost(page, overrides);
  await page.goto("/overlay.html?theme=dark&lang=en");
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.ready"))).toBe(1);
  await page.evaluate(
    ([kind, data]) => window.__mock.emit("overlay.show", { kind, data, generation: 3, max_width: 900, max_height: 600, anchor_width: 720 }),
    [kind, data]
  );
  await expect.poll(() => page.evaluate(() => window.__mock.count("overlay.resize"))).toBeGreaterThan(0);
  return errors;
}
const last = (page, cmd) => page.evaluate((cmd) => window.__mock.last(cmd), cmd);
const count = (page, cmd) => page.evaluate((cmd) => window.__mock.count(cmd), cmd);

test("the selection's bar computes a sum and copies its value", async ({ page }) => {
  const errors = await openPopup(page, "selection", { text: "125 * 4 + 10", engine: "DuckDuckGo" }, { "selection.copy": null });
  const chip = page.locator('[data-action="sel-calc"]');
  await expect(chip).toHaveText("=510");
  await chip.click();
  expect(await last(page, "selection.copy")).toEqual({ text: "510" });
  await expect(page.locator(".sel-answer.ok")).toHaveText("Copied");
  await expect(page.locator('[data-action="sel-search"]')).toHaveAttribute("title", "Search DuckDuckGo");
  expect(errors).toEqual([]);
});

test("the selection's bar converts a quantity", async ({ page }) => {
  await openPopup(page, "selection", { text: "5 km", engine: "Google" }, { "selection.copy": null });
  await expect(page.locator('[data-action="sel-unit"]')).toHaveText("≈3.10686 mi");
  await expect(page.locator('[data-action="sel-calc"]')).toHaveCount(0);
});

test("plain text gets the actions only: copy closes the bar, search, translate and notes go to the host", async ({ page }) => {
  const errors = await openPopup(
    page,
    "selection",
    { text: "Bonjour le monde", engine: "Google" },
    { "selection.copy": null, "selection.translate": { text: "Hello world", language: "en" }, "selection.note": { id: 4 } }
  );
  await expect(page.locator(".sel-chip")).toHaveCount(0);
  await page.locator('[data-action="sel-translate"]').click();
  await expect(page.locator(".sel-translation-text")).toHaveText("Hello world");
  expect(await last(page, "selection.translate")).toEqual({ text: "Bonjour le monde" });
  await page.locator('[data-action="sel-note"]').click();
  await expect(page.locator(".sel-answer.ok")).toContainText("Saved to notes");
  expect(await last(page, "selection.note")).toEqual({ text: "Bonjour le monde" });
  await page.locator('[data-action="sel-search"]').click();
  expect(await last(page, "selection.search")).toEqual({ text: "Bonjour le monde" });
  await page.locator('[data-action="sel-copy"]').click();
  await expect.poll(() => count(page, "overlay.close")).toBeGreaterThan(0);
  expect(await last(page, "selection.copy")).toEqual({ text: "Bonjour le monde" });
  expect(errors).toEqual([]);
});

test("a delayed copy cannot close a newer selection", async ({ page }) => {
  const errors = await openPopup(page, "selection", { text: "First" }, { "selection.copy": null });
  await page.evaluate(async () => {
    document.querySelector('[data-action="sel-copy"]').click();
    window.__mock.emit("overlay.show", {
      kind: "selection", generation: 8, data: { text: "Second" },
      max_width: 900, max_height: 600, anchor_width: 640,
    });
    // The mock's reply is already queued before this timer is registered.
    await new Promise(resolve => setTimeout(resolve, 0));
  });
  expect(await page.evaluate(() => window.__mock.count("selection.copy"))).toBe(1);
  expect(await page.evaluate(() => window.__mock.count("overlay.close"))).toBe(0);
  expect(errors).toEqual([]);
});

test("the selection translate button makes one pending request without losing focus", async ({ page }) => {
  await openPopup(page, "selection", { text: "Bonjour" }, {
    "selection.translate": { __delay: 200, __data: { text: "Hello" } },
  });
  const button = page.locator('[data-action="sel-translate"]');
  const pending = await button.evaluate((element) => {
    element.focus();
    element.click();
    element.click();
    return {
      calls: window.__mock.count("selection.translate"),
      keepsFocus: document.activeElement === element,
      unavailable: element.getAttribute("aria-disabled"),
    };
  });
  expect(pending).toEqual({ calls: 1, keepsFocus: true, unavailable: "true" });
  await expect(page.locator(".sel-translation-text")).toHaveText("Hello");
  await expect(button).toBeEnabled();
});

test("a translation that failed is said in words", async ({ page }) => {
  await openPopup(page, "selection", { text: "Hallo" }, { "selection.translate": { __error: { code: "unreachable", message: "x" } } });
  await page.locator('[data-action="sel-translate"]').click();
  await expect(page.locator(".sel-answer.bad")).toContainText("could not be reached");
});

test("the preview's header shows its page, follows it, and opens it in a tab", async ({ page }) => {
  const errors = await openPopup(page, "peek", { url: "https://a.example/page", title: "", loading: true, width: 720 });
  await expect(page.locator(".peek-url")).toHaveText("https://a.example/page");
  await expect(page.locator(".peek-mark .spinner")).toBeVisible();
  await page.evaluate(() => window.__mock.emit("peek.state", { url: "https://a.example/page", title: "A page", loading: false, width: 720 }));
  await expect(page.locator(".peek-title")).toHaveText("A page");
  await expect(page.locator(".peek-mark .spinner")).toHaveCount(0);
  // It stays when the keyboard goes into the preview's page.
  await page.evaluate(() => {
    window.dispatchEvent(new Event("focus"));
    window.dispatchEvent(new Event("blur"));
  });
  expect(await count(page, "overlay.close")).toBe(0);
  await page.locator('[data-action="peek-open"]').click();
  expect(await count(page, "peek.open_tab")).toBe(1);
  await page.locator('[data-action="peek-close"]').click();
  await expect.poll(() => count(page, "overlay.close")).toBe(1);
  expect(errors).toEqual([]);
});

test("the notes open from the main menu, link their page and are deleted", async ({ page }) => {
  const notes = [
    { id: 2, text: "A newer note", url: "https://b.example/x", title: "B page", created_at: Date.now() - 60000 },
    { id: 1, text: "An older note", url: "", title: "", created_at: Date.now() - 3600000 },
  ];
  const errors = await openPopup(page, "main_menu", { zoom: 1, web_page: true }, { "notes.list": notes, "notes.delete": { deleted: true }, "selection.copy": null });
  await page.locator('[data-action="notes"]').click();
  await expect(page.locator(".note")).toHaveCount(2);
  await expect(page.locator(".note").first()).toContainText("A newer note");
  await expect(page.locator(".note").first().locator(".note-source")).toContainText("B page");
  await page.locator(".note").nth(1).locator('[data-action="note-delete"]').click();
  await expect(page.locator(".note")).toHaveCount(1);
  expect(await last(page, "notes.delete")).toEqual({ id: 1 });
  await page.locator(".note-source").click();
  expect(await last(page, "tabs.open")).toMatchObject({ url: "https://b.example/x" });
  expect(errors).toEqual([]);
});

test("no notes yet says how to make one", async ({ page }) => {
  await openPopup(page, "main_menu", { zoom: 1 }, { "notes.list": [] });
  await page.locator('[data-action="notes"]').click();
  await expect(page.locator(".notes-empty")).toContainText("To notes");
});

test("a selected web address is offered to open in a tab", async ({ page }) => {
  await openPopup(page, "selection", { text: "github.com/user/repo", link: "https://github.com/user/repo", engine: "Google" });
  await page.locator('[data-action="sel-open-link"]').click();
  expect(await last(page, "tabs.open")).toMatchObject({ url: "https://github.com/user/repo" });
});

test("a sum of money is converted into the user's currency when asked, then copied", async ({ page }) => {
  const errors = await openPopup(page, "selection", { text: "$100", money: { amount: 100, currency: "USD" }, engine: "Google", currency: "RUB" }, { "selection.currency": { value: 9250.4, currency: "RUB", rate: 92.504 }, "selection.copy": null });
  const chip = page.locator('[data-action="sel-money"]');
  await expect(chip).toHaveText("→RUB");
  // Nothing is asked before the click.
  expect(await count(page, "selection.currency")).toBe(0);
  await chip.click();
  expect(await last(page, "selection.currency")).toEqual({ amount: 100, currency: "USD" });
  await expect(chip).toHaveText("≈9250.4 RUB");
  await chip.click();
  expect(await last(page, "selection.copy")).toEqual({ text: "9250.4 RUB" });
  expect(errors).toEqual([]);
});

test("a sum already in the user's currency offers no conversion", async ({ page }) => {
  await openPopup(page, "selection", { text: "100 ₽", money: { amount: 100, currency: "RUB" }, currency: "RUB" });
  await expect(page.locator('[data-action="sel-money"]')).toHaveCount(0);
});

test("all the notes are copied at once, each with its page", async ({ page }) => {
  const notes = [
    { id: 2, text: "Second", url: "https://b.example/x", title: "B page", created_at: Date.now() },
    { id: 1, text: "First", url: "", title: "", created_at: Date.now() - 1000 },
  ];
  await openPopup(page, "main_menu", { zoom: 1 }, { "notes.list": notes, "selection.copy": null });
  await page.locator('[data-action="notes"]').click();
  await page.locator('[data-action="notes-copy-all"]').click();
  expect(await last(page, "selection.copy")).toEqual({ text: "Second\n— B page (https://b.example/x)\n\nFirst" });
});

test("the preview's header shows the site's icon once its page has loaded", async ({ page }) => {
  const icon = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
  await openPopup(page, "peek", { url: "https://a.example/", title: "A", loading: false, favicon: icon, width: 720 });
  await expect(page.locator(".peek-mark img.favicon")).toHaveAttribute("src", icon);
});

test("the preview is made larger from its header, and back", async ({ page }) => {
  await openPopup(page, "peek", { url: "https://a.example/", title: "A", loading: false, expanded: false, width: 720 });
  const size = page.locator('[data-action="peek-size"]');
  await expect(size).toHaveAttribute("title", "Make the preview larger");
  await size.click();
  expect(await count(page, "peek.toggle_size")).toBe(1);
  await page.evaluate(() => window.__mock.emit("peek.state", { url: "https://a.example/", title: "A", loading: false, expanded: true, width: 1200 }));
  await expect(size).toHaveAttribute("title", "Back to the preview's size");
});

// The full input cases for URLs and currencies now run in browser::selection.
test("a selection without a host-approved action offers no URL or money conversion", async ({ page }) => {
  await openPopup(page, "selection", { text: "name@example.com", link: null, money: null, currency: "RUB" });
  await expect(page.locator('[data-action="sel-open-link"], [data-action="sel-money"]')).toHaveCount(0);
});

test("opening a selected address uses the host's whole normalized URL", async ({ page }) => {
  const link = "https://example.com/wiki/C_(language)";
  await openPopup(page, "selection", { text: link + ".", link });
  await page.locator('[data-action="sel-open-link"]').click();
  expect(await last(page, "tabs.open")).toMatchObject({ url: link });
});

test("a localized selected price uses the host's amount and waits for a click", async ({ page }) => {
  const money = { amount: 1234.56, currency: "EUR" };
  await openPopup(page, "selection", { text: "1.234,56 €", money, currency: "RUB" }, {
    "selection.currency": { value: 123456, currency: "RUB", rate: 100 },
  });
  expect(await count(page, "selection.currency")).toBe(0);
  await page.locator('[data-action="sel-money"]').click();
  expect(await last(page, "selection.currency")).toEqual(money);
});

test("Escape and scroll cancel selection work before its delayed toolbar opens", async ({ page }) => {
  await webPage(page);
  for (const type of ["keydown", "scroll"]) {
    await page.evaluate(type => {
      const selection = document.getSelection();
      selection.selectAllChildren(document.getElementById("word"));
      document.dispatchEvent(new MouseEvent("mouseup", { button: 0, bubbles: true }));
      window.dispatchEvent(type === "keydown" ? new KeyboardEvent(type, { key: "Escape" }) : new Event(type));
    }, type);
    await page.waitForTimeout(140);
    expect(await sent(page)).toEqual([]);
  }
});

test("recycling a card does not preview its replacement URL while Shift is held", async ({ page }) => {
  await webPage(page);
  await page.hover("#link");
  await page.keyboard.down("Shift");
  await page.locator("#link").evaluate(el => el.href = "/replaced");
  await page.waitForTimeout(450);
  await page.keyboard.up("Shift");
  expect(await sent(page)).toEqual([]);
  await page.keyboard.down("Shift");
  await expect.poll(() => sent(page)).toEqual([{ kind: "peek", url: new URL("/replaced", page.url()).href }]);
  await page.keyboard.up("Shift");
});

test("a link inside a web component supports preview over its icon", async ({ page }) => {
  await webPage(page);
  await page.evaluate(() => {
    const link = document.getElementById("link");
    const span = document.createElement("span");
    link.replaceChildren(span);
    span.attachShadow({ mode: "open" }).innerHTML = "<b>web icon</b>";
  });
  await page.hover("#link b");
  await page.keyboard.down("Shift");
  await expect.poll(() => sent(page)).toEqual([{ kind: "peek", url: new URL("/next.html?a=1", page.url()).href }]);
  await page.keyboard.up("Shift");
});
