// The `chrome` object of extensions run by the browser's own runtime
// (src/extensions/runtime/api.js), over a stand-in of the engine's bridge:
// what it sends to the browser, and what it does with the answers.
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");

const api = fs.readFileSync(path.join(__dirname, "..", "..", "src", "extensions", "runtime", "api.js"), "utf8");

/** A page with the API over a bridge that keeps what is sent in
 * `window.sent` and lets a test answer with `window.deliver(message)`. */
async function open(page, manifest = { name: "Test", version: "1" }) {
  await page.addInitScript((manifest) => {
    window.sent = [];
    let listener = null;
    window.deliver = (message) => listener(message);
    window.__velocityExtensionId = "abcdefghijklmnopabcdefghijklmnop";
    window.__velocityExtensionManifest = manifest;
    window.__velocityExtensionMessages = { greeting: "Hello, $1 and $2 ($$)" };
    window.__velocityExtensionTransport = {
      send: (message) => window.sent.push(JSON.parse(JSON.stringify(message))),
      onMessage: (fn) => (listener = fn),
    };
  }, manifest);
  await page.addInitScript(api);
  await page.route("http://ext.test/", (route) => route.fulfill({ contentType: "text/html", body: "<p>ext</p>" }));
  await page.goto("http://ext.test/");
}

test("a call is sent and its promise gets the answer", async ({ page }) => {
  await open(page);
  const value = await page.evaluate(async () => {
    const promise = chrome.storage.local.get(["a", "b"]);
    const call = window.sent[0];
    window.deliver({ type: "result", id: call.id, value: { a: 1 } });
    return { call, value: await promise };
  });
  expect(value.call).toEqual({ type: "call", id: 1, method: "storage.local.get", args: [["a", "b"]] });
  expect(value.value).toEqual({ a: 1 });
});

test("a callback gets the answer, and lastError only while it runs on a failure", async ({ page }) => {
  await open(page);
  const seen = await page.evaluate(
    () =>
      new Promise((resolve) => {
        const out = {};
        // storage.get(callback): no keys, the callback alone.
        const returned = chrome.storage.sync.get((items) => {
          out.items = items;
          chrome.tabs.query({ active: true }, (tabs) => {
            out.tabs = tabs;
            out.error = chrome.runtime.lastError && chrome.runtime.lastError.message;
            setTimeout(() => {
              out.after = chrome.runtime.lastError;
              out.sent = window.sent;
              resolve(out);
            });
          });
          window.deliver({ type: "error", id: 2, message: "No such tab" });
        });
        out.returned = returned === undefined;
        window.deliver({ type: "result", id: 1, value: { x: true } });
      })
  );
  expect(seen.returned).toBe(true);
  expect(seen.items).toEqual({ x: true });
  expect(seen.sent[0].args).toEqual([]);
  expect(seen.sent[1]).toMatchObject({ method: "tabs.query", args: [{ active: true }] });
  expect(seen.tabs).toBeUndefined();
  expect(seen.error).toBe("No such tab");
  expect(seen.after).toBeUndefined();
});

test("runtime.sendMessage reads Chrome's arguments and refuses another extension", async ({ page }) => {
  await open(page);
  const seen = await page.evaluate(async () => {
    chrome.runtime.sendMessage({ hi: 1 });
    chrome.runtime.sendMessage(chrome.runtime.id, "own id", {});
    chrome.runtime.sendMessage("just a string");
    let refused = null;
    await chrome.runtime.sendMessage("someotherextensionid", { x: 1 }).catch((error) => (refused = error.message));
    return { sent: window.sent.map((call) => call.args), refused };
  });
  expect(seen.sent).toEqual([[{ hi: 1 }], ["own id"], ["just a string"]]);
  expect(seen.refused).toContain("Receiving end does not exist");
});

test("onMessage: sendResponse, a promise, true to answer later, or no answer", async ({ page }) => {
  await open(page);
  const sent = await page.evaluate(async () => {
    chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
      if (message === "sync") sendResponse({ got: sender.tab.id });
      if (message === "later") {
        setTimeout(() => sendResponse("late"));
        return true;
      }
      if (message === "promise") return Promise.resolve("from a promise");
      return undefined;
    });
    for (const [call, text] of [[10, "sync"], [11, "later"], [12, "promise"], [13, "nobody"]]) {
      window.deliver({ type: "message", call, message: text, sender: { tab: { id: 7 } } });
    }
    await new Promise((resolve) => setTimeout(resolve, 20));
    return window.sent;
  });
  expect(sent).toContainEqual({ type: "answer", call: 10, value: { got: 7 } });
  expect(sent).toContainEqual({ type: "answer", call: 11, value: "late" });
  expect(sent).toContainEqual({ type: "answer", call: 12, value: "from a promise" });
  expect(sent).toContainEqual({ type: "no-answer", call: 13 });
  expect(sent.filter((message) => message.call === 10)).toHaveLength(1);
});

test("a port posts what was queued once the browser opens it, and closes both ways", async ({ page }) => {
  await open(page);
  const seen = await page.evaluate(async () => {
    const out = { received: [], disconnected: 0 };
    const port = chrome.runtime.connect({ name: "panel" });
    port.onMessage.addListener((message, from) => out.received.push([message, from === port]));
    port.onDisconnect.addListener((from) => (out.disconnected += from === port ? 1 : 100));
    port.postMessage("early");
    out.beforeOpen = window.sent.length;
    window.deliver({ type: "result", id: 1, value: 42 });
    await Promise.resolve();
    port.postMessage("late");
    window.deliver({ type: "port.message", port: 42, message: { reply: true } });
    window.deliver({ type: "port.closed", port: 42 });
    try {
      port.postMessage("after");
    } catch (error) {
      out.thrown = error.message;
    }
    // One the other side opens.
    let opened = null;
    chrome.runtime.onConnect.addListener((p) => (opened = p));
    window.deliver({ type: "port.open", port: 43, name: "from-tab", sender: { tab: { id: 3 } } });
    opened.postMessage("hello");
    opened.disconnect();
    out.opened = { name: opened.name, tab: opened.sender.tab.id };
    out.sent = window.sent;
    out.name = port.name;
    return out;
  });
  expect(seen.name).toBe("panel");
  expect(seen.beforeOpen).toBe(1);
  expect(seen.sent[0]).toMatchObject({ type: "call", method: "runtime.connect", args: ["panel"] });
  expect(seen.sent.slice(1, 3)).toEqual([
    { type: "port.post", port: 42, message: "early" },
    { type: "port.post", port: 42, message: "late" },
  ]);
  expect(seen.received).toEqual([[{ reply: true }, true]]);
  expect(seen.disconnected).toBe(1);
  expect(seen.thrown).toContain("disconnected");
  expect(seen.opened).toEqual({ name: "from-tab", tab: 3 });
  expect(seen.sent.slice(3)).toEqual([
    { type: "port.post", port: 43, message: "hello" },
    { type: "port.disconnect", port: 43 },
  ]);
});

test("a port the browser refuses to open is disconnected", async ({ page }) => {
  await open(page);
  const seen = await page.evaluate(async () => {
    const port = chrome.tabs.connect(5, { name: "x", frameId: 0 });
    let disconnected = false;
    port.onDisconnect.addListener(() => (disconnected = true));
    const call = window.sent[0];
    window.deliver({ type: "error", id: call.id, message: "No tab" });
    await new Promise((resolve) => setTimeout(resolve));
    return { call, disconnected };
  });
  expect(seen.call.args).toEqual([5, "x", 0]);
  expect(seen.disconnected).toBe(true);
});

test("events, i18n and the extension's own facts", async ({ page }) => {
  await open(page);
  const seen = await page.evaluate(() => {
    const out = { all: [], local: [] };
    chrome.storage.onChanged.addListener((changes, area) => out.all.push([changes, area]));
    chrome.storage.local.onChanged.addListener((changes) => out.local.push(changes));
    window.deliver({ type: "event", name: "storage.onChanged", args: [{ a: { newValue: 1 } }, "local"] });
    window.deliver({ type: "event", name: "storage.onChanged", args: [{ b: { oldValue: 2 } }, "sync"] });
    return {
      ...out,
      message: chrome.i18n.getMessage("Greeting", ["A", "B"]),
      missing: chrome.i18n.getMessage("nothing"),
      url: chrome.runtime.getURL("/popup.html"),
      manifest: chrome.runtime.getManifest().name,
      same: browser === chrome,
      frozen: Object.isFrozen(chrome),
    };
  });
  expect(seen.all).toEqual([
    [{ a: { newValue: 1 } }, "local"],
    [{ b: { oldValue: 2 } }, "sync"],
  ]);
  expect(seen.local).toEqual([{ a: { newValue: 1 } }]);
  expect(seen.message).toBe("Hello, A and B ($)");
  expect(seen.missing).toBe("");
  expect(seen.url).toBe("chrome-extension://abcdefghijklmnopabcdefghijklmnop/popup.html");
  expect(seen.manifest).toBe("Test");
  expect(seen.same).toBe(true);
  expect(seen.frozen).toBe(true);
});

test("the toolbar button is the manifest's own, and its calls go to the browser", async ({ page }) => {
  await open(page, { manifest_version: 3, name: "S", version: "1", action: { default_popup: "popup.html" } });
  const seen = await page.evaluate(async () => {
    const clicked = [];
    chrome.action.onClicked.addListener((tab) => clicked.push(tab.id));
    chrome.action.setBadgeText({ text: "3", tabId: 5 });
    window.deliver({ type: "event", name: "action.onClicked", args: [{ id: 5 }] });
    return {
      sent: window.sent,
      clicked,
      others: [typeof chrome.browserAction, typeof chrome.pageAction],
      textColor: typeof chrome.action.setBadgeTextColor,
    };
  });
  expect(seen.sent).toEqual([{ type: "call", id: 1, method: "action.setBadgeText", args: [{ text: "3", tabId: 5 }] }]);
  expect(seen.clicked).toEqual([5]);
  expect(seen.others).toEqual(["undefined", "undefined"]);
  expect(seen.textColor).toBe("function");
});

test("a version 2 page action shows in a tab through the same calls", async ({ page }) => {
  await open(page, { manifest_version: 2, name: "P", version: "1", page_action: {} });
  const seen = await page.evaluate(() => {
    chrome.pageAction.show(4);
    return { sent: window.sent, action: typeof chrome.action, badge: typeof chrome.pageAction.setBadgeText };
  });
  expect(seen.sent).toEqual([{ type: "call", id: 1, method: "action.show", args: [4] }]);
  expect(seen.action).toBe("undefined");
  expect(seen.badge).toBe("undefined");
});

test("permissions and scripting go to the browser, and their events come back", async ({ page }) => {
  await open(page);
  const seen = await page.evaluate(async () => {
    const added = [];
    const before = typeof chrome.scripting;
    let during = null;
    chrome.permissions.onAdded.addListener((what) => {
      added.push(what);
      during = typeof chrome.scripting;
    });
    const asked = chrome.permissions.request({ permissions: ["scripting"], origins: ["*://www.youtube.com/*"] });
    window.deliver({ type: "result", id: 1, value: true });
    window.deliver({ type: "event", name: "permissions.onAdded", args: [{ permissions: ["scripting"], origins: [] }] });
    chrome.scripting.registerContentScripts([{ id: "a", matches: ["*://www.youtube.com/*"], js: ["c.js"] }]);
    const result = { granted: await asked, added, before, during, sent: window.sent.map((call) => [call.method, call.args]) };
    window.deliver({ type: "event", name: "permissions.onRemoved", args: [{ permissions: ["scripting"], origins: [] }] });
    result.after = typeof chrome.scripting;
    return result;
  });
  expect(seen.granted).toBe(true);
  // Only once it is given, as in Chrome, and gone again with it.
  expect([seen.before, seen.during, seen.after]).toEqual(["undefined", "object", "undefined"]);
  expect(seen.added).toEqual([{ permissions: ["scripting"], origins: [] }]);
  expect(seen.sent).toEqual([
    ["permissions.request", [{ permissions: ["scripting"], origins: ["*://www.youtube.com/*"] }]],
    ["scripting.registerContentScripts", [[{ id: "a", matches: ["*://www.youtube.com/*"], js: ["c.js"] }]]],
  ]);
});

test("setIcon's drawn pixels reach the browser as bytes, one image or one per size", async ({ page }) => {
  await open(page, { name: "Test", version: "1", action: {} });
  const sent = await page.evaluate(() => {
    const canvas = new OffscreenCanvas(2, 1);
    const context = canvas.getContext("2d");
    context.fillStyle = "rgb(255, 0, 0)";
    context.fillRect(0, 0, 1, 1);
    const image = context.getImageData(0, 0, 2, 1);
    chrome.action.setIcon({ imageData: image, tabId: 3 });
    chrome.action.setIcon({ imageData: { 16: image, 32: image } }, () => {});
    chrome.action.setIcon({ path: "icon.png" });
    return window.sent;
  });
  const bytes = Buffer.from([255, 0, 0, 255, 0, 0, 0, 0]).toString("base64");
  const one = { width: 2, height: 1, rgba: bytes };
  expect(sent.map((m) => [m.method, m.args])).toEqual([
    ["action.setIcon", [{ imageData: one, tabId: 3 }]],
    ["action.setIcon", [{ imageData: { 16: one, 32: one } }]],
    ["action.setIcon", [{ path: "icon.png" }]],
  ]);
});

test("an install told before the background listens is kept for its first listener", async ({ page }) => {
  await open(page);
  const heard = await page.evaluate(
    () =>
      new Promise((resolve) => {
        // The browser tells of it before the background's script ran.
        window.deliver({ type: "event", name: "runtime.onInstalled", args: [{ reason: "install" }] });
        const got = [];
        chrome.runtime.onInstalled.addListener((details) => got.push(details));
        // Told once only: a second listener gets nothing.
        chrome.runtime.onInstalled.addListener((details) => got.push({ second: details }));
        // Other events are not kept.
        window.deliver({ type: "event", name: "tabs.onCreated", args: [{ id: 1 }] });
        const tabs = [];
        chrome.tabs.onCreated.addListener((tab) => tabs.push(tab));
        setTimeout(() => resolve({ got, tabs }), 50);
      })
  );
  expect(heard).toEqual({ got: [{ reason: "install" }], tabs: [] });
});

test("alarms: there with their permission, Chrome's argument forms, onAlarm", async ({ page }) => {
  await open(page, { name: "Test", version: "1", permissions: ["alarms"] });
  const seen = await page.evaluate(async () => {
    const fired = [];
    chrome.alarms.onAlarm.addListener((alarm) => fired.push(alarm.name));
    chrome.alarms.create({ delayInMinutes: 1 });
    chrome.alarms.create("poll", { periodInMinutes: 5 });
    chrome.alarms.get(() => {});
    chrome.alarms.clear("poll", () => {});
    window.deliver({ type: "event", name: "alarms.onAlarm", args: [{ name: "poll", scheduledTime: 1 }] });
    return { sent: window.sent.map((m) => [m.method, m.args]), fired };
  });
  expect(seen.sent).toEqual([
    ["alarms.create", [null, { delayInMinutes: 1 }]],
    ["alarms.create", ["poll", { periodInMinutes: 5 }]],
    ["alarms.get", [null]],
    ["alarms.clear", ["poll"]],
  ]);
  expect(seen.fired).toEqual(["poll"]);
});

test("without the alarms permission there is no chrome.alarms", async ({ page }) => {
  await open(page);
  expect(await page.evaluate(() => typeof chrome.alarms)).toBe("undefined");
});

test("windows: calls go to the browser, its events come back", async ({ page }) => {
  await open(page);
  const seen = await page.evaluate(() => {
    const focus = [];
    chrome.windows.onFocusChanged.addListener((id) => focus.push(id));
    chrome.windows.getCurrent({ populate: true }, () => {});
    chrome.windows.get(chrome.windows.WINDOW_ID_CURRENT);
    chrome.windows.create({ url: "popup.html", type: "popup", width: 400, height: 600 });
    window.deliver({ type: "event", name: "windows.onFocusChanged", args: [chrome.windows.WINDOW_ID_NONE] });
    return { sent: window.sent.map((m) => [m.method, m.args]), focus };
  });
  expect(seen.sent).toEqual([
    ["windows.getCurrent", [{ populate: true }]],
    ["windows.get", [-2]],
    ["windows.create", [{ url: "popup.html", type: "popup", width: 400, height: 600 }]],
  ]);
  expect(seen.focus).toEqual([-1]);
});

test("declarativeNetRequest: there with its permission, its calls go to the browser", async ({ page }) => {
  await open(page, { name: "Blocker", version: "1", permissions: ["declarativeNetRequest"] });
  const sent = await page.evaluate(() => {
    const dnr = chrome.declarativeNetRequest;
    dnr.updateDynamicRules({ addRules: [{ id: 1, action: { type: "block" }, condition: { urlFilter: "||ads.example^" } }] });
    dnr.getEnabledRulesets(() => {});
    return { sent: window.sent.map((m) => [m.method, m.args]), max: dnr.MAX_NUMBER_OF_DYNAMIC_RULES };
  });
  expect(sent.sent).toEqual([
    ["declarativeNetRequest.updateDynamicRules", [{ addRules: [{ id: 1, action: { type: "block" }, condition: { urlFilter: "||ads.example^" } }] }]],
    ["declarativeNetRequest.getEnabledRulesets", []],
  ]);
  expect(sent.max).toBe(30000);
});
