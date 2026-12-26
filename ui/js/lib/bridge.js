// Message bridge to the Rust host.
//
// Every document generates a random token on load. Requests carry it, and the
// host addresses replies and events to `window["__vb_<token>"]`, so a document
// that replaces this one cannot receive data meant for it (see src/ui/ipc.rs).

const tokenBytes = crypto.getRandomValues(new Uint8Array(16));
const token = Array.from(tokenBytes, (b) => b.toString(16).padStart(2, "0")).join("");

let nextId = 1;
const pending = new Map();
const listeners = new Map();

// A backstop against a host that never answers a specific command at all
// (a bug, an unhandled path), which would otherwise leave the matching
// Promise - and whatever UI controls are waiting on it, e.g. a dialog's
// footer buttons - stuck forever. Well above every command's own known
// worst case on the host side (the slowest, an extension or update
// install, is 180s: src/extensions/webstore.rs's PACKAGE_TIMEOUT; an update's
// install, src/update/mod.rs's INSTALL_TIMEOUT, has a limit of its own in
// LONG_CALLS), so this only ever fires for a
// command that was never going to answer, not one still working.
const CALL_TIMEOUT_MS = 240_000;
// Commands whose own worst case is longer: an update's installer (over
// 100 MB with the browser's engine) may take 20 minutes to download.
const LONG_CALLS = { "update.install": 21 * 60_000 };

function receive(message) {
  if (!message || typeof message !== "object") return;
  if (typeof message.event === "string") {
    const handlers = listeners.get(message.event);
    if (handlers) {
      for (const handler of Array.from(handlers)) {
        try {
          handler(message.data);
        } catch (error) {
          console.error("event handler failed", message.event, error);
        }
      }
    }
    return;
  }
  const entry = pending.get(message.id);
  if (!entry) return;
  pending.delete(message.id);
  clearTimeout(entry.timer);
  if (message.ok) {
    entry.resolve(message.data);
  } else {
    const info = message.error || {};
    const error = new Error(info.message || "request failed");
    error.code = info.code || "error";
    entry.reject(error);
  }
}

Object.defineProperty(window, "__vb_" + token, {
  value: receive,
  enumerable: false,
  writable: false,
  configurable: false,
});

// The host drops messages above its size limit without looking at them, so
// it cannot even say which request it was. The check is made here, where the
// request can still be answered: a file that is too large is a clear error,
// not a dialog that waits for ever. (MAX_MESSAGE_BYTES in src/security/ipc.rs;
// counted in UTF-8 bytes, like the host does.)
export const MAX_MESSAGE_BYTES = 2 * 1024 * 1024;

function post(message) {
  const text = JSON.stringify(message);
  // Cheap bound first: UTF-8 is at most three bytes per UTF-16 unit.
  if (text.length * 3 > MAX_MESSAGE_BYTES && new Blob([text]).size > MAX_MESSAGE_BYTES) {
    return "too_large";
  }
  if (window.ipc && typeof window.ipc.postMessage === "function") {
    try {
      window.ipc.postMessage(text);
      return "sent";
    } catch {
      return "send_failed";
    }
  }
  return "no_host";
}

/** Calls a host command; resolves with its result or rejects with `{code, message}`. */
export function call(cmd, args) {
  return new Promise((resolve, reject) => {
    const id = nextId++;
    const entry = { resolve, reject, timer: null };
    pending.set(id, entry);
    entry.timer = setTimeout(() => {
      if (pending.delete(id)) {
        const error = new Error(`"${cmd}" did not answer in time`);
        error.code = "timeout";
        reject(error);
      }
    }, LONG_CALLS[cmd] || CALL_TIMEOUT_MS);
    const outcome = post({ id, cmd, args: args === undefined ? {} : args, t: token });
    if (outcome !== "sent") {
      pending.delete(id);
      clearTimeout(entry.timer);
      const error = new Error(
        outcome === "too_large"
          ? "the request is too large"
          : outcome === "send_failed"
            ? "failed to send request to host"
            : "host bridge unavailable"
      );
      error.code = outcome;
      reject(error);
    }
  });
}

/** Fire-and-forget command (errors are logged, not thrown). */
export function send(cmd, args) {
  call(cmd, args).catch((error) => {
    if (error.code !== "no_host") console.warn(cmd, error.code, error.message);
  });
}

/** Subscribes to a host event. Returns an unsubscribe function. */
export function on(event, handler) {
  let handlers = listeners.get(event);
  if (!handlers) {
    handlers = new Set();
    listeners.set(event, handlers);
  }
  handlers.add(handler);
  return () => handlers.delete(handler);
}

export const bridgeToken = token;
