// Velocity Browser - windows for an extension.
//
// The web engine gives an extension no windows of its own. Velocity opens
// them itself, and this script gives the extension's background and its
// pages the part of chrome.windows that extensions use - and the pages of
// those windows in chrome.tabs.query - by asking Velocity through the
// extension's bridge page (velocity/bridge.html), which Velocity keeps open
// in the engine for this extension. Where the engine has chrome.windows of
// its own, this script does nothing.
(() => {
  const api = globalThis.chrome;
  if (!api || !api.runtime || !api.runtime.id) return;
  if (api.windows && typeof api.windows.create === "function") return;
  if (api.__velocityWindows) return;

  const KEY = "__velocityWindows";
  const PORT = "velocity:windows";
  const BRIDGE = api.runtime.getURL("velocity/bridge.html");
  // The bridge page is opened when the extension starts; a call made
  // before it is there waits for it this long.
  const PATIENCE_MS = 8000;

  // The windows of this extension Velocity has open, as far as this script
  // knows (from Velocity's answers and news); null until it knows.
  let open = null;

  // One call to Velocity: a port of its own, answered on it. A call for a
  // window waits a moment for the bridge page, which may be opening; a
  // query of tabs does not - without the bridge there is nothing to add.
  function call(method, args) {
    const patient = method !== "tabs";
    return new Promise((resolve, reject) => {
      const started = Date.now();
      const attempt = () => {
        let port;
        try {
          port = api.runtime.connect({ name: PORT });
        } catch (error) {
          reject(error);
          return;
        }
        let answered = false;
        // Once the bridge has the call it is not made again: it may have
        // been carried out already (a window opened).
        let taken = false;
        port.onMessage.addListener((message) => {
          if (message && message[KEY] === "taken") taken = true;
          if (!message || message[KEY] !== "answer") return;
          answered = true;
          try {
            port.disconnect();
          } catch (error) {}
          if (message.error) reject(new Error(message.error));
          else resolve(message.value);
        });
        port.onDisconnect.addListener(() => {
          void api.runtime.lastError;
          if (answered) return;
          if (taken) reject(new Error("Velocity's bridge went away before it answered"));
          else if (patient && Date.now() - started < PATIENCE_MS) setTimeout(attempt, 150);
          else reject(new Error("Velocity has no windows for this extension here"));
        });
        port.postMessage({ [KEY]: "call", method, args });
      };
      attempt();
    });
  }

  // Chrome's APIs take a callback or return a promise; both are kept.
  function method(name, then) {
    return function (...args) {
      const callback = typeof args[args.length - 1] === "function" ? args.pop() : null;
      const promise = call(name, args).then((value) => {
        if (then) then(value);
        return value;
      });
      if (!callback) return promise;
      promise.then(
        (value) => callback(value),
        (error) => {
          console.warn(`chrome.windows.${name}: ${error.message}`);
          callback(undefined);
        },
      );
      return undefined;
    };
  }

  const listeners = new Map();
  function event(name) {
    const set = new Set();
    listeners.set(name, set);
    return {
      addListener: (listener) => set.add(listener),
      removeListener: (listener) => set.delete(listener),
      hasListener: (listener) => set.has(listener),
      hasListeners: () => set.size > 0,
    };
  }

  // Velocity's news of the windows, sent by the bridge page alone.
  api.runtime.onMessage.addListener((message, sender) => {
    if (!message || message[KEY] !== "event") return;
    if (!sender || sender.id !== api.runtime.id || sender.url !== BRIDGE) return;
    if (open && message.name === "onCreated" && message.args && message.args[0]) open.add(message.args[0].id);
    if (open && message.name === "onRemoved") open.delete(message.args && message.args[0]);
    const set = listeners.get(message.name);
    if (!set) return;
    for (const listener of [...set]) {
      try {
        listener(...(message.args || []));
      } catch (error) {
        console.error(error);
      }
    }
  });

  const windows = {
    WINDOW_ID_NONE: -1,
    WINDOW_ID_CURRENT: -2,
    CreateType: { NORMAL: "normal", POPUP: "popup", PANEL: "panel" },
    WindowType: { NORMAL: "normal", POPUP: "popup", PANEL: "panel", APP: "app", DEVTOOLS: "devtools" },
    WindowState: {
      NORMAL: "normal",
      MINIMIZED: "minimized",
      MAXIMIZED: "maximized",
      FULLSCREEN: "fullscreen",
      LOCKED_FULLSCREEN: "locked-fullscreen",
    },
    create: method("create", (window) => {
      if (open && window && typeof window.id === "number") open.add(window.id);
    }),
    get: method("get"),
    getAll: method("getAll"),
    getCurrent: method("getCurrent"),
    getLastFocused: method("getLastFocused"),
    update: method("update"),
    remove: method("remove"),
    onCreated: event("onCreated"),
    onRemoved: event("onRemoved"),
    onFocusChanged: event("onFocusChanged"),
    onBoundsChanged: event("onBoundsChanged"),
  };
  // The engine may have the name without a working API behind it.
  try {
    Object.defineProperty(api, "windows", { value: windows, configurable: true, enumerable: true, writable: true });
  } catch (error) {
    api.windows = windows;
  }
  Object.defineProperty(api, "__velocityWindows", { value: true });

  // The pages of those windows are tabs to the extension as well: it looks
  // for its own window among the tabs to bring it forward or close it.
  // Queries about the current window are left to the engine alone.
  const tabs = api.tabs;
  if (tabs && typeof tabs.query === "function") {
    const engineQuery = tabs.query.bind(tabs);
    const query = function (info, callback) {
      const asked = info && typeof info === "object" ? info : {};
      const theirs = new Promise((resolve) => {
        try {
          const result = engineQuery(asked, (found) => {
            void api.runtime.lastError;
            resolve(Array.isArray(found) ? found : []);
          });
          if (result && typeof result.then === "function") result.then(resolve, () => resolve([]));
        } catch (error) {
          resolve([]);
        }
      });
      const wantsCurrent = asked.currentWindow === true || asked.lastFocusedWindow === true;
      // Nothing to ask while no window of the extension's is open.
      const none = wantsCurrent || (open !== null && open.size === 0);
      const ours = none
        ? Promise.resolve([])
        : call("tabs", [asked]).then(
            (answer) => {
              open = new Set(answer && Array.isArray(answer.windows) ? answer.windows : []);
              return answer && Array.isArray(answer.tabs) ? answer.tabs : [];
            },
            () => {
              // No bridge here: what opens from now on is told all the same.
              if (open === null) open = new Set();
              return [];
            },
          );
      const promise = Promise.all([theirs, ours]).then(([engine, own]) => {
        const shown = new Set(own.map((tab) => tab.url));
        // A page of Velocity's window the engine lists as well is told once,
        // as Velocity has it (with its window).
        return engine.filter((tab) => !shown.has(tab.url)).concat(own);
      });
      if (typeof callback !== "function") return promise;
      promise.then(callback, () => callback([]));
      return undefined;
    };
    try {
      Object.defineProperty(tabs, "query", { value: query, configurable: true, enumerable: true, writable: true });
    } catch (error) {
      tabs.query = query;
    }
  }
})();
