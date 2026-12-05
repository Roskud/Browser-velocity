//! Printing a page the engine cannot print itself (Servo).
//!
//! WebView2 prints with its own dialog. Servo has no printing: the browser
//! takes the page as the user sees it - scrolled from top to bottom, a
//! picture of each screen ([`Picture`]) - and cuts that picture into pages
//! ([`page_slices`]), each cut put where a row of the picture is one colour
//! when there is one near, so that a line of text is not cut in two. The
//! pages go to a printer the user picks in the system's dialog (`system`,
//! Windows) or into a PDF file ([`pdf`]).
//!
//! What this cannot do, and is not made to look as if it did: the page's
//! print style (`@media print`) is not applied, text is printed as a
//! picture (a PDF made so has no text to select or search), and a part of
//! the page that scrolls by itself (a frame, a scrolling box) is printed as
//! far as it shows on the screen.

pub mod pdf;
#[cfg(windows)]
pub mod system;

/// The tallest page taken, in CSS pixels: about 40 printed pages at the
/// width of a desktop screen. The rest of a longer page is left out, and the
/// user is told so.
pub const MAX_HEIGHT: u32 = 40_000;

/// The page's size and where it is scrolled, as [`METRICS_SCRIPT`] answers
/// (CSS pixels).
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Deserialize)]
#[serde(default)]
pub struct Metrics {
    /// The viewport.
    pub width: f64,
    pub height: f64,
    /// The document's whole height.
    pub total: f64,
    /// Where the user had scrolled to; restored afterwards.
    pub x: f64,
    pub y: f64,
}

impl Metrics {
    /// The answer of [`METRICS_SCRIPT`] - the JSON of the string it returned
    /// or, from an engine that unwraps it, that string - if it is one. The
    /// page cannot make it claim a viewport of no size; [`Metrics::taken`]
    /// keeps the height within [`MAX_HEIGHT`].
    pub fn parse(answer: &str) -> Option<Metrics> {
        let mut metrics: Metrics = serde_json::from_str(&unwrap_string(answer)?).ok()?;
        let finite = [
            metrics.width,
            metrics.height,
            metrics.total,
            metrics.x,
            metrics.y,
        ]
        .iter()
        .all(|value| value.is_finite());
        if !finite || metrics.width < 1.0 || metrics.height < 1.0 {
            return None;
        }
        metrics.total = metrics.total.max(metrics.height);
        Some(metrics)
    }

    /// The height taken: the document's, at most [`MAX_HEIGHT`].
    pub fn taken(&self) -> f64 {
        self.total.min(f64::from(MAX_HEIGHT))
    }

    /// Is part of the page left out ([`MAX_HEIGHT`])?
    pub fn cut_short(&self) -> bool {
        self.total > f64::from(MAX_HEIGHT)
    }
}

/// The viewport, the document's height and the scroll position.
pub const METRICS_SCRIPT: &str = r#"(() => {
  const root = document.documentElement;
  const body = document.body;
  const total = Math.max(root ? root.scrollHeight : 0, body ? body.scrollHeight : 0);
  return JSON.stringify({ width: innerWidth, height: innerHeight, total, x: scrollX, y: scrollY });
})()"#;

/// Where [`scroll_script`] got the page to, and the viewport's height then
/// (the view may change while it is taken: a bar of the browser closes).
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Deserialize)]
#[serde(default)]
pub struct Scrolled {
    pub y: f64,
    pub height: f64,
}

impl Scrolled {
    /// The answer of [`scroll_script`], as [`Metrics::parse`] reads one.
    pub fn parse(answer: &str) -> Option<Scrolled> {
        let scrolled: Scrolled = serde_json::from_str(&unwrap_string(answer)?).ok()?;
        (scrolled.y.is_finite() && scrolled.y >= 0.0 && scrolled.height >= 1.0).then_some(scrolled)
    }
}

/// The JSON a script's string came back as, or that string itself.
fn unwrap_string(answer: &str) -> Option<String> {
    if answer.len() > 4096 {
        return None;
    }
    match serde_json::from_str::<serde_json::Value>(answer).ok()? {
        serde_json::Value::String(text) => Some(text),
        serde_json::Value::Object(_) => Some(answer.to_string()),
        _ => None,
    }
}

/// Scrolls the page to `y` and answers where it is now ([`Scrolled`]). From the second
/// screen on (`hide_fixed`), what stays in place on the screen (a fixed
/// header, a sticky bar) is hidden, so that it is printed once and not on
/// every screen; [`restore_script`] shows it again.
pub fn scroll_script(y: f64, hide_fixed: bool) -> String {
    format!(
        r#"(() => {{
  if ({hide_fixed} && !window.__velocityPrintHidden) {{
    const hidden = [];
    const all = document.querySelectorAll("body *");
    for (let i = 0; i < all.length && i < 20000; i++) {{
      const element = all[i];
      const position = getComputedStyle(element).position;
      if (position === "fixed" || position === "sticky") {{
        hidden.push([element, element.style.getPropertyValue("visibility"), element.style.getPropertyPriority("visibility")]);
        element.style.setProperty("visibility", "hidden", "important");
      }}
    }}
    Object.defineProperty(window, "__velocityPrintHidden", {{ value: hidden, configurable: true }});
  }}
  window.scrollTo(0, {y});
  return JSON.stringify({{ y: scrollY, height: innerHeight }});
}})()"#
    )
}

/// Shows what [`scroll_script`] hid and scrolls back to where the user was.
pub fn restore_script(x: f64, y: f64) -> String {
    format!(
        r#"(() => {{
  const hidden = window.__velocityPrintHidden || [];
  for (const [element, value, priority] of hidden) {{
    if (value) element.style.setProperty("visibility", value, priority);
    else element.style.removeProperty("visibility");
  }}
  delete window.__velocityPrintHidden;
  window.scrollTo({x}, {y});
}})()"#
    )
}

/// A picture of the whole page, top to bottom: RGBA, 4 bytes a pixel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Picture {
    /// A white picture of that size.
    pub fn new(width: u32, height: u32) -> Picture {
        Picture {
            width,
            height,
            rgba: vec![255; width as usize * height as usize * 4],
        }
    }

    /// Puts rows `from..to` of `screen` (a picture of the screen, RGBA, as
    /// wide as this one) at the rows of this picture that start at `at`;
    /// what would fall outside is left out.
    pub fn put_rows(&mut self, screen: &[u8], from: u32, to: u32, at: u32) {
        let row = self.width as usize * 4;
        let rows_in_screen = (screen.len() / row.max(1)) as u32;
        let to = to.min(rows_in_screen);
        for (index, source) in (from..to).enumerate() {
            let target = at as usize + index;
            if target >= self.height as usize {
                break;
            }
            let source = source as usize * row;
            self.rgba[target * row..(target + 1) * row]
                .copy_from_slice(&screen[source..source + row]);
        }
    }

    /// Is row `y` one colour throughout (a gap between lines)?
    fn quiet_row(&self, y: u32) -> bool {
        let row = self.width as usize * 4;
        let start = y as usize * row;
        let pixels = &self.rgba[start..start + row];
        let (pixels, _) = pixels.as_chunks::<4>();
        pixels.iter().all(|pixel| *pixel == pixels[0])
    }

    /// Rows `y..y + height` as RGB on white (alpha put over white).
    pub fn rgb_rows(&self, y: u32, height: u32) -> Vec<u8> {
        let row = self.width as usize * 4;
        let start = y as usize * row;
        let end = (y + height) as usize * row;
        let mut out = Vec::with_capacity((end - start) / 4 * 3);
        for pixel in self.rgba[start..end].as_chunks::<4>().0 {
            let alpha = u16::from(pixel[3]);
            for &channel in &pixel[..3] {
                out.push(((u16::from(channel) * alpha + 255 * (255 - alpha)) / 255) as u8);
            }
        }
        out
    }
}

/// Cuts a picture of `picture.height` rows into pages of at most
/// `page_height` rows: `(first row, rows)` of each. A cut goes up to the
/// nearest row of one colour within the last fifth of the page, if there is
/// one, so that it falls between lines of text.
pub fn page_slices(picture: &Picture, page_height: u32) -> Vec<(u32, u32)> {
    let page_height = page_height.max(1);
    let mut slices = Vec::new();
    let mut top = 0;
    while top < picture.height {
        let mut bottom = (top + page_height).min(picture.height);
        if bottom < picture.height {
            let lowest = bottom - page_height / 5;
            if let Some(quiet) = (lowest.max(top + 1)..bottom)
                .rev()
                .find(|&y| picture.quiet_row(y))
            {
                bottom = quiet + 1;
            }
        }
        slices.push((top, bottom - top));
        top = bottom;
    }
    slices
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture `width` wide whose rows `dark` are black, the rest white
    /// but for one grey pixel (rows that are not of one colour).
    fn striped(width: u32, height: u32, quiet: &[u32]) -> Picture {
        let mut picture = Picture::new(width, height);
        for y in 0..height {
            if !quiet.contains(&y) {
                let at = (y * width) as usize * 4;
                picture.rgba[at..at + 3].copy_from_slice(&[128, 128, 128]);
            }
        }
        picture
    }

    #[test]
    fn metrics_come_from_the_page_and_are_kept_in_bounds() {
        let metrics =
            Metrics::parse(r#"{"width":1000,"height":600,"total":2500,"x":0,"y":120}"#).unwrap();
        assert_eq!(metrics.taken(), 2500.0);
        assert!(!metrics.cut_short());
        // As a JSON string, the way an engine hands back a string.
        let wrapped = serde_json::to_string(r#"{"width":10,"height":5,"total":7}"#).unwrap();
        assert_eq!(Metrics::parse(&wrapped).unwrap().total, 7.0);
        let long =
            Metrics::parse(r#"{"width":1000,"height":600,"total":1e9,"x":0,"y":0}"#).unwrap();
        assert_eq!(long.taken(), f64::from(MAX_HEIGHT));
        assert!(long.cut_short());
        // A document shorter than its viewport is printed as the viewport.
        let short = Metrics::parse(r#"{"width":800,"height":600,"total":10}"#).unwrap();
        assert_eq!(short.total, 600.0);
        for bad in [
            "null",
            "\"x\"",
            r#"{"width":0,"height":600,"total":600}"#,
            r#"{"width":800,"height":-1,"total":600}"#,
        ] {
            assert_eq!(Metrics::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn rows_of_each_screen_land_where_they_belong() {
        let mut picture = Picture::new(2, 5);
        let screen: Vec<u8> = (0..3u8).flat_map(|row| [row; 8]).collect();
        // Rows 1..3 of the screen at rows 3 and 4; the rest falls outside.
        picture.put_rows(&screen, 1, 3, 3);
        assert_eq!(&picture.rgba[3 * 8..4 * 8], &[1; 8]);
        assert_eq!(&picture.rgba[4 * 8..5 * 8], &[2; 8]);
        assert_eq!(&picture.rgba[..3 * 8], &[255; 24]);
        // A screen shorter than asked gives what it has.
        picture.put_rows(&screen, 2, 10, 0);
        assert_eq!(&picture.rgba[..8], &[2; 8]);
        assert_eq!(&picture.rgba[8..16], &[255; 8]);
    }

    #[test]
    fn pages_cover_the_picture_once_and_cut_between_lines() {
        // Pages of 100 rows; one-colour rows at 90 and 185.
        let picture = striped(4, 250, &[90, 185]);
        let slices = page_slices(&picture, 100);
        assert_eq!(slices, vec![(0, 91), (91, 95), (186, 64)]);
        // No row is lost or printed twice.
        let mut next = 0;
        for (top, rows) in &slices {
            assert_eq!(*top, next);
            assert!(*rows <= 100);
            next = top + rows;
        }
        assert_eq!(next, 250);
    }

    #[test]
    fn without_a_gap_the_page_is_cut_where_it_ends() {
        // A gap too high up (above the last fifth) is not taken.
        let picture = striped(4, 230, &[40]);
        assert_eq!(
            page_slices(&picture, 100),
            vec![(0, 100), (100, 100), (200, 30)]
        );
        let tiny = Picture::new(1, 1);
        assert_eq!(page_slices(&tiny, 0), vec![(0, 1)]);
    }

    #[test]
    fn see_through_pixels_are_printed_on_white() {
        let mut picture = Picture::new(2, 1);
        picture.rgba = vec![0, 0, 0, 255, 0, 0, 0, 0];
        assert_eq!(picture.rgb_rows(0, 1), vec![0, 0, 0, 255, 255, 255]);
    }

    #[test]
    fn where_the_page_scrolled_to_is_read_with_care() {
        let answer = serde_json::to_string(r#"{"y":660,"height":704}"#).unwrap();
        assert_eq!(
            Scrolled::parse(&answer),
            Some(Scrolled {
                y: 660.0,
                height: 704.0
            })
        );
        for bad in ["660", r#"{"y":-1,"height":5}"#, r#"{"y":0,"height":0}"#] {
            assert_eq!(Scrolled::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn scripts_take_numbers_only() {
        let scroll = scroll_script(1200.0, true);
        assert!(scroll.contains("window.scrollTo(0, 1200)"));
        assert!(scroll.contains("if (true &&"));
        assert!(!scroll_script(0.0, false).contains("if (true"));
        assert!(restore_script(3.0, 450.5).contains("window.scrollTo(3, 450.5)"));
    }
}
