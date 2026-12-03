//! Making a tab louder than the page itself plays it.
//!
//! WebView2 gives extensions no way to capture a tab's sound
//! (`chrome.tabCapture`), so volume boosters such as Volume Master do
//! nothing in it. The browser boosts it itself: each `<video>` and `<audio>`
//! of the page is routed through a Web Audio gain. Two things would make a
//! boost silence a page instead, and both are kept clear of:
//!
//! - media from another origin without CORS: Chromium plays it through Web
//!   Audio as silence, so it is left as it is (most players stream through
//!   `blob:` URLs of the page's own, which are fine);
//! - a page the user has not yet clicked in: its audio context would start
//!   suspended, and the sound routed into it would stop until a click.
//!   Then nothing is routed, and the user is told to click the page first.

/// Supported volume range in percent (0 = silent, 100 = normal, 300 = 3x boost).
pub const MIN_PERCENT: u16 = 0;
pub const MAX_PERCENT: u16 = 300;
pub const LEVELS: &[u16] = &[0, 100, 150, 200, 300];

/// What the page answered: whether the boost is on, and why not if not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Every media element that can be boosted is.
    Applied,
    /// The page has not been clicked in yet: sound cannot be routed.
    NeedsClick,
    /// The page's media all come from elsewhere without CORS.
    CrossOrigin,
}

/// The script that sets the tab's volume to `percent` (0..=300; 100 = as the
/// page plays it). Uses a limiter above 100% only, glides between levels
/// without a click, and keeps following media
/// elements as tracks change or new elements appear.
pub fn script(percent: u16) -> String {
    let gain = f64::from(percent.clamp(MIN_PERCENT, MAX_PERCENT)) / 100.0;
    format!(
        r#"(() => {{
  const s = window.__velocityVolume || (window.__velocityVolume = {{ ctx: null, comp: null, nodes: new WeakMap(), gain: 1, skipped: 0, watching: false }});
  s.gain = {gain};
  const ownSource = (el) => {{
    const src = el.currentSrc || el.src;
    if (!src || /^(blob|data|mediastream):/.test(src)) return true;
    try {{ return new URL(src, location.href).origin === location.origin || !!el.crossOrigin; }} catch (e) {{ return false; }}
  }};
  const ensureOut = () => {{
    if (!s.comp && s.ctx) {{
      const c = s.ctx.createDynamicsCompressor();
      c.threshold.value = -3;
      c.knee.value = 6;
      c.ratio.value = 12;
      c.attack.value = 0.003;
      c.release.value = 0.15;
      c.connect(s.ctx.destination);
      s.comp = c;
    }}
    return s.comp || s.ctx.destination;
  }};
  const ready = () => {{
    if (!s.ctx) {{
      try {{ s.ctx = new AudioContext(); }} catch (e) {{ return false; }}
    }}
    if (s.ctx.state !== 'running' && !s.waking) {{
      s.waking = true;
      s.ctx.resume().then(() => {{ s.waking = false; if (s.ctx.state === 'running') all(); }}, () => {{ s.waking = false; }});
    }}
    return s.ctx.state === 'running';
  }};
  // Above 100% the sound goes through a limiter, so that a boost never
  // clips; at 100% and below it does not, and the page sounds as it was
  // made. A change of level glides over a few milliseconds: a jump
  // clicks in the speakers.
  const route = (node) => {{
    const out = s.gain > 1 ? ensureOut() : s.ctx.destination;
    if (node.out !== out) {{
      try {{ node.disconnect(); }} catch (e) {{}}
      node.connect(out);
      node.out = out;
    }}
    try {{ node.gain.setTargetAtTime(s.gain, s.ctx.currentTime, 0.015); }} catch (e) {{ node.gain.value = s.gain; }}
  }};
  const hook = (el) => {{
    const known = s.nodes.get(el);
    if (known) {{ route(known); return 'applied'; }}
    if (s.gain === 1) return 'applied';
    if (!ownSource(el)) {{ s.skipped += 1; return 'cross'; }}
    if (!ready()) return 'click';
    try {{
      const gain = s.ctx.createGain();
      gain.gain.value = s.gain;
      s.ctx.createMediaElementSource(el).connect(gain);
      route(gain);
      s.nodes.set(el, gain);
      return 'applied';
    }} catch (e) {{ return 'applied'; }}
  }};
  const all = () => Array.from(document.querySelectorAll('video, audio')).map(hook);
  if (!s.watching) {{
    s.watching = true;
    for (const ev of ['play', 'playing', 'loadedmetadata', 'canplay']) {{
      document.addEventListener(ev, (e) => {{ if (e.target instanceof HTMLMediaElement) hook(e.target); }}, true);
    }}
    // Pages that keep changing (feeds, chats) change the document many
    // times a second: new media is looked for at most a few times a second,
    // not after every change.
    let queued = false;
    new MutationObserver(() => {{
      if (s.gain === 1 || queued) return;
      queued = true;
      setTimeout(() => {{ queued = false; if (s.gain !== 1) all(); }}, 200);
    }}).observe(document.documentElement, {{ childList: true, subtree: true }});
  }}
  const results = all();
  if (results.includes('click')) return 'click';
  if (results.length && results.every((r) => r === 'cross')) return 'cross';
  return 'applied';
}})()"#
    )
}

/// Reads the page's answer to [`script`] (the JSON of a string, as the
/// engine hands it over, or the string itself).
pub fn outcome(answer: &str) -> Outcome {
    let word = serde_json::from_str::<String>(answer).unwrap_or_else(|_| answer.to_string());
    match word.as_str() {
        "click" => Outcome::NeedsClick,
        "cross" => Outcome::CrossOrigin,
        _ => Outcome::Applied,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gain_is_one_of_the_levels_and_never_beyond_them() {
        assert!(script(200).contains("s.gain = 2;"));
        assert!(script(150).contains("s.gain = 1.5;"));
        assert!(script(100).contains("s.gain = 1;"));
        assert!(script(75).contains("s.gain = 0.75;"));
        assert!(script(10_000).contains("s.gain = 3;"));
        assert!(script(0).contains("s.gain = 0;"));
    }

    #[test]
    fn only_a_boost_goes_through_the_limiter_and_levels_glide() {
        let script = script(250);
        assert!(script.contains("s.gain > 1 ? ensureOut() : s.ctx.destination"));
        assert!(script.contains("setTargetAtTime"));
    }

    #[test]
    fn new_media_is_looked_for_at_most_a_few_times_a_second() {
        let script = script(200);
        assert!(script.contains("if (s.gain === 1 || queued) return;"));
        assert!(script.contains("}, 200);"));
    }

    #[test]
    fn the_answer_is_read_as_the_engine_hands_it_over() {
        assert_eq!(outcome("\"click\""), Outcome::NeedsClick);
        assert_eq!(outcome("cross"), Outcome::CrossOrigin);
        assert_eq!(outcome("\"applied\""), Outcome::Applied);
        assert_eq!(outcome(""), Outcome::Applied);
    }
}
