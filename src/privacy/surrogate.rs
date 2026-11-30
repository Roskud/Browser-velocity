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
        for script in [ANALYTICS, TAG_MANAGER] {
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
