// @ts-check
const { defineConfig } = require("@playwright/test");

module.exports = defineConfig({
  testDir: "./tests",
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: 0,
  reporter: [["list"]],
  timeout: 20_000,
  use: {
    baseURL: "http://127.0.0.1:4173",
    viewport: { width: 1280, height: 800 },
    // The UI is designed for a dark graphite theme by default.
    colorScheme: "dark",
  },
  webServer: {
    command: "node server.js",
    url: "http://127.0.0.1:4173/chrome.html",
    reuseExistingServer: !process.env.CI,
    timeout: 20_000,
  },
});
