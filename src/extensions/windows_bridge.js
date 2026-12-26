// Velocity Browser - the bridge of an extension's windows.
//
// Velocity keeps this page of the extension open, unseen, while the
// extension runs. Calls for windows made by the extension's background or
// its pages (velocity/windows.js) come here on a port and go on to
// Velocity; its answers come back the same way, and its news of the
// windows goes to every part of the extension. Calls are taken from the
// extension's own pages and background only - not from its content scripts,
// which run in web pages.
(() => {
  const KEY = "__velocityWindows";
  const PORT = "velocity:windows";
  const origin = location.origin + "/";
  const waiting = new Map();
  let next = 1;

  chrome.runtime.onConnect.addListener((port) => {
    if (port.name !== PORT) return;
    const sender = port.sender || {};
    const own = sender.id === chrome.runtime.id && typeof sender.url === "string" && sender.url.startsWith(origin);
    port.onMessage.addListener((message) => {
      if (!message || message[KEY] !== "call") return;
      if (!own) {
        port.postMessage({ [KEY]: "answer", error: "only the extension's own pages may ask for windows" });
        return;
      }
      if (typeof message.method !== "string" || !message.method) {
        port.postMessage({ [KEY]: "answer", error: "missing windows method" });
        return;
      }
      const id = next++;
      waiting.set(id, port);
      port.postMessage({ [KEY]: "taken" });
      try {
        window.ipc.postMessage(
          JSON.stringify({ windows: { id, method: message.method, args: message.args || [], from: sender.url } }),
        );
      } catch (error) {
        waiting.delete(id);
        try {
          port.postMessage({ [KEY]: "answer", error: String(error && error.message || error) });
        } catch (_) {}
      }
    });
    port.onDisconnect.addListener(() => {
      for (const [id, waitingPort] of waiting) if (waitingPort === port) waiting.delete(id);
    });
  });

  // Velocity's answer to call `id`: `{ value }` or `{ error }`.
  window.__velocityWindowsAnswer = (id, answer) => {
    const port = waiting.get(id);
    waiting.delete(id);
    if (!port) return;
    try {
      port.postMessage(Object.assign({ [KEY]: "answer" }, answer));
    } catch (error) {}
  };

  // Velocity's news of a window, for every part of the extension.
  window.__velocityWindowsEvent = (name, args) => {
    try {
      const sent = chrome.runtime.sendMessage({ [KEY]: "event", name, args });
      if (sent && typeof sent.catch === "function") sent.catch(() => {});
    } catch (error) {}
  };

  window.ipc.postMessage(JSON.stringify({ windows: { ready: true } }));
})();
