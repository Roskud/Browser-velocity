//! Downloads on Servo (agent B; docs/SERVO-NETWORK.md, "Загрузки").
//!
//! Servo has none: the patched network layer hands the browser a
//! navigation's response that is to be saved (`net::velocity_downloads`),
//! and here it is written - in a thread of its own, so the disk never holds
//! the network back - to the tab's download folder under the name the
//! server gave, marked as from the internet (`downloads::transfer`). What
//! happens is told as the same `DownloadEvent`s WebView2's downloads give,
//! through a channel to the event loop, which hands each to its view.
//!
//! "Ask where to save": the user is asked while it is written, and it
//! takes the place chosen once whole. Paused, the body is not read on
//! (`DownloadSink::paused`) and the connection holds the server back; a
//! server that gives up on it meanwhile ends the download with an error,
//! and "Retry" starts it again from the beginning.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use net::velocity_downloads::{DownloadSink, DownloadStart, set_handler};
use servo::WebViewId;
use velocity_browser::downloads::transfer::{Origin, Transfer, suggested_name};
use velocity_browser::downloads::{release_path, reserve_unique_path};
use velocity_browser::webview::events::DownloadEvent;

/// Where a tab's downloads go.
#[derive(Debug, Clone)]
pub struct Target {
    pub dir: PathBuf,
    /// A private window's tab: the file's mark keeps no address.
    pub private: bool,
    /// "Ask where to save": the user is asked (`DownloadEvent::ChoosePath`)
    /// while it is written; it takes the place chosen ([`Downloads::choose`])
    /// once whole, and waits for the answer if it is whole first.
    pub ask: bool,
}

/// The user's answer to "where to save", for one download.
#[derive(Default)]
struct Choice {
    chosen: Mutex<Option<PathBuf>>,
    ready: Condvar,
}

/// A running download.
struct Run {
    webview: WebViewId,
    cancelled: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    choice: Option<Arc<Choice>>,
}

type Events = Sender<(WebViewId, DownloadEvent)>;

struct Shared {
    targets: Mutex<HashMap<WebViewId, Target>>,
    /// Running downloads: whom they are for, and their "cancel" flag.
    running: Mutex<HashMap<u64, Run>>,
    next_key: AtomicU64,
    events: Mutex<Events>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn tell(&self, webview: WebViewId, event: DownloadEvent) {
        if let Ok(events) = self.events.lock() {
            let _ = events.send((webview, event));
        }
        (self.wake)();
    }
}

/// The browser's downloads on Servo.
#[derive(Clone)]
pub struct Downloads(Arc<Shared>);

/// How often a running download reports how far it got.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

impl Downloads {
    /// Takes Servo's downloads (once, before the first navigation): what
    /// happens goes to `events`, after which `wake` wakes the event loop.
    /// None if the network layer's handler was set already.
    pub fn install(events: Events, wake: impl Fn() + Send + Sync + 'static) -> Option<Downloads> {
        let shared = Arc::new(Shared {
            targets: Mutex::new(HashMap::new()),
            running: Mutex::new(HashMap::new()),
            next_key: AtomicU64::new(1),
            events: Mutex::new(events),
            wake: Box::new(wake),
        });
        let handler = shared.clone();
        let saver = shared.clone();
        // The PDF viewer's "Save" hands its document over as a download.
        crate::pdf::set_saver(Box::new(move |start| begin(&saver, start)));
        set_handler(move |start| begin(&handler, start)).then_some(Downloads(shared))
    }

    /// Where `webview`'s downloads go (None: it has none, its responses are
    /// shown); kept current as the setting changes.
    pub fn set_target(&self, webview: WebViewId, target: Option<Target>) {
        if let Ok(mut targets) = self.0.targets.lock() {
            match target {
                Some(target) => targets.insert(webview, target),
                None => targets.remove(&webview),
            };
        }
    }

    /// Cancels download `key`; false if it is not running.
    pub fn cancel(&self, key: u64) -> bool {
        let Ok(running) = self.0.running.lock() else {
            return false;
        };
        match running.get(&key) {
            Some(run) => {
                run.cancelled.store(true, Ordering::SeqCst);
                if let Some(choice) = &run.choice {
                    choice.ready.notify_all();
                }
                true
            }
            None => false,
        }
    }

    /// Pauses (`true`) or resumes download `key`; false if it is not
    /// running.
    pub fn set_paused(&self, key: u64, paused: bool) -> bool {
        let Ok(running) = self.0.running.lock() else {
            return false;
        };
        match running.get(&key) {
            Some(run) => {
                run.paused.store(paused, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    /// The user's answer to `ChoosePath` for download `key`: the place, or
    /// None to cancel it. False if it is not running or was not asked.
    pub fn choose(&self, key: u64, place: Option<PathBuf>) -> bool {
        let Some(place) = place else {
            return self.cancel(key);
        };
        let Ok(running) = self.0.running.lock() else {
            return false;
        };
        let Some(choice) = running.get(&key).and_then(|run| run.choice.clone()) else {
            return false;
        };
        if let Ok(mut chosen) = choice.chosen.lock() {
            *chosen = Some(place);
        }
        choice.ready.notify_all();
        true
    }

    /// Does `webview` have a download still running?
    pub fn has_active(&self, webview: WebViewId) -> bool {
        self.0
            .running
            .lock()
            .is_ok_and(|running| running.values().any(|run| run.webview == webview))
    }
}

/// A page asks (`download_links.js`, through the bridge) that its next
/// navigation to `link` be saved as `name`: only a link to the page's own
/// site (http or https), as in Chrome - the bridge's recorded `page_url`
/// decides, not the page. False if refused.
pub fn expect_link(webview: WebViewId, page_url: &str, link: &str, name: Option<&str>) -> bool {
    let (Ok(page), Ok(link_url)) = (url::Url::parse(page_url), url::Url::parse(link)) else {
        return false;
    };
    let web = |url: &url::Url| matches!(url.scheme(), "http" | "https");
    if !web(&page) || !web(&link_url) || page.origin() != link_url.origin() {
        return false;
    }
    let Ok(address) = servo_url::ServoUrl::parse(link) else {
        return false;
    };
    let name = name
        .map(|name| name.chars().take(260).collect::<String>())
        .filter(|name| !name.trim().is_empty());
    net::velocity_downloads::expect_download(address, webview, name);
    true
}

enum Piece {
    Bytes(Vec<u8>),
    End(Result<(), String>),
}

/// The network layer's side: hands each part to the writer.
struct Sink {
    pieces: SyncSender<Piece>,
    cancelled: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
}

impl DownloadSink for Sink {
    fn chunk(&mut self, bytes: &[u8]) -> bool {
        !self.cancelled.load(Ordering::SeqCst)
            && self.pieces.send(Piece::Bytes(bytes.to_vec())).is_ok()
    }

    /// A cancelled download is not held: it goes on to its end.
    fn paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst) && !self.cancelled.load(Ordering::SeqCst)
    }

    fn finished(self: Box<Self>, result: Result<(), String>) {
        let _ = self.pieces.send(Piece::End(result));
    }
}

fn header(start: &DownloadStart, name: &str) -> Option<String> {
    start
        .headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

/// A download starts: its name, its file, and the thread that writes it.
fn begin(shared: &Arc<Shared>, start: DownloadStart) -> Option<Box<dyn DownloadSink>> {
    let webview = start.webview?;
    let target = shared.targets.lock().ok()?.get(&webview).cloned()?;
    // A PDF the tab went to is shown in it, as WebView2 shows one
    // (`pdf`): not saved.
    if crate::pdf::is_shown(&start) {
        let shared = shared.clone();
        return Some(crate::pdf::sink(
            webview,
            &start,
            Box::new(move || (shared.wake)()),
        ));
    }
    let key = shared.next_key.fetch_add(1, Ordering::SeqCst);
    // A link's download the server refused (an error page): failed, as in
    // Chrome, and nothing is written.
    if !(200..300).contains(&start.status) {
        shared.tell(
            webview,
            DownloadEvent::Finished {
                key,
                path: None,
                success: false,
                cancelled: false,
                error: Some(format!("server_error_{}", start.status)),
                received_bytes: 0,
                total_bytes: 0,
            },
        );
        let (pieces, _) = sync_channel(1);
        return Some(Box::new(Sink {
            pieces,
            cancelled: Arc::new(AtomicBool::new(true)),
            paused: Arc::default(),
        }));
    }
    let url = start.url.as_str().to_string();
    let mime = header(&start, "content-type")
        .map(|value| value.split(';').next().unwrap_or("").trim().to_string())
        .unwrap_or_default();
    let total = header(&start, "content-length")
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let name = suggested_name(
        header(&start, "content-disposition").as_deref(),
        start.suggested_name.as_deref(),
        &url,
        Some(&mime)
            .filter(|mime| !mime.is_empty())
            .map(String::as_str),
    );
    // The folder is made if it is not there (a new profile's, one removed
    // since), as WebView2's downloads do.
    if let Err(error) = std::fs::create_dir_all(&target.dir) {
        tracing::warn!(%error, "the download folder could not be made");
    }
    let path = reserve_unique_path(&target.dir, &name);
    let cancelled = Arc::new(AtomicBool::new(false));
    let transfer = match Transfer::begin(path.clone()) {
        Ok(transfer) => transfer,
        Err(error) => {
            release_path(&path);
            tracing::warn!(%error, "a download's file could not be made");
            shared.tell(
                webview,
                DownloadEvent::Finished {
                    key,
                    path: None,
                    success: false,
                    cancelled: false,
                    error: Some(error.to_string()),
                    received_bytes: 0,
                    total_bytes: total,
                },
            );
            // The body is not read; the page stays, as for any download.
            cancelled.store(true, Ordering::SeqCst);
            let (pieces, _) = sync_channel(1);
            return Some(Box::new(Sink {
                pieces,
                cancelled,
                paused: Arc::default(),
            }));
        }
    };
    let choice = target.ask.then(|| Arc::new(Choice::default()));
    let paused = Arc::new(AtomicBool::new(false));
    if let Ok(mut running) = shared.running.lock() {
        running.insert(
            key,
            Run {
                webview,
                cancelled: cancelled.clone(),
                paused: paused.clone(),
                choice: choice.clone(),
            },
        );
    }
    shared.tell(
        webview,
        DownloadEvent::Started {
            key,
            url: url.clone(),
            path: path.to_string_lossy().into_owned(),
            mime,
            total_bytes: total,
        },
    );
    if target.ask {
        shared.tell(
            webview,
            DownloadEvent::ChoosePath {
                request: key,
                suggested: path.clone(),
            },
        );
    }
    let (pieces, received) = sync_channel(64);
    let writer = shared.clone();
    let origin = Origin {
        url,
        referrer: None,
        private: target.private,
    };
    let flags = Flags {
        cancelled: cancelled.clone(),
        paused: paused.clone(),
    };
    std::thread::Builder::new()
        .name("velocity-download".into())
        .spawn(move || {
            write(
                &writer, webview, key, total, transfer, origin, flags, choice, received,
            )
        })
        .ok()?;
    Some(Box::new(Sink {
        pieces,
        cancelled,
        paused,
    }))
}

/// The place the user chose, once they have; None if the download was
/// cancelled first.
fn wait_for_choice(choice: &Choice, cancelled: &AtomicBool) -> Option<PathBuf> {
    let mut chosen = choice.chosen.lock().ok()?;
    loop {
        if cancelled.load(Ordering::SeqCst) {
            return None;
        }
        if let Some(place) = chosen.take() {
            return Some(place);
        }
        chosen = choice.ready.wait_timeout(chosen, PROGRESS_EVERY).ok()?.0;
    }
}

/// What the user can do to a running download.
struct Flags {
    cancelled: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
}

/// The writer of one download.
#[allow(clippy::too_many_arguments)]
fn write(
    shared: &Shared,
    webview: WebViewId,
    key: u64,
    total: i64,
    mut transfer: Transfer,
    origin: Origin,
    Flags { cancelled, paused }: Flags,
    choice: Option<Arc<Choice>>,
    pieces: Receiver<Piece>,
) {
    // The name kept for it, given back at the end whatever place it took.
    let reserved = transfer.path().to_path_buf();
    let mut reported = Instant::now();
    // Whether the browser was last told it is paused.
    let mut told_paused = false;
    let result = loop {
        if cancelled.load(Ordering::SeqCst) {
            break Err(None);
        }
        // Paused or resumed: told at once, with how far it got.
        let now_paused = paused.load(Ordering::SeqCst);
        if now_paused != told_paused {
            told_paused = now_paused;
            reported = Instant::now();
            shared.tell(
                webview,
                DownloadEvent::Progress {
                    key,
                    received_bytes: transfer.received() as i64,
                    total_bytes: total,
                    paused: now_paused,
                    interrupted: None,
                },
            );
        }
        // Woken now and then without a part, to see a cancel of a
        // download whose connection went quiet.
        match pieces.recv_timeout(PROGRESS_EVERY) {
            Err(RecvTimeoutError::Timeout) => continue,
            Ok(Piece::Bytes(bytes)) => {
                if let Err(error) = transfer.write(&bytes) {
                    cancelled.store(true, Ordering::SeqCst);
                    break Err(Some(error.to_string()));
                }
                if reported.elapsed() >= PROGRESS_EVERY {
                    reported = Instant::now();
                    shared.tell(
                        webview,
                        DownloadEvent::Progress {
                            key,
                            received_bytes: transfer.received() as i64,
                            total_bytes: total,
                            paused: told_paused,
                            interrupted: None,
                        },
                    );
                }
            }
            Ok(Piece::End(Ok(()))) => break Ok(()),
            Ok(Piece::End(Err(error))) => {
                break Err((!cancelled.load(Ordering::SeqCst)).then_some(error));
            }
            // The network side went away without a word.
            Err(RecvTimeoutError::Disconnected) => break Err(Some("the connection ended".into())),
        }
    };
    // Whole, but the user has not said where yet: it waits for the answer
    // (or a cancel).
    let result = match (result, &choice) {
        (Ok(()), Some(choice)) => match wait_for_choice(choice, &cancelled) {
            Some(place) => {
                transfer.set_destination(place);
                Ok(())
            }
            None => Err(None),
        },
        (result, _) => result,
    };
    let received = transfer.received() as i64;
    let event = match result {
        Ok(()) => match transfer.finish(&origin) {
            Ok(path) => DownloadEvent::Finished {
                key,
                path: Some(path.to_string_lossy().into_owned()),
                success: true,
                cancelled: false,
                error: None,
                received_bytes: received,
                total_bytes: total,
            },
            Err(error) => DownloadEvent::Finished {
                key,
                path: None,
                success: false,
                cancelled: false,
                error: Some(error.to_string()),
                received_bytes: received,
                total_bytes: total,
            },
        },
        // Dropping the transfer takes its part away.
        Err(error) => {
            drop(transfer);
            DownloadEvent::Finished {
                key,
                path: None,
                success: false,
                cancelled: error.is_none(),
                error,
                received_bytes: received,
                total_bytes: total,
            }
        }
    };
    release_path(&reserved);
    if let Ok(mut running) = shared.running.lock() {
        running.remove(&key);
    }
    shared.tell(webview, event);
}
