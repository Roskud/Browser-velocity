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

#[test]
fn a_louder_tab_plays_at_the_page_s_volume_times_its_own() {
    let player = player();
    player.set_volume(0.5).expect("the page's volume");
    assert_eq!(player.velocity_output_volume(), Some(0.5));
    player.velocity_set_tab_level(2.0);
    assert_eq!(player.velocity_output_volume(), Some(1.0));
    // The page's own volume changes under the tab's.
    player.set_volume(0.25).expect("the page's volume");
    assert_eq!(player.velocity_output_volume(), Some(0.5));
    assert_eq!(player.volume(), 0.25);
    player.velocity_set_tab_level(1.0);
    assert_eq!(player.velocity_output_volume(), Some(0.25));
}

#[test]
fn a_player_set_up_in_a_louder_tab_starts_at_its_volume() {
    let player = player();
    player.velocity_set_tab_level(3.0);
    assert_eq!(player.velocity_output_volume(), None);
    player.set_volume(1.0).expect("set up");
    assert_eq!(player.velocity_output_volume(), Some(3.0));
}

#[test]
fn a_document_s_level_reaches_its_players_and_later_ones() {
    use servo_media_gstreamer::velocity_volume::velocity_set_tab_level;
    // A context of this test's own, so that the others are not touched.
    let context = ClientContextId::build(7, 7);
    velocity_set_tab_level(context, 2.0);
    // The level is clamped, and 1 forgets it.
    velocity_set_tab_level(context, 9.0);
    velocity_set_tab_level(context, 1.0);
    velocity_set_tab_level(context, 1.5);
    // `register` is the backend's: as the backend makes a player.
    let made = std::sync::Arc::new(Mutex::new(player()));
    servo_media_gstreamer::velocity_volume::velocity_register_for_tests(&context, &made);
    made.lock().unwrap().set_volume(1.0).expect("set up");
    assert_eq!(made.lock().unwrap().velocity_output_volume(), Some(1.5));
    velocity_set_tab_level(context, 0.5);
    assert_eq!(made.lock().unwrap().velocity_output_volume(), Some(0.5));
    velocity_set_tab_level(context, 1.0);
    assert_eq!(made.lock().unwrap().velocity_output_volume(), Some(1.0));
}
