// The message bridge to the Rust host (ui/js/lib/bridge.js), in isolation.
const { test, expect } = require("@playwright/test");

test("call() rejects with a distinct timeout code if the host never answers at all", async ({ page }) => {
  await page.goto("/overlay.html?lang=en");
  // The page's own time stands still until advanced below - the real
  // backstop is 240s, far too long to actually wait out in a test.
  await page.clock.install();
  await page.evaluate(async () => {
    const { call } = await import("/js/lib/bridge.js");
    // A host that accepts the request but never sends a reply.
    window.ipc = { postMessage() {} };
    // Mapped to a value, never itself rejecting, so there is nothing left
    // pending (or unhandled) once this evaluate() call returns.
    window.__pendingCall = call("some.command", {}).then(
      (data) => ({ ok: true, data }),
      (error) => ({ ok: false, code: error.code, message: error.message })
    );
  });
  await page.clock.runFor(240_000);
  const outcome = await page.evaluate(() => window.__pendingCall);
  expect(outcome).toEqual({ ok: false, code: "timeout", message: '"some.command" did not answer in time' });
});

test("call() still resolves normally well inside the timeout", async ({ page }) => {
  await page.goto("/overlay.html?lang=en");
  await page.clock.install();
  await page.evaluate(async () => {
    const { call } = await import("/js/lib/bridge.js");
    let sent = null;
    window.ipc = {
      postMessage(text) {
        sent = JSON.parse(text);
      },
    };
    window.__pendingCall = call("some.command", { x: 1 }).then(
      (data) => ({ ok: true, data }),
      (error) => ({ ok: false, code: error.code })
    );
    // The host answers a moment later - long before the backstop.
    setTimeout(() => window[`__vb_${sent.t}`]({ id: sent.id, ok: true, data: { y: 2 } }), 1000);
  });
  await page.clock.runFor(1000);
  const outcome = await page.evaluate(() => window.__pendingCall);
  expect(outcome).toEqual({ ok: true, data: { y: 2 } });
});
