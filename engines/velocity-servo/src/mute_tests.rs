//! A muted tab stays silent: the browser mutes a player apart from the page's
//! own `muted` (engines/patches/servo-media-gstreamer), so a page that sets
//! `el.muted = false` does not unmute it, and a player set up in a tab
//! that is already muted starts silent.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use servo_base::generic_channel::GenericCallback;
use servo_media_gstreamer::player::GStreamerPlayer;
use servo_media_player::context::{GlApi, GlContext, NativeDisplay, PlayerGLContext};
use servo_media_player::{Player, StreamType};
use servo_media_traits::{ClientContextId, MediaInstance};

struct NoGl;

impl PlayerGLContext for NoGl {
    fn get_gl_context(&self) -> GlContext {
        GlContext::Unknown
    }
    fn get_native_display(&self) -> NativeDisplay {
        NativeDisplay::Unknown
    }
    fn get_gl_api(&self) -> GlApi {
        GlApi::None
    }
}

fn player() -> GStreamerPlayer {
    gstreamer::init().expect("GStreamer starts");
    // The backend's end is dropped at once: the player's farewell on drop
    // then goes nowhere instead of waiting for an answer.
    let (backend, _) = mpsc::channel();
    GStreamerPlayer::new(
        0,
        &ClientContextId::build(1, 1),
        Arc::new(Mutex::new(backend)),
        StreamType::Seekable,
        GenericCallback::new(|_| {}).expect("a callback"),
        None,
        None,
        Box::new(NoGl),
    )
}

#[test]
fn the_page_cannot_unmute_a_muted_tab() {
    let player = player();
    player.set_mute(false).expect("the page's muted");
    assert_eq!(player.velocity_output_muted(), Some(false));
    player.mute(true).expect("the tab muted");
    assert_eq!(player.velocity_output_muted(), Some(true));
    // The page's own switch: still silent, and the page sees its own value.
    player.set_mute(false).expect("the page's muted");
    assert_eq!(player.velocity_output_muted(), Some(true));
    assert!(!player.muted());
    player.mute(false).expect("the tab unmuted");
    assert_eq!(player.velocity_output_muted(), Some(false));
    // A page that muted itself stays muted when the tab is unmuted.
    player.set_mute(true).expect("the page's muted");
    player.mute(true).expect("the tab muted");
    player.mute(false).expect("the tab unmuted");
    assert_eq!(player.velocity_output_muted(), Some(true));
}

#[test]
fn a_player_set_up_in_a_muted_tab_starts_silent() {
    let player = player();
    player.mute(true).expect("the tab muted");
    assert_eq!(player.velocity_output_muted(), None);
    player.set_volume(1.0).expect("set up");
    assert_eq!(player.velocity_output_muted(), Some(true));
}
