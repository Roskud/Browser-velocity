//! Printing on Servo, which has no printing of its own: the page is taken
//! as the user sees it - scrolled from top to bottom, a picture of each
//! screen - and the browser's own code prints that (`velocity_browser::
//! print`): to the printer chosen in the system's dialog on Windows, into a
//! PDF file elsewhere and for the self-test. What it leaves out is said in
//! that module and told to the user.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use servo::{WebView, WebViewId};
use velocity_browser::print::{
    METRICS_SCRIPT, Metrics, Picture, Scrolled, restore_script, scroll_script,
};
use velocity_browser::webview::events::ViewEvent;

use crate::bridge;

/// Where the pages go.
pub enum Output {
    /// A printer the user chose.
    #[cfg(windows)]
    Printer(velocity_browser::print::system::Printer),
    /// A PDF file.
    Pdf(PathBuf),
}

/// How it ended: pages, and whether only the top of the page was taken.
pub type Ended = Box<dyn FnOnce(Result<usize, String>, bool) + Send>;

/// Runs a step later, on the browser's thread, outside Servo's callbacks:
/// Servo does not take a script or a picture asked for from inside the
/// callback of another (`EngineState::deferrer`).
pub type Defer = Rc<dyn Fn(Box<dyn FnOnce()>)>;

/// The most screens taken of one page, whatever it answers of its size.
const MAX_SCREENS: usize = 400;

struct Capture {
    webview: WebView,
    metrics: Metrics,
    /// Device pixels per CSS pixel, from the first screen.
    scale: f64,
    picture: Option<Picture>,
    /// How far down the picture is filled, in CSS pixels.
    filled: f64,
    screens: usize,
    output: Option<Output>,
    title: String,
    ended: Option<Ended>,
    defer: Defer,
}

/// Takes the page of `webview` and prints it to `output`; `ended` is called
/// once, on another thread when the pages were made.
pub fn start(webview: WebView, output: Output, ended: Ended, defer: Defer) {
    let title = webview
        .page_title()
        .filter(|title| !title.trim().is_empty())
        .or_else(|| webview.url().map(|url| url.to_string()))
        .unwrap_or_default();
    let capture = Rc::new(RefCell::new(Capture {
        webview: webview.clone(),
        metrics: Metrics::default(),
        scale: 1.0,
        picture: None,
        filled: 0.0,
        screens: 0,
        output: Some(output),
        title,
        ended: Some(ended),
        defer: defer.clone(),
    }));
    defer(Box::new(move || {
        webview.evaluate_javascript(METRICS_SCRIPT, move |result| {
            let answer = result
                .map(|value| bridge::to_json(&value).to_string())
                .unwrap_or_default();
            let defer = capture.borrow().defer.clone();
            defer(Box::new(move || match Metrics::parse(&answer) {
                Some(metrics) => {
                    capture.borrow_mut().metrics = metrics;
                    next_screen(capture);
                }
                None => fail(&capture, "the page did not tell its size".into()),
            }));
        });
    }));
}

fn fail(capture: &Rc<RefCell<Capture>>, error: String) {
    let mut capture = capture.borrow_mut();
    let metrics = capture.metrics;
    capture
        .webview
        .evaluate_javascript(restore_script(metrics.x, metrics.y), |_| {});
    if let Some(ended) = capture.ended.take() {
        ended(Err(error), false);
    }
}

/// Scrolls to where the picture is filled to and takes that screen.
fn next_screen(capture: Rc<RefCell<Capture>>) {
    let (webview, script) = {
        let capture = capture.borrow();
        let hide_fixed = capture.screens > 0;
        (
            capture.webview.clone(),
            scroll_script(capture.filled.floor(), hide_fixed),
        )
    };
    webview.clone().evaluate_javascript(script, move |result| {
        let scrolled = result
            .ok()
            .and_then(|value| Scrolled::parse(&bridge::to_json(&value).to_string()));
        let defer = capture.borrow().defer.clone();
        defer(Box::new(move || {
            let Some(scrolled) = scrolled else {
                return fail(&capture, "the page could not be scrolled".into());
            };
            webview.take_screenshot(None, move |screen| {
                let defer = capture.borrow().defer.clone();
                defer(Box::new(move || match screen {
                    Ok(screen) => {
                        if put_screen(&capture, scrolled, screen) {
                            next_screen(capture);
                        } else {
                            finish(&capture);
                        }
                    }
                    Err(err) => fail(&capture, format!("no picture of the page: {err:?}")),
                }));
            });
        }));
    });
}

/// Puts what a screen shows below what the picture has; whether there is
/// more of the page to take.
fn put_screen(
    capture: &Rc<RefCell<Capture>>,
    Scrolled {
        y: scrolled,
        height: viewport,
    }: Scrolled,
    screen: servo::RgbaImage,
) -> bool {
    let mut capture = capture.borrow_mut();
    let metrics = capture.metrics;
    let (width, height) = screen.dimensions();
    if capture.picture.is_none() {
        capture.scale = f64::from(width) / metrics.width;
        let rows = (metrics.taken() * capture.scale).round() as u32;
        capture.picture = Some(Picture::new(width, rows.max(1)));
    }
    let scale = capture.scale;
    // What the picture shows of the page: the viewport, or less where the
    // view is smaller than the page's viewport says.
    let shown = viewport.min(f64::from(height) / scale);
    tracing::debug!(
        width,
        height,
        scale,
        viewport,
        scrolled,
        "a screen of the page to print"
    );
    let start = capture.filled.max(scrolled);
    let end = (scrolled + shown).min(metrics.taken());
    capture.screens += 1;
    if end <= capture.filled {
        // The page did not scroll on: it ends here (or scrolls inside).
        return false;
    }
    let from = ((start - scrolled) * scale).round() as u32;
    let to = (((end - scrolled) * scale).round() as u32).min(height);
    let at = (start * scale).round() as u32;
    let picture = capture.picture.as_mut().expect("made above");
    if picture.width == width {
        picture.put_rows(screen.as_raw(), from, to, at);
    }
    capture.filled = end;
    end < metrics.taken() && capture.screens < MAX_SCREENS
}

/// Gives the page back as it was and makes the pages, off this thread.
fn finish(capture: &Rc<RefCell<Capture>>) {
    let mut capture = capture.borrow_mut();
    let metrics = capture.metrics;
    capture
        .webview
        .evaluate_javascript(restore_script(metrics.x, metrics.y), |_| {});
    let (Some(mut picture), Some(output), Some(ended)) = (
        capture.picture.take(),
        capture.output.take(),
        capture.ended.take(),
    ) else {
        return;
    };
    // What the page did not reach (it stopped scrolling) is not printed.
    let rows = ((capture.filled * capture.scale).round() as u32).clamp(1, picture.height);
    picture.height = rows;
    picture
        .rgba
        .truncate(picture.width as usize * rows as usize * 4);
    let cut_short = metrics.cut_short() || capture.screens >= MAX_SCREENS;
    let title = capture.title.clone();
    std::thread::spawn(move || {
        let pages = match output {
            #[cfg(windows)]
            Output::Printer(printer) => {
                velocity_browser::print::system::print(&printer, &title, &picture)
            }
            Output::Pdf(path) => {
                let (file, pages) = velocity_browser::print::pdf::write(&picture, &title);
                std::fs::write(&path, file)
                    .map(|()| pages)
                    .map_err(|err| format!("{}: {err}", path.display()))
            }
        };
        ended(pages, cut_short);
    });
}

/// What printing tells a view, from the thread that made the pages: handed
/// to the view on the browser's thread (`EngineState::later_events`).
pub fn tell(
    events: std::sync::mpsc::Sender<(WebViewId, ViewEvent)>,
    wake: impl Fn() + Send + 'static,
    webview: WebViewId,
    file: Option<PathBuf>,
) -> Ended {
    Box::new(move |pages, cut_short| {
        let _ = events.send((
            webview,
            ViewEvent::Printed {
                pages,
                file,
                cut_short,
            },
        ));
        wake();
    })
}

/// A name for the PDF of a page titled `title`, in `dir`, not taken yet.
pub fn pdf_path(dir: &std::path::Path, title: &str) -> PathBuf {
    let name: String = title
        .chars()
        .map(|ch| {
            if ch.is_control() || r#"<>:"/\|?*"#.contains(ch) {
                '_'
            } else {
                ch
            }
        })
        .take(80)
        .collect();
    let name = name.trim().trim_matches('.');
    let name = if name.is_empty() { "page" } else { name };
    let mut path = dir.join(format!("{name}.pdf"));
    let mut number = 1;
    while path.exists() {
        number += 1;
        path = dir.join(format!("{name} ({number}).pdf"));
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pdf_is_named_after_its_page_and_takes_no_ones_place() {
        let dir = std::env::temp_dir().join(format!("velocity-print-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(pdf_path(&dir, "A/B: c?"), dir.join("A_B_ c_.pdf"));
        assert_eq!(pdf_path(&dir, "  ..  "), dir.join("page.pdf"));
        std::fs::write(dir.join("page.pdf"), b"").unwrap();
        assert_eq!(pdf_path(&dir, ""), dir.join("page (2).pdf"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
