// Rutube without its ads: run in every document of a tab before the page's
// own scripts (the browser's content filter, src/privacy/mod.rs), it does
// nothing anywhere but on Rutube.
//
// 1. Player options fetched from /api/play/options/ or parsed via JSON have
//    their ad payloads (ad_fox, adfox, advertising, vast, preroll, midroll,
//    postroll, ad_url, ads...) removed before the player reads them.
// 2. AdFox / Ya callbacks on Rutube are neutralized so they never stall video.
// 3. Ad banners/overlays are hidden, and any ad skip button is clicked at once.
(() => {
  const host = location.hostname;
  const rutube = /(^|\.)rutube\.ru$/.test(host);
  if (!rutube || window.__velocityRutubeAds) return;
  Object.defineProperty(window, "__velocityRutubeAds", { value: true });

  const AD_KEYS = [
    "ad_url",
    "ad_urls",
    "adfox",
    "ad_fox",
    "advertising",
    "ads",
    "vast",
    "preroll",
    "midroll",
    "postroll",
    "pauseroll",
    "overroll",
    "ad_slots",
    "ad_breaks",
  ];
  const AD_TEXT_RE = /"(?:ad_url|ad_urls|adfox|ad_fox|advertising|ads|vast|preroll|midroll|postroll|pauseroll|overroll|ad_slots|ad_breaks)"/;

  function prune(value, depth = 0, budget = { left: 400 }) {
    if (!value || typeof value !== "object" || depth > 5 || budget.left <= 0) return value;
    budget.left -= 1;
    if (Array.isArray(value)) {
      for (const item of value) {
        if (budget.left <= 0) break;
        prune(item, depth + 1, budget);
      }
      return value;
    }
    const isPlayerPayload =
      "video_balancer" in value ||
      "live_streams" in value ||
      "playlist" in value ||
      "ad_fox" in value ||
      "adfox" in value ||
      "advertising" in value ||
      "vast" in value;
    if (isPlayerPayload) {
      for (const key of AD_KEYS) {
        if (key in value) {
          if (Array.isArray(value[key])) value[key] = [];
          else delete value[key];
        }
      }
    }
    for (const key of Object.keys(value)) {
      if (budget.left <= 0) break;
      const child = value[key];
      if (child && typeof child === "object") prune(child, depth + 1, budget);
    }
    return value;
  }

  // 1a. JSON.parse
  const parse = JSON.parse;
  JSON.parse = new Proxy(parse, {
    apply(target, self, args) {
      const result = Reflect.apply(target, self, args);
      try {
        if (typeof args[0] !== "string" || AD_TEXT_RE.test(args[0])) prune(result);
      } catch (error) {}
      return result;
    },
  });

  // 1b. Response.prototype.json / text for fetch('/api/play/options/...')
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
      if (url.includes("/api/play/") || url.includes("/api/video/")) {
        try {
          const parsed = parse(text);
          prune(parsed);
          return JSON.stringify(parsed);
        } catch (error) {}
      }
      return text;
    });
  };

  // 2. Neutralize AdFox / Ya callbacks on Rutube
  try {
    const noop = () => {};
    const notifyStub = (opts) => {
      if (!opts || typeof opts !== "object") return;
      if (typeof opts.onStub === "function") setTimeout(() => { try { opts.onStub(); } catch (e) {} }, 0);
      else if (typeof opts.onError === "function") setTimeout(() => { try { opts.onError(); } catch (e) {} }, 0);
    };
    window.Ya = window.Ya || {};
    if (!window.Ya.adfoxCode) {
      window.Ya.adfoxCode = {
        create: notifyStub,
        createAdaptive: notifyStub,
        createScroll: notifyStub,
        destroy: noop,
        reload: noop,
      };
    }
    const existing = Array.isArray(window.yaContextCb) ? window.yaContextCb.slice() : [];
    const cb = (window.yaContextCb = []);
    const run = (fn) => {
      if (typeof fn === "function") {
        try {
          fn();
        } catch (error) {}
      }
    };
    cb.push = (...fns) => {
      for (const fn of fns) run(fn);
      return cb.length;
    };
    for (const fn of existing) run(fn);
  } catch (error) {}

  // 3. Hide ad banners/overlays & auto-skip any confirmed in-player ad
  const STYLE = `
    [class*="ad-banner"], [class*="adBanner"], [class*="ad_banner"],
    [class*="advertising-module"], .ra-ad, [class^="ra-ad-"], [class*=" ra-ad-"],
    [class^="ra-ad_"], [class*=" ra-ad_"], [data-testid*="ad-banner"],
    [data-testid*="advertising"], [id^="adfox_"], [class^="adfox"],
    iframe[src*="adfox"], iframe[src*="yandex.ru/ads"], iframe[src*="yast.rutube.ru"]
    { display: none !important; }`;
  const addStyle = () => {
    const root = document.head || document.documentElement;
    if (!root || document.getElementById("velocity-rutube-ads")) return;
    const style = document.createElement("style");
    style.id = "velocity-rutube-ads";
    style.textContent = STYLE;
    root.appendChild(style);
  };
  if (document.documentElement) addStyle();
  else document.addEventListener("readystatechange", addStyle, { once: true });

  const SKIP_AD_TEXT = /пропустить\s+реклам|skip\s+ad/i;
  const AD_CONTAINER =
    "[class*='ad-overlay' i], [class*='adOverlay' i], [data-testid*='ad-skip' i], [class*='video-ad' i], [class*='player-ad' i]";
  const AD_PLAYBACK_FLAG =
    "[class*='ad-playing' i], [class*='ad-showing' i], [data-testid*='ad-countdown' i], [data-testid*='ad-skip' i]";
  let wasMuted = null;
  let prevRate = null;
  function check() {
    addStyle();
    const video = document.querySelector("video");
    if (!video) return;
    const playerRoot =
      video.closest("[class*='player' i], [data-testid*='player' i]") ||
      video.parentElement ||
      document;
    // Only treat an ad as actively playing when a skip control or explicit
    // ad-playback state indicator is visible (never static banner overlays).
    let adActive = Boolean(
      playerRoot.matches && playerRoot.matches(AD_PLAYBACK_FLAG)
    );
    if (!adActive) {
      const flag = playerRoot.querySelector(AD_PLAYBACK_FLAG);
      if (flag && flag.offsetParent !== null) adActive = true;
    }
    let skipClicked = false;
    const buttons = playerRoot.querySelectorAll("button, [role='button']");
    for (const btn of buttons) {
      if (btn.offsetParent === null) {
        const st = getComputedStyle(btn);
        if (st.position !== "fixed" || st.display === "none" || st.visibility === "hidden") continue;
      }
      const label = (btn.textContent || btn.getAttribute("aria-label") || "").trim();
      const inAd = Boolean(btn.closest(AD_CONTAINER));
      if ((label && SKIP_AD_TEXT.test(label)) || (inAd && /пропустить|skip/i.test(label))) {
        adActive = true;
        skipClicked = true;
        btn.click();
      }
    }
    if (adActive) {
      if (wasMuted === null) wasMuted = video.muted;
      if (prevRate === null) prevRate = video.playbackRate;
      video.muted = true;
      video.playbackRate = 16;
      // Seek to end only when a real skip control confirmed an active ad break
      // (avoid skipping legitimate short videos on false-positive DOM matches).
      if (
        skipClicked &&
        Number.isFinite(video.duration) &&
        video.duration > 0 &&
        video.duration < 180 &&
        video.currentTime < video.duration - 0.1
      ) {
        video.currentTime = video.duration;
      }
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

  let queued = false;
  const schedule = () => {
    if (queued) return;
    queued = true;
    setTimeout(() => {
      queued = false;
      check();
    }, 80);
  };
  const start = () => {
    if (!document.documentElement) return;
    new MutationObserver(schedule).observe(document.documentElement, {
      subtree: true,
      childList: true,
    });
    check();
  };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", start, { once: true });
  else start();
})();
