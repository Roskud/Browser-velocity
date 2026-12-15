// YouTube's ads taken out (src/privacy/youtube.js) in a real Chromium page.
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");

const source = fs.readFileSync(path.resolve(__dirname, "..", "..", "src", "privacy", "youtube.js"), "utf8");
/** The script as it runs on `host`. */
const on = (host) => source.replace("const host = location.hostname;", `const host = ${JSON.stringify(host)};`);

test("the ads of a player's answer are taken out as it is read", async ({ page }) => {
  await page.setContent("<body></body>");
  await page.addScriptTag({ content: on("www.youtube.com") });
  const read = await page.evaluate(() => {
    const answer = JSON.parse(
      JSON.stringify({
        playabilityStatus: { status: "OK" },
        streamingData: { formats: [1] },
        adPlacements: [{ ad: 1 }],
        playerAds: [{ ad: 2 }],
        adSlots: [{ ad: 3 }],
        videoDetails: { videoId: "x" },
      })
    );
    const page = JSON.parse(JSON.stringify({ playerResponse: { streamingData: {}, adPlacements: [1] }, other: { adPlacements: [1] } }));
    return {
      answer,
      page,
      native: JSON.parse.toString(),
      plain: JSON.parse("[1,2,3]"),
      thrown: (() => {
        try {
          JSON.parse("{bad");
        } catch (error) {
          return error.name;
        }
      })(),
    };
  });
  expect(read.answer).toEqual({ playabilityStatus: { status: "OK" }, streamingData: { formats: [1] }, videoDetails: { videoId: "x" } });
  expect(read.page.playerResponse).toEqual({ streamingData: {} });
  // What is not a player's answer keeps all it has.
  expect(read.page.other).toEqual({ adPlacements: [1] });
  expect(read.native).toContain("[native code]");
  expect(read.plain).toEqual([1, 2, 3]);
  expect(read.thrown).toBe("SyntaxError");
});

test("the first video's answer, set by the page, has its ads taken out", async ({ page }) => {
  await page.setContent("<body></body>");
  await page.addScriptTag({ content: on("www.youtube.com") });
  await page.addScriptTag({ content: "var ytInitialPlayerResponse = { streamingData: {}, adPlacements: [1], playerAds: [2] };" });
  expect(await page.evaluate(() => window.ytInitialPlayerResponse)).toEqual({ streamingData: {} });
});

test("an ad that plays all the same is muted, run to its end and skipped", async ({ page }) => {
  await page.setContent(`<body><div class="html5-video-player"><video></video></div><button class="ytp-skip-ad-button">Skip</button></body>`);
  await page.addScriptTag({ content: on("www.youtube.com") });
  await page.evaluate(() => {
    const video = document.querySelector("video");
    Object.defineProperty(video, "duration", { value: 30 });
    let time = 0;
    Object.defineProperty(video, "currentTime", { get: () => time, set: (value) => (time = value) });
    window.__skipped = 0;
    document.querySelector(".ytp-skip-ad-button").addEventListener("click", () => window.__skipped++);
    document.querySelector(".html5-video-player").classList.add("ad-showing");
  });
  await expect.poll(() => page.evaluate(() => window.__skipped)).toBeGreaterThan(0);
  expect(await page.evaluate(() => [document.querySelector("video").muted, document.querySelector("video").currentTime])).toEqual([true, 30]);
  // The ad over: the video's sound as it was.
  await page.evaluate(() => document.querySelector(".html5-video-player").classList.remove("ad-showing"));
  await expect.poll(() => page.evaluate(() => document.querySelector("video").muted)).toBe(false);
  // And the ads of the page are hidden.
  expect(await page.evaluate(() => !!document.getElementById("velocity-youtube-ads"))).toBe(true);
});

test("enforcement backdrop is hidden without affecting normal dialogs", async ({ page }) => {
  await page.setContent(`
    <body style="overflow: hidden">
      <div class="html5-video-player"><video></video></div>
      <tp-yt-paper-dialog><ytd-enforcement-message-view-model></ytd-enforcement-message-view-model></tp-yt-paper-dialog>
      <tp-yt-iron-overlay-backdrop id="backdrop"></tp-yt-iron-overlay-backdrop>
    </body>
  `);
  await page.addScriptTag({ content: on("www.youtube.com") });
  await expect.poll(() => page.evaluate(() => getComputedStyle(document.getElementById("backdrop")).display)).toBe("none");
  expect(await page.evaluate(() => document.body.style.overflow)).toBe("");
});

test("nothing is done on any other site", async ({ page }) => {
  await page.setContent("<body></body>");
  await page.addScriptTag({ content: on("rutube.ru") });
  const answer = await page.evaluate(() => JSON.parse('{"streamingData":{},"adPlacements":[1]}'));
  expect(answer.adPlacements).toEqual([1]);
  expect(await page.evaluate(() => document.getElementById("velocity-youtube-ads"))).toBeNull();
});
