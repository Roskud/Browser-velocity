//! The text of a PDF's pages, where it is drawn: the viewer
//! (`pdf.rs`) lays it, unseen, over each page's picture, so that the
//! browser's find counts and shows it and the user can select and copy
//! it, as in WebView2's viewer.
//!
//! The pages are read by [`hayro`]'s interpreter with a device of its own
//! that only notes each glyph: its character, and where on the page, in
//! CSS pixels, it stands. Glyphs on one baseline, one after another, make a
//! line; a gap of about a space between them is one.

use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::kurbo::{Affine, BezPath, Point, Rect};
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask, interpret_page,
};
use hayro::hayro_syntax::page::Page;

/// Glyph space: a glyph's outline is 1000 units to its em.
const UNITS_PER_EM: f64 = 1000.0;
/// The most characters kept of one page: a page of a scanned book's text
/// has a few thousand.
const MAX_CHARS: usize = 50_000;

/// One line of a page's text.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// Its left end and its baseline, in CSS pixels from the page's top left.
    pub x: f32,
    pub baseline: f32,
    /// How wide it is, and its em (the height of its font).
    pub width: f32,
    pub em: f32,
    pub text: String,
}

/// The lines of `page`, in the order the page draws them.
pub fn lines(page: &Page<'_>) -> Vec<Line> {
    // Points to CSS pixels, with the page's own rotation and box.
    let transform = Affine::scale(96.0 / 72.0) * to_kurbo(page.initial_transform(true));
    let (width, height) = page.render_dimensions();
    let cache = InterpreterCache::new();
    let mut context = Context::new(
        transform,
        Rect::new(
            0.0,
            0.0,
            f64::from(width) * 96.0 / 72.0,
            f64::from(height) * 96.0 / 72.0,
        ),
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut device = Collect::default();
    interpret_page(page, &mut context, &mut device);
    device.finish();
    device.lines
}

fn to_kurbo(transform: impl hayro::hayro_interpret::TransformExt) -> Affine {
    transform.to_kurbo()
}

#[derive(Default)]
struct Collect {
    lines: Vec<Line>,
    /// The line being made, and where its last glyph ends.
    open: Option<(Line, Point)>,
    chars: usize,
}

impl Collect {
    fn glyph(&mut self, transform: Affine, text: &str, advance: Option<f32>) {
        if self.chars >= MAX_CHARS || text.is_empty() {
            return;
        }
        let origin = transform * Point::ZERO;
        let up = transform * Point::new(0.0, UNITS_PER_EM) - origin;
        let em = up.hypot();
        // Text that is not upright (rotated, or vertical writing) is
        // left out: the viewer lays lines out level.
        if !(em > 0.5) || up.x.abs() > em * 0.05 {
            return;
        }
        let end = match advance {
            Some(advance) if advance > 0.0 => transform * Point::new(f64::from(advance), 0.0),
            _ => origin + (em * 0.5, 0.0),
        };
        if end.x <= origin.x {
            return;
        }
        if let Some((line, last)) = &mut self.open {
            let same_line = (f64::from(line.baseline) - origin.y).abs() < em * 0.3
                && (f64::from(line.em) - em).abs() < em * 0.3
                && origin.x > last.x - em * 0.3
                && origin.x < last.x + em * 3.0;
            if same_line {
                if origin.x > last.x + em * 0.2
                    && !line.text.ends_with(' ')
                    && !text.starts_with(' ')
                {
                    line.text.push(' ');
                }
                line.text.push_str(text);
                line.width = (end.x as f32 - line.x).max(line.width);
                *last = end;
                self.chars += text.chars().count();
                return;
            }
        }
        self.finish();
        self.chars += text.chars().count();
        self.open = Some((
            Line {
                x: origin.x as f32,
                baseline: origin.y as f32,
                width: (end.x - origin.x) as f32,
                em: em as f32,
                text: text.to_string(),
            },
            end,
        ));
    }

    fn finish(&mut self) {
        if let Some((mut line, _)) = self.open.take() {
            let kept = line.text.trim_end().len();
            line.text.truncate(kept);
            if !line.text.trim().is_empty() {
                self.lines.push(line);
            }
        }
    }
}

impl<'a> Device<'a> for Collect {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        for glyph in run.glyphs() {
            let text = match glyph.as_unicode() {
                Some(hayro::hayro_interpret::hayro_cmap::BfString::Char(c)) => c.to_string(),
                Some(hayro::hayro_interpret::hayro_cmap::BfString::String(text)) => text,
                None => continue,
            };
            // Control characters say nothing to a reader.
            let text: String = text
                .chars()
                .map(|c| if c.is_whitespace() { ' ' } else { c })
                .filter(|c| !c.is_control())
                .collect();
            let advance = match &**glyph {
                Glyph::Outline(outline) => outline.advance_width(),
                Glyph::Type3(type3) => type3.advance_width(),
            };
            self.glyph(props.transform * glyph.transform(), &text, advance);
        }
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}
