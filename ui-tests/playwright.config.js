// @ts-check
const { defineConfig } = require("@playwright/test");

// The test server's port. Another checkout of the project running its own
// tests at the same time needs another one: PORT=4174 npx playwright test
const port = Number(process.env.PORT || 4173);

module.exports = defineConfig({
  testDir: "./tests",
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: 0,
  reporter: [["list"]],
  timeout: 20_000,
  use: {
    baseURL: `http://127.0.0.1:${port}`,
    viewport: { width: 1280, height: 800 },
    // The UI is designed for a dark graphite theme by default.
    colorScheme: "dark",
    // Geometry is measured at once: the UI's own animations (which follow
    // prefers-reduced-motion) are done before they start. Tests of the
    // animations themselves ask for motion.
    reducedMotion: "reduce",
  },
  webServer: {
    command: "node server.js",
    url: `http://127.0.0.1:${port}/chrome.html`,
    reuseExistingServer: !process.env.CI,
    timeout: 20_000,
  },
});
