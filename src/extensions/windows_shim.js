// Velocity Browser - windows for an extension.
//
// The web engine opens no window for an extension: its chrome.windows may
// be there, but create() makes no window and answers nothing. Velocity
// opens such windows itself, and this script gives the extension's
// background and its pages a chrome.windows that does - and the pages of
// those windows in chrome.tabs.query - by asking Velocity through the
// extension's bridge page (velocity/bridge.html), which Velocity keeps open
// in the engine of ordinary tabs. Where there is no bridge (the engine of a
// tab bound to a proxy), what the engine's own chrome.windows answers is
// answered, as before, and a window cannot be opened.
(() => {
  const api = globalThis.chrome;
  if (!api || !api.runtime || !api.runtime.id) return;
  if (api.__velocityWindows) return;

  const KEY = "__velocityWindows";
  const PORT = "velocity:windows";
  const EXT_ORIGIN = api.runtime.getURL("");
  const BRIDGE = api.runtime.getURL("velocity/bridge.html");
  // The bridge page is opened when the extension starts; a call that only
  // Velocity can answer, made before it is there, waits for it this long.
  const PATIENCE_MS = 8000;
  // Identifiers Velocity gives its windows start here (extensions/windows.rs).
  const FIRST_WINDOW_ID = 1000000001;
  // What the engine has of its own, kept for what it can answer.
  let engine = null;
  try {
    engine = api.windows || null;
  } catch (error) {}

  // The windows of this extension Velocity has open, as far as this script
  // knows (from Velocity's answers and news); null until it knows.
  let open = null;

  function noBridge() {
    const error = new Error("Velocity has no windows for this extension here");
    error.noBridge = true;
    return error;
  }

  // One call to Velocity: a port of its own, answered on it. A patient call
  // waits a moment for the bridge page, which may be opening; another one
  // gives up at once when there is none.
  function call(method, args, patient) {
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
          else reject(noBridge());
        });
        port.postMessage({ [KEY]: "call", method, args });
      };
      attempt();
    });
  }

  // The engine's own method `name`, called as Chrome's APIs are called.
  function engineCall(name, args) {
    const own = engine && engine[name];
    if (typeof own !== "function") return null;
    return new Promise((resolve, reject) => {
      try {
        const result = own.call(engine, ...args, (value) => {
          const error = api.runtime.lastError;
          if (error) reject(new Error(error.message));
          else resolve(value);
        });
        if (result && typeof result.then === "function") result.then(resolve, reject);
      } catch (error) {
        reject(error);
      }
    });
  }

  // Is the window `id` one of Velocity's?
  const velocitys = (id) => typeof id === "number" && id >= FIRST_WINDOW_ID;

  // Chrome's APIs take a callback or return a promise; both are kept.
  function method(name, then) {
    return function (...args) {
      const callback = typeof args[args.length - 1] === "function" ? args.pop() : null;
      // Only Velocity opens a window, and only it knows its own: such a
      // call waits for the bridge, as does one the engine has no answer
      // to. Anything else the engine answers where there is no bridge.
      const patient =
        name === "create" || velocitys(args[0]) || !(engine && typeof engine[name] === "function");
      const promise = call(name, args, patient)
        .catch((error) => {
          const fallback = error.noBridge && name !== "create" && engineCall(name, args);
          if (fallback) return fallback;
          throw error;
        })
        .then((value) => {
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
  function dispatch(name, args) {
    const set = listeners.get(name);
    if (!set) return;
    for (const listener of [...set]) {
      try {
        listener(...args);
      } catch (error) {
        console.error(error);
      }
    }
  }
  // An event: Velocity's news, and the engine's of its own windows - asked
  // of the engine only once the extension listens, so that the engine does
  // not wake the extension for events it never wanted.
  function event(name) {
    const set = new Set();
    listeners.set(name, set);
    let relayed = false;
    return {
      addListener(listener) {
        set.add(listener);
        if (relayed) return;
        relayed = true;
        try {
          const own = engine && engine[name];
          if (own && typeof own.addListener === "function") own.addListener((...args) => dispatch(name, args));
        } catch (error) {}
      },
      removeListener: (listener) => set.delete(listener),
      hasListener: (listener) => set.has(listener),
      hasListeners: () => set.size > 0,
    };
  }

  // Velocity's news of the windows, sent by the bridge page alone.
  // Wrap `runtime.onMessage` so internal `{ __velocityWindows: "event" }`
  // broadcasts do not leak into the extension's own message listeners.
  const isVelocityEvent = (message, sender) =>
    Boolean(
      message &&
        message[KEY] === "event" &&
        sender &&
        sender.id === api.runtime.id &&
        sender.url === BRIDGE,
    );
  const handleVelocityEvent = (message) => {
    // The engine has set its APIs again (an extension loaded or went, or
    // permissions changed): this script's go back in their place.
    if (message.name === "__velocityReinstall") {
      reinstall();
      return;
    }
    if (open && message.name === "onCreated" && message.args && message.args[0]) open.add(message.args[0].id);
    if (open && message.name === "onRemoved") open.delete(message.args && message.args[0]);
    dispatch(message.name, message.args || []);
  };
  const onMsg = api.runtime.onMessage;
  if (onMsg && typeof onMsg.addListener === "function") {
    const rawAdd = onMsg.addListener.bind(onMsg);
    const rawRemove = typeof onMsg.removeListener === "function" ? onMsg.removeListener.bind(onMsg) : null;
    const rawHas = typeof onMsg.hasListener === "function" ? onMsg.hasListener.bind(onMsg) : null;
    const wrappedListeners = new WeakMap();
    rawAdd((message, sender) => {
      if (isVelocityEvent(message, sender)) handleVelocityEvent(message);
    });
    define(onMsg, "addListener", function (listener) {
      if (typeof listener !== "function") return rawAdd(listener);
      if (wrappedListeners.has(listener)) return;
      const wrapped = function (message, sender, sendResponse) {
        if (isVelocityEvent(message, sender)) return undefined;
        return listener.call(this, message, sender, sendResponse);
      };
      wrappedListeners.set(listener, wrapped);
      return rawAdd(wrapped);
    });
    if (rawRemove) {
      define(onMsg, "removeListener", function (listener) {
        const wrapped = wrappedListeners.get(listener);
        if (wrapped) {
          wrappedListeners.delete(listener);
          return rawRemove(wrapped);
        }
        return rawRemove(listener);
      });
    }
    if (rawHas) {
      define(onMsg, "hasListener", function (listener) {
        const wrapped = wrappedListeners.get(listener);
        return rawHas(wrapped || listener);
      });
    }
  }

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
  // In the place of the engine's: on the namespace, or member by member
  // where the namespace cannot be replaced.
  //
  // The engine sets its own APIs again in the extension's pages when the
  // extension's permissions change (its access to sites, say): this one is
  // put in their place again then (`reinstall`, below).
  function installWindows() {
    if (api.windows === windows || (api.windows && api.windows.create === windows.create)) return;
    try {
      Object.defineProperty(api, "windows", { value: windows, configurable: true, enumerable: true, writable: true });
    } catch (error) {}
    if (api.windows !== windows && api.windows) {
      for (const [name, value] of Object.entries(windows)) {
        try {
          Object.defineProperty(api.windows, name, { value, configurable: true, enumerable: true, writable: true });
        } catch (error) {}
      }
    }
  }
  installWindows();
  const installed = !!api.windows && api.windows.create === windows.create;
  Object.defineProperty(api, KEY, { value: installed });
  // What the engine had of its own (the self-test reports it).
  let had = "none";
  try {
    if (engine) had = Object.keys(engine).sort().join(",") || "empty";
  } catch (error) {}
  Object.defineProperty(api, "__velocityWindowsEngine", { value: had });

  // The pages of those windows are tabs to the extension as well: it looks
  // for its own window among the tabs to bring it forward or close it.
  // Queries about the current window are left to the engine alone.
  // The address of the page this script runs in (a page of the extension's,
  // or its background).
  let here = "";
  try {
    here = String(globalThis.location && globalThis.location.href ? globalThis.location.href : "");
  } catch (error) {}
  function installTabs() {
  const tabs = api.tabs;
  // Already this script's: its methods are not wrapped again (the engine's
  // own, taken below, would then be this script's, calling itself).
  if (tabs && tabs.query && tabs.query.__velocity) return;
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
        : call("tabs", [asked], false).then(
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
      const promise = Promise.all([theirs, ours]).then(([engineTabs, own]) => {
        const ownIds = new Set(own.map((tab) => tab.id));
        const ownUrls = new Set(own.map((tab) => tab.url));
        // A page of Velocity's window the engine lists as well is told once,
        // as Velocity has it (with its window); never drop an unrelated web
        // tab whose URL happens to collide.
        const merged = engineTabs
          .filter(
            (tab) =>
              !ownIds.has(tab.id) &&
              !(typeof tab.url === "string" && tab.url.startsWith(EXT_ORIGIN) && ownUrls.has(tab.url)),
          )
          .concat(own);
        if (!wantsCurrent || !here || !engineTabs.some((tab) => tab.url === here)) return merged;
        return browsersTab(asked, merged);
      });
      if (typeof callback !== "function") return promise;
      promise.then(callback, () => callback([]));
      return undefined;
    };
    define(tabs, "query", query);

    // The page asking, shown over the browser's window (its toolbar
    // window): the engine counts it as the active tab of a window of its
    // own, where in Chrome the page's current window is the browser's and
    // its active tab the site the user is on - the tab a site's switch in
    // that window is for. Velocity says which tab that is; the engine's own
    // record of it is answered (its id, for sending it messages). Without
    // an answer, what the engine said stands.
    function browsersTab(asked, merged) {
      return call("activeTab", [], false).then(
        (active) => {
          if (!active || typeof active.url !== "string") return merged;
          const rest = Object.assign({}, asked);
          delete rest.currentWindow;
          delete rest.lastFocusedWindow;
          delete rest.active;
          delete rest.windowId;
          return new Promise((resolve) => {
            try {
              const result = engineQuery(rest, (found) => {
                void api.runtime.lastError;
                resolve(Array.isArray(found) ? found : []);
              });
              if (result && typeof result.then === "function") result.then(resolve, () => resolve([]));
            } catch (error) {
              resolve([]);
            }
          }).then((found) => {
            const stripHash = (u) => (typeof u === "string" ? u.split("#")[0] : "");
            const candidates = found.filter(
              (tab) => tab.url !== here && !(typeof tab.url === "string" && tab.url.startsWith(EXT_ORIGIN) && !active.url.startsWith(EXT_ORIGIN)),
            );
            let same = candidates.filter((tab) => tab.url === active.url);
            if (!same.length) {
              same = candidates.filter((tab) => tab.pendingUrl === active.url);
            }
            if (!same.length) {
              const target = stripHash(active.url);
              if (target) {
                same = candidates.filter(
                  (tab) => stripHash(tab.url) === target || stripHash(tab.pendingUrl) === target,
                );
              }
            }
            if (!same.length) return merged;
            const chosen =
              (active.title && same.find((tab) => tab.active && tab.title === active.title)) ||
              same.find((tab) => tab.active) ||
              (active.title && same.find((tab) => tab.title === active.title)) ||
              same[0];
            if (asked.active === true) return [Object.assign({}, chosen, { active: true })];
            return merged.filter((tab) => tab.url !== here).concat(chosen);
          });
        },
        () => merged,
      );
    }

    // Calls about the tab of one of Velocity's windows go to Velocity, as
    // when a password manager closes its window by its tab; the engine's
    // own tabs stay the engine's.
    const FIRST_TAB_ID = 2000000001;
    const ours = (id) => typeof id === "number" && id >= FIRST_TAB_ID;
    const settle = (promise, callback, name) => {
      if (typeof callback !== "function") return promise;
      promise.then(
        (value) => callback(value),
        (error) => {
          console.warn(`chrome.tabs.${name}: ${error.message}`);
          callback(undefined);
        },
      );
      return undefined;
    };
    for (const name of ["get", "update"]) {
      const own = tabs[name];
      if (typeof own !== "function") continue;
      define(tabs, name, function (...args) {
        if (!ours(args[0])) return own.apply(tabs, args);
        const callback = typeof args[args.length - 1] === "function" ? args.pop() : null;
        return settle(call("tabs." + name, args, true), callback, name);
      });
    }
    const engineRemove = tabs.remove;
    if (typeof engineRemove === "function") {
      define(tabs, "remove", function (ids, callback) {
        const list = Array.isArray(ids) ? ids : [ids];
        const mine = list.filter(ours);
        if (!mine.length) return engineRemove.apply(tabs, arguments);
        const theirs = list.filter((id) => !ours(id));
        const engineDone = theirs.length
          ? new Promise((resolve, reject) =>
              engineRemove.call(tabs, theirs, () => {
                const error = api.runtime.lastError;
                if (error) reject(new Error(error.message));
                else resolve();
              }),
            )
          : Promise.resolve();
        const done = Promise.all([...mine.map((id) => call("tabs.remove", [id], true)), engineDone]).then(
          () => undefined,
        );
        return settle(done, callback, "remove");
      });
    }
  }

  }
  installTabs();

  // Toolbar action (`chrome.action` / `chrome.browserAction`): badges, titles,
  // and `onClicked` for extensions without a popup.
  //
  // The engine's own method is taken once, before this one takes its place:
  // taken at the call, it was this one - which called itself again after
  // each answer, for ever (an extension that set a badge once kept the
  // browser and the engine busy from then on).
  const actionMethod = (apiName, rpcName) => {
    const ownNs = api[apiName];
    const ownFn = ownNs && typeof ownNs[rpcName] === "function" ? ownNs[rpcName].bind(ownNs) : null;
    return function (details, callback) {
      const cb = typeof callback === "function" ? callback : typeof details === "function" ? details : null;
      const arg = details && typeof details === "object" ? details : {};
      const promise = pageOf(arg.tabId)
        .then((page) => call(`action.${rpcName}`, [page ? Object.assign({}, arg, { __velocityPage: page }) : arg], false))
        .catch(() => undefined)
        .then(() => {
          if (!ownFn) return undefined;
          return new Promise((resolve) => {
            try {
              const res = ownFn(arg, () => {
                void api.runtime.lastError;
                resolve(undefined);
              });
              if (res && typeof res.then === "function") res.then(() => resolve(undefined), () => resolve(undefined));
            } catch (error) {
              resolve(undefined);
            }
          });
        });
      if (!cb) return promise;
      promise.then(() => cb(), () => cb());
      return undefined;
    };
  };
  // The address of the page in the engine's tab `tabId`, for values an
  // extension sets for that tab alone ("" when there is none to tell).
  function pageOf(tabId) {
    const engineTabs = api.tabs;
    if (typeof tabId !== "number" || !engineTabs || typeof engineTabs.get !== "function") return Promise.resolve("");
    const tabUrl = (tab) =>
      (tab && ((typeof tab.url === "string" && tab.url) || (typeof tab.pendingUrl === "string" && tab.pendingUrl))) || "";
    return new Promise((resolve) => {
      try {
        const result = engineTabs.get(tabId, (tab) => {
          void api.runtime.lastError;
          resolve(tabUrl(tab));
        });
        if (result && typeof result.then === "function") {
          result.then((tab) => resolve(tabUrl(tab)), () => resolve(""));
        }
      } catch (error) {
        resolve("");
      }
    });
  }

  const onActionClicked = event("action.onClicked");
  function installActions() {
  for (const nsName of ["action", "browserAction"]) {
    const existing = api[nsName];
    const target = existing && typeof existing === "object" ? existing : {};
    if (target.setBadgeText && target.setBadgeText.__velocity) continue;
    define(target, "setBadgeText", actionMethod(nsName, "setBadgeText"));
    define(target, "setBadgeBackgroundColor", actionMethod(nsName, "setBadgeBackgroundColor"));
    define(target, "setTitle", actionMethod(nsName, "setTitle"));
    define(target, "onClicked", onActionClicked);
    if (!existing) {
      try {
        Object.defineProperty(api, nsName, { value: target, configurable: true, enumerable: true, writable: true });
      } catch (error) {}
    }
  }

  }
  installActions();

  // The engine has set its own APIs again (see `installWindows`): this
  // script's go back in their place, once the engine is done.
  //
  // The engine sets them again on a thread of its own, a moment after it
  // was told to (and after this script may have heard of it): put back
  // then, and again a little later - each time nothing where they still
  // are this script's.
  let reinstalls = 0;
  let reinstallTimer = 0;
  const REINSTALL_DELAYS = [150, 600, 2400];
  try {
    Object.defineProperty(api, "__velocityReinstalls", { get: () => reinstalls, configurable: true });
  } catch (error) {}
  function applyShims() {
    installWindows();
    installTabs();
    installActions();
  }
  function reinstall() {
    reinstalls += 1;
    if (reinstallTimer) {
      clearTimeout(reinstallTimer);
      reinstallTimer = 0;
    }
    applyShims();
    let step = 0;
    const next = () => {
      if (step >= REINSTALL_DELAYS.length) {
        reinstallTimer = 0;
        return;
      }
      const delay = REINSTALL_DELAYS[step++];
      reinstallTimer = setTimeout(() => {
        reinstallTimer = 0;
        applyShims();
        next();
      }, delay);
    };
    next();
  }
  // A background that has just started (the engine starts an extension's
  // service worker for each event, after it stopped for being idle) is
  // given the engine's APIs once more a moment after its scripts ran: they
  // go back in their place then as well.
  reinstall();
  reinstalls = 0;
  try {
    if (api.permissions && api.permissions.onAdded) api.permissions.onAdded.addListener(reinstall);
    if (api.permissions && api.permissions.onRemoved) api.permissions.onRemoved.addListener(reinstall);
  } catch (error) {}
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("pagehide", () => {
      if (reinstallTimer) {
        clearTimeout(reinstallTimer);
        reinstallTimer = 0;
      }
    });
  }

  function define(target, name, value) {
    // Marked as this script's, so that it is never wrapped by itself.
    if (typeof value === "function") {
      try {
        Object.defineProperty(value, "__velocity", { value: true });
      } catch (error) {}
    }
    try {
      Object.defineProperty(target, name, { value, configurable: true, enumerable: true, writable: true });
    } catch (error) {
      target[name] = value;
    }
  }
})();
