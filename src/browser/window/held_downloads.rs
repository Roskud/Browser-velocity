//! Programs the engine holds for the user's decision, and the two lists of
//! downloads.
//!
//! WebView2 holds a program it distrusts (SmartScreen: "rarely
//! downloaded") with every byte there until the user decides, keep or
//! delete - and that decision can be made in the engine's own downloads
//! window only: the engine offers no call to make it. So the browser shows
//! that window for such a download, and keeps one rule:
//!
//! **the engine's window and the browser's list of downloads are never
//! open together.**
//!
//! - A program held a moment ([`HELD_PATIENCE`]) opens the engine's window
//!   for it, and the browser's list closes.
//! - "Review" beside a held program in the list does the same at once.
//! - The browser's list opened closes the engine's window; the held
//!   program keeps its "Review" there.
//! - The engine opening its window by itself (as a program it holds
//!   starts) is closed at once (`webview::win::DIALOG_ASKED`): the browser
//!   decides when it is shown.

use std::time::{Duration, Instant};

use super::BrowserWindow;
use crate::app::shell::{state::AppAction, Core};

/// How long a program's download is let be with every byte there and not
/// ended (a download that just ends passes through that) before the
/// engine's window for the user's decision is opened for it.
pub const HELD_PATIENCE: Duration = Duration::from_millis(1500);

impl BrowserWindow {
    /// A download of row `row`, file `name`, has `received` of `total`
    /// bytes and is running: with every byte there, a program the engine
    /// may hold is looked at again in a moment.
    pub fn note_download_progress(&mut self, row: i64, name: &str, received: i64, total: i64) {
        if total > 0
            && received >= total
            && crate::downloads::engine_may_hold(name)
            && !self.held_downloads.iter().any(|(held, _)| *held == row)
            && !self.held_shown.contains(&row)
        {
            self.held_downloads
                .push((row, Instant::now() + HELD_PATIENCE));
        }
    }

    /// The download of row `row` ended: nothing more to look at.
    pub fn forget_held_download(&mut self, row: i64) {
        self.held_downloads.retain(|(held, _)| *held != row);
        self.held_shown.remove(&row);
    }

    /// When a held program is next to be looked at.
    pub fn held_download_due(&self) -> Option<Instant> {
        self.held_downloads.iter().map(|(_, due)| *due).min()
    }

    /// The programs the engine still holds once their moment has passed:
    /// the engine's window is opened for them, and the browser's list
    /// closes.
    pub fn decide_held_downloads(&mut self, core: &mut Core) {
        let now = Instant::now();
        let (due, waiting): (Vec<_>, Vec<_>) = self
            .held_downloads
            .drain(..)
            .partition(|(_, at)| now >= *at);
        self.held_downloads = waiting;
        let Some(row) = due
            .into_iter()
            .map(|(row, _)| row)
            .find(|row| core.downloads_live.contains_key(row))
        else {
            return;
        };
        // Once only: from then on the program's "Review" in the browser's
        // list brings the engine's window back. A later report of the same
        // download (the engine reports it again as its window opens and
        // closes) opened it anew, over the list the user has opened since.
        self.held_shown.insert(row);
        // Opened here and now, not queued: a queued "Review" ran after the
        // browser's list had opened in the meantime, over it.
        let route = self
            .downloads
            .iter()
            .find(|(_, (candidate, _))| *candidate == row)
            .map(|(key, _)| *key);
        match route.and_then(|(view, key)| Some((self.view_by_id(view)?, key))) {
            Some((view, key)) => {
                view.control_download(key, crate::webview::host::DownloadAction::Review);
            }
            None => core.queue(AppAction::ControlDownload {
                row,
                action: crate::webview::host::DownloadAction::Review,
            }),
        }
        if self.overlay_kind() == Some("downloads") {
            self.close_overlay(core, "the engine's window for a held download opens");
        }
    }

    /// While the browser's list of downloads is open, the engine's window
    /// is not: closed again should it still show (the engine can leave a
    /// close asked for as its window opens unheeded).
    pub fn keep_download_lists_apart(&self) {
        if self.overlay_kind() != Some("downloads") {
            return;
        }
        for view in self.views.values() {
            if view.download_dialog_open() == Some(true) {
                tracing::debug!(
                    "the engine's downloads window shows under the browser's list: closed"
                );
                view.close_download_dialog();
            }
        }
    }

    /// The browser's list of downloads opens: the engine's window goes, and
    /// a held program keeps its "Review" in the list to bring it back.
    pub(super) fn downloads_list_opens(&mut self) {
        for view in self.views.values() {
            view.close_download_dialog();
        }
        self.held_downloads.clear();
    }
}
