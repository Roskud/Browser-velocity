//! Harmless stand-ins for blocked analytics scripts.
//!
//! Blocking a tracker's script outright breaks some sites: a link or a form
//! that waits for the analytics library to say "the hit was sent" before it
//! goes on (`hitCallback`, `eventCallback`, `event_callback`) waits forever,
//! and a page hidden by an "anti-flicker" snippet until the tag manager
//! loads stays blank for seconds. Content blockers answer such requests
//! with a script that does nothing but keep the page's own code going - the
//! same is done here for the few scripts that matter most. The stand-in is
//! the browser's own text: nothing is fetched, nothing is sent anywhere.

/// The stand-in for a blocked request to `url`, if there is one.
pub fn for_url(url: &str) -> Option<&'static str> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed
        .host_str()?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let path = parsed.path();
    let host_is = |domain: &str| {
        host == domain
            || host
                .strip_suffix(domain)
                .is_some_and(|rest| rest.ends_with('.'))
    };
    if host_is("google-analytics.com") && matches!(path, "/analytics.js" | "/ga.js") {
        return Some(ANALYTICS);
    }
    if host_is("googletagmanager.com") && matches!(path, "/gtag/js" | "/gtm.js") {
        return Some(TAG_MANAGER);
    }
    if (host_is("mc.yandex.ru") || host_is("mc.yandex.com"))
        && matches!(
            path,
            "/metrika/tag.js"
                | "/metrika/tag_ww.js"
                | "/metrika/tag_turbo.js"
                | "/metrika/watch.js"
        )
    {
        return Some(YANDEX_METRIKA);
    }
    if host_is("imasdk.googleapis.com")
        && matches!(
            path,
            "/js/sdkloader/ima3.js" | "/js/sdkloader/ima3_debug.js"
        )
    {
        return Some(GOOGLE_IMA);
    }
    if (host_is("doubleclick.net") || host_is("googletagservices.com")) && path == "/tag/js/gpt.js"
    {
        return Some(GOOGLE_GPT);
    }
    if (host_is("yastatic.net") && path.starts_with("/pcode/adfox/"))
        || (host_is("an.yandex.ru")
            && matches!(path, "/system/context.js" | "/system/header-bidding.js"))
        || (host_is("yandex.ru")
            && matches!(
                path,
                "/ads/system/context.js" | "/ads/system/header-bidding.js"
            ))
    {
        return Some(ADFOX);
    }
    if (host_is("yastatic.net")
        && (path.ends_with("/adsdk.js") || path.ends_with("/video-ad-sdk.js")))
        || (host_is("an.yandex.ru") && matches!(path, "/system/adsdk.js" | "/system/video-ad.js"))
        || (host_is("yandex.ru")
            && matches!(path, "/ads/system/adsdk.js" | "/ads/system/video-ad.js"))
    {
        return Some(YANDEX_VIDEO_AD);
    }
    if (host_is("ad.mail.ru") || host_is("r.mradx.net"))
        && (path.ends_with("/rbadman-html5.min.js")
            || path.ends_with("/rbadman-html5.js")
            || path.ends_with("/rbadman.js"))
    {
        return Some(RBADMAN);
    }
    if (host_is("top-fwz1.mail.ru") || host_is("top.mail.ru")) && path == "/js/code.js" {
        return Some(TOP_MAIL_RU);
    }
    if host_is("connect.facebook.net") && path.ends_with("/fbevents.js") {
        return Some(FB_EVENTS);
    }
    if host_is("googlesyndication.com") && path == "/pagead/js/adsbygoogle.js" {
        return Some(ADSBYGOOGLE);
    }
    None
}

/// `analytics.js` / `ga.js`: `ga()` takes every call as the real one would,
/// and calls back what was to be called once a hit was sent.
const ANALYTICS: &str = r#"(function () {
  'use strict';
  var noop = function () {};
  var tracker = { get: noop, set: noop, send: noop };
  var callBack = function (args) {
    for (var i = 0; i < args.length; i++) {
      var fields = args[i];
      if (fields && typeof fields === 'object' && typeof fields.hitCallback === 'function') {
        try { fields.hitCallback(); } catch (e) {}
      }
    }
    var last = args[args.length - 1];
    if (typeof last === 'function') {
      try { last(tracker); } catch (e) {}
    }
  };
  var name = window.GoogleAnalyticsObject || 'ga';
  var queued = window[name] && window[name].q;
  var ga = function () { callBack(Array.prototype.slice.call(arguments)); };
  ga.create = function () { return tracker; };
  ga.getByName = function () { return tracker; };
  ga.getAll = function () { return [tracker]; };
  ga.remove = noop;
  ga.loaded = true;
  window[name] = ga;
  if (Array.isArray(queued)) {
    for (var i = 0; i < queued.length; i++) callBack(Array.prototype.slice.call(queued[i]));
  }
  // ga.js, the older library.
  window._gaq = window._gaq || { push: noop };
  window._gat = window._gat || { _getTracker: function () { return { _trackPageview: noop, _trackEvent: noop }; } };
})();"#;

/// `gtag.js` / `gtm.js`: what is pushed onto `dataLayer` - by `gtag()` or
/// directly - has its callback called, and a page hidden until the tag
/// manager loaded ("anti-flicker") is shown at once.
const TAG_MANAGER: &str = r#"(function () {
  'use strict';
  var callBack = function (item) {
    if (!item || typeof item !== 'object') return;
    var fn = item.eventCallback;
    // gtag('event', name, { event_callback: fn }) pushes its arguments.
    if (typeof fn !== 'function' && item.length >= 3 && item[2] && typeof item[2] === 'object') {
      fn = item[2].event_callback;
    }
    if (typeof fn === 'function') {
      setTimeout(function () { try { fn(); } catch (e) {} }, 0);
    }
  };
  var layer = window.dataLayer = window.dataLayer || [];
  for (var i = 0; i < layer.length; i++) callBack(layer[i]);
  var push = layer.push;
  layer.push = function () {
    for (var i = 0; i < arguments.length; i++) callBack(arguments[i]);
    return push.apply(layer, arguments);
  };
  // Anti-flicker: the page is hidden until this script says it is ready.
  if (layer.hide && typeof layer.hide.end === 'function') {
    try { layer.hide.end(); } catch (e) {}
    layer.hide.end = null;
  }
  var root = document.documentElement;
  if (root && typeof root.className === 'string') root.className = root.className.replace(/\basync-hide\b/g, '');
  window.google_tag_manager = window.google_tag_manager || {};
})();"#;

/// `mc.yandex.ru/metrika/tag.js` / `watch.js`: keeps `ym()` and `Ya.Metrika`
/// callers moving without sending telemetry.
const YANDEX_METRIKA: &str = r#"(function () {
  'use strict';
  var noop = function () {};
  var callOpts = function (opts) {
    if (opts && typeof opts === 'object' && typeof opts.callback === 'function') {
      try { opts.callback.call(opts.ctx || null); } catch (e) {}
      return true;
    }
    return false;
  };
  var callGoal = function (target, params, cb, ctx) {
    if (typeof cb === 'function') { try { cb.call(ctx || null); } catch (e) {} return; }
    if (typeof params === 'function') { try { params(); } catch (e) {} return; }
    var last = arguments[arguments.length - 1];
    if (typeof last === 'function') { try { last(); } catch (e) {} }
  };
  var metrika = function () {
    return {
      reachGoal: callGoal,
      hit: function (url, opts) { callOpts(opts); },
      params: noop,
      userParams: noop,
      extLink: function (url, opts) { callOpts(opts); },
      file: function (url, opts) { callOpts(opts); },
      notBounce: function (opts) { callOpts(opts); },
      getClientID: function (cb) {
        if (typeof cb === 'function') { try { cb('0'); } catch (e) {} }
        return '0';
      }
    };
  };
  window.Ya = window.Ya || {};
  window.Ya.Metrika = window.Ya.Metrika || metrika;
  window.Ya.Metrika2 = window.Ya.Metrika2 || metrika;
  var invoke = function (args) {
    if (!args || !args.length) return;
    var method = args[1];
    if (method === 'reachGoal') {
      if (typeof args[4] === 'function') { try { args[4].call(args[5] || null); } catch (e) {} return; }
    } else if (method === 'hit' || method === 'extLink' || method === 'file') {
      if (callOpts(args[3])) return;
    } else if (callOpts(args[2])) {
      return;
    }
    var last = args[args.length - 1];
    if (typeof last === 'function') {
      try { method === 'getClientID' ? last('0') : last(); } catch (e) {}
    }
  };
  var queued = window.ym && window.ym.a;
  var ym = function () { invoke(arguments); };
  ym.a = [];
  ym.l = Date.now();
  window.ym = ym;
  if (Array.isArray(queued)) {
    for (var i = 0; i < queued.length; i++) invoke(queued[i]);
  }
})();"#;

/// `imasdk.googleapis.com/js/sdkloader/ima3.js`: video players that wait for
/// Google IMA before starting playback receive an immediate `adError` event
/// so they skip straight to the main video instead of hanging on a spinner.
const GOOGLE_IMA: &str = r#"(function () {
  'use strict';
  var noop = function () {};
  var AdError = function (msg) { this._msg = msg || 'Ad blocked'; };
  AdError.prototype = {
    getErrorCode: function () { return 1009; },
    getInnerError: function () { return null; },
    getMessage: function () { return this._msg; },
    getType: function () { return 'adLoadError'; },
    getVastErrorCode: function () { return 400; },
    toString: function () { return this._msg; }
  };
  var AdErrorEvent = function (err) { this._err = err; this.type = 'adError'; };
  AdErrorEvent.Type = { AD_ERROR: 'adError' };
  AdErrorEvent.prototype = { getError: function () { return this._err; }, getUserRequestContext: function () { return null; } };
  var AdsLoader = function () { this._listeners = {}; };
  AdsLoader.prototype = {
    addEventListener: function (type, fn) {
      if (typeof fn !== 'function') return;
      (this._listeners[type] = this._listeners[type] || []).push(fn);
    },
    removeEventListener: function (type, fn) {
      var list = this._listeners[type];
      if (!list) return;
      var i = list.indexOf(fn);
      if (i >= 0) list.splice(i, 1);
    },
    requestAds: function () {
      var list = (this._listeners.adError || []).slice();
      var ev = new AdErrorEvent(new AdError('Ad blocked'));
      setTimeout(function () {
        for (var i = 0; i < list.length; i++) {
          try { list[i](ev); } catch (e) {}
        }
      }, 0);
    },
    contentComplete: noop,
    destroy: noop,
    getSettings: function () { return settings; }
  };
  var settings = {
    setVpaidMode: noop, setLocale: noop, setDisableCustomPlaybackForIOS10Plus: noop,
    setAutoPlayAdBreaks: noop, setNumRedirects: noop, setPlayerType: noop,
    setPlayerVersion: noop, setCookiesEnabled: noop, getLocale: function () { return 'en'; },
    VpaidMode: { ENABLED: 1, INSECURE: 2, DISABLED: 0 }
  };
  var Ctor = function () {};
  Ctor.prototype = {
    initialize: noop, destroy: noop, requestAds: noop, addEventListener: noop,
    removeEventListener: noop, init: noop, start: noop, skip: noop,
    stop: noop, pause: noop, resume: noop, resize: noop, setVolume: noop,
    getVolume: function () { return 0; }, getRemainingTime: function () { return 0; },
    getCuePoints: function () { return []; }, setAutoPlayAdBreaks: noop,
    setContentType: noop, setVpaidMode: noop, setLocale: noop
  };
  window.google = window.google || {};
  window.google.ima = window.google.ima || {
    VERSION: '3.0',
    AdDisplayContainer: Ctor,
    AdsLoader: AdsLoader,
    AdsManager: Ctor,
    AdsRequest: Ctor,
    AdsRenderingSettings: Ctor,
    ImaSdkSettings: settings,
    settings: settings,
    AdError: AdError,
    AdErrorEvent: AdErrorEvent,
    AdsManagerLoadedEvent: { Type: { ADS_MANAGER_LOADED: 'adsManagerLoaded' } },
    AdEvent: { Type: { CONTENT_PAUSE_REQUESTED: 'contentPauseRequested', CONTENT_RESUME_REQUESTED: 'contentResumeRequested', ALL_ADS_COMPLETED: 'allAdsCompleted', COMPLETE: 'complete', LOADED: 'loaded', STARTED: 'started' } },
    ViewMode: { NORMAL: 'normal', FULLSCREEN: 'fullscreen' }
  };
})();"#;

/// `doubleclick.net/tag/js/gpt.js` and `googletagservices.com/tag/js/gpt.js`:
/// drains `googletag.cmd` so pages relying on GPT setup callbacks keep working.
const GOOGLE_GPT: &str = r#"(function () {
  'use strict';
  var noop = function () {};
  var self = function () { return this; };
  var slot = {
    addService: self, clearCategoryExclusions: self, clearTargeting: self,
    defineSizeMapping: self, get: function () { return null; }, getAdUnitPath: function () { return ''; },
    getAttributeKeys: function () { return []; }, getCategoryExclusions: function () { return []; },
    getDomId: function () { return ''; }, getSlotElementId: function () { return ''; },
    getTargeting: function () { return []; }, getTargetingKeys: function () { return []; },
    set: self, setCategoryExclusion: self, setClickUrl: self, setCollapseEmptyDiv: self,
    setForceSafeFrame: self, setSafeFrameConfig: self, setTargeting: self, updateTargetingFromMap: self
  };
  var pubads = {
    addEventListener: self, clear: noop, clearCategoryExclusions: self, clearTargeting: self,
    collapseEmptyDivs: noop, defineOutOfPagePassback: function () { return slot; },
    definePassback: function () { return slot; }, disableInitialLoad: noop,
    display: noop, enableAsyncRendering: noop, enableLazyLoad: noop, enableSingleRequest: noop,
    enableSyncRendering: noop, enableVideoAds: noop, get: function () { return null; },
    getAttributeKeys: function () { return []; }, getSlots: function () { return []; },
    getTargeting: function () { return []; }, getTargetingKeys: function () { return []; },
    isInitialLoadDisabled: function () { return true; }, refresh: noop,
    removeEventListener: function () { return false; }, set: self, setCategoryExclusion: self,
    setCentering: noop, setCookieOptions: self, setForceSafeFrame: self, setLocation: self,
    setPrivacySettings: self, setPublisherProvidedId: self, setRequestNonPersonalizedAds: self,
    setSafeFrameConfig: self, setTagForChildDirectedTreatment: self,
    setTagForUnderAgeOfConsent: self, setTargeting: self, setVideoContent: self,
    updateCorrelator: self
  };
  var sizeMapping = { addSize: self, build: function () { return []; } };
  var gt = window.googletag = window.googletag || {};
  gt.apiReady = true;
  gt.pubadsReady = true;
  gt.defineSlot = gt.defineSlot || function () { return slot; };
  gt.defineOutOfPageSlot = gt.defineOutOfPageSlot || function () { return slot; };
  gt.destroySlots = gt.destroySlots || function () { return true; };
  gt.display = gt.display || noop;
  gt.enableServices = gt.enableServices || noop;
  gt.pubads = gt.pubads || function () { return pubads; };
  gt.companionAds = gt.companionAds || function () { return { setRefreshUnfilledSlots: noop }; };
  gt.content = gt.content || function () { return { setContent: noop }; };
  gt.sizeMapping = gt.sizeMapping || function () { return sizeMapping; };
  gt.openConsole = gt.openConsole || noop;
  gt.setAdIframeTitle = gt.setAdIframeTitle || noop;
  var run = function (fn) { if (typeof fn === 'function') { try { fn(); } catch (e) {} } };
  var queued = Array.isArray(gt.cmd) ? gt.cmd.slice() : [];
  gt.cmd = { push: function () { for (var i = 0; i < arguments.length; i++) run(arguments[i]); return 0; } };
  for (var i = 0; i < queued.length; i++) run(queued[i]);
})();"#;

/// `yastatic.net/pcode/adfox/*` and `an.yandex.ru/system/context.js`: keeps
/// pages and players using AdFox / RSYA callbacks from stalling when blocked.
const ADFOX: &str = r#"(function () {
  'use strict';
  var noop = function () {};
  var notifyStub = function (opts) {
    if (!opts || typeof opts !== 'object') return;
    if (typeof opts.onStub === 'function') setTimeout(function () { try { opts.onStub(); } catch (e) {} }, 0);
    else if (typeof opts.onError === 'function') setTimeout(function () { try { opts.onError(); } catch (e) {} }, 0);
  };
  window.Ya = window.Ya || {};
  window.Ya.adfoxCode = window.Ya.adfoxCode || {
    create: notifyStub, createAdaptive: notifyStub, createScroll: notifyStub,
    destroy: noop, reload: noop
  };
  window.Ya.Context = window.Ya.Context || {};
  window.Ya.Context.AdvManager = window.Ya.Context.AdvManager || {
    render: notifyStub, renderWidget: notifyStub, destroy: noop, getPlatform: function () { return 'desktop'; }
  };
  window.Ya.headerBidding = window.Ya.headerBidding || {
    pushAdUnits: noop, setSettings: noop, getBidsReceived: function () { return []; }
  };
  var run = function (fn) { if (typeof fn === 'function') { try { fn(); } catch (e) {} } };
  var existing = Array.isArray(window.yaContextCb) ? window.yaContextCb.slice() : [];
  var cb = window.yaContextCb = [];
  cb.push = function () {
    for (var i = 0; i < arguments.length; i++) run(arguments[i]);
    return cb.length;
  };
  for (var i = 0; i < existing.length; i++) run(existing[i]);
})();"#;

/// `yastatic.net/*/adsdk.js` and `an.yandex.ru/system/adsdk.js`: Yandex Video
/// Ad SDK used by Kinopoisk, Ivi, Rutube, Okko, MatchTV, and other players.
/// Rejecting ad loads immediately lets players jump straight to the video.
const YANDEX_VIDEO_AD: &str = r#"(function () {
  'use strict';
  var noop = function () {};
  var emptyLoader = {
    loadAd: function () { return Promise.reject(new Error('No ads')); },
    load: function () { return Promise.reject(new Error('No ads')); },
    destroy: noop
  };
  var emptyController = {
    start: noop, stop: noop, pause: noop, resume: noop, destroy: noop,
    subscribe: noop, unsubscribe: noop, on: noop, off: noop,
    setVolume: noop, getVolume: function () { return 0; },
    getAdState: function () { return 'finished'; }
  };
  var loadModule = function (name) {
    if (name === 'AdLoader') {
      return Promise.resolve({ create: function () { return emptyLoader; } });
    }
    if (name === 'AdController') {
      return Promise.resolve({ create: function () { return emptyController; } });
    }
    return Promise.resolve({ create: function (cfg) { return cfg || {}; } });
  };
  var create = function (opts) {
    if (opts && typeof opts === 'object') {
      var cb = typeof opts.onError === 'function' ? opts.onError
        : typeof opts.onComplete === 'function' ? opts.onComplete
        : typeof opts.onFinished === 'function' ? opts.onFinished : null;
      if (cb) setTimeout(function () { try { cb(); } catch (e) {} }, 0);
    }
    return emptyController;
  };
  window.ya = window.ya || {};
  window.ya.videoAd = window.ya.videoAd || {
    loadModule: loadModule,
    create: create,
    VERSION: '1.0'
  };
  window.Ya = window.Ya || {};
  window.Ya.VideoAd = window.Ya.VideoAd || window.ya.videoAd;
  var run = function (fn) { if (typeof fn === 'function') { try { fn(); } catch (e) {} } };
  var queued = Array.isArray(window.yaVideoAdCb) ? window.yaVideoAdCb.slice() : [];
  var cb = window.yaVideoAdCb = [];
  cb.push = function () {
    for (var i = 0; i < arguments.length; i++) run(arguments[i]);
    return cb.length;
  };
  for (var i = 0; i < queued.length; i++) run(queued[i]);
})();"#;

/// `ad.mail.ru/static/admanhtml/rbadman-html5.min.js`: VK / myTarget / Mail.Ru
/// pre-roll video ad SDK. Reporting no ads right away lets the player begin
/// playback immediately without waiting for timeouts.
const RBADMAN: &str = r#"(function () {
  'use strict';
  var noop = function () {};
  function AdmanHTML() {
    this._noAds = null;
    this._completed = null;
    this._error = null;
    this._fired = false;
  }
  AdmanHTML.prototype = {
    _finish: function () {
      if (this._fired) return;
      this._fired = true;
      var fn = this._noAds || this._completed || this._error;
      if (typeof fn === 'function') {
        setTimeout(function () { try { fn(); } catch (e) {} }, 0);
      }
    },
    onReady: function () { return this; },
    onStarted: function () { return this; },
    onPaused: function () { return this; },
    onResumed: function () { return this; },
    onSkipped: function () { return this; },
    onCompleted: function (fn) { this._completed = fn; return this; },
    onNoAds: function (fn) { this._noAds = fn; return this; },
    onError: function (fn) { this._error = fn; return this; },
    start: function () { this._finish(); return this; },
    stop: noop,
    skip: noop,
    pause: noop,
    resume: noop,
    resize: noop,
    setVolume: noop,
    destroy: noop
  };
  AdmanHTML.create = function () { return new AdmanHTML(); };
  window.AdmanHTML = window.AdmanHTML || AdmanHTML;
})();"#;

/// `top-fwz1.mail.ru/js/code.js` (VK Pixel / Top.Mail.Ru): keeps `_tmr` queue
/// callers working without sending telemetry.
const TOP_MAIL_RU: &str = r#"(function () {
  'use strict';
  var noop = function () {};
  var existing = Array.isArray(window._tmr) ? window._tmr : [];
  var tmr = window._tmr = {
    push: function () { return 0; },
    unload: noop,
    pageView: noop,
    reachGoal: noop
  };
  if (existing.length) tmr.push.apply(tmr, existing);
})();"#;

/// `connect.facebook.net/*/fbevents.js`: keeps Facebook Pixel `fbq()` callers
/// from throwing when blocked.
const FB_EVENTS: &str = r#"(function () {
  'use strict';
  var noop = function () {};
  var fbq = window.fbq = window.fbq || function () {};
  fbq.callMethod = fbq.callMethod || noop;
  fbq.queue = [];
  fbq.push = noop;
  fbq.loaded = true;
  fbq.version = '2.0';
  window._fbq = window._fbq || fbq;
})();"#;

/// `pagead2.googlesyndication.com/pagead/js/adsbygoogle.js`: satisfies pages
/// and anti-adblock checks that test `window.adsbygoogle.loaded` or push onto
/// `window.adsbygoogle` without requesting any ads.
const ADSBYGOOGLE: &str = r#"(function () {
  'use strict';
  var queue = Array.isArray(window.adsbygoogle) ? window.adsbygoogle.slice() : [];
  var stub = [];
  stub.loaded = true;
  Object.defineProperty(stub, 'push', {
    value: function () { return 0; },
    writable: true,
    configurable: true,
    enumerable: false
  });
  for (var i = 0; i < queue.length; i++) { stub.push(queue[i]); }
  window.adsbygoogle = stub;
})();"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_scripts_known_to_be_waited_for_are_stood_in_for() {
        for url in [
            "https://www.google-analytics.com/analytics.js",
            "https://ssl.google-analytics.com/ga.js",
            "https://google-analytics.com/analytics.js",
        ] {
            assert_eq!(for_url(url), Some(ANALYTICS), "{url}");
        }
        for url in [
            "https://www.googletagmanager.com/gtag/js?id=G-ABC",
            "https://www.googletagmanager.com/gtm.js?id=GTM-ABC",
            "https://WWW.GoogleTagManager.com./gtm.js",
        ] {
            assert_eq!(for_url(url), Some(TAG_MANAGER), "{url}");
        }
        for url in [
            "https://mc.yandex.ru/metrika/tag.js",
            "https://mc.yandex.com/metrika/tag_ww.js",
            "https://mc.yandex.ru/metrika/watch.js",
        ] {
            assert_eq!(for_url(url), Some(YANDEX_METRIKA), "{url}");
        }
        assert_eq!(
            for_url("https://imasdk.googleapis.com/js/sdkloader/ima3.js"),
            Some(GOOGLE_IMA)
        );
        for url in [
            "https://securepubads.g.doubleclick.net/tag/js/gpt.js",
            "https://www.googletagservices.com/tag/js/gpt.js",
        ] {
            assert_eq!(for_url(url), Some(GOOGLE_GPT), "{url}");
        }
        for url in [
            "https://yastatic.net/pcode/adfox/loader.js",
            "https://an.yandex.ru/system/context.js",
            "https://an.yandex.ru/system/header-bidding.js",
            "https://yandex.ru/ads/system/context.js",
            "https://yandex.ru/ads/system/header-bidding.js",
        ] {
            assert_eq!(for_url(url), Some(ADFOX), "{url}");
        }
        for url in [
            "https://yastatic.net/pcode/media/adsdk.js",
            "https://yastatic.net/partner-code-bundles/12345/video-ad-sdk.js",
            "https://an.yandex.ru/system/adsdk.js",
            "https://yandex.ru/ads/system/adsdk.js",
            "https://yandex.ru/ads/system/video-ad.js",
        ] {
            assert_eq!(for_url(url), Some(YANDEX_VIDEO_AD), "{url}");
        }
        for url in [
            "https://ad.mail.ru/static/admanhtml/rbadman-html5.min.js",
            "https://ad.mail.ru/static/admanhtml/rbadman-html5.js",
            "https://r.mradx.net/img/admanhtml/rbadman.js",
        ] {
            assert_eq!(for_url(url), Some(RBADMAN), "{url}");
        }
        for url in [
            "https://top-fwz1.mail.ru/js/code.js",
            "https://top.mail.ru/js/code.js",
        ] {
            assert_eq!(for_url(url), Some(TOP_MAIL_RU), "{url}");
        }
        assert_eq!(
            for_url("https://connect.facebook.net/en_US/fbevents.js"),
            Some(FB_EVENTS)
        );
        assert_eq!(
            for_url("https://mc.yandex.ru/metrika/tag_turbo.js"),
            Some(YANDEX_METRIKA)
        );
        assert_eq!(
            for_url("https://imasdk.googleapis.com/js/sdkloader/ima3_debug.js"),
            Some(GOOGLE_IMA)
        );
        assert_eq!(
            for_url(
                "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js?client=ca-pub-1"
            ),
            Some(ADSBYGOOGLE)
        );
        for url in [
            // Other requests to the same hosts are just blocked.
            "https://www.google-analytics.com/collect?v=1",
            "https://www.google-analytics.com/g/collect",
            "https://www.googletagmanager.com/ns.html?id=GTM-ABC",
            // Lookalikes are not those hosts.
            "https://google-analytics.com.evil.example/analytics.js",
            "https://notgoogletagmanager.com/gtm.js",
            "https://www.doubleclick.net/gtm.js",
            "not a url",
        ] {
            assert_eq!(for_url(url), None, "{url}");
        }
    }

    #[test]
    fn the_stand_ins_are_plain_scripts_of_their_own() {
        for script in [
            ANALYTICS,
            TAG_MANAGER,
            YANDEX_METRIKA,
            GOOGLE_IMA,
            GOOGLE_GPT,
            ADFOX,
            YANDEX_VIDEO_AD,
            RBADMAN,
            TOP_MAIL_RU,
            FB_EVENTS,
            ADSBYGOOGLE,
        ] {
            // Nothing that loads or sends anything.
            for word in [
                "fetch(",
                "XMLHttpRequest",
                "sendBeacon",
                "src =",
                "import(",
                "http",
            ] {
                assert!(!script.contains(word), "{word}");
            }
        }
    }

    #[test]
    fn yandex_metrika_surrogate_invokes_legacy_and_ym_callbacks() {
        assert!(YANDEX_METRIKA.contains("reachGoal: callGoal"));
        assert!(YANDEX_METRIKA
            .contains("method === 'hit' || method === 'extLink' || method === 'file'"));
        assert!(YANDEX_METRIKA.contains("callOpts(args[3])"));
        assert!(YANDEX_METRIKA.contains("getClientID: function (cb)"));
    }
}
