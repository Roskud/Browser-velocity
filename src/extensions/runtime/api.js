// Velocity Browser - the `chrome` object of extensions run by the browser's
// own runtime (engines that run no extensions themselves: Servo).
//
// Put into an extension's pages and its content scripts before their own
// scripts. Every call goes to the browser through `transport`, the bridge of
// the engine's layer:
//   transport.send(message)    - a JSON-able object to the browser;
//   transport.onMessage(fn)    - fn(message) for each message from it.
// A call is {type: "call", id, method, args}; the browser answers
// {type: "result", id, value} or {type: "error", id, message}, and sends
// {type: "event", name, args} for an event (storage.onChanged...) and
// {type: "message", call, message, sender} for a message to this part.
//
// What the browser does with a call is Rust's (src/extensions/runtime):
// this file only shapes Chrome's API over it - promises and callbacks,
// lastError, events - and holds no decision of its own.
(function install(global, transport) {
  "use strict";
  if (!transport || global.__velocityChrome) return;

  let nextId = 1;
  const pending = new Map();
  let lastError = null;

  /** A call to the browser: a promise of its answer. */
  function call(method, args) {
    const id = nextId++;
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      transport.send({ type: "call", id, method, args: args === undefined ? [] : args });
    });
  }

  /**
   * Chrome's two ways of answering: a promise, or a callback (with
   * runtime.lastError set while it runs when the call failed). A function
   * is never an argument the browser takes, so a last one is the callback.
   */
  function answer(promise, callback) {
    if (!callback) return promise;
    promise.then(
      (value) => callback(value),
      (error) => {
        lastError = { message: String((error && error.message) || error) };
        try {
          callback();
        } finally {
          lastError = null;
        }
      }
    );
    return undefined;
  }

  function takeCallback(args) {
    return typeof args[args.length - 1] === "function" ? args.pop() : null;
  }

  function api(method) {
    return function (...args) {
      const callback = takeCallback(args);
      return answer(call(method, args), callback);
    };
  }

  /**
   * An event: addListener, removeListener, hasListener(s). A `held` event
   * that comes before anyone listens is kept for the first listener (the
   * browser may tell of an install before the background's script ran).
   */
  function event(held) {
    const listeners = new Set();
    let kept = null;
    return {
      addListener(listener) {
        if (typeof listener !== "function") return;
        listeners.add(listener);
        if (kept) {
          const args = kept;
          kept = null;
          setTimeout(() => {
            try {
              listener(...args);
            } catch (error) {
              console.error(error);
            }
          });
        }
      },
      removeListener(listener) {
        listeners.delete(listener);
      },
      hasListener(listener) {
        return listeners.has(listener);
      },
      hasListeners() {
        return listeners.size > 0;
      },
      dispatch(...args) {
        if (held && listeners.size === 0) {
          kept = args;
          return [];
        }
        const results = [];
        for (const listener of [...listeners]) {
          try {
            results.push(listener(...args));
          } catch (error) {
            console.error(error);
          }
        }
        return results;
      },
    };
  }

  const events = {
    "storage.onChanged": event(),
    "runtime.onMessage": event(),
    "runtime.onConnect": event(),
    "runtime.onInstalled": event(true),
    "runtime.onStartup": event(true),
    "tabs.onUpdated": event(),
    "tabs.onActivated": event(),
    "tabs.onRemoved": event(),
    "tabs.onCreated": event(),
    "webRequest.onBeforeRequest": event(),
    "webRequest.onBeforeSendHeaders": event(),
    "webRequest.onSendHeaders": event(),
    "webRequest.onHeadersReceived": event(),
    "webRequest.onResponseStarted": event(),
    "webRequest.onBeforeRedirect": event(),
    // Never fired here: the browser does not swap a tab's contents.
    "tabs.onReplaced": event(),
    "webNavigation.onBeforeNavigate": event(),
    "webNavigation.onCommitted": event(),
    "webNavigation.onDOMContentLoaded": event(),
    "webNavigation.onCompleted": event(),
    "webNavigation.onHistoryStateUpdated": event(),
    "webNavigation.onReferenceFragmentUpdated": event(),
    "webNavigation.onErrorOccurred": event(),
    // Frames are not reported on this engine; nor are new windows a page
    // opens, as targets of its own.
    "webNavigation.onCreatedNavigationTarget": event(),
    "webNavigation.onTabReplaced": event(),
    "action.onClicked": event(),
    "alarms.onAlarm": event(),
    "commands.onCommand": event(),
    "contextMenus.onClicked": event(),
    "cookies.onChanged": event(),
    "history.onVisited": event(),
    "bookmarks.onCreated": event(),
    "bookmarks.onRemoved": event(),
    "bookmarks.onChanged": event(),
    "bookmarks.onMoved": event(),
    "downloads.onCreated": event(),
    "downloads.onChanged": event(),
    "downloads.onErased": event(),
    "notifications.onClosed": event(),
    "notifications.onClicked": event(),
    "notifications.onButtonClicked": event(),
    "windows.onCreated": event(),
    "windows.onRemoved": event(),
    "windows.onFocusChanged": event(),
    "windows.onBoundsChanged": event(),
    "permissions.onAdded": event(),
    "permissions.onRemoved": event(),
  };

  function storageArea(area) {
    const changed = event();
    return {
      get: api(`storage.${area}.get`),
      set: api(`storage.${area}.set`),
      remove: api(`storage.${area}.remove`),
      clear: api(`storage.${area}.clear`),
      getBytesInUse: api(`storage.${area}.getBytesInUse`),
      setAccessLevel: api(`storage.${area}.setAccessLevel`),
      onChanged: changed,
    };
  }

  // The policy's store: there is no policy here, so it is empty and read-only
  // (what Chrome shows for an extension no administrator configured).
  function managedArea() {
    const wrap = (work) => (...args) => {
      const callback = takeCallback(args);
      return answer(Promise.resolve().then(() => work(...args)), callback);
    };
    const readOnly = () => {
      throw new Error("This is a read-only store.");
    };
    return {
      get: wrap((keys) => (keys && typeof keys === "object" && !Array.isArray(keys) ? { ...keys } : {})),
      getBytesInUse: wrap(() => 0),
      set: wrap(readOnly),
      remove: wrap(readOnly),
      clear: wrap(readOnly),
      onChanged: event(),
    };
  }

  const storage = {
    managed: managedArea(),
    local: storageArea("local"),
    sync: storageArea("sync"),
    session: storageArea("session"),
    onChanged: events["storage.onChanged"],
  };

  // Ports. One object for the extension's code from its creation on; the
  // browser's number for it comes with the answer to `connect` (what is
  // posted before that waits), or with `port.open` for one opened to us.
  const ports = new Map();
  function makePort(name, sender) {
    let id = null;
    let open = true;
    const queued = [];
    const port = {
      name: name || "",
      sender,
      onMessage: event(),
      onDisconnect: event(),
      postMessage(message) {
        if (!open) throw new Error("Attempting to use a disconnected port object");
        if (id === null) queued.push(message);
        else transport.send({ type: "port.post", port: id, message });
      },
      disconnect() {
        if (!open) return;
        open = false;
        queued.length = 0;
        if (id !== null) {
          ports.delete(id);
          transport.send({ type: "port.disconnect", port: id });
        }
      },
    };
    const control = {
      port,
      opened(number) {
        id = number;
        if (!open) {
          transport.send({ type: "port.disconnect", port: id });
          return;
        }
        ports.set(id, control);
        for (const message of queued.splice(0)) transport.send({ type: "port.post", port: id, message });
      },
      closed() {
        if (!open) return;
        open = false;
        queued.length = 0;
        if (id !== null) ports.delete(id);
        port.onDisconnect.dispatch(port);
      },
    };
    return control;
  }

  function connect(method, args, name) {
    const control = makePort(name);
    call(method, args).then(
      (number) => control.opened(number),
      () => control.closed()
    );
    return control.port;
  }

  const runtime = {
    get lastError() {
      return lastError || undefined;
    },
    get id() {
      return global.__velocityExtensionId || "";
    },
    getURL(path) {
      return `chrome-extension://${runtime.id}/${String(path).replace(/^\/+/, "")}`;
    },
    getManifest() {
      return global.__velocityExtensionManifest || {};
    },
    getPlatformInfo: api("runtime.getPlatformInfo"),
    // The extension is loaded again: its pages stop, its background starts
    // anew; nobody is left to be answered.
    reload() {
      call("runtime.reload", []).catch(() => {});
    },
    // The extension is loaded again: its pages stop, its background starts
    // anew; nobody is left to be answered.
    reload() {
      call("runtime.reload", []).catch(() => {});
    },
    sendMessage(...args) {
      // (extensionId?, message, options?, callback?), as Chrome reads it:
      // a string first, with more after it, is an extension's id. Only its
      // own is served: messages to other extensions are not supported.
      const callback = takeCallback(args);
      let message = args[0];
      if (args.length >= 2 && (typeof args[0] === "string" || args[0] === null || args[0] === undefined)) {
        if (args[0] && args[0] !== runtime.id) {
          return answer(Promise.reject(new Error("Could not establish connection. Receiving end does not exist.")), callback);
        }
        message = args[1];
      }
      return answer(call("runtime.sendMessage", [message]), callback);
    },
    connect(...args) {
      const info = args.find((arg) => arg && typeof arg === "object") || {};
      return connect("runtime.connect", [info.name || ""], info.name);
    },
    openOptionsPage: api("runtime.openOptionsPage"),
    onMessage: events["runtime.onMessage"],
    onConnect: events["runtime.onConnect"],
    onInstalled: events["runtime.onInstalled"],
    onStartup: events["runtime.onStartup"],
  };

  const tabs = {
    query: api("tabs.query"),
    get: api("tabs.get"),
    create: api("tabs.create"),
    update: api("tabs.update"),
    remove: api("tabs.remove"),
    reload: api("tabs.reload"),
    sendMessage(tabId, message, ...rest) {
      const callback = takeCallback(rest);
      const options = rest[0] || {};
      return answer(call("tabs.sendMessage", [tabId, message, options.frameId ?? null]), callback);
    },
    connect(tabId, info) {
      return connect("tabs.connect", [tabId, (info && info.name) || "", (info && info.frameId) ?? null], info && info.name);
    },
    onUpdated: events["tabs.onUpdated"],
    onActivated: events["tabs.onActivated"],
    onRemoved: events["tabs.onRemoved"],
    captureVisibleTab: api("tabs.captureVisibleTab"),
    getCurrent: api("tabs.getCurrent"),
    getZoom: api("tabs.getZoom"),
    setZoom: api("tabs.setZoom"),
    duplicate: api("tabs.duplicate"),
    move: api("tabs.move"),
    onCreated: events["tabs.onCreated"],
    onReplaced: events["tabs.onReplaced"],
  };

  // The toolbar button: `action` (V3), `browserAction` or `pageAction`
  // (V2), as the manifest has it. The browser keeps its state; every
  // namespace's call goes to it as `action.<name>`.
  const manifest = global.__velocityExtensionManifest || {};
  // An `ImageData` does not survive JSON (its fields are the prototype's):
  // setIcon's pixels go as {width, height, rgba: base64}, one per size.
  function pixels(image) {
    if (!image || typeof image.width !== "number" || !image.data) return image;
    const bytes = image.data;
    let binary = "";
    for (let i = 0; i < bytes.length; i += 0x8000) {
      binary += String.fromCharCode.apply(null, Array.prototype.slice.call(bytes, i, i + 0x8000));
    }
    return { width: image.width, height: image.height, rgba: btoa(binary) };
  }
  function iconDetails(details) {
    if (!details || !details.imageData) return details;
    const image = details.imageData;
    const out = Object.assign({}, details);
    if (typeof image.width === "number") {
      out.imageData = pixels(image);
    } else {
      out.imageData = {};
      for (const size of Object.keys(image)) out.imageData[size] = pixels(image[size]);
    }
    return out;
  }
  function button(names) {
    const out = { onClicked: events["action.onClicked"] };
    for (const [name, method] of names) out[name] = api(`action.${method}`);
    const setIcon = out.setIcon;
    if (setIcon) out.setIcon = (details, ...rest) => setIcon(iconDetails(details), ...rest);
    return out;
  }
  const common = [
    ["setTitle", "setTitle"],
    ["getTitle", "getTitle"],
    ["setIcon", "setIcon"],
    ["setPopup", "setPopup"],
    ["getPopup", "getPopup"],
  ];
  const badge = [
    ["setBadgeText", "setBadgeText"],
    ["getBadgeText", "getBadgeText"],
    ["setBadgeBackgroundColor", "setBadgeBackgroundColor"],
    ["getBadgeBackgroundColor", "getBadgeBackgroundColor"],
    ["enable", "enable"],
    ["disable", "disable"],
  ];
  const buttons = {};
  if (manifest.action) {
    buttons.action = button([
      ...common,
      ...badge,
      ["setBadgeTextColor", "setBadgeTextColor"],
      ["getBadgeTextColor", "getBadgeTextColor"],
      ["isEnabled", "isEnabled"],
    ]);
  } else if (manifest.browser_action) {
    buttons.browserAction = button([...common, ...badge]);
  } else if (manifest.page_action) {
    buttons.pageAction = button([...common, ["show", "show"], ["hide", "hide"]]);
  }

  const permissions = {
    request: api("permissions.request"),
    contains: api("permissions.contains"),
    remove: api("permissions.remove"),
    getAll: api("permissions.getAll"),
    onAdded: events["permissions.onAdded"],
    onRemoved: events["permissions.onRemoved"],
  };

  // An API given later (an optional permission) is there only once it is
  // given, as in Chrome: extensions test for it (`chrome.scripting ?`).
  // The browser puts the permissions the extension has now in
  // __velocityExtensionPermissions; the events keep the list current.
  const has = new Set(global.__velocityExtensionPermissions || manifest.permissions || []);
  events["permissions.onAdded"].addListener((what) => (what.permissions || []).forEach((name) => has.add(name)));
  events["permissions.onRemoved"].addListener((what) => (what.permissions || []).forEach((name) => has.delete(name)));

  // The function goes as its source: it runs in the tab's page.
  function injectionOf(injection) {
    if (!injection || typeof injection !== "object") return injection;
    const { func, function: older, ...rest } = injection;
    const fn = func || older;
    return typeof fn === "function" ? { ...rest, funcSource: String(fn) } : rest;
  }

  const scripting = {
    executeScript(injection, callback) {
      return answer(call("scripting.executeScript", [injectionOf(injection)]), callback);
    },
    insertCSS: api("scripting.insertCSS"),
    removeCSS: api("scripting.removeCSS"),
    registerContentScripts: api("scripting.registerContentScripts"),
    getRegisteredContentScripts: api("scripting.getRegisteredContentScripts"),
    unregisterContentScripts: api("scripting.unregisterContentScripts"),
    updateContentScripts: api("scripting.updateContentScripts"),
  };

  const alarms = {
    create(...args) {
      const callback = takeCallback(args);
      // (name?, alarmInfo): without a name, the alarm named "".
      const [name, info] = args.length >= 2 ? args : [null, args[0]];
      return answer(call("alarms.create", [name ?? null, info ?? null]), callback);
    },
    get(...args) {
      const callback = takeCallback(args);
      return answer(call("alarms.get", [args[0] ?? null]), callback);
    },
    getAll: api("alarms.getAll"),
    clear(...args) {
      const callback = takeCallback(args);
      return answer(call("alarms.clear", [args[0] ?? null]), callback);
    },
    clearAll: api("alarms.clearAll"),
    onAlarm: events["alarms.onAlarm"],
  };

  // The browser's windows (no permission needed; their tabs' addresses
  // only as the extension may see them).
  const windows = {
    WINDOW_ID_NONE: -1,
    WINDOW_ID_CURRENT: -2,
    get: api("windows.get"),
    getCurrent: api("windows.getCurrent"),
    getLastFocused: api("windows.getLastFocused"),
    getAll: api("windows.getAll"),
    create: api("windows.create"),
    update: api("windows.update"),
    remove: api("windows.remove"),
    onCreated: events["windows.onCreated"],
    onRemoved: events["windows.onRemoved"],
    onFocusChanged: events["windows.onFocusChanged"],
    onBoundsChanged: events["windows.onBoundsChanged"],
  };

  const declarativeNetRequest = {
    MAX_NUMBER_OF_DYNAMIC_RULES: 30000,
    MAX_NUMBER_OF_SESSION_RULES: 5000,
    MAX_NUMBER_OF_ENABLED_STATIC_RULESETS: 50,
    GUARANTEED_MINIMUM_STATIC_RULES: 30000,
    DYNAMIC_RULESET_ID: "_dynamic",
    SESSION_RULESET_ID: "_session",
    updateDynamicRules: api("declarativeNetRequest.updateDynamicRules"),
    getDynamicRules: api("declarativeNetRequest.getDynamicRules"),
    updateSessionRules: api("declarativeNetRequest.updateSessionRules"),
    getSessionRules: api("declarativeNetRequest.getSessionRules"),
    updateEnabledRulesets: api("declarativeNetRequest.updateEnabledRulesets"),
    getEnabledRulesets: api("declarativeNetRequest.getEnabledRulesets"),
    getAvailableStaticRuleCount: api("declarativeNetRequest.getAvailableStaticRuleCount"),
    isRegexSupported: api("declarativeNetRequest.isRegexSupported"),
  };

  const messages = global.__velocityExtensionMessages || {};
  const i18n = {
    getMessage(name, substitutions) {
      // The browser gives the page its messages, already in its language
      // and with placeholders resolved to $1..$9; only those are left.
      const text = messages[String(name).toLowerCase()];
      if (text === undefined) return "";
      const values = substitutions === undefined ? [] : [].concat(substitutions).map(String);
      return text.replace(/\$(\$|[1-9])/g, (_, which) => (which === "$" ? "$" : values[Number(which) - 1] ?? ""));
    },
    getUILanguage() {
      return global.__velocityUiLanguage || "en";
    },
  };

  // A message, a port or an event that comes before the part's own scripts
  // have run (its page is still loading: a background whose script is not
  // there yet) waits for them - as Chrome starts a worker and waits for it -
  // rather than finding no listener. Answers to its own calls do not wait.
  const held = [];
  const loaded = () => typeof document === "undefined" || document.readyState === "complete";
  transport.onMessage((message) => {
    const waits = message && (message.type === "message" || message.type === "port.open" || message.type === "event");
    // What follows a held message waits behind it (a port's messages).
    if ((waits || held.length > 0) && !loaded()) {
      held.push(message);
      if (held.length === 1) {
        // The page's window (for content scripts `global` is their own
        // object, not the page's).
        self.addEventListener("load", () => {
          for (const each of held.splice(0)) handle(each);
        }, { once: true });
      }
      return;
    }
    handle(message);
  });

  function handle(message) {
    if (!message || typeof message !== "object") return;
    if (message.type === "result" || message.type === "error") {
      const waiting = pending.get(message.id);
      if (!waiting) return;
      pending.delete(message.id);
      if (message.type === "result") waiting.resolve(message.value);
      else waiting.reject(new Error(message.message || "Unknown error"));
    } else if (message.type === "event") {
      const target = events[message.name];
      if (target) target.dispatch(...(message.args || []));
      if (message.name === "storage.onChanged") {
        const [changes, area] = message.args || [];
        if (storage[area]) storage[area].onChanged.dispatch(changes);
      }
    } else if (message.type === "message") {
      // onMessage: the first listener that answers (sendResponse, or a
      // promise it returns) answers; one that returns true keeps the
      // channel open for an answer later.
      let answered = false;
      const respond = (value) => {
        if (answered) return;
        answered = true;
        transport.send({ type: "answer", call: message.call, value });
      };
      const results = events["runtime.onMessage"].dispatch(message.message, message.sender || {}, respond);
      let waiting = false;
      for (const result of results) {
        if (result === true) waiting = true;
        else if (result && typeof result.then === "function") {
          waiting = true;
          result.then(respond, () => respond(undefined));
        }
      }
      if (!answered && !waiting) transport.send({ type: "no-answer", call: message.call });
    } else if (message.type === "port.open") {
      const control = makePort(message.name, message.sender || {});
      control.opened(message.port);
      events["runtime.onConnect"].dispatch(control.port);
    } else if (message.type === "port.message") {
      const control = ports.get(message.port);
      if (control) control.port.onMessage.dispatch(message.message, control.port);
    } else if (message.type === "port.closed") {
      const control = ports.get(message.port);
      if (control) control.closed();
    }
  }

  // Its keyboard commands; descriptions in the browser's language.
  const commands = {
    getAll(callback) {
      const named = call("commands.getAll", []).then((list) =>
        (list || []).map((command) => {
          const key = /^__MSG_(\w+)__$/.exec(command.description || "");
          return key ? { ...command, description: i18n.getMessage(key[1]) } : command;
        })
      );
      return answer(named, callback);
    },
    onCommand: events["commands.onCommand"],
  };

  // A chrome match pattern as a test of an address.
  function patternTest(pattern) {
    if (pattern === "<all_urls>") return (url) => /^(https?|wss?):/.test(url);
    const m = /^(\*|https?|wss?):\/\/([^/]*)(\/.*)$/.exec(pattern);
    if (!m) return () => false;
    const [, scheme, host, path] = m;
    const escape = (text) => text.replace(/[.+?^${}()|[\]\\]/g, "\\$&");
    const pathRe = new RegExp("^" + path.split("*").map(escape).join(".*") + "$");
    return (url) => {
      let u;
      try { u = new URL(url); } catch { return false; }
      const protocol = u.protocol.slice(0, -1);
      if (scheme === "*" ? !/^(https?|wss?)$/.test(protocol) : scheme !== protocol) return false;
      if (host !== "*") {
        if (host.startsWith("*.")) {
          const base = host.slice(2);
          if (u.hostname !== base && !u.hostname.endsWith("." + base)) return false;
        } else if (u.hostname !== host) return false;
      }
      return pathRe.test(u.pathname + u.search);
    };
  }

  // A `webRequest` event: with its filter (urls, types, tabId). Listeners
  // only observe: the browser lets no extension block a request this way
  // (as Chrome for an extension not installed by policy).
  function webRequestEvent(name) {
    const base = events[name];
    const wrapped = new Map();
    return {
      addListener(listener, filter, extraInfoSpec) {
        if (typeof listener !== "function") return;
        if ((extraInfoSpec || []).includes("blocking")) {
          throw new Error("You do not have permission to use blocking webRequest listeners. Be sure to declare the webRequestBlocking permission in your manifest. Note that webRequestBlocking is only allowed for extensions that are installed using policy.");
        }
        const tests = ((filter && filter.urls) || ["<all_urls>"]).map(patternTest);
        const types = filter && filter.types;
        const tab = filter && filter.tabId;
        const check = (details) => {
          if (types && !types.includes(details.type)) return;
          if (tab !== undefined && tab !== details.tabId) return;
          if (!tests.some((test) => test(details.url))) return;
          return listener(details);
        };
        wrapped.set(listener, check);
        base.addListener(check);
      },
      removeListener(listener) {
        const check = wrapped.get(listener);
        if (check) base.removeListener(check);
        wrapped.delete(listener);
      },
      hasListener(listener) {
        return wrapped.has(listener);
      },
      hasListeners() {
        return wrapped.size > 0;
      },
    };
  }

  const webRequest = {
    onBeforeRequest: webRequestEvent("webRequest.onBeforeRequest"),
    // The headers the page's request carries when the engine gives it to the
    // browser: those the page and the engine set, not the ones the network
    // layer adds after (cookies, Accept-Encoding...). Only observed.
    onBeforeSendHeaders: webRequestEvent("webRequest.onBeforeSendHeaders"),
    onSendHeaders: webRequestEvent("webRequest.onSendHeaders"),
    // The response's headers, when the network layer has them (before the
    // body): observed only. `onCompleted` and `onErrorOccurred` do not exist
    // here: the layer says nothing of when a body ends or a request fails.
    onHeadersReceived: webRequestEvent("webRequest.onHeadersReceived"),
    onResponseStarted: webRequestEvent("webRequest.onResponseStarted"),
    onBeforeRedirect: webRequestEvent("webRequest.onBeforeRedirect"),
  };

  const webNavigation = {
    getFrame: api("webNavigation.getFrame"),
    getAllFrames: api("webNavigation.getAllFrames"),
    onBeforeNavigate: events["webNavigation.onBeforeNavigate"],
    onCommitted: events["webNavigation.onCommitted"],
    onDOMContentLoaded: events["webNavigation.onDOMContentLoaded"],
    onCompleted: events["webNavigation.onCompleted"],
    onHistoryStateUpdated: events["webNavigation.onHistoryStateUpdated"],
    onReferenceFragmentUpdated: events["webNavigation.onReferenceFragmentUpdated"],
    onErrorOccurred: events["webNavigation.onErrorOccurred"],
    onCreatedNavigationTarget: events["webNavigation.onCreatedNavigationTarget"],
    onTabReplaced: events["webNavigation.onTabReplaced"],
  };

  // The parts of the older `chrome.extension` that still exist in Chrome.
  const extension = {
    inIncognitoContext: !!global.__velocityIncognito,
    getURL: (path) => runtime.getURL(path),
  };

  // The entries it adds to the page menu. `create` gives the id back at
  // once, as Chrome does (one is made when none is given).
  let menuCounter = 0;
  const contextMenus = {
    create(properties, callback) {
      const props = { ...(properties || {}) };
      if (props.id === undefined || props.id === null || props.id === "") props.id = ++menuCounter;
      call("contextMenus.create", [props]).then(
        () => callback && callback(),
        (error) => {
          lastError = { message: String((error && error.message) || error) };
          try {
            if (callback) callback();
            else console.error("Unchecked runtime.lastError: " + lastError.message);
          } finally {
            lastError = null;
          }
        }
      );
      return props.id;
    },
    update: api("contextMenus.update"),
    remove: api("contextMenus.remove"),
    removeAll: api("contextMenus.removeAll"),
    onClicked: events["contextMenus.onClicked"],
  };

  // Shown in the browser's window under the extension's name. The user
  // cannot click one: the events exist and are not fired.
  let notificationCounter = 0;
  const notifications = {
    create(...args) {
      const callback = takeCallback(args);
      let [notificationId, options] = args;
      if (typeof notificationId === "object" && notificationId !== null) {
        options = notificationId;
        notificationId = "";
      }
      if (!notificationId) notificationId = `velocity-${++notificationCounter}`;
      return answer(call("notifications.create", [notificationId, options]).then(() => notificationId), callback);
    },
    update: api("notifications.update"),
    clear: api("notifications.clear"),
    getAll: api("notifications.getAll"),
    getPermissionLevel: api("notifications.getPermissionLevel"),
    onClosed: events["notifications.onClosed"],
    onClicked: events["notifications.onClicked"],
    onButtonClicked: events["notifications.onButtonClicked"],
  };

  // The browser's cookies (one store, "0": the ordinary profile's).
  // An event the browser only tells while a page listens: the browser is told
  // when the first listener comes and the last goes (`<space>.listen`).
  function listened(space, name) {
    const base = events[name];
    const watch = () => {
      const wanted = Object.keys(events).some((each) => each.startsWith(space + ".on") && events[each].hasListeners());
      call(space + (wanted ? ".listen" : ".unlisten"), []).catch(() => {});
    };
    return {
      addListener(listener) {
        base.addListener(listener);
        watch();
      },
      removeListener(listener) {
        base.removeListener(listener);
        watch();
      },
      hasListener: (listener) => base.hasListener(listener),
      hasListeners: () => base.hasListeners(),
    };
  }

  const cookies = {
    get: api("cookies.get"),
    getAll: api("cookies.getAll"),
    set: api("cookies.set"),
    remove: api("cookies.remove"),
    getAllCookieStores: api("cookies.getAllCookieStores"),
    // The browser looks at its cookies once a second while a page listens
    // (the engine says nothing of changes): a change is told within about a
    // second, with the cause "explicit" (the engine does not say why).
    onChanged: listened("cookies", "cookies.onChanged"),
  };

  // The tabs closed lately, and bringing one back.
  const sessions = {
    MAX_SESSION_RESULTS: 25,
    getRecentlyClosed: api("sessions.getRecentlyClosed"),
    restore: api("sessions.restore"),
  };

  // History and bookmarks, to read.
  const history = {
    // `onVisitRemoved` is not offered.
    onVisited: listened("history", "history.onVisited"),
    search: api("history.search"),
    getVisits: api("history.getVisits"),
    addUrl: api("history.addUrl"),
    deleteUrl: api("history.deleteUrl"),
    deleteRange: api("history.deleteRange"),
    deleteAll: api("history.deleteAll"),
  };
  const topSites = {
    get: api("topSites.get"),
  };
  const bookmarks = {
    onCreated: listened("bookmarks", "bookmarks.onCreated"),
    onRemoved: listened("bookmarks", "bookmarks.onRemoved"),
    onChanged: listened("bookmarks", "bookmarks.onChanged"),
    onMoved: listened("bookmarks", "bookmarks.onMoved"),
    getTree: api("bookmarks.getTree"),
    get: api("bookmarks.get"),
    getChildren: api("bookmarks.getChildren"),
    search: api("bookmarks.search"),
    create: api("bookmarks.create"),
    update: api("bookmarks.update"),
    move: api("bookmarks.move"),
    remove: api("bookmarks.remove"),
    removeTree: api("bookmarks.removeTree"),
  };

  // A search with the browser's search engine, shown in a tab.
  const search = { query: api("search.query") };

  // Sign-in through a page the user is shown: it ends when the page goes to
  // the extension's redirect address (`https://<id>.chromiumapp.org/`), which
  // is never fetched. Only `interactive: true`: with nobody to ask there is
  // nothing to try. No Google account functions (`getAuthToken`...).
  const identity = {
    getRedirectURL: (path) => `https://${runtime.id}.chromiumapp.org/${String(path || "").replace(/^\/+/, "")}`,
    launchWebAuthFlow: api("identity.launchWebAuthFlow"),
  };

  // The browser's list of downloads (ordinary windows'): searched, erased from
  // the list, and the running ones paused, resumed, cancelled. `download`
  // answers that it is not supported (the engine cannot be made to save what
  // it would show) and no events come (`onCreated`, `onChanged`, `onErased`).
  const downloads = {
    search: api("downloads.search"),
    erase: api("downloads.erase"),
    pause: api("downloads.pause"),
    resume: api("downloads.resume"),
    cancel: api("downloads.cancel"),
    download: api("downloads.download"),
    // The browser looks at its list once a second while a page listens.
    onCreated: listened("downloads", "downloads.onCreated"),
    onChanged: listened("downloads", "downloads.onChanged"),
    onErased: listened("downloads", "downloads.onErased"),
  };

  // Whether the user has used the computer lately; the system must say
  // (Windows does). `onStateChanged` is not offered: nothing tells of changes.
  const idle = {
    queryState: api("idle.queryState"),
  };

  // A page of the extension that lives hidden (one at most).
  const offscreen = {
    createDocument: api("offscreen.createDocument"),
    closeDocument: api("offscreen.closeDocument"),
    Reason: Object.freeze(
      Object.fromEntries(
        ["TESTING", "AUDIO_PLAYBACK", "IFRAME_SCRIPTING", "DOM_SCRAPING", "BLOBS", "DOM_PARSER", "USER_MEDIA", "DISPLAY_MEDIA", "WEB_RTC", "CLIPBOARD", "LOCAL_STORAGE", "WORKERS", "BATTERY_STATUS", "MATCH_MEDIA", "GEOLOCATION"].map((name) => [name, name])
      )
    ),
  };

  // Only the extension's own description, as Chrome gives it to every
  // extension without a permission.
  const management = {
    getSelf: api("management.getSelf"),
  };

  const chrome = Object.freeze({
    runtime,
    management,
    extension,
    commands,
    get idle() {
      return has.has("idle") ? idle : undefined;
    },
    get offscreen() {
      return has.has("offscreen") ? offscreen : undefined;
    },
    get history() {
      return has.has("history") ? history : undefined;
    },
    get sessions() {
      return has.has("sessions") ? sessions : undefined;
    },
    get topSites() {
      return has.has("topSites") ? topSites : undefined;
    },
    get search() {
      return has.has("search") ? search : undefined;
    },
    get identity() {
      return has.has("identity") ? identity : undefined;
    },
    get downloads() {
      return has.has("downloads") ? downloads : undefined;
    },
    get bookmarks() {
      return has.has("bookmarks") ? bookmarks : undefined;
    },
    get cookies() {
      return has.has("cookies") ? cookies : undefined;
    },
    get notifications() {
      return has.has("notifications") ? notifications : undefined;
    },
    get contextMenus() {
      return has.has("contextMenus") ? contextMenus : undefined;
    },
    get webRequest() {
      return has.has("webRequest") ? webRequest : undefined;
    },
    get webNavigation() {
      return has.has("webNavigation") ? webNavigation : undefined;
    },
    storage,
    tabs,
    i18n,
    permissions,
    windows,
    get scripting() {
      return has.has("scripting") ? scripting : undefined;
    },
    get declarativeNetRequest() {
      return has.has("declarativeNetRequest") || has.has("declarativeNetRequestWithHostAccess")
        ? declarativeNetRequest
        : undefined;
    },
    get alarms() {
      return has.has("alarms") ? alarms : undefined;
    },
    ...buttons,
  });
  Object.defineProperty(global, "__velocityChrome", { value: chrome });
  if (!global.chrome || !global.chrome.runtime || !global.chrome.runtime.id) {
    Object.defineProperty(global, "chrome", { value: chrome, configurable: true });
  }
  if (!global.browser) Object.defineProperty(global, "browser", { value: chrome, configurable: true });
})(globalThis, globalThis.__velocityExtensionTransport);
