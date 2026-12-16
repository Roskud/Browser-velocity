// Run with node benchmark-toolbar.js. Measures synchronous UI work, not frame rate.
const { chromium } = require("@playwright/test");
const { installMockHost, snapshot } = require("./mock-host");
const { start } = require("./server");

(async () => {
  const browser = await chromium.launch();
  const server = await start(4193);
  try {
    for (const count of [1, 10, 20, 50, 100]) {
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
        const incremental = { ...common, tab_changes: [] };
        function update(payload) {
          payload.nav.blocked++;
          window.__mock.emit("state", { ...payload, rev: ++rev });
          void document.body.offsetWidth;
        }
        for (let i = 0; i < 10; i++) {
          update(model);
          update(incremental);
        }
        const observer = new MutationObserver(() => {});
        observer.observe(document.querySelector("#tabs"), { attributes: true, childList: true, subtree: true });
        update(incremental);
        const mutations = observer.takeRecords().length;
        observer.disconnect();
        const measure = payload => {
          const start = performance.now();
          for (let i = 0; i < 50; i++) update(payload);
          return (performance.now() - start) * 20;
        };
        const full = [], delta = [];
        for (let i = 0; i < 9; i++) {
          if (i % 2 === 0) full.push(measure(model));
          delta.push(measure(incremental));
          if (i % 2 !== 0) full.push(measure(model));
        }
        if (window.__mock.count("chrome.ready") !== 1) throw Error("Unexpected resync");
        const median = samples => Math.round(samples.sort((a, b) => a - b)[4]);
        return { mutations, fullUs: median(full), incrementalUs: median(delta) };
      }, state));
      await page.close();
    }
  } finally {
    server.close();
    await browser.close();
  }
})();
