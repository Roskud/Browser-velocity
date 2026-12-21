// The tab volume script (src/browser/volume.js) in a real Chromium page.
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");

const source = fs.readFileSync(path.resolve(__dirname, "..", "..", "src", "browser", "volume.js"), "utf8");
/** The script as the browser sends it for `percent` (see volume.rs). */
const script = (percent) => source.replaceAll("__VELOCITY_GAIN__", String(percent / 100));

/** A page with an <audio> of a short silent WAV of its own (a data: URL). */
async function audioPage(page) {
  await page.setContent("<body><p>page</p></body>");
  await page.evaluate(() => {
    const rate = 8000;
    const samples = rate / 4;
    const buffer = new ArrayBuffer(44 + samples * 2);
    const view = new DataView(buffer);
    const text = (at, value) => [...value].forEach((c, i) => view.setUint8(at + i, c.charCodeAt(0)));
    text(0, "RIFF");
    view.setUint32(4, 36 + samples * 2, true);
    text(8, "WAVEfmt ");
    view.setUint32(16, 16, true);
    view.setUint16(20, 1, true);
    view.setUint16(22, 1, true);
    view.setUint32(24, rate, true);
    view.setUint32(28, rate * 2, true);
    view.setUint16(32, 2, true);
    view.setUint16(34, 16, true);
    text(36, "data");
    view.setUint32(40, samples * 2, true);
    const bytes = new Uint8Array(buffer);
    let binary = "";
    for (const b of bytes) binary += String.fromCharCode(b);
    const audio = document.createElement("audio");
    audio.src = "data:audio/wav;base64," + btoa(binary);
    document.body.append(audio);
  });
}

const volume = (page) => page.evaluate(() => document.querySelector("audio").volume);

test("quieter than the page lowers the element's own volume, from the page's level, and back", async ({ page }) => {
  await audioPage(page);
  await page.evaluate(() => (document.querySelector("audio").volume = 0.8));
  expect(await page.evaluate(script(50))).toBe("applied");
  expect(await volume(page)).toBeCloseTo(0.4, 5);
  // Lower still: from the page's level, not from the lowered one.
  expect(await page.evaluate(script(25))).toBe("applied");
  expect(await volume(page)).toBeCloseTo(0.2, 5);
  // 100% puts the page's own level back.
  expect(await page.evaluate(script(100))).toBe("applied");
  expect(await volume(page)).toBeCloseTo(0.8, 5);
  // Silent is silent, with no audio context needed.
  expect(await page.evaluate(script(0))).toBe("applied");
  expect(await volume(page)).toBe(0);
  expect(await page.evaluate(() => window.__velocityVolume.ctx)).toBeNull();
});

test("the page's own volume control is not undone at the next play", async ({ page }) => {
  await audioPage(page);
  await page.evaluate(script(50));
  expect(await volume(page)).toBeCloseTo(0.5, 5);
  // The site's player turns itself down to 30% of what is heard...
  await page.evaluate(() => (document.querySelector("audio").volume = 0.3));
  // ...and the next track starts: the tab's level is applied to that.
  await page.evaluate(() => document.querySelector("audio").dispatchEvent(new Event("play")));
  expect(await volume(page)).toBeCloseTo(0.3, 5);
  // A change of the tab's level keeps the page's: 50% -> 100% doubles it.
  await page.evaluate(script(100));
  expect(await volume(page)).toBeCloseTo(0.6, 5);
});

test("a media element added later follows the level set", async ({ page }) => {
  await audioPage(page);
  await page.evaluate(script(50));
  await page.evaluate(() => {
    const second = document.querySelector("audio").cloneNode();
    second.id = "late";
    document.body.append(second);
  });
  await expect.poll(() => page.evaluate(() => document.getElementById("late").volume)).toBeCloseTo(0.5, 5);
});

test("a boost routes the element through a gain once the page may play sound, without the volume being set again", async ({ page }) => {
  await audioPage(page);
  const first = await page.evaluate(script(200));
  if (first === "click") {
    // The engine wants a click first: the click itself starts the boost.
    await page.mouse.click(10, 10);
    await expect.poll(() => page.evaluate(() => window.__velocityVolume.ctx.state)).toBe("running");
  } else {
    expect(first).toBe("applied");
  }
  await expect.poll(() => page.evaluate(() => window.__velocityVolume.nodes.has(document.querySelector("audio")))).toBe(true);
  // The element itself plays at full level; the gain does the rest.
  expect(await volume(page)).toBe(1);
  // Back to 100%: the gain is 1 and goes no longer through the limiter.
  await page.evaluate(script(100));
  await expect.poll(() => page.evaluate(() => window.__velocityVolume.gain)).toBe(1);
});

test("running the script again only changes the level (one watcher, one set of listeners)", async ({ page }) => {
  await audioPage(page);
  for (const percent of [50, 150, 75, 100, 50]) await page.evaluate(script(percent));
  expect(await page.evaluate(() => window.__velocityVolume.gain)).toBe(0.5);
  // What is heard: the element's own volume times the gain it was routed
  // through, if it was (the boost routed it, when the page could play).
  await expect
    .poll(() =>
      page.evaluate(() => {
        const el = document.querySelector("audio");
        const node = window.__velocityVolume.nodes.get(el);
        return el.volume * (node ? node.gain.value : 1);
      })
    )
    .toBeCloseTo(0.5, 2);
});

test("DRM media with mediaKeys is never routed into Web Audio and Shadow DOM media is adjusted", async ({ page }) => {
  await audioPage(page);
  await page.evaluate(() => {
    const audio = document.querySelector("audio");
    Object.defineProperty(audio, "mediaKeys", { value: {}, configurable: true });
    const host = document.createElement("div");
    host.id = "shadow-host";
    const shadow = host.attachShadow({ mode: "open" });
    const inner = audio.cloneNode();
    shadow.appendChild(inner);
    document.body.appendChild(host);
  });
  expect(await page.evaluate(script(50))).toBe("applied");
  expect(
    await page.evaluate(() => document.getElementById("shadow-host").shadowRoot.querySelector("audio").volume)
  ).toBeCloseTo(0.5, 5);
  await page.evaluate(() => {
    const host = document.getElementById("shadow-host");
    host.remove();
  });
  expect(await page.evaluate(script(200))).toBe("cross");
  expect(await page.evaluate(() => window.__velocityVolume.nodes.has(document.querySelector("audio")))).toBe(false);
});

test("boost waits for a source and never captures a player that later attaches keys", async ({ page }) => {
  await page.setContent("<video></video>");
  await page.mouse.click(10, 10);
  await page.evaluate(script(200));
  await page.evaluate(() => {
    const video = document.querySelector("video");
    Object.defineProperty(video, "mediaKeys", { value: {} });
    video.dispatchEvent(new Event("loadedmetadata"));
  });
  expect(await page.evaluate(() => window.__velocityVolume.nodes.has(document.querySelector("video")))).toBe(false);
});

test("a suspended audio route resumes even after returning to 100 percent", async ({ page }) => {
  await audioPage(page);
  await page.mouse.click(10, 10);
  await page.evaluate(script(200));
  await expect.poll(() => page.evaluate(() => window.__velocityVolume.nodes.has(document.querySelector("audio")))).toBe(true);
  await page.evaluate(script(100));
  await page.evaluate(() => window.__velocityVolume.ctx.suspend());
  await page.mouse.click(10, 10);
  await expect.poll(() => page.evaluate(() => window.__velocityVolume.ctx.state), { timeout: 2000 }).toBe("running");
});

test("chat updates only inspect new subtrees, including late media in shadow roots", async ({ page }) => {
  await page.setContent("<main></main><div id='player'></div>");
  await page.evaluate(() => document.querySelector("#player").attachShadow({ mode: "open" }) && true);
  await page.evaluate(script(50));
  await page.evaluate(() => {
    window.scans = 0;
    const find = document.querySelectorAll.bind(document);
    document.querySelectorAll = (...args) => { window.scans++; return find(...args); };
    const chat = document.querySelector("main");
    for (let i = 0; i < 50; i++) chat.append(document.createElement("p"));
    chat.lastChild.innerHTML = "<audio></audio>";
    document.querySelector("#player").shadowRoot.innerHTML = "<video></video>";
  });
  await expect.poll(() => page.evaluate(() => document.querySelector("audio").volume)).toBe(0.5);
  expect(await page.evaluate(() => window.scans)).toBe(0);
  await expect.poll(() => page.evaluate(() => document.querySelector("#player").shadowRoot.querySelector("video").volume)).toBe(0.5);
});

test("two mutation bursts share one timer without dropping the second player", async ({page}) => {
  await page.setContent("<main></main>");
  await page.evaluate(script(50));
  const result = await page.evaluate(async () => {
    const timers = [];
    const original = window.setTimeout;
    window.setTimeout = (fn, ms, ...args) => ms === 200 ? timers.push(fn) : original(fn, ms, ...args);
    try {
      document.body.append(document.createElement("video"));
      await Promise.resolve();
      document.body.append(document.createElement("audio"));
      await Promise.resolve();
      for (const tick of timers) tick();
      return [timers.length, document.querySelector("video").volume, document.querySelector("audio").volume];
    } finally {
      window.setTimeout = original;
    }
  });
  expect(result).toEqual([1, 0.5, 0.5]);
});
