// Site icons in the interface (ui/js/lib/dom.js favicon()).
const { test, expect } = require("@playwright/test");

test("an icon that cannot be drawn gives way to the site's letter; a good one is shown", async ({ page }) => {
  await page.goto("/overlay.html?lang=en");
  const result = await page.evaluate(`(async () => {
    const dom = await import("/js/lib/dom.js");
    const box = document.createElement("div");
    document.body.append(box);
    // A 1x1 PNG, and an image that is not one.
    const good = dom.favicon("data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=", "good.example");
    const bad = dom.favicon("data:image/png;base64,AAAA", "https://www.broken.example/x");
    const none = dom.favicon(null, "plain.example");
    const remote = dom.favicon("https://evil.example/i.png", "remote.example");
    box.append(good, bad, none, remote);
    await new Promise((resolve) => setTimeout(resolve, 300));
    return [...box.children].map((node) => [node.tagName, node.className, node.textContent]);
  })()`);
  expect(result[0][0]).toBe("IMG");
  expect(result[1]).toEqual(["SPAN", "favicon letter", "b"]);
  expect(result[2]).toEqual(["SPAN", "favicon letter", "p"]);
  // A remote address is never loaded by the interface.
  expect(result[3]).toEqual(["SPAN", "favicon letter", "r"]);
});
