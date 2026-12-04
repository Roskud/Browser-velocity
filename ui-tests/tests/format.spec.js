// Pure formatting helpers shared by the UI documents (ui/js/lib/format.js).
const { test, expect } = require("@playwright/test");

/** Imports lib/format.js inside the page and calls `name` with `args`. */
function formatCall(page, name, args) {
  return page.evaluate(
    async ([name, args]) => {
      const format = await import("/js/lib/format.js");
      return format[name](...args);
    },
    [name, args]
  );
}

test("relativeTime hands off from minutes to hours before the minute count would round to 60", async ({ page }) => {
  await page.goto("/overlay.html?lang=en");
  // 59 minutes 45 seconds ago: Math.round(3585 / 60) is 60, the exact
  // value this branch exists to hand off at - must already read as an
  // hour, not "60 min ago".
  const now = await page.evaluate(() => Date.now());
  expect(await formatCall(page, "relativeTime", [now - 3585 * 1000])).toBe("1 h ago");
  // Just inside the minutes branch still reads in minutes.
  expect(await formatCall(page, "relativeTime", [now - 3540 * 1000])).toBe("59 min ago");
  // Comfortably within the hour branch, unaffected by the fix.
  expect(await formatCall(page, "relativeTime", [now - 7200 * 1000])).toBe("2 h ago");
});

test("a downloaded file's kind and badge come from its name", async ({ page }) => {
  await page.goto("/overlay.html?lang=en");
  const result = await page.evaluate(async () => {
    const lib = await import("/js/lib/download-state.js");
    return {
      kinds: ["C:\\Downloads\\setup.EXE", "/home/a/b.tar.gz", "photo.jpeg", "film.mkv", "song.flac", "report.pdf", "data.bin", "README"].map(lib.fileKind),
      texts: ["report.pdf", "archive.zst", "noext", "page.webmanifest", "C:\\dir.with.dots\\file"].map(lib.badgeText),
    };
  });
  expect(result.kinds).toEqual(["program", "archive", "image", "video", "audio", "document", "other", "other"]);
  expect(result.texts).toEqual(["PDF", "ZST", "", "", ""]);
});
