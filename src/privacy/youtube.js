// YouTube without its ads: run in every document of a tab before the page's
// own scripts (the browser's content filter, src/privacy/mod.rs), it does
// nothing anywhere but on YouTube.
//
// 1. What the player is told to play has its ads taken out: the fields of
//    its answer that name ads (adPlacements, playerAds, adSlots...) are
//    removed as the answer is read - through JSON.parse, and as the page
//    sets ytInitialPlayerResponse for the first video.
// 2. An ad that plays all the same (one the stream itself carries) is
//    muted, run to its end and skipped, and the video plays on.
// 3. The ads of YouTube's pages (banners, ads among the videos) are hidden.
(() => {
  const host = location.hostname;
  const youtube = /(^|\.)(youtube\.com|youtube-nocookie\.com)$/.test(host);
  if (!youtube || window.__velocityYoutubeAds) return;
  Object.defineProperty(window, "__velocityYoutubeAds", { value: true });

  // The fields of a player's answer that are its ads.
  const AD_KEYS = ["adPlacements", "adSlots", "playerAds", "adBreakHeartbeatParams", "adInferredBlockingStatus"];
  const AD_TEXT_RE = /"(?:adPlacements|adSlots|playerAds|adBreakHeartbeatParams|adInferredBlockingStatus)"/;

  /** Removes the ads of a player's answer, wherever in `value` one is. */
  function prune(value, depth = 0) {
    if (!value || typeof value !== "object" || depth > 4) return value;
    if (Array.isArray(value)) {
      for (const item of value) prune(item, depth + 1);
      return value;
    }
    // A player's answer: it has what to play.
    if ("streamingData" in value || "videoDetails" in value || "playabilityStatus" in value) {
      for (const key of AD_KEYS) {
        if (key in value) delete value[key];
      }
    }
    // The answer of a page holds the player's inside it.
    for (const key of ["playerResponse", "response"]) {
      if (value[key] && typeof value[key] === "object") prune(value[key], depth + 1);
    }
    return value;
  }

  // 1a. Whatever the page reads with JSON.parse or fetch Response.json/text.
  const parse = JSON.parse;
  JSON.parse = new Proxy(parse, {
    apply(target, self, args) {
      const result = Reflect.apply(target, self, args);
      try {
        if (typeof args[0] !== "string" || AD_TEXT_RE.test(args[0])) prune(result);
      } catch (error) {
        // An odd answer is the page's: it gets it as it was.
      }
      return result;
    },
  });

  const origJson = Response.prototype.json;
  Response.prototype.json = function () {
    return origJson.call(this).then((data) => {
      try {
        prune(data);
      } catch (error) {}
      return data;
    });
  };

  const origText = Response.prototype.text;
  Response.prototype.text = function () {
    const url = this.url || "";
    return origText.call(this).then((text) => {
      if (url.includes("/youtubei/v1/player") || url.includes("/youtubei/v1/next")) {
        try {
          const parsed = parse(text);
          prune(parsed);
          return JSON.stringify(parsed);
        } catch (error) {}
      }
      return text;
    });
  };

  // 1b. The first video's answer, which the page sets as a variable.
  let initial;
  try {
    Object.defineProperty(window, "ytInitialPlayerResponse", {
      configurable: true,
      get: () => initial,
      set: (value) => {
        try {
          prune(value);
        } catch (error) {}
        initial = value;
      },
    });
  } catch (error) {}

  // 3. The ads of the pages, hidden.
  const STYLE = `
    #masthead-ad, #player-ads, .ytp-ad-overlay-container, .ytp-ad-image-overlay,
    ytd-ad-slot-renderer, ytd-in-feed-ad-layout-renderer, ytd-banner-promo-renderer,
    ytd-promoted-sparkles-web-renderer, ytd-promoted-video-renderer, ytd-display-ad-renderer,
    ytd-companion-slot-renderer, ytd-action-companion-ad-renderer, ytd-statement-banner-renderer,
    ytd-rich-item-renderer:has(> #content > ytd-ad-slot-renderer),
    ytd-reel-video-renderer:has(.ytd-ad-slot-renderer),
    ytm-promoted-sparkles-web-renderer, ytm-companion-ad-renderer, ad-slot-renderer,
    ytd-enforcement-message-view-model, tp-yt-paper-dialog:has(ytd-enforcement-message-view-model),
    body:has(ytd-enforcement-message-view-model) tp-yt-iron-overlay-backdrop
    { display: none !important; }`;
  const addStyle = () => {
    const root = document.head || document.documentElement;
    if (!root || document.getElementById("velocity-youtube-ads")) return;
    const style = document.createElement("style");
    style.id = "velocity-youtube-ads";
    style.textContent = STYLE;
    root.appendChild(style);
  };
  if (document.documentElement) addStyle();
  else document.addEventListener("readystatechange", addStyle, { once: true });

  // 2. An ad that plays all the same, or anti-adblock pause.
  const SKIP = ".ytp-skip-ad-button, .ytp-ad-skip-button, .ytp-ad-skip-button-modern, .ytp-ad-skip-button-slot button";
  let wasMuted = null;
  let prevRate = null;
  function check() {
    addStyle();
    const enforcement = document.querySelector("ytd-enforcement-message-view-model");
    const player = document.querySelector(".html5-video-player");
    const video = player && player.querySelector("video");
    if (!player || !video) return;
    if (enforcement) {
      if (document.body && document.body.style.overflow === "hidden") {
        document.body.style.overflow = "";
      }
      if (!enforcement.dataset.velocityResumed && video.paused && video.currentTime > 0 && !video.ended) {
        enforcement.dataset.velocityResumed = "1";
        video.play().catch(() => {});
      }
    }
    if (player.classList.contains("ad-showing") || player.classList.contains("ad-interrupting")) {
      if (wasMuted === null) wasMuted = video.muted;
      if (prevRate === null) prevRate = video.playbackRate;
      video.muted = true;
      video.playbackRate = 16;
      if (Number.isFinite(video.duration) && video.duration > 0 && video.duration < 300 && video.currentTime < video.duration - 0.1) {
        video.currentTime = video.duration;
      }
      for (const button of document.querySelectorAll(SKIP)) button.click();
    } else {
      if (wasMuted !== null) {
        video.muted = wasMuted;
        wasMuted = null;
      }
      if (prevRate !== null) {
        video.playbackRate = prevRate;
        prevRate = null;
      }
    }
  }
  // YouTube's pages change all the time: looked at no more often than every
  // 50 ms, however many changes come in that time.
  let queued = false;
  const schedule = () => {
    if (queued) return;
    queued = true;
    setTimeout(() => {
      queued = false;
      check();
    }, 50);
  };
  const start = () => {
    if (!document.documentElement) return;
    new MutationObserver(schedule).observe(document.documentElement, {
      subtree: true,
      attributes: true,
      attributeFilter: ["class"],
      childList: true,
    });
    check();
  };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", start, { once: true });
  else start();
})();
