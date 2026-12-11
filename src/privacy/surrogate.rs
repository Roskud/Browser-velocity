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
    let host_is = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    if host_is("google-analytics.com") && matches!(path, "/analytics.js" | "/ga.js") {
        return Some(ANALYTICS);
    }
    if host_is("googletagmanager.com") && matches!(path, "/gtag/js" | "/gtm.js") {
        return Some(TAG_MANAGER);
    }
    if host_is("mc.yandex.ru") && matches!(path, "/metrika/tag.js" | "/metrika/watch.js") {
        return Some(YANDEX_METRIKA);
    }
    if host_is("imasdk.googleapis.com") && path == "/js/sdkloader/ima3.js" {
        return Some(GOOGLE_IMA);
    }
    if host_is("yastatic.net") && path.starts_with("/pcode/adfox/") {
        return Some(ADFOX);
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
  if (root && root.className) root.className = root.className.replace(/\basync-hide\b/g, '');
  window.google_tag_manager = window.google_tag_manager || {};
})();"#;

/// `mc.yandex.ru/metrika/tag.js` / `watch.js`: keeps `ym()` and `Ya.Metrika`
/// callers moving without sending telemetry.
const YANDEX_METRIKA: &str = r#"(function () {
  'use strict';
  var noop = function () {};
  var metrika = function () { return { reachGoal: noop, hit: noop, params: noop, userParams: noop, extLink: noop, file: noop, notBounce: noop }; };
  window.Ya = window.Ya || {};
  window.Ya.Metrika = window.Ya.Metrika || metrika;
  window.Ya.Metrika2 = window.Ya.Metrika2 || metrika;
  if (typeof window.ym !== 'function') {
    window.ym = function () {
      var last = arguments[arguments.length - 1];
      if (typeof last === 'function') { try { last(); } catch (e) {} }
      var opts = arguments[2];
      if (opts && typeof opts === 'object' && typeof opts.callback === 'function') {
        try { opts.callback.call(opts.ctx || null); } catch (e) {}
      }
    };
  }
})();"#;

/// `imasdk.googleapis.com/js/sdkloader/ima3.js`: video players that wait for
/// Google IMA before starting playback get a harmless stub instead of hanging.
const GOOGLE_IMA: &str = r#"(function () {
  'use strict';
  var noop = function () {};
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
    AdDisplayContainer: Ctor,
    AdsLoader: Ctor,
    AdsManager: Ctor,
    AdsRequest: Ctor,
    AdsRenderingSettings: Ctor,
    ImaSdkSettings: { setVpaidMode: noop, setLocale: noop, VpaidMode: { ENABLED: 1, INSECURE: 2, DISABLED: 0 } },
    AdErrorEvent: { Type: { AD_ERROR: 'adError' } },
    AdsManagerLoadedEvent: { Type: { ADS_MANAGER_LOADED: 'adsManagerLoaded' } },
    AdEvent: { Type: { CONTENT_PAUSE_REQUESTED: 'contentPauseRequested', CONTENT_RESUME_REQUESTED: 'contentResumeRequested', ALL_ADS_COMPLETED: 'allAdsCompleted' } },
    ViewMode: { NORMAL: 'normal', FULLSCREEN: 'fullscreen' }
  };
})();"#;

/// `yastatic.net/pcode/adfox/loader.js`: keeps pages using AdFox callbacks
/// from stalling when AdFox is blocked.
const ADFOX: &str = r#"(function () {
  'use strict';
  var noop = function () {};
  window.Ya = window.Ya || {};
  window.Ya.adfoxCode = window.Ya.adfoxCode || {
    create: noop, createAdaptive: noop, createScroll: noop, destroy: noop, reload: noop
  };
  var cb = window.yaContextCb = window.yaContextCb || [];
  cb.push = function (fn) {
    if (typeof fn === 'function') { try { fn(); } catch (e) {} }
    return cb.length;
  };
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
        for script in [ANALYTICS, TAG_MANAGER, YANDEX_METRIKA, GOOGLE_IMA, ADFOX] {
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
}
