//! PDF documents in a tab, on Servo (docs/SERVO-PARITY.md).
//!
//! WebView2 shows a PDF itself; Servo has no viewer, and a PDF a tab goes to
//! would be saved as a download. Here it is shown instead: the network
//! layer hands its body to the browser as for a download
//! (`net::velocity_downloads`), the browser keeps it in memory and opens
//! `https://velocity-pdf.localhost/<token>/` in the tab, a page of pictures
//! of its pages, drawn in Rust ([`hayro`]) as they are asked for. Over each
//! picture lies the page's text, unseen (`pdf_text.rs`): find counts it,
//! and it can be selected and copied. "Save" above it hands the document
//! to the browser's downloads, as one from the network would be.
//!
//! The viewer is not one of the browser's pages: it runs no script and has
//! no bridge, and its token is random, so no other page can name a
//! document it was not given. Documents are kept for the program's run
//! only, the last [`KEPT`] of them; a private tab's are kept the same way
//! and never written anywhere.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use http::{HeaderMap, HeaderValue, StatusCode};
use net::velocity_downloads::{DownloadSink, DownloadStart};
use servo::{WebResourceLoad, WebResourceResponse, WebViewId};

/// The viewer's host: answered here, never by the network.
pub const HOST: &str = "velocity-pdf.localhost";
/// The largest PDF shown; a larger one stops loading (and is not saved).
const MAX_BYTES: usize = 256 << 20;
/// How many documents are kept for their tabs.
const KEPT: usize = 8;
/// Pixels drawn per point of the page: sharp on a screen at 150%.
const DRAW_SCALE: f32 = 2.0;
/// The most pixels of one page's picture (side), whatever its size.
const MAX_SIDE: f32 = 8000.0;

struct Doc {
    token: String,
    bytes: Arc<Vec<u8>>,
    /// The address it came from, shown above it.
    source: String,
    /// Each page's size in CSS pixels; empty if it could not be read.
    pages: Vec<(f32, f32)>,
    /// Each page's text (`pdf_text.rs`); fewer than `pages` when reading
    /// it was cut short ([`TEXT_TIME`], [`TEXT_CHARS`]).
    text: Vec<Vec<crate::pdf_text::Line>>,
}

/// How long the text of a document is read for before its viewer opens:
/// the pages after that are shown without it.
const TEXT_TIME: std::time::Duration = std::time::Duration::from_secs(5);
/// The most characters of a document's text laid over its pages.
const TEXT_CHARS: usize = 2_000_000;

static DOCS: Mutex<VecDeque<Arc<Doc>>> = Mutex::new(VecDeque::new());
/// Viewers to open: the tab, and the address.
static OPENED: Mutex<Vec<(WebViewId, String)>> = Mutex::new(Vec::new());

type Saver = Box<dyn Fn(DownloadStart) -> Option<Box<dyn DownloadSink>> + Send + Sync>;
/// The browser's downloads, for "Save" (set by `downloads.rs`).
static SAVER: std::sync::OnceLock<Saver> = std::sync::OnceLock::new();

/// Where "Save" hands a document over: the browser's downloads.
pub fn set_saver(saver: Saver) {
    let _ = SAVER.set(saver);
}

/// The viewer's "Save": the document goes to the browser's downloads as
/// if its address had been a download (`<a download>`), under its own
/// name, and the viewer stays as it is.
fn save(doc: &Arc<Doc>, webview: WebViewId) -> bool {
    let Some(saver) = SAVER.get() else {
        return false;
    };
    let Ok(url) = servo_url::ServoUrl::parse(&doc.source) else {
        return false;
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/pdf"),
    );
    if let Ok(length) = HeaderValue::from_str(&doc.bytes.len().to_string()) {
        headers.insert(http::header::CONTENT_LENGTH, length);
    }
    let Some(mut sink) = saver(DownloadStart {
        url,
        status: 200,
        headers,
        webview: Some(webview),
        suggested_name: Some(file_name(doc)),
    }) else {
        return false;
    };
    let bytes = doc.bytes.clone();
    std::thread::spawn(move || {
        let mut result = Ok(());
        for chunk in bytes.chunks(256 << 10) {
            while sink.paused() {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            if !sink.chunk(chunk) {
                result = Err("cancelled".to_string());
                break;
            }
        }
        sink.finished(result);
    });
    true
}

/// The document's file name: the last part of its address, a PDF's.
fn file_name(doc: &Doc) -> String {
    let name = doc
        .source
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('/')
        .find(|part| !part.is_empty())
        .map(percent_decode)
        .unwrap_or_default();
    let name: String = name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\'))
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "document.pdf".to_string()
    } else if name.to_ascii_lowercase().ends_with(".pdf") {
        name.to_string()
    } else {
        format!("{name}.pdf")
    }
}

/// Is this response a PDF to be shown in its tab: of type PDF, and neither
/// an attachment nor a link's download?
pub fn is_shown(start: &DownloadStart) -> bool {
    if start.suggested_name.is_some() || !(200..300).contains(&start.status) {
        return false;
    }
    let header = |name: http::header::HeaderName| {
        start
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.trim().to_ascii_lowercase())
    };
    shown_type(
        header(http::header::CONTENT_TYPE).as_deref(),
        header(http::header::CONTENT_DISPOSITION).as_deref(),
    )
}

fn shown_type(content_type: Option<&str>, disposition: Option<&str>) -> bool {
    let attachment = disposition.is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|kind| kind.trim() == "attachment")
    });
    let pdf = content_type
        .is_some_and(|value| value.split(';').next().map(str::trim) == Some("application/pdf"));
    pdf && !attachment
}

/// Takes the body of the PDF `start` is of, for `webview`; `wake` wakes
/// the event loop once its viewer is to be opened ([`take_opened`]).
pub fn sink(
    webview: WebViewId,
    start: &DownloadStart,
    wake: Box<dyn Fn() + Send>,
) -> Box<dyn DownloadSink> {
    Box::new(Sink {
        webview,
        source: start.url.as_str().to_string(),
        bytes: Vec::new(),
        wake,
    })
}

struct Sink {
    webview: WebViewId,
    source: String,
    bytes: Vec<u8>,
    wake: Box<dyn Fn() + Send>,
}

impl DownloadSink for Sink {
    fn chunk(&mut self, bytes: &[u8]) -> bool {
        if self.bytes.len() + bytes.len() > MAX_BYTES {
            tracing::warn!("a PDF larger than the viewer takes was not shown");
            return false;
        }
        self.bytes.extend_from_slice(bytes);
        true
    }

    fn finished(self: Box<Self>, result: Result<(), String>) {
        if let Err(error) = result {
            tracing::debug!(%error, "a PDF did not arrive whole");
            return;
        }
        let Sink {
            webview,
            source,
            bytes,
            wake,
        } = *self;
        let address = keep(source, bytes);
        if let Ok(mut opened) = OPENED.lock() {
            opened.push((webview, address));
        }
        wake();
    }
}

/// Keeps a document; the address of its viewer.
fn keep(source: String, bytes: Vec<u8>) -> String {
    let bytes = Arc::new(bytes);
    let (pages, text) = read(&bytes);
    let doc = Arc::new(Doc {
        token: token(),
        bytes,
        source,
        pages,
        text,
    });
    let address = format!("https://{HOST}/{}/", doc.token);
    if let Ok(mut docs) = DOCS.lock() {
        docs.push_back(doc);
        while docs.len() > KEPT {
            docs.pop_front();
        }
    }
    address
}

/// The viewers to open now, for their tabs.
pub fn take_opened() -> Vec<(WebViewId, String)> {
    OPENED
        .lock()
        .map(|mut opened| std::mem::take(&mut *opened))
        .unwrap_or_default()
}

fn token() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system gives random bytes");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn find(token: &str) -> Option<Arc<Doc>> {
    DOCS.lock()
        .ok()?
        .iter()
        .find(|doc| doc.token == token)
        .cloned()
}

/// Each page's size in CSS pixels, and the text of as many pages as is
/// read in [`TEXT_TIME`] (and up to [`TEXT_CHARS`]).
fn read(bytes: &Arc<Vec<u8>>) -> (Vec<(f32, f32)>, Vec<Vec<crate::pdf_text::Line>>) {
    let pdf = match hayro::hayro_syntax::Pdf::new(bytes.clone()) {
        Ok(pdf) => pdf,
        Err(error) => {
            tracing::warn!(?error, "a PDF could not be read");
            return (Vec::new(), Vec::new());
        }
    };
    let pages = pdf.pages();
    let sizes = pages
        .iter()
        .map(|page| {
            let (width, height) = page.render_dimensions();
            // Points (1/72 inch) to CSS pixels (1/96 inch).
            (width * 96.0 / 72.0, height * 96.0 / 72.0)
        })
        .collect();
    let started = std::time::Instant::now();
    let mut chars = 0;
    let mut text = Vec::new();
    for page in pages.iter() {
        if started.elapsed() > TEXT_TIME || chars > TEXT_CHARS {
            tracing::info!(
                read = text.len(),
                pages = pages.len(),
                "a long PDF's text is laid over its first pages only"
            );
            break;
        }
        let lines = crate::pdf_text::lines(page);
        chars += lines.iter().map(|line| line.text.len()).sum::<usize>();
        text.push(lines);
    }
    (sizes, text)
}

/// Page `number` (from 1) of `bytes`, drawn as PNG.
fn draw(bytes: &Arc<Vec<u8>>, number: usize) -> Option<Vec<u8>> {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings};

    let pdf = hayro::hayro_syntax::Pdf::new(bytes.clone()).ok()?;
    let pages = pdf.pages();
    let page = pages.get(number.checked_sub(1)?)?;
    let (width, height) = page.render_dimensions();
    let scale = DRAW_SCALE.min(MAX_SIDE / width.max(height).max(1.0));
    let pixmap = hayro::render(
        page,
        &RenderCache::new(),
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );
    pixmap.into_png().ok()
}

/// Answers `load` if it is for the viewer; otherwise gives it back.
pub fn serve(load: WebResourceLoad, webview: WebViewId) -> Option<WebResourceLoad> {
    let url = load.request().url.clone().into_url();
    if url.scheme() != "https" || url.port().is_some() || url.host_str() != Some(HOST) {
        return Some(load);
    }
    let (doc, rest) = {
        let mut parts = url.path().trim_start_matches('/').splitn(2, '/');
        let doc = parts.next().and_then(find);
        (doc, parts.next().unwrap_or("").to_string())
    };
    let Some(doc) = doc else {
        answer(load, url, StatusCode::NOT_FOUND, "text/plain", b"".to_vec());
        return None;
    };
    if rest == "save" {
        // A navigation answered with nothing: the viewer stays shown.
        let status = if save(&doc, webview) {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        };
        answer(load, url, status, "text/plain", Vec::new());
        return None;
    }
    if rest.is_empty() {
        let page = viewer(&doc);
        answer(
            load,
            url,
            StatusCode::OK,
            "text/html; charset=utf-8",
            page.into_bytes(),
        );
        return None;
    }
    let number = rest
        .strip_suffix(".png")
        .and_then(|number| number.parse::<usize>().ok())
        .filter(|number| (1..=doc.pages.len()).contains(number));
    let Some(number) = number else {
        answer(load, url, StatusCode::NOT_FOUND, "text/plain", b"".to_vec());
        return None;
    };
    // Drawing takes a while: not on the window's thread. The answer is
    // given there once drawn ([`answer_drawn`]).
    let key = WAITING.with(|waiting| {
        let mut waiting = waiting.borrow_mut();
        let key = waiting.0;
        waiting.0 += 1;
        waiting.1.insert(key, (load, url));
        key
    });
    std::thread::spawn(move || {
        let png = draw(&doc.bytes, number);
        if let Ok(mut drawn) = DRAWN.lock() {
            drawn.push((key, png));
        }
        if let Some(wake) = WAKE.lock().ok().and_then(|wake| wake.clone()) {
            wake();
        }
    });
    None
}

/// Wakes the window's event loop (set by the engine's backend).
pub fn set_wake(wake: Arc<dyn Fn() + Send + Sync>) {
    if let Ok(mut slot) = WAKE.lock() {
        *slot = Some(wake);
    }
}

/// Gives the pages drawn since to the requests that wait for them.
pub fn answer_drawn() {
    let drawn = DRAWN
        .lock()
        .map(|mut drawn| std::mem::take(&mut *drawn))
        .unwrap_or_default();
    for (key, png) in drawn {
        let Some((load, url)) = WAITING.with(|waiting| waiting.borrow_mut().1.remove(&key)) else {
            continue;
        };
        match png {
            Some(png) => answer(load, url, StatusCode::OK, "image/png", png),
            None => answer(
                load,
                url,
                StatusCode::INTERNAL_SERVER_ERROR,
                "text/plain",
                Vec::new(),
            ),
        }
    }
}

type Waiting = (u64, HashMap<u64, (WebResourceLoad, url::Url)>);

thread_local! {
    /// The requests for pages being drawn, on the window's thread.
    static WAITING: RefCell<Waiting> = RefCell::new((0, HashMap::new()));
}
/// Pages drawn, for [`answer_drawn`].
static DRAWN: Mutex<Vec<(u64, Option<Vec<u8>>)>> = Mutex::new(Vec::new());
static WAKE: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

fn answer(load: WebResourceLoad, url: url::Url, status: StatusCode, kind: &str, body: Vec<u8>) {
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_str(kind).unwrap_or(HeaderValue::from_static("text/plain")),
    );
    // The viewer runs nothing and loads only its own pictures.
    headers.insert(
        http::header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; frame-ancestors 'none'",
        ),
    );
    headers.insert(
        http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    headers.insert(
        http::header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    let mut answer = load.intercept(
        WebResourceResponse::new(url)
            .status_code(status)
            .headers(headers),
    );
    answer.send_body_data(body);
    answer.finish();
}

fn escape(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            '\'' => "&#39;".to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// The viewer: the document's address, then its pages one under another.
fn viewer(doc: &Doc) -> String {
    let name = doc
        .source
        .rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or(&doc.source);
    let name = escape(&percent_decode(name));
    let mut pages = String::new();
    for (index, (width, height)) in doc.pages.iter().enumerate() {
        // The page at its size: its text lies where the picture shows it.
        pages.push_str(&format!(
            "<div class=\"p\" style=\"width:{width:.0}px;height:{height:.0}px\">\
             <img src=\"{}.png\" alt=\"\" loading=\"lazy\" width=\"{width:.0}\" height=\"{height:.0}\">",
            index + 1,
        ));
        for line in doc.text.get(index).into_iter().flatten() {
            pages.push_str(&text_line(line));
        }
        pages.push_str("</div>");
    }
    if doc.pages.is_empty() {
        pages.push_str("<p class=\"none\">This PDF could not be read.</p>");
    }
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{name}</title>\
         <style>html{{background:#525659;color:#eee;font:14px system-ui,sans-serif}}\
         body{{margin:0}}header{{position:sticky;top:0;z-index:1;background:#323639;padding:8px 16px;\
         display:flex;gap:16px;align-items:center}}\
         header span{{flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}}\
         header a{{color:#eee;text-decoration:none;padding:2px 10px;border-radius:4px;\
         background:#ffffff1a}}header a:hover{{background:#ffffff33}}\
         main{{display:flex;flex-direction:column;align-items:center;gap:12px;padding:16px}}\
         .p{{position:relative;flex:none;background:#fff;box-shadow:0 2px 8px #0008}}\
         img{{display:block;user-select:none}}\
         .p span{{position:absolute;white-space:pre;color:transparent;line-height:1;\
         font-family:monospace;cursor:text}}\
         .p span::selection{{background:#3b82f666;color:transparent}}\
         .none{{padding:32px}}</style></head>\
         <body><header><span>{source} &middot; {count}</span>\
         <a href=\"save\" id=\"save\">&#x2913; PDF</a></header><main>{pages}</main></body></html>",
        source = escape(&doc.source),
        count = doc.pages.len(),
    )
}

/// A line of a page's text, unseen over the picture where it is drawn. A
/// monospace font's character is 0.6 em wide; the spacing between them
/// makes up the rest of the line's width, so that a selection covers it.
fn text_line(line: &crate::pdf_text::Line) -> String {
    let chars = line.text.chars().count().max(1) as f32;
    let spacing = line.width / chars - line.em * 0.6;
    format!(
        "<span style=\"left:{:.1}px;top:{:.1}px;font-size:{:.1}px;letter-spacing:{spacing:.2}px\">{}</span>",
        line.x,
        line.baseline - line.em * 0.8,
        line.em,
        escape(&line.text),
    )
}

fn percent_decode(text: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", text.replace('+', "%2B")).as_bytes())
        .next()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_else(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-page PDF with a black square on it.
    fn square_pdf() -> Vec<u8> {
        pdf_of("0 0 0 rg 50 50 100 100 re f")
    }

    /// A one-page PDF (200 by 300 points) drawing `content`, with
    /// Helvetica as its font `F1`.
    pub(crate) fn pdf_of(content: &str) -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_string(),
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    #[test]
    fn a_pdf_is_shown_unless_it_is_an_attachment() {
        assert!(shown_type(Some("application/pdf"), None));
        assert!(shown_type(
            Some("application/pdf; qs=0.001"),
            Some("inline; filename=a.pdf")
        ));
        assert!(!shown_type(
            Some("application/pdf"),
            Some("attachment; filename=a.pdf")
        ));
        assert!(!shown_type(Some("application/zip"), None));
        assert!(!shown_type(None, None));
    }

    #[test]
    fn a_page_is_read_and_drawn() {
        let bytes = Arc::new(square_pdf());
        let (pages, text) = read(&bytes);
        assert_eq!(text, vec![Vec::new()]);
        assert_eq!(pages.len(), 1);
        assert!((pages[0].0 - 266.7).abs() < 0.5, "{pages:?}");
        let png = draw(&bytes, 1).expect("drawn");
        assert_eq!(&png[1..4], b"PNG");
        let picture = image::load_from_memory(&png).expect("a PNG").to_rgb8();
        assert_eq!(picture.dimensions(), (400, 600));
        // The square (50..150 points from the bottom left), and white
        // around it.
        assert_eq!(picture.get_pixel(200, 400).0, [0, 0, 0]);
        assert_eq!(picture.get_pixel(20, 20).0, [255, 255, 255]);
        assert!(draw(&bytes, 2).is_none());
        assert!(draw(&bytes, 0).is_none());
    }

    #[test]
    fn a_kept_document_is_found_by_its_token_only() {
        let address = keep("https://example.com/files/a%20b.pdf".into(), square_pdf());
        let token = address
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap()
            .to_string();
        assert_eq!(token.len(), 32);
        let doc = find(&token).expect("kept");
        let page = viewer(&doc);
        assert!(page.contains("<title>a b.pdf</title>"), "{page}");
        assert!(page.contains("src=\"1.png\""));
        assert!(find("0123456789abcdef0123456789abcdef").is_none());
    }

    #[test]
    fn the_text_lies_where_the_page_shows_it() {
        // 24 points from the left, 100 from the top (200 from the bottom).
        let bytes = Arc::new(pdf_of(
            "BT /F1 24 Tf 24 200 Td (Hello world) Tj 0 -30 Td (<second> & line) Tj ET",
        ));
        let (_, text) = read(&bytes);
        let lines = &text[0];
        assert_eq!(lines.len(), 2, "{lines:?}");
        let first = &lines[0];
        assert_eq!(first.text, "Hello world");
        assert!((first.x - 32.0).abs() < 0.5, "{first:?}");
        assert!((first.baseline - 133.3).abs() < 0.5, "{first:?}");
        assert!((first.em - 32.0).abs() < 0.5, "{first:?}");
        // Helvetica's "Hello world" is about 5.3 em wide.
        assert!((150.0..190.0).contains(&first.width), "{first:?}");
        assert_eq!(lines[1].text, "<second> & line");
        assert!((lines[1].baseline - 173.3).abs() < 0.5, "{:?}", lines[1]);

        let address = keep("https://example.com/t.pdf".into(), (*bytes).clone());
        let token = address.trim_end_matches('/').rsplit('/').next().unwrap();
        let page = viewer(&find(token).expect("kept"));
        assert!(page.contains(">Hello world</span>"), "{page}");
        // A page's text is text, never markup.
        assert!(page.contains(">&lt;second&gt; &amp; line</span>"), "{page}");
        assert!(
            page.contains("left:32.0px;top:107.7px;font-size:32.0px"),
            "{page}"
        );
    }

    #[test]
    fn a_saved_document_is_named_after_its_address() {
        let named = |source: &str| {
            file_name(&Doc {
                token: String::new(),
                bytes: Arc::new(Vec::new()),
                source: source.into(),
                pages: Vec::new(),
                text: Vec::new(),
            })
        };
        assert_eq!(named("https://example.com/files/a%20b.pdf"), "a b.pdf");
        assert_eq!(named("https://example.com/report?id=3"), "report.pdf");
        assert_eq!(named("https://example.com/"), "example.com.pdf");
        assert_eq!(named("https://example.com/x%2F..%5Cy.PDF"), "x..y.PDF");
    }

    #[test]
    fn what_a_site_names_is_written_as_text() {
        assert_eq!(escape("<b>\"x\"&'"), "&lt;b&gt;&quot;x&quot;&amp;&#39;");
    }
}
