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
//!   Then nothing is routed, the user is told to click the page, and the
//!   boost follows by itself at that click.
//!
//! A tab made quieter (100% and below) needs neither: the media elements'
//! own volume is lowered. The script runs in every frame of the page, so a
//! player embedded from another site (an `<iframe>`) follows it too.

/// Supported volume range in percent (0 = silent, 100 = normal, 300 = 3x boost).
pub const MIN_PERCENT: u16 = 0;
pub const MAX_PERCENT: u16 = 300;
pub const LEVELS: &[u16] = &[0, 100, 150, 200, 300];

/// The key under which a site's volume is kept (`site_settings`).
pub const SITE_VOLUME_KEY: &str = "volume";

/// Is `percent` a volume a site is kept at: any level but 100%.
pub fn valid_site_volume(percent: u16) -> bool {
    percent != 100 && percent <= MAX_PERCENT
}

/// The volume a tab takes when it goes to another site: the one kept for
/// that site, else 100% - the level belongs to the site it was set on (and
/// stays while the tab is on that site: the next video of the same site
/// sounds the same).
pub fn volume_for_site(kept: Option<u16>) -> u16 {
    kept.filter(|percent| valid_site_volume(*percent))
        .unwrap_or(100)
}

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
/// page plays it), in a frame of the page (`volume.js`). At 100% and below
/// it sets the media elements' own volume, which works for media of any
/// site and before the page was clicked; above, it routes them through a
/// gain and a limiter, glides between levels without a click, and keeps
/// following media elements as tracks change or new elements appear.
pub fn script(percent: u16) -> String {
    let gain = f64::from(percent.clamp(MIN_PERCENT, MAX_PERCENT)) / 100.0;
    SCRIPT.replace("__VELOCITY_GAIN__", &gain.to_string())
}

const SCRIPT: &str = include_str!("volume.js");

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
        assert!(script.contains("if (s.gain === 1 || overflow) return;"));
        assert!(script.contains("if (queued || (!overflow && !pending.size)) return;"));
        assert!(script.contains("}, 200);"));
    }

    #[test]
    fn quieter_needs_no_audio_context_and_a_boost_waits_for_a_click() {
        let script = script(50);
        assert!(script.contains("if (s.gain <= 1) {"));
        assert!(script.contains("setOwnVolume(el, s.gain)"));
        assert!(script.contains("if (el.mediaKeys) return false;"));
        assert!(script.contains("node.shadowRoot"));
        // A start of the audio context the engine refused is asked again
        // at the user's first click or key.
        assert!(script.contains(r#"["pointerdown", "keydown", "touchend"]"#));
        assert!(!script.contains("__VELOCITY_GAIN__"));
    }

    #[test]
    fn a_site_opens_at_the_volume_kept_for_it_else_at_100() {
        assert_eq!(volume_for_site(Some(250)), 250);
        assert_eq!(volume_for_site(Some(40)), 40);
        assert_eq!(volume_for_site(None), 100);
        // 100% and nonsense are not kept, so never given back.
        assert_eq!(volume_for_site(Some(999)), 100);
        assert!(valid_site_volume(0));
        assert!(!valid_site_volume(100));
    }

    #[test]
    fn the_answer_is_read_as_the_engine_hands_it_over() {
        assert_eq!(outcome("\"click\""), Outcome::NeedsClick);
        assert_eq!(outcome("cross"), Outcome::CrossOrigin);
        assert_eq!(outcome("\"applied\""), Outcome::Applied);
        assert_eq!(outcome(""), Outcome::Applied);
    }
}
