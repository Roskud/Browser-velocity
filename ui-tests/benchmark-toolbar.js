// From ui-tests: node benchmark-toolbar.js
// Reports mock-host JSON bytes and synchronous renderer work. It does not
// measure IPC transport latency, native CEF, frame rate or total browser CPU.
const { chromium } = require("@playwright/test");
const { installMockHost, snapshot } = require("./mock-host");
const { start } = require("./server");

(async () => {
  const browser = await chromium.launch();
  const server = await start(4193);
  try {
    for (const count of [1, 10, 20, 50, 100, 128, 256]) {
      const page = await browser.newPage({ reducedMotion: "reduce" });
      const state = { ...snapshot, rev: 1, active: 1, tabs: Array.from({ length: count }, (_, i) => ({
        ...snapshot.tabs[1], id: i + 1, title: "Example " + i, url: "https://s" + i + ".example/", audible: false,
      })) };
      await installMockHost(page, { "chrome.ready": state });
      await page.goto("http://127.0.0.1:4193/chrome.html?theme=dark&accent=violet&lang=en&frame=custom&platform=windows");
      await page.locator(".tab").nth(count - 1).waitFor();
      console.log(count, await page.evaluate((model) => {
        let rev = model.rev;
        const { tabs, ...common } = model;
        const cases = {
          full: { ...common, tabs },
          scalar: { ...common, tab_changes: [] },
          oneTab: { ...common, tab_changes: [tabs[tabs.length - 1]] },
        };
        function next(name, revision) {
          const base = cases[name];
          return {
            ...base,
            rev: revision,
            nav: { ...base.nav, blocked: revision % 2 },
            ...(name === "oneTab" ? {
              tab_changes: [{ ...base.tab_changes[0], title: "Updated " + (revision % 2) }],
            } : {}),
          };
        }
        function update(name) {
          window.__mock.emit("state", next(name, ++rev));
          void document.body.offsetWidth;
        }
        const names = Object.keys(cases);
        for (let i = 0; i < 10; i++) for (const name of names) update(name);
        const observer = new MutationObserver(() => {});
        observer.observe(document.querySelector("#tabs"), { attributes: true, childList: true, subtree: true });
        update("scalar");
        const mutations = observer.takeRecords().length;
        observer.disconnect();
        const measure = name => {
          const start = performance.now();
          for (let i = 0; i < 50; i++) update(name);
          return (performance.now() - start) * 20;
        };
        const samples = Object.fromEntries(names.map(name => [name, []]));
        for (let i = 0; i < 9; i++) {
          // Each scenario gets each position equally often to limit drift.
          for (let j = 0; j < names.length; j++) {
            const name = names[(i + j) % names.length];
            samples[name].push(measure(name));
          }
        }
        if (window.__mock.count("chrome.ready") !== 1) throw Error("Unexpected resync");
        const encoder = new TextEncoder();
        const scenarios = Object.fromEntries(names.map(name => {
          const data = next(name, 1000);
          const jsonBytes = encoder.encode(JSON.stringify({ event: "state", data })).byteLength;
          const values = samples[name].sort((a, b) => a - b).map(Math.round);
          return [name, { jsonBytes, minUs: values[0], medianUs: values[4], maxUs: values[8] }];
        }));
        return { scalarTabMutations: mutations, scenarios };
      }, state));
      await page.close();
    }
  } finally {
    server.close();
    await browser.close();
  }
})();
