/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Velocity: a tab's volume, set by the browser for a whole `WebView`
//! (`WebView::set_audio_volume`). Each document (`ClientContextId`) of the
//! tab gets the level; its players play at the page's own volume times it
//! (`PlayerInner::tab_level`), those made later included.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};

use servo_media_traits::ClientContextId;

use crate::player::GStreamerPlayer;

type Players = HashMap<ClientContextId, Vec<Weak<Mutex<GStreamerPlayer>>>>;

static LEVELS: LazyLock<Mutex<HashMap<ClientContextId, f64>>> = LazyLock::new(Default::default);
static PLAYERS: LazyLock<Mutex<Players>> = LazyLock::new(Default::default);

/// The highest level: three times as loud.
pub const MAX_LEVEL: f64 = 3.0;

/// Sets the level of a document's sound (1 = as the page plays it), for
/// its players and those it makes later.
pub fn velocity_set_tab_level(context: ClientContextId, level: f64) {
    let level = if level.is_finite() {
        level.clamp(0.0, MAX_LEVEL)
    } else {
        1.0
    };
    {
        let mut levels = LEVELS.lock().unwrap();
        if level == 1.0 {
            levels.remove(&context);
        } else {
            levels.insert(context, level);
        }
    }
    let players: Vec<_> = {
        let mut all = PLAYERS.lock().unwrap();
        let Some(players) = all.get_mut(&context) else {
            return;
        };
        players.retain(|player| player.strong_count() > 0);
        let alive = players.iter().filter_map(Weak::upgrade).collect();
        if players.is_empty() {
            all.remove(&context);
        }
        alive
    };
    for player in players {
        player.lock().unwrap().velocity_set_tab_level(level);
    }
}

/// Notes a new player of `context`, and gives it the document's level.
pub(crate) fn register(context: &ClientContextId, player: &Arc<Mutex<GStreamerPlayer>>) {
    let level = LEVELS.lock().unwrap().get(context).copied();
    if let Some(level) = level {
        player.lock().unwrap().velocity_set_tab_level(level);
    }
    let mut all = PLAYERS.lock().unwrap();
    let players = all.entry(*context).or_default();
    players.retain(|player| player.strong_count() > 0);
    players.push(Arc::downgrade(player));
}

/// What the backend does with a player it makes ([`register`]), for the
/// browser's tests, which make players of their own.
pub fn velocity_register_for_tests(context: &ClientContextId, player: &Arc<Mutex<GStreamerPlayer>>) {
    register(context, player);
}
