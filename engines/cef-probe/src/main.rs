//! Velocity on CEF, stage 0: the Chromium Embedded Framework runs on this
//! machine, loads a page and hands a download to the program.
//!
//! The probe starts a small HTTP server of its own, opens one browser window
//! at its page, waits for the page's title, then asks the engine to download
//! a file from the server. The download goes through the probe's own
//! handler: saved where the probe says, with no dialog and no window of the
//! engine's. It then writes `report.json` (the path given as the first
//! argument) and exits with 0 when every check passed.
//!
//! The same executable is CEF's sub-processes (renderer, GPU, network): it
//! hands those over to CEF at once.

use std::{
    cell::RefCell,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use cef::*;
use serde_json::{json, Value};

/// What the probe found, written to the report at the end.
#[derive(Default)]
struct Found {
    started_ms: u128,
    title: Option<String>,
    title_ms: Option<u128>,
    load_error: Option<String>,
    download_path: Option<String>,
    download_bytes: Option<i64>,
    download_ms: Option<u128>,
    download_dialogs: u32,
}

/// The file the server hands out to be downloaded.
const FILE: &[u8] = b"velocity cef probe: a file saved by the browser's own handler\n";
const TITLE: &str = "Velocity CEF probe";

fn found() -> &'static Mutex<Found> {
    static FOUND: std::sync::OnceLock<Mutex<Found>> = std::sync::OnceLock::new();
    FOUND.get_or_init(|| Mutex::new(Found::default()))
}

fn epoch() -> Instant {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

fn since_start() -> u128 {
    epoch().elapsed().as_millis()
}

/// A server for the page and the file, on a port of its own.
fn serve() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a local port");
    let port = listener.local_addr().expect("its address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(match stream.try_clone() {
                Ok(clone) => clone,
                Err(_) => continue,
            });
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            // The rest of the head.
            loop {
                let mut header = String::new();
                match reader.read_line(&mut header) {
                    Ok(n) if n > 2 => continue,
                    _ => break,
                }
            }
            let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
            let (kind, extra, body): (&str, &str, Vec<u8>) = if path.starts_with("/file") {
                (
                    "application/octet-stream",
                    "Content-Disposition: attachment; filename=\"velocity-cef-probe.bin\"\r\n",
                    FILE.to_vec(),
                )
            } else {
                (
                    "text/html; charset=utf-8",
                    "",
                    format!(
                        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{TITLE}</title></head><body><p>CEF</p></body></html>"
                    )
                    .into_bytes(),
                )
            };
            let mut stream = stream;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{extra}Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    port
}

wrap_download_handler! {
    struct ProbeDownloads {
        folder: PathBuf,
    }

    impl DownloadHandler {
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            _url: Option<&CefString>,
            _request_method: Option<&CefString>,
        ) -> ::std::os::raw::c_int {
            1
        }

        fn on_before_download(
            &self,
            _browser: Option<&mut Browser>,
            _download_item: Option<&mut DownloadItem>,
            suggested_name: Option<&CefString>,
            callback: Option<&mut BeforeDownloadCallback>,
        ) -> ::std::os::raw::c_int {
            let name = suggested_name
                .map(|name| name.to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "download.bin".to_string());
            let path = self.folder.join(name);
            if let Some(callback) = callback {
                // Saved where the browser says, and no dialog of the engine's.
                callback.cont(Some(&CefString::from(path.to_string_lossy().as_ref())), 0);
            }
            1
        }

        fn on_download_updated(
            &self,
            browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            _callback: Option<&mut DownloadItemCallback>,
        ) {
            let Some(item) = download_item else {
                return;
            };
            if item.is_complete() == 0 {
                return;
            }
            if let Ok(mut found) = found().lock() {
                found.download_path = Some(CefString::from(&item.full_path()).to_string());
                found.download_bytes = Some(item.received_bytes());
                found.download_ms = Some(since_start());
            }
            // Done: the window goes, and with it the message loop.
            if let Some(host) = browser.and_then(|browser| browser.host()) {
                host.close_browser(1);
            }
        }
    }
}

wrap_display_handler! {
    struct ProbeDisplay {
        port: u16,
        asked: Arc<AtomicBool>,
    }

    impl DisplayHandler {
        fn on_title_change(&self, browser: Option<&mut Browser>, title: Option<&CefString>) {
            let title = title.map(|title| title.to_string()).unwrap_or_default();
            if title != TITLE {
                return;
            }
            if let Ok(mut found) = found().lock() {
                if found.title.is_none() {
                    found.title = Some(title);
                    found.title_ms = Some(since_start());
                }
            }
            // The page is there: the browser itself asks for a file.
            if !self.asked.swap(true, Ordering::SeqCst) {
                if let Some(host) = browser.and_then(|browser| browser.host()) {
                    let url = format!("http://127.0.0.1:{}/file", self.port);
                    host.start_download(Some(&CefString::from(url.as_str())));
                }
            }
        }
    }
}

wrap_load_handler! {
    struct ProbeLoad;

    impl LoadHandler {
        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            error_text: Option<&CefString>,
            failed_url: Option<&CefString>,
        ) {
            if frame.is_some_and(|frame| frame.is_main() == 0) {
                return;
            }
            if let Ok(mut found) = found().lock() {
                found.load_error = Some(format!(
                    "{:?} {} at {}",
                    error_code,
                    error_text.map(|text| text.to_string()).unwrap_or_default(),
                    failed_url.map(|url| url.to_string()).unwrap_or_default()
                ));
            }
        }
    }
}

wrap_life_span_handler! {
    struct ProbeLifeSpan;

    impl LifeSpanHandler {
        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            quit_message_loop();
        }
    }
}

wrap_client! {
    struct ProbeClient {
        downloads: DownloadHandler,
        display: DisplayHandler,
        load: LoadHandler,
        life_span: LifeSpanHandler,
    }

    impl Client {
        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(self.downloads.clone())
        }

        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.display.clone())
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.load.clone())
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life_span.clone())
        }
    }
}

wrap_browser_process_handler! {
    struct ProbeProcess {
        port: u16,
        folder: PathBuf,
        client: RefCell<Option<Client>>,
    }

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            let client = ProbeClient::new(
                ProbeDownloads::new(self.folder.clone()),
                ProbeDisplay::new(self.port, Arc::new(AtomicBool::new(false))),
                ProbeLoad::new(),
                ProbeLifeSpan::new(),
            );
            *self.client.borrow_mut() = Some(client);
            #[cfg(windows)]
            let window_info = WindowInfo::default().set_as_popup(Default::default(), TITLE);
            #[cfg(not(windows))]
            let window_info = WindowInfo::default();
            let url = CefString::from(format!("http://127.0.0.1:{}/page", self.port).as_str());
            let settings = BrowserSettings::default();
            let mut client = self.client.borrow().clone();
            browser_host_create_browser(
                Some(&window_info),
                client.as_mut(),
                Some(&url),
                Some(&settings),
                None,
                None,
            );
        }
    }
}

wrap_app! {
    struct ProbeApp {
        port: u16,
        folder: PathBuf,
    }

    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(ProbeProcess::new(self.port, self.folder.clone(), RefCell::new(None)))
        }
    }
}

fn main() {
    let _ = epoch();
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let args = cef::args::Args::new();
    let Some(cmd_line) = args.as_cmd_line() else {
        eprintln!("the command line could not be read");
        std::process::exit(2);
    };
    // A sub-process of CEF's: handed over, and nothing of the probe runs.
    let is_browser = cmd_line.has_switch(Some(&CefString::from("type"))) != 1;
    let code = execute_process(Some(args.as_main_args()), None, std::ptr::null_mut());
    if !is_browser {
        std::process::exit(code.max(0));
    }

    let report: PathBuf = std::env::args()
        .skip(1)
        .find(|arg| !arg.starts_with("--"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("cef-probe-report.json"));
    let work = std::env::temp_dir().join(format!("velocity-cef-probe-{}", std::process::id()));
    let folder = work.join("downloads");
    let _ = std::fs::create_dir_all(&folder);
    let port = serve();

    // Gives up after a minute: whatever was found by then is reported.
    {
        let report = report.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(60));
            write_report(&report, Some("timed out after 60 s"));
            std::process::exit(1);
        });
    }

    let mut app = ProbeApp::new(port, folder);
    let settings = Settings {
        no_sandbox: 1,
        root_cache_path: CefString::from(work.join("cache").to_string_lossy().as_ref()),
        ..Default::default()
    };
    if found().lock().is_ok_and(|mut found| {
        found.started_ms = since_start();
        true
    }) && initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        std::ptr::null_mut(),
    ) != 1
    {
        write_report(&report, Some("CEF did not initialize"));
        std::process::exit(1);
    }
    run_message_loop();
    shutdown();
    let ok = write_report(&report, None);
    std::process::exit(if ok { 0 } else { 1 });
}

/// Writes what was found; true when every check passed.
fn write_report(path: &PathBuf, failure: Option<&str>) -> bool {
    let found = found().lock().map(|found| {
        let saved = found
            .download_path
            .as_ref()
            .and_then(|path| std::fs::read(path).ok());
        json!({
            "title": found.title,
            "title_ms": found.title_ms,
            "load_error": found.load_error,
            "download_path": found.download_path,
            "download_bytes": found.download_bytes,
            "download_ms": found.download_ms,
            "download_dialogs": found.download_dialogs,
            "download_is_the_file": saved.as_deref() == Some(FILE),
        })
    });
    let mut report = found.unwrap_or(Value::Null);
    let checks = [
        ("page_title", report["title"] == TITLE),
        (
            "download_saved_by_the_browser",
            report["download_is_the_file"] == true,
        ),
        ("no_load_error", report["load_error"].is_null()),
    ];
    let ok = failure.is_none() && checks.iter().all(|(_, passed)| *passed);
    report["checks"] = json!(checks
        .iter()
        .map(|(name, passed)| json!({"name": name, "passed": passed}))
        .collect::<Vec<_>>());
    report["failure"] = json!(failure);
    report["ok"] = json!(ok);
    let text = serde_json::to_string_pretty(&report).unwrap_or_default();
    println!("{text}");
    let _ = std::fs::write(path, text);
    ok
}
