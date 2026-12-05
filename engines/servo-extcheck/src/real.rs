//! `velocity-servo-extcheck --real <ubol|signal-skip> <package.crx>`: a real
//! extension from the Chrome Web Store, run on Servo by the browser's host
//! of the runtime (`runtime::host`), as the browser on Servo runs it.
//!
//! The package is read as the browser installs one (`Package::from_bytes`:
//! its CRX signatures checked, its id from its key) and written to a folder.
//! Its background runs in a view of its own; its popup is opened as a click
//! on its button would; tabs are opened on pages of the check's own web
//! (`Delegate::web`: no request leaves the machine), where the host puts in
//! its content scripts and its network rules act.
//!
//! What is checked is printed as "pass/FAIL name: detail", with every API
//! call the extension made and every one refused, so that a failure says
//! what is missing. The user's consent to a permission is given by the
//! check, as a click on "Allow" in the browser's notice would.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use dpi::PhysicalSize;
use serde_json::Value;
use servo::{
    RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, UserContentManager,
    UserScript, WebView, WebViewBuilder, WebViewId,
};
use velocity_browser::extensions::package::Package;
use velocity_browser::extensions::runtime::calls::{NetAction, Request};
use velocity_browser::extensions::runtime::dnr::{RequestInfo, ResourceType};
use velocity_browser::extensions::runtime::host::Host;
use velocity_browser::extensions::runtime::messaging::{Endpoint, Place};
use velocity_browser::extensions::runtime::shared;
use velocity_browser::extensions::runtime::tabs::TabInfo;
use velocity_browser::extensions::store::Wanted;

use crate::{Asked, Delegate, ExtensionFiles, MARK, NetRules, Parts, Report, Waker, Web, evaluate};

const UBOL: &str = "ddkjiahejlhfcafbddmgiahcphecmpfh";
const SIGNAL_SKIP: &str = "olbhbkoaachepoahjnpfcfbjmmhdcpbn";

/// The check's own web: pages for the tabs, and a script for each address a
/// page asks for, which says on the page that it ran. Anything else: 404.
fn web(asked: Rc<RefCell<Vec<String>>>) -> Web {
    Rc::new(move |url: &url::Url| {
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        asked.borrow_mut().push(url.to_string());
        let host = url.host_str().unwrap_or_default();
        let answer = match (host, url.path()) {
            ("www.example.com", "/") => (200, "text/html", NEWS_PAGE.to_string()),
            ("www.example.com", "/app.js") => (200, "text/javascript", ran("app")),
            ("securepubads.g.doubleclick.net", _) => (200, "text/javascript", ran("ad")),
            ("www.google-analytics.com", _) => (200, "text/javascript", ran("tracker")),
            ("www.youtube.com", "/watch") => (200, "text/html", VIDEO_PAGE.to_string()),
            _ => (404, "text/plain", String::new()),
        };
        Some(answer)
    })
}

fn ran(name: &str) -> String {
    format!("(window.__ran = window.__ran || []).push({name:?});")
}

/// A news site's page: its own script, an ad server's and a tracker's.
const NEWS_PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>news</title>
<p>An article.</p>
<script src="https://securepubads.g.doubleclick.net/tag/js/gpt.js"></script>
<script src="https://www.google-analytics.com/analytics.js"></script>
<script src="/app.js"></script>"#;

/// A video page at YouTube's address (the check's own page, not YouTube's).
const VIDEO_PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>video - YouTube</title>
<div id="movie_player" class="html5-video-player"><video class="html5-main-video" src=""></video></div>
<div id="above-the-fold"><h1>A video</h1></div>"#;

/// A view of the check: the part of the extension it is to the host, its
/// view, its events, its address.
struct View {
    part: Endpoint,
    webview: WebView,
    events: Rc<Delegate>,
    url: String,
}

/// One API call of the extension's, and how it ended.
#[derive(Default)]
struct Calls {
    /// (part, method) -> (made, refused with these messages)
    seen: BTreeMap<(String, String), (usize, Vec<String>)>,
    /// (part, call id) -> method, until answered.
    open: BTreeMap<(String, u64), String>,
}

fn part_name(part: &Endpoint) -> String {
    match part.place {
        Place::Background => "background".into(),
        Place::Page(n) => format!("page {n}"),
        Place::ContentScript { tab, frame } => format!("content script (tab {tab}, frame {frame})"),
    }
}

impl Calls {
    fn made(&mut self, part: &Endpoint, message: &Value) {
        if message["type"] != "call" {
            return;
        }
        let method = message["method"].as_str().unwrap_or("?").to_string();
        let name = part_name(part);
        if let Some(id) = message["id"].as_u64() {
            self.open.insert((name.clone(), id), method.clone());
        }
        self.seen.entry((name, method)).or_default().0 += 1;
    }

    fn answered(&mut self, part: &Endpoint, message: &Value) {
        let Some(id) = message["id"].as_u64() else {
            return;
        };
        let name = part_name(part);
        let Some(method) = self.open.remove(&(name.clone(), id)) else {
            return;
        };
        if message["type"] == "error" {
            let error = message["message"].as_str().unwrap_or_default().to_string();
            self.seen.entry((name, method)).or_default().1.push(error);
        }
    }

    fn refused(&self, part: Option<&str>) -> Vec<String> {
        self.seen
            .iter()
            .filter(|((name, _), _)| part.is_none_or(|part| name.starts_with(part)))
            .filter(|(_, (_, errors))| !errors.is_empty())
            .map(|((name, method), (_, errors))| format!("{name} {method}: {}", errors[0]))
            .collect()
    }

    fn made_by(&self, part: &str) -> Vec<String> {
        self.seen
            .iter()
            .filter(|((name, _), _)| name.starts_with(part))
            .map(|((_, method), (count, _))| format!("{method} x{count}"))
            .collect()
    }

    fn print(&self) {
        for ((name, method), (count, errors)) in &self.seen {
            let refused = if errors.is_empty() {
                String::new()
            } else {
                format!(" - refused: {:?}", errors)
            };
            println!("  call: {name} {method} x{count}{refused}");
        }
    }
}

/// The browser on Servo, as small as the check needs: the host of the
/// runtime, the views of the extension's parts and of the tabs.
struct Browser {
    servo: Servo,
    rendering: Rc<dyn RenderingContext>,
    host: Rc<RefCell<Host>>,
    asked: Rc<RefCell<Asked>>,
    messages: Rc<RefCell<Vec<(WebViewId, String)>>>,
    views: Vec<View>,
    id: String,
    files: PathBuf,
    calls: Calls,
    /// What the extension asked the browser to do (requests), in order.
    requests: Vec<String>,
    /// The permissions it asked the user for, and was given.
    permissions_asked: Vec<String>,
    /// The scripts and styles the host put into each tab.
    injected: BTreeMap<u64, Vec<String>>,
    web_asked: Rc<RefCell<Vec<String>>>,
    tabs: Vec<TabInfo>,
    next_page: u64,
}

impl Browser {
    fn new(id: &str, files: &Path, data: &Path) -> Browser {
        let manifest = velocity_browser::extensions::manifest::Manifest::parse(
            &std::fs::read(files.join("manifest.json")).expect("its manifest"),
        )
        .expect("a manifest");
        let rendering: Rc<dyn RenderingContext> = Rc::new(
            SoftwareRenderingContext::new(PhysicalSize {
                width: 800,
                height: 600,
            })
            .expect("a software rendering context"),
        );
        rendering
            .make_current()
            .expect("the rendering context made current");
        let mut protocols = servo::protocol_handler::ProtocolRegistry::default();
        protocols
            .register(
                "chrome-extension",
                ExtensionFiles {
                    id: id.into(),
                    manifest: manifest.document().clone(),
                    files: files.to_path_buf(),
                },
            )
            .expect("chrome-extension is not a scheme Servo keeps");
        let servo = ServoBuilder::default()
            .protocol_registry(protocols)
            .event_loop_waker(Box::new(Waker(Arc::new(AtomicBool::new(false)))))
            .build();
        let asked: Rc<RefCell<Asked>> = Rc::default();
        let host = Rc::new(RefCell::new(Host::new(
            Box::new(Parts(asked.clone())),
            data.to_path_buf(),
        )));
        Browser {
            servo,
            rendering,
            host,
            asked,
            messages: Rc::default(),
            views: Vec::new(),
            id: id.into(),
            files: files.to_path_buf(),
            calls: Calls::default(),
            requests: Vec::new(),
            permissions_asked: Vec::new(),
            injected: BTreeMap::new(),
            web_asked: Rc::default(),
            tabs: Vec::new(),
            next_page: 1,
        }
    }

    /// The bridge and the extension's data, then `api.js`: what the
    /// browser puts into a part's page before its own scripts.
    fn part_script(&self) -> String {
        let data = self
            .host
            .borrow()
            .runtime()
            .extensions
            .get(&self.id)
            .map(|ext| shared::part_data(ext, "en"))
            .unwrap_or(Value::Null);
        let mark = serde_json::to_string(MARK).expect("a string");
        format!(
            r#"(() => {{
  const send = window.prompt.bind(window);
  let deliver = null;
  window.__velocityExtensionTransport = {{
    send(message) {{ send({mark} + JSON.stringify(message)); }},
    onMessage(fn) {{ deliver = fn; }},
  }};
  Object.defineProperty(window, "__velocityExtDeliver", {{ value: (message) => deliver && deliver(message) }});
}})();
{globals}
{api}"#,
            globals = shared::globals_script("window", &data),
            api = shared::API_SCRIPT,
        )
    }

    fn open(&mut self, part: Endpoint, url: &str, tab: Option<u64>) {
        let scripts = Rc::new(UserContentManager::new(&self.servo));
        scripts.add_script(Rc::new(UserScript::new(self.part_script(), None)));
        let rules: Option<(u64, NetRules)> = tab.map(|tab| {
            let host = self.host.clone();
            let rules: NetRules =
                Rc::new(move |info: &RequestInfo| host.borrow_mut().net_request(info));
            (tab, rules)
        });
        let events = Rc::new(Delegate {
            messages: self.messages.clone(),
            net_rules: rules,
            web: Some(web(self.web_asked.clone())),
            ..Delegate::default()
        });
        let webview = WebViewBuilder::new(&self.servo, self.rendering.clone())
            .delegate(events.clone())
            .user_content_manager(scripts)
            .url(url::Url::parse(url).expect("an address"))
            .build();
        if !matches!(part.place, Place::ContentScript { .. }) {
            self.host.borrow_mut().part_started(part.clone());
        }
        self.views.push(View {
            part,
            webview,
            events,
            url: url.to_string(),
        });
    }

    /// Opens a page of the extension's own (its popup, say).
    fn open_page(&mut self, path: &str) -> Endpoint {
        let part = Endpoint {
            extension: self.id.clone(),
            place: Place::Page(self.next_page),
        };
        self.next_page += 1;
        let url = format!(
            "chrome-extension://{}/{}",
            self.id,
            path.trim_start_matches('/')
        );
        self.open(part.clone(), &url, None);
        part
    }

    /// Opens tab `tab` on `url`; the host is told of it, and of its
    /// document once it has loaded.
    fn open_tab(&mut self, tab: u64, url: &str) {
        for other in &mut self.tabs {
            other.active = false;
        }
        self.tabs.push(TabInfo {
            id: tab,
            window_id: 1,
            url: url.into(),
            title: String::new(),
            active: true,
            ..TabInfo::default()
        });
        self.host.borrow_mut().set_tabs(self.tabs.clone());
        self.host.borrow_mut().window_focused(Some(1));
        let part = Endpoint {
            extension: self.id.clone(),
            place: Place::ContentScript { tab, frame: 0 },
        };
        self.open(part, url, Some(tab));
    }

    fn view_of(&self, part: &Endpoint) -> Option<&View> {
        self.views.iter().find(|view| view.part == *part)
    }

    /// Runs the browser for `time`, or until `done` says so.
    fn run(&mut self, time: Duration, done: impl Fn(&Browser) -> bool) {
        let started = Instant::now();
        while started.elapsed() < time && !done(self) {
            self.servo.spin_event_loop();
            self.step();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn step(&mut self) {
        let mut work = std::mem::take(&mut *self.asked.borrow_mut());
        for (extension, url) in work.start.drain(..) {
            let part = Endpoint {
                extension,
                place: Place::Background,
            };
            self.open(part, &url, None);
        }
        for extension in work.stop.drain(..) {
            self.views.retain(|view| {
                !(view.part.extension == extension && view.part.place == Place::Background)
            });
        }
        for (tab, frame, injections) in work.inject.drain(..) {
            for (extension, injection) in injections {
                let part = Endpoint {
                    extension,
                    place: Place::ContentScript { tab, frame },
                };
                let Some(view) = self.view_of(&part) else {
                    continue;
                };
                let mut code = String::new();
                for path in &injection.css {
                    let css = std::fs::read_to_string(self.files.join(path)).unwrap_or_default();
                    code.push_str(&format!(
                        "(() => {{ const s = document.createElement('style'); s.textContent = {}; (document.head || document.documentElement).appendChild(s); }})();\n",
                        serde_json::to_string(&css).unwrap_or_default()
                    ));
                }
                for path in &injection.js {
                    code.push_str(
                        &std::fs::read_to_string(self.files.join(path)).unwrap_or_default(),
                    );
                    code.push_str("\n;\n");
                }
                let names: Vec<String> =
                    injection.css.iter().chain(&injection.js).cloned().collect();
                view.webview.evaluate_javascript(code, |result| {
                    if let Err(error) = result {
                        println!("  a content script threw: {error:?}");
                    }
                });
                self.host.borrow_mut().part_started(part);
                self.injected.entry(tab).or_default().extend(names);
            }
        }
        for (to, message) in work.deliver.drain(..) {
            self.calls.answered(&to, &message);
            if let Some(view) = self.view_of(&to) {
                view.webview
                    .evaluate_javascript(format!("window.__velocityExtDeliver({message})"), |_| {});
            }
        }
        // A tab's document has loaded: the host puts in what goes there.
        let loaded: Vec<(u64, String)> = self
            .views
            .iter()
            .filter_map(|view| match view.part.place {
                Place::ContentScript { tab, frame: 0 } if view.events.complete.get() => {
                    view.events.complete.set(false);
                    Some((tab, view.url.clone()))
                }
                _ => None,
            })
            .collect();
        for (tab, url) in loaded {
            let out = self.host.borrow_mut().document_started(tab, 0, &url);
            self.for_browser(out);
        }
        let pending: Vec<_> = self.messages.borrow_mut().drain(..).collect();
        for (from, text) in pending {
            let Some(view) = self.views.iter().find(|view| view.webview.id() == from) else {
                continue;
            };
            let Ok(message) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let (part, url) = (view.part.clone(), view.url.clone());
            self.calls.made(&part, &message);
            let out = self.host.borrow_mut().message(&part, &url, &message);
            self.for_browser(out);
        }
    }

    /// What only the browser does: the user says yes to what is asked;
    /// the rest is not this check's, and is answered so.
    fn for_browser(&mut self, out: velocity_browser::extensions::runtime::host::ForBrowser) {
        for pending in out.requests {
            self.requests.push(format!("{:?}", pending.request));
            if let Request::AskPermissions(wanted) = &pending.request {
                self.permissions_asked
                    .extend(wanted.apis.iter().chain(&wanted.origins).cloned());
                let more = self.host.borrow_mut().permission_decision(&pending, true);
                self.for_browser(more);
            } else {
                self.host
                    .borrow_mut()
                    .done(&pending, Err("Not done in this check.".into()));
            }
        }
    }

    fn evaluate(&self, part: &Endpoint, script: &str) -> String {
        match self.view_of(part) {
            Some(view) => evaluate(&self.servo, &view.webview, script),
            None => "no such view".into(),
        }
    }
}

/// The package as the browser installs it, written to `dir`.
fn unpack(crx: &Path, id: &str, dir: &Path, report: &mut Report) -> Option<String> {
    let bytes = std::fs::read(crx).expect("the package");
    let package = match Package::from_bytes(&bytes, &["en"]) {
        Ok(package) => package,
        Err(error) => {
            report.check(
                "the_package_is_read_as_the_browser_installs_it",
                false,
                format!("{error:?}"),
            );
            return None;
        }
    };
    report.check(
        "the_package_is_read_as_the_browser_installs_it",
        package.id == id && package.verified,
        format!(
            "{} {} (id {}, signature checked: {}, {} files)",
            package.name,
            package.manifest.version,
            package.id,
            package.verified,
            package.file_count()
        ),
    );
    package.write_to(dir).expect("the package's files written");
    Some(format!("{} {}", package.name, package.manifest.version))
}

fn start(id: &str, crx: &Path, report: &mut Report) -> Option<(Browser, PathBuf)> {
    let root = std::env::temp_dir().join(format!("velocity-extreal-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let files = root.join("files");
    unpack(crx, id, &files, report)?;
    let mut browser = Browser::new(id, &files, &root.join("data"));
    let not_loaded = browser.host.borrow_mut().sync(
        &[Wanted {
            id: id.into(),
            directory: "1".into(),
            path: files.clone(),
            enabled: true,
            options_page: None,
            popup_page: None,
        }],
        &|_| false,
    );
    report.check(
        "the_host_runs_the_extension",
        not_loaded.is_empty() && browser.host.borrow().running().any(|running| running == id),
        format!("not loaded: {not_loaded:?}"),
    );
    if !not_loaded.is_empty() {
        return None;
    }
    let background = Endpoint {
        extension: id.into(),
        place: Place::Background,
    };
    // Its background, given time to set itself up.
    browser.run(Duration::from_secs(20), |_| false);
    let inside = browser.evaluate(
        &background,
        "[document.readyState, typeof chrome, document.scripts.length].join(' | ')",
    );
    let refused = browser.calls.refused(Some("background"));
    report.check(
        "its_background_runs_and_nothing_it_asks_is_refused",
        browser.view_of(&background).is_some()
            && !browser.calls.made_by("background").is_empty()
            && refused.is_empty(),
        format!(
            "the page: {inside}; calls: {:?}; refused: {refused:?}",
            browser.calls.made_by("background")
        ),
    );
    Some((browser, root))
}

fn finish(browser: Browser, root: PathBuf) {
    println!(
        "  what the extension asked of the browser: {:?}",
        browser.requests
    );
    println!(
        "  what its pages asked of the web: {:?}",
        browser.web_asked.borrow()
    );
    browser.calls.print();
    let Browser { servo, views, .. } = browser;
    drop(views);
    drop(servo);
    let _ = std::fs::remove_dir_all(&root);
}

/// uBlock Origin Lite: its rules block an ad server's and a tracker's
/// scripts in a page on Servo, and let the site's own run.
fn ubol(crx: &Path, report: &mut Report) {
    let Some((mut browser, root)) = start(UBOL, crx, report) else {
        return;
    };
    let rulesets = browser
        .host
        .borrow()
        .runtime()
        .extensions
        .get(UBOL)
        .map(|ext| format!("{:?}", ext.net_rules))
        .unwrap_or_default();
    println!(
        "  its rules: {}",
        rulesets.chars().take(400).collect::<String>()
    );
    let probe = url::Url::parse("https://securepubads.g.doubleclick.net/tag/js/gpt.js")
        .expect("an address");
    browser.open_tab(1, "https://www.example.com/");
    let decided = browser.host.borrow_mut().net_request(&RequestInfo {
        url: &probe,
        method: "GET",
        resource_type: ResourceType::Script,
        initiator: Some("www.example.com"),
        third_party: true,
        tab: Some(1),
    });
    // Blocked, or sent to a harmless stand-in of the extension's own (what
    // uBOL does with the ad server's library, so that pages using it do not
    // break).
    let surrogate = format!("chrome-extension://{UBOL}/web_accessible_resources/");
    report.check(
        "its_rules_stop_an_ad_server",
        match &decided {
            Some(NetAction::Block) => true,
            Some(NetAction::Redirect(to)) => to.starts_with(&surrogate),
            None => false,
        },
        format!("{probe} from www.example.com: {decided:?}"),
    );
    let tab = Endpoint {
        extension: UBOL.into(),
        place: Place::ContentScript { tab: 1, frame: 0 },
    };
    browser.run(Duration::from_secs(30), |browser| {
        browser
            .view_of(&tab)
            .is_some_and(|view| view.events.title.borrow().as_deref() == Some("news"))
    });
    browser.run(Duration::from_secs(5), |_| false);
    let ran = browser.evaluate(&tab, "JSON.stringify((window.__ran || []).slice().sort())");
    report.check(
        "a_page_on_servo_runs_its_own_script_and_not_the_ads",
        ran == r#"["app"]"#,
        format!("scripts that ran on https://www.example.com/: {ran} (the ad server's and the tracker's must not)"),
    );
    let stand_in = browser.evaluate(&tab, "typeof window.googletag");
    println!("  the stand-in for the ad server's library on the page: googletag is {stand_in}");
    println!("  put into the tab: {:?}", browser.injected.get(&1));
    let refused = browser.calls.refused(None);
    report.check(
        "nothing_it_asks_is_refused",
        refused.is_empty(),
        format!("refused: {refused:?}"),
    );
    finish(browser, root);
}

/// The popup's switch for a site: the element that names it, clicked as a
/// user would (its input, button or switch if it has one).
const CLICK_YOUTUBE: &str = r#"(() => {
  const named = [...document.querySelectorAll('*')]
    .filter((el) => /youtube/i.test(el.textContent || '') && (el.textContent || '').length < 120)
    .sort((a, b) => a.textContent.length - b.textContent.length);
  for (const el of named) {
    let box = el;
    for (let i = 0; i < 4 && box; i++, box = box.parentElement) {
      const target = box.querySelector('input, button, [role=switch], [role=checkbox]');
      if (target) {
        target.click();
        return 'clicked ' + target.outerHTML.slice(0, 160) + ' near ' + JSON.stringify(el.textContent.trim().slice(0, 60));
      }
    }
  }
  return 'nothing names YouTube: ' + (document.body ? document.body.innerHTML.slice(0, 600) : '');
})()"#;

/// Signal Skip: its popup turns it on for YouTube (the permission asked,
/// the user says yes), its background registers its content script, and
/// that script runs on a video page with its settings.
fn signal_skip(crx: &Path, report: &mut Report) {
    let Some((mut browser, root)) = start(SIGNAL_SKIP, crx, report) else {
        return;
    };
    let popup_path = browser
        .host
        .borrow()
        .runtime()
        .extensions
        .get(SIGNAL_SKIP)
        .and_then(|ext| {
            let document = ext.manifest.document();
            document
                .get("action")
                .and_then(|action| action.get("default_popup"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    let Some(popup_path) = popup_path else {
        report.check("its_popup_opens", false, "no default_popup in its manifest");
        finish(browser, root);
        return;
    };
    // The active tab is a video page, as when the user opens the popup there.
    browser.open_tab(1, "https://www.youtube.com/watch?v=aqz-KE-bpKQ");
    let popup = browser.open_page(&popup_path);
    browser.run(Duration::from_secs(10), |_| false);
    let shown = browser.evaluate(
        &popup,
        "(document.body ? document.body.innerText : '').replace(/\\s+/g, ' ').slice(0, 300)",
    );
    report.check(
        "its_popup_opens",
        shown.to_lowercase().contains("youtube") && browser.calls.refused(Some("page")).is_empty(),
        format!(
            "it shows: {shown}; refused: {:?}",
            browser.calls.refused(Some("page"))
        ),
    );
    let clicked = browser.evaluate(&popup, CLICK_YOUTUBE);
    println!("  the popup's YouTube switch: {clicked}");
    browser.run(Duration::from_secs(10), |browser| {
        browser
            .host
            .borrow()
            .runtime()
            .extensions
            .get(SIGNAL_SKIP)
            .is_some_and(|ext| {
                ext.scripts
                    .get(&Value::Null)
                    .to_string()
                    .contains("youtube")
            })
    });
    let registered = browser
        .host
        .borrow()
        .runtime()
        .extensions
        .get(SIGNAL_SKIP)
        .map(|ext| ext.scripts.get(&Value::Null).to_string())
        .unwrap_or_default();
    report.check(
        "turned_on_for_youtube_it_asks_and_registers_its_script",
        browser
            .permissions_asked
            .iter()
            .any(|asked| asked.contains("youtube.com"))
            && registered.contains("youtube"),
        format!(
            "asked the user for: {:?}; registered: {registered}",
            browser.permissions_asked
        ),
    );
    // A new video page: the registered script goes in.
    browser
        .views
        .retain(|view| view.part.place != (Place::ContentScript { tab: 1, frame: 0 }));
    browser.tabs.clear();
    browser.open_tab(2, "https://www.youtube.com/watch?v=aqz-KE-bpKQ");
    browser.run(Duration::from_secs(20), |_| false);
    let injected = browser.injected.get(&2).cloned().unwrap_or_default();
    let content = browser.calls.made_by("content script (tab 2");
    let refused = browser.calls.refused(Some("content script (tab 2"));
    report.check(
        "its_content_script_runs_on_a_video_page_with_its_settings",
        !injected.is_empty()
            && content
                .iter()
                .any(|call| call.starts_with("storage.local.get"))
            && refused.is_empty(),
        format!("put in: {injected:?}; its calls: {content:?}; refused: {refused:?}"),
    );
    let refused = browser.calls.refused(None);
    report.check(
        "nothing_it_asks_is_refused",
        refused.is_empty(),
        format!("refused: {refused:?}"),
    );
    finish(browser, root);
}

pub fn run(kind: &str, crx: &Path) -> Report {
    let mut report = Report::default();
    match kind {
        "ubol" => ubol(crx, &mut report),
        "signal-skip" => signal_skip(crx, &mut report),
        other => report.check(
            "a_known_extension",
            false,
            format!("{other}: ubol or signal-skip"),
        ),
    }
    report
}
