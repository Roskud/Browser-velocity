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

/// The levels offered, in percent.
pub const LEVELS: &[u16] = &[100, 150, 200, 300];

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

/// The script that sets the tab's volume to `percent` (100 = as the page
/// plays it). It keeps following media the page adds later.
pub fn script(percent: u16) -> String {
    let gain = f64::from(percent.clamp(LEVELS[0], LEVELS[LEVELS.len() - 1])) / 100.0;
    format!(
        r#"(() => {{
  const s = window.__velocityVolume || (window.__velocityVolume = {{ ctx: null, nodes: new WeakMap(), gain: 1, skipped: 0, watching: false }});
  s.gain = {gain};
  const ownSource = (el) => {{
    const src = el.currentSrc || el.src;
    if (!src || /^(blob|data|mediastream):/.test(src)) return true;
    try {{ return new URL(src, location.href).origin === location.origin || !!el.crossOrigin; }} catch (e) {{ return false; }}
  }};
  const ready = () => {{
    if (!s.ctx) {{
      try {{ s.ctx = new AudioContext(); }} catch (e) {{ return false; }}
    }}
    // Started asleep (no click in the page yet): woken as soon as the page
    // allows it, and everything boosted then.
    if (s.ctx.state !== 'running' && !s.waking) {{
      s.waking = true;
      s.ctx.resume().then(() => {{ s.waking = false; if (s.ctx.state === 'running') all(); }}, () => {{ s.waking = false; }});
    }}
    return s.ctx.state === 'running';
  }};
  const hook = (el) => {{
    const known = s.nodes.get(el);
    if (known) {{ known.gain.value = s.gain; return 'applied'; }}
    if (s.gain === 1) return 'applied';
    if (!ownSource(el)) {{ s.skipped += 1; return 'cross'; }}
    if (!ready()) return 'click';
    try {{
      const gain = s.ctx.createGain();
      gain.gain.value = s.gain;
      s.ctx.createMediaElementSource(el).connect(gain).connect(s.ctx.destination);
      s.nodes.set(el, gain);
      return 'applied';
    }} catch (e) {{ return 'applied'; }}
  }};
  const all = () => Array.from(document.querySelectorAll('video, audio')).map(hook);
  if (!s.watching) {{
    s.watching = true;
    document.addEventListener('play', (e) => {{ if (e.target instanceof HTMLMediaElement) hook(e.target); }}, true);
    new MutationObserver(() => {{ if (s.gain !== 1) all(); }}).observe(document.documentElement, {{ childList: true, subtree: true }});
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
        assert!(script(10_000).contains("s.gain = 3;"));
        assert!(script(0).contains("s.gain = 1;"));
    }

    #[test]
    fn the_answer_is_read_as_the_engine_hands_it_over() {
        assert_eq!(outcome("\"click\""), Outcome::NeedsClick);
        assert_eq!(outcome("cross"), Outcome::CrossOrigin);
        assert_eq!(outcome("\"applied\""), Outcome::Applied);
        assert_eq!(outcome(""), Outcome::Applied);
    }
}
