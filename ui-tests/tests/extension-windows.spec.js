// The two scripts Velocity puts into an extension that opens windows of its
// own (src/extensions/windows_shim.js and windows_bridge.js; the rules they
// carry calls to are Rust's, src/extensions/windows.rs). Run here in Node,
// each in a context of its own, over a stand-in for the engine's messaging
// between an extension's parts: ports that connect one part to every other
// part listening, messages copied as JSON. The browser's side - what
// Velocity answers - is played by the test.
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");
const vm = require("vm");

const source = (name) => fs.readFileSync(path.join(__dirname, "..", "..", "src", "extensions", name), "utf8");
const SHIM = source("windows_shim.js");
const BRIDGE = source("windows_bridge.js");
const ID = "abcdefghijklmnopabcdefghijklmnop";
const ORIGIN = `chrome-extension://${ID}/`;
const KEY = "__velocityWindows";

const tick = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms));
/** Why `promise` (of another context: neither a promise nor an error of
 * this one to the test's matchers) failed, or null if it did not. */
async function failure(promise) {
  try {
    await promise;
    return null;
  } catch (error) {
    return String(error && error.message);
  }
}
const copy = (value) => (value === undefined ? undefined : JSON.parse(JSON.stringify(value)));

function event() {
  const listeners = [];
  return {
    listeners,
    addListener: (listener) => listeners.push(listener),
    removeListener: (listener) => listeners.splice(listeners.indexOf(listener) >>> 0, 1),
    hasListener: (listener) => listeners.includes(listener),
  };
}

/** The parts of one extension, and the messaging between them. */
function extension() {
  const parts = [];

  function port(name, sender) {
    const end = { name, sender, onMessage: event(), onDisconnect: event(), peers: new Set(), open: true };
    // What the connecting side posts before the other side has it waits,
    // as in the engine.
    end.queue = sender ? null : [];
    const deliver = (sent) => {
      for (const peer of end.peers) setTimeout(() => peer.open && peer.onMessage.listeners.forEach((l) => l(copy(sent), peer)));
    };
    end.postMessage = (message) => {
      if (!end.open) throw new Error("Attempting to use a disconnected port object");
      if (end.queue) end.queue.push(copy(message));
      else deliver(copy(message));
    };
    end.flush = () => {
      const queued = end.queue || [];
      end.queue = null;
      queued.forEach(deliver);
    };
    end.disconnect = () => close(end, false);
    return end;
  }

  function close(end, notify) {
    if (!end.open) return;
    end.open = false;
    if (notify) end.onDisconnect.listeners.forEach((l) => l(end));
    for (const peer of end.peers) {
      peer.peers.delete(end);
      if (peer.open && peer.peers.size === 0) close(peer, true);
    }
    end.peers.clear();
  }

  /** A part of the extension at `url`: its background, a page, or - at a
   * website's address - a content script. */
  function part(url, globals = {}) {
    const self = { url, onConnect: event(), onMessage: event(), ports: new Set(), alive: true };
    const runtime = {
      id: ID,
      lastError: undefined,
      getURL: (page) => ORIGIN + String(page).replace(/^\//, ""),
      onConnect: self.onConnect,
      onMessage: self.onMessage,
      connect({ name }) {
        const mine = port(name, undefined);
        self.ports.add(mine);
        setTimeout(() => {
          const others = parts.filter((other) => other !== self && other.alive && other.onConnect.listeners.length);
          if (!others.length) return close(mine, true);
          for (const other of others) {
            const theirs = port(name, { id: ID, url: self.url });
            other.ports.add(theirs);
            mine.peers.add(theirs);
            theirs.peers.add(mine);
            other.onConnect.listeners.forEach((l) => l(theirs));
          }
          mine.flush();
        });
        return mine;
      },
      sendMessage(message) {
        const sent = copy(message);
        const sender = { id: ID, url: self.url };
        for (const other of parts.filter((other) => other !== self && other.alive)) {
          setTimeout(() => other.onMessage.listeners.forEach((l) => l(copy(sent), sender, () => {})));
        }
        return Promise.resolve();
      },
    };
    const chrome = { runtime, ...(globals.chrome || {}) };
    const context = vm.createContext({
      ...globals,
      chrome,
      console,
      setTimeout,
      clearTimeout,
      location: { origin: ORIGIN.slice(0, -1), href: url },
    });
    vm.runInContext("globalThis.window = globalThis;", context);
    self.context = context;
    self.chrome = chrome;
    self.run = (script) => vm.runInContext(script, context);
    /** The part goes away: its ports close on the other side. */
    self.end = () => {
      self.alive = false;
      for (const end of self.ports) close(end, false);
    };
    parts.push(self);
    return self;
  }

  return { part };
}

/** The bridge page, with Velocity's side played by `host`: it is handed
 * each call and answers it with `answer(id, { value } | { error })`. */
function bridge(ext, host) {
  const calls = [];
  const page = ext.part(ORIGIN + "velocity/bridge.html", {
    ipc: {
      postMessage(text) {
        const message = JSON.parse(text).windows;
        if (message.ready) return;
        calls.push(message);
        if (host) setTimeout(() => host(message, (id, answer) => page.context.__velocityWindowsAnswer(id, answer)));
      },
    },
  });
  page.run(BRIDGE);
  page.calls = calls;
  page.tell = (name, args) => page.context.__velocityWindowsEvent(name, args);
  return page;
}

/** The engine's own chrome.windows, as WebView2 has it: create() opens no
 * window and answers nothing; what it says of its own window it says. */
function engineWindows() {
  const focus = event();
  return {
    create: (options, callback) => setTimeout(() => callback(undefined)),
    getCurrent: (options, callback) => setTimeout(() => callback({ id: 7, left: 0, top: 0, width: 800, height: 600 })),
    update: (id, info, callback) => setTimeout(() => callback({ id, focused: !!info.focused })),
    onFocusChanged: focus,
    focus,
  };
}

test("the engine's windows, which open nothing, are replaced by Velocity's", async () => {
  const ext = extension();
  const own = engineWindows();
  const host = bridge(ext, (call, answer) => answer(call.id, { value: { id: 1000000001, type: "popup" } }));
  const background = ext.part(ORIGIN + "velocity/background.js", { chrome: { windows: own } });
  background.run(SHIM);
  expect(background.chrome.windows).not.toBe(own);
  expect(background.chrome[KEY]).toBe(true);
  expect(background.chrome.__velocityWindowsEngine).toBe("create,focus,getCurrent,onFocusChanged,update");
  expect(await background.chrome.windows.create({ url: "popup.html", type: "popup" })).toEqual({
    id: 1000000001,
    type: "popup",
  });
  expect(host.calls.map((call) => call.method)).toEqual(["create"]);
  // The engine's news of its own windows is heard as well, once listened to.
  const heard = [];
  expect(own.focus.listeners.length).toBe(0);
  background.chrome.windows.onFocusChanged.addListener((id) => heard.push(id));
  own.focus.listeners.forEach((listener) => listener(7));
  expect(heard).toEqual([7]);
});

test("without a bridge, the engine answers what it can, at once", async () => {
  const ext = extension();
  const background = ext.part(ORIGIN + "velocity/background.js", { chrome: { windows: engineWindows() } });
  background.run(SHIM);
  const started = Date.now();
  expect(await background.chrome.windows.getCurrent({})).toEqual({ id: 7, left: 0, top: 0, width: 800, height: 600 });
  // The engine's window brought forward, as a password manager does after
  // its own window closed: the engine's to answer.
  expect(await background.chrome.windows.update(7, { focused: true })).toEqual({ id: 7, focused: true });
  expect(Date.now() - started).toBeLessThan(500);
});

test("a call goes to Velocity through the bridge and its answer comes back", async () => {
  const ext = extension();
  const host = bridge(ext, (call, answer) => answer(call.id, { value: { id: 1000000001, type: call.args[0].type } }));
  const background = ext.part(ORIGIN + "velocity/background.js");
  background.run(SHIM);
  expect(background.chrome[KEY]).toBe(true);
  const created = await background.chrome.windows.create({ url: "popup.html", type: "popup" });
  expect(created).toEqual({ id: 1000000001, type: "popup" });
  expect(host.calls).toEqual([
    { id: 1, method: "create", args: [{ url: "popup.html", type: "popup" }], from: ORIGIN + "velocity/background.js" },
  ]);
  // The callback form, as older code uses it.
  const answered = await new Promise((resolve) => background.chrome.windows.getCurrent({ populate: true }, resolve));
  expect(answered).toEqual({ id: 1000000001 });
  // An error is the promise's; a callback is called without a window.
  const failing = bridge(ext, (call, answer) => answer(call.id, { error: "No window with id: 7." }));
  host.end();
  expect(await failure(background.chrome.windows.get(7))).toContain("No window with id: 7.");
  expect(failing.calls.map((call) => call.method)).toEqual(["get"]);
});

test("a call made before the bridge is there waits for it", async () => {
  const ext = extension();
  const background = ext.part(ORIGIN + "velocity/background.js");
  background.run(SHIM);
  const asked = background.chrome.windows.getLastFocused();
  await tick(400);
  const host = bridge(ext, (call, answer) => answer(call.id, { value: { id: 1 } }));
  expect(await asked).toEqual({ id: 1 });
  expect(host.calls.length).toBe(1);
});

test("a call the bridge took is not made again when the bridge goes", async () => {
  const ext = extension();
  const silent = bridge(ext, null);
  const background = ext.part(ORIGIN + "velocity/background.js");
  background.run(SHIM);
  const asked = background.chrome.windows.create({ url: "popup.html" });
  await tick(50);
  expect(silent.calls.length).toBe(1);
  silent.end();
  const later = bridge(ext, (call, answer) => answer(call.id, { value: { id: 2 } }));
  expect(await failure(asked)).toContain("went away");
  // Not made a second time: a window may have opened already.
  await tick(400);
  expect(later.calls.length).toBe(0);
});

test("only the extension's own pages may ask, not its content scripts", async () => {
  const ext = extension();
  const host = bridge(ext, (call, answer) => answer(call.id, { value: null }));
  const content = ext.part("https://example.com/login");
  content.run(SHIM);
  expect(await failure(content.chrome.windows.create({ url: "popup.html" }))).toContain("own pages");
  expect(host.calls).toEqual([]);
});

test("the tabs of the extension's windows are added to the engine's, and asked for only while some are open", async () => {
  const ext = extension();
  const popout = { id: 2000000001, windowId: 1000000001, url: ORIGIN + "popup/index.html?singleActionPopout=fido2_1" };
  let open = [1000000001];
  const host = bridge(ext, (call, answer) => answer(call.id, { value: { tabs: open.length ? [popout] : [], windows: open } }));
  const engine = [
    { id: 5, windowId: 1, url: "https://example.com/" },
    // The engine may list the page of Velocity's window as well: told once.
    { id: 9, windowId: -1, url: popout.url },
  ];
  const background = ext.part(ORIGIN + "velocity/background.js", {
    chrome: { tabs: { query: (info, callback) => setTimeout(() => callback(copy(engine))) } },
  });
  background.run(SHIM);
  const all = await background.chrome.tabs.query({ url: ORIGIN + "popup/index.html*" });
  expect(all).toEqual([engine[0], popout]);
  expect(host.calls[0].args).toEqual([{ url: ORIGIN + "popup/index.html*" }]);
  // The current window's tabs are the engine's alone.
  await new Promise((resolve) => background.chrome.tabs.query({ active: true, currentWindow: true }, resolve));
  expect(host.calls.length).toBe(1);
  // Once none is open, nothing is asked - until one opens.
  open = [];
  await background.chrome.tabs.query({});
  expect(host.calls.length).toBe(2);
  await background.chrome.tabs.query({});
  expect(host.calls.length).toBe(2);
  host.tell("onCreated", [{ id: 1000000002 }]);
  await tick(20);
  await background.chrome.tabs.query({});
  expect(host.calls.length).toBe(3);
});

test("without a bridge, a query of tabs is the engine's at once", async () => {
  const ext = extension();
  const engine = [{ id: 5, windowId: 1, url: "https://example.com/" }];
  const background = ext.part(ORIGIN + "velocity/background.js", {
    chrome: { tabs: { query: () => Promise.resolve(copy(engine)) } },
  });
  background.run(SHIM);
  const started = Date.now();
  expect(await background.chrome.tabs.query({})).toEqual(engine);
  expect(Date.now() - started).toBeLessThan(500);
});

test("news of the windows is heard from the bridge alone", async () => {
  const ext = extension();
  const host = bridge(ext, null);
  const background = ext.part(ORIGIN + "velocity/background.js");
  background.run(SHIM);
  const heard = [];
  background.chrome.windows.onRemoved.addListener((id) => heard.push(id));
  const page = ext.part(ORIGIN + "popup.html");
  page.chrome.runtime.sendMessage({ [KEY]: "event", name: "onRemoved", args: [42] });
  await tick(20);
  expect(heard).toEqual([]);
  host.tell("onRemoved", [1000000001]);
  await tick(20);
  expect(heard).toEqual([1000000001]);
  expect(background.chrome.windows.WINDOW_ID_NONE).toBe(-1);
});

test("the tab of a window of Velocity's is closed, read and brought forward through Velocity", async () => {
  const ext = extension();
  const host = bridge(ext, (call, answer) =>
    answer(call.id, { value: call.method === "tabs.remove" ? null : { id: call.args[0], windowId: 1000000001 } }),
  );
  const engine = { removed: [], read: [] };
  const background = ext.part(ORIGIN + "velocity/background.js", {
    chrome: {
      tabs: {
        query: () => Promise.resolve([]),
        get: (id, callback) => setTimeout(() => (engine.read.push(id), callback({ id, windowId: 1 }))),
        update: (id, info, callback) => setTimeout(() => callback({ id, active: !!info.active })),
        remove: (ids, callback) => setTimeout(() => (engine.removed.push(ids), callback())),
      },
    },
  });
  background.run(SHIM);
  const tabs = background.chrome.tabs;
  // Velocity's tab: Velocity's to answer.
  await tabs.remove(2000000001);
  expect(await tabs.get(2000000001)).toEqual({ id: 2000000001, windowId: 1000000001 });
  await new Promise((resolve) => tabs.update(2000000001, { active: true }, resolve));
  expect(host.calls.map((call) => [call.method, call.args[0]])).toEqual([
    ["tabs.remove", 2000000001],
    ["tabs.get", 2000000001],
    ["tabs.update", 2000000001],
  ]);
  // The engine's tabs stay the engine's, also beside one of Velocity's.
  expect(await new Promise((resolve) => tabs.get(5, resolve))).toEqual({ id: 5, windowId: 1 });
  await tabs.remove([5, 2000000002]);
  expect(engine.removed).toEqual([[5]]);
  expect(engine.read).toEqual([5]);
  expect(host.calls.length).toBe(4);
  expect(host.calls[3]).toMatchObject({ method: "tabs.remove", args: [2000000002] });
});

test("a badge set once is set once: on the toolbar, and in the engine", async () => {
  const ext = extension();
  const host = bridge(ext, (call, answer) => answer(call.id, { value: null }));
  // The engine's own chrome.action, counting what it is told.
  const told = [];
  const engineAction = {
    setBadgeText: (details, callback) => {
      told.push(["setBadgeText", details.text]);
      setTimeout(() => callback && callback());
    },
    setBadgeBackgroundColor: (details, callback) => {
      told.push(["setBadgeBackgroundColor", details.color]);
      setTimeout(() => callback && callback());
    },
  };
  const background = ext.part(ORIGIN + "velocity/background.js", { chrome: { action: engineAction } });
  background.run(SHIM);
  await background.chrome.action.setBadgeText({ text: "3" });
  await new Promise((resolve) => background.chrome.action.setBadgeBackgroundColor({ color: "#d00" }, resolve));
  // Given time to call itself again, as it once did for ever.
  await tick(300);
  expect(host.calls.map((call) => call.method)).toEqual(["action.setBadgeText", "action.setBadgeBackgroundColor"]);
  expect(told).toEqual([
    ["setBadgeText", "3"],
    ["setBadgeBackgroundColor", "#d00"],
  ]);
});

test("the engine's APIs set again (the extension's permissions changed) are replaced again, each once", async () => {
  const ext = extension();
  const host = bridge(ext, (call, answer) => answer(call.id, { value: call.method === "create" ? { id: 1000000001, type: "popup" } : null }));
  const permissions = { onAdded: event(), onRemoved: event() };
  const told = [];
  const engineAction = () => ({
    setBadgeText: (details, callback) => {
      told.push(details.text);
      setTimeout(() => callback && callback());
    },
  });
  const background = ext.part(ORIGIN + "velocity/background.js", {
    chrome: { windows: engineWindows(), action: engineAction(), permissions },
  });
  background.run(SHIM);
  // The engine puts its own back, as it does when permissions change.
  background.chrome.windows = engineWindows();
  background.chrome.action = engineAction();
  permissions.onAdded.listeners.forEach((listener) => listener({ origins: ["https://example.com/*"] }));
  await tick(10);
  expect(await background.chrome.windows.create({ url: "popup.html", type: "popup" })).toEqual({
    id: 1000000001,
    type: "popup",
  });
  await background.chrome.action.setBadgeText({ text: "7" });
  // Told again: nothing is wrapped twice.
  permissions.onAdded.listeners.forEach((listener) => listener({}));
  await tick(10);
  await background.chrome.action.setBadgeText({ text: "8" });
  await tick(200);
  expect(host.calls.map((call) => call.method)).toEqual(["create", "action.setBadgeText", "action.setBadgeText"]);
  expect(told).toEqual(["7", "8"]);
});

test("told by Velocity that the engine set its APIs again (an extension loaded or went), Velocity's are put back", async () => {
  const ext = extension();
  const host = bridge(ext, (call, answer) => answer(call.id, { value: { id: 1000000001, type: "popup" } }));
  const background = ext.part(ORIGIN + "velocity/background.js", { chrome: { windows: engineWindows() } });
  background.run(SHIM);
  background.chrome.windows = engineWindows();
  host.tell("__velocityReinstall", []);
  await tick(20);
  expect(await background.chrome.windows.create({ url: "popup.html", type: "popup" })).toEqual({ id: 1000000001, type: "popup" });
  expect(host.calls.map((call) => call.method)).toEqual(["create"]);
});

test("a background given the engine's APIs again just after it started gets Velocity's back by itself", async () => {
  const ext = extension();
  const host = bridge(ext, (call, answer) => answer(call.id, { value: { id: 1000000001, type: "popup" } }));
  const background = ext.part(ORIGIN + "velocity/background.js", { chrome: { windows: engineWindows() } });
  background.run(SHIM);
  // The engine sets its APIs once more a moment after the scripts ran.
  await tick(30);
  background.chrome.windows = engineWindows();
  await tick(150);
  expect(await background.chrome.windows.create({ url: "popup.html", type: "popup" })).toEqual({ id: 1000000001, type: "popup" });
  expect(host.calls.map((call) => call.method)).toEqual(["create"]);
});

test("an extension popup resolves the active browser tab via pendingUrl or hash-stripped SPA url", async () => {
  const ext = extension();
  let activeUrl = "https://web.telegram.org/k/#@channel";
  bridge(ext, (call, answer) => {
    if (call.method === "activeTab") answer(call.id, { value: { url: activeUrl } });
    else answer(call.id, { value: { tabs: [], windows: [] } });
  });
  const popupUrl = ORIGIN + "popup.html";
  const engineTabs = [
    { id: 10, windowId: 2, active: true, url: popupUrl },
    { id: 21, windowId: 1, active: true, url: "https://web.telegram.org/k/" },
    { id: 22, windowId: 1, active: false, url: "about:blank", pendingUrl: "https://www.ivi.ru/watch/42" },
  ];
  const popup = ext.part(popupUrl, {
    location: { href: popupUrl },
    chrome: {
      tabs: {
        query: (info, callback) => {
          const list = info && info.currentWindow ? [engineTabs[0]] : engineTabs;
          setTimeout(() => callback(copy(list)));
        },
      },
    },
  });
  popup.run(SHIM);
  const hashMatch = await popup.chrome.tabs.query({ active: true, currentWindow: true });
  expect(hashMatch).toHaveLength(1);
  expect(hashMatch[0].id).toBe(21);

  activeUrl = "https://www.ivi.ru/watch/42";
  const pendingMatch = await popup.chrome.tabs.query({ active: true, currentWindow: true });
  expect(pendingMatch).toHaveLength(1);
  expect(pendingMatch[0].id).toBe(22);
});

test("per-tab action badges fall back to pendingUrl while a tab is navigating", async () => {
  const ext = extension();
  const host = bridge(ext, (call, answer) => answer(call.id, { value: null }));
  const background = ext.part(ORIGIN + "velocity/background.js", {
    chrome: {
      tabs: {
        get: (id, callback) => setTimeout(() => callback({ id, url: "", pendingUrl: "https://kinopoisk.ru/film/1" })),
      },
      action: { setBadgeText: (_details, callback) => setTimeout(() => callback && callback()) },
    },
  });
  background.run(SHIM);
  await background.chrome.action.setBadgeText({ tabId: 7, text: "4" });
  expect(host.calls).toHaveLength(1);
  expect(host.calls[0]).toMatchObject({
    method: "action.setBadgeText",
    args: [{ tabId: 7, text: "4", __velocityPage: "https://kinopoisk.ru/film/1" }],
  });
});
