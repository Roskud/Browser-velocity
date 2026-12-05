//! A PDF file of a page's picture ([`super::Picture`]): A4 portrait pages
//! with a margin of 10 mm, the picture as wide as the page allows and cut
//! into pages by [`super::page_slices`]. Each page holds one image (RGB,
//! compressed with Deflate); there is no text in it.

use std::fmt::Write as _;

use super::{page_slices, Picture};

/// A4, in points (1/72 inch).
const PAGE_WIDTH: f64 = 595.28;
const PAGE_HEIGHT: f64 = 841.89;
/// 10 mm.
const MARGIN: f64 = 28.35;

/// The rows of `picture` that fit on one page at the width of the page.
pub fn page_rows(picture: &Picture) -> u32 {
    let width = PAGE_WIDTH - 2.0 * MARGIN;
    let height = PAGE_HEIGHT - 2.0 * MARGIN;
    ((f64::from(picture.width) * height / width).floor() as u32).max(1)
}

/// The file, and how many pages it has.
pub fn write(picture: &Picture, title: &str) -> (Vec<u8>, usize) {
    let slices = page_slices(picture, page_rows(picture));
    let mut file = Writer::default();
    file.bytes
        .extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    // 1: the catalog, 2: the page tree, 3: the document's information, then
    // three objects a page: the page, its content and its image.
    let page_object = |index: usize| 4 + 3 * index;
    file.object(1, b"<< /Type /Catalog /Pages 2 0 R >>");
    let kids: String = (0..slices.len())
        .map(|index| format!("{} 0 R", page_object(index)))
        .collect::<Vec<_>>()
        .join(" ");
    file.object(
        2,
        format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", slices.len()).as_bytes(),
    );
    file.object(
        3,
        format!(
            "<< /Title {} /Producer {} >>",
            text_string(title),
            text_string(crate::PRODUCT_NAME)
        )
        .as_bytes(),
    );
    let width = PAGE_WIDTH - 2.0 * MARGIN;
    for (index, (top, rows)) in slices.iter().enumerate() {
        let page = page_object(index);
        let (content, image) = (page + 1, page + 2);
        file.object(
            page,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_WIDTH} {PAGE_HEIGHT}] \
                 /Resources << /XObject << /Im0 {image} 0 R >> >> /Contents {content} 0 R >>"
            )
            .as_bytes(),
        );
        let height = f64::from(*rows) * width / f64::from(picture.width);
        let bottom = PAGE_HEIGHT - MARGIN - height;
        let draw = format!("q {width:.2} 0 0 {height:.2} {MARGIN:.2} {bottom:.2} cm /Im0 Do Q");
        file.stream(content, "", draw.as_bytes());
        let pixels = miniz_oxide::deflate::compress_to_vec_zlib(&picture.rgb_rows(*top, *rows), 6);
        file.stream(
            image,
            &format!(
                "/Type /XObject /Subtype /Image /Width {} /Height {rows} /ColorSpace /DeviceRGB \
                 /BitsPerComponent 8 /Filter /FlateDecode ",
                picture.width
            ),
            &pixels,
        );
    }
    let count = page_object(slices.len());
    (file.finish(count), slices.len())
}

/// The pages' pictures of a file [`write`] made, as RGB: width, height and
/// pixels of each. For checks: it reads only what `write` writes.
pub fn pictures(file: &[u8]) -> Vec<(u32, u32, Vec<u8>)> {
    let find = |from: usize, needle: &[u8]| {
        file.get(from..)?
            .windows(needle.len())
            .position(|window| window == needle)
            .map(|at| at + from)
    };
    let number = |from: usize| -> Option<(u32, usize)> {
        let digits = file[from..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let text = std::str::from_utf8(&file[from..from + digits]).ok()?;
        Some((text.parse().ok()?, from + digits))
    };
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(image) = find(at, b"/Subtype /Image /Width ") {
        let Some((width, next)) = number(image + 23) else {
            break;
        };
        let read = (|| {
            let height = find(next, b"/Height ")?;
            let (height, next) = number(height + 8)?;
            let length = find(next, b"/Length ")?;
            let (length, next) = number(length + 8)?;
            let data = find(next, b"stream\n")? + 7;
            let pixels = file.get(data..data + length as usize)?;
            let rgb = miniz_oxide::inflate::decompress_to_vec_zlib(pixels).ok()?;
            Some(((width, height, rgb), data + length as usize))
        })();
        let Some((picture, next)) = read else {
            break;
        };
        out.push(picture);
        at = next;
    }
    out
}

/// A text string of PDF: UTF-16BE with its byte order mark, in hex.
fn text_string(text: &str) -> String {
    let mut out = String::from("<FEFF");
    for unit in text.encode_utf16() {
        let _ = write!(out, "{unit:04X}");
    }
    out.push('>');
    out
}

#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
    /// Where each object starts, by number (from 1).
    offsets: Vec<(usize, usize)>,
}

impl Writer {
    fn object(&mut self, number: usize, body: &[u8]) {
        self.offsets.push((number, self.bytes.len()));
        self.bytes
            .extend_from_slice(format!("{number} 0 obj\n").as_bytes());
        self.bytes.extend_from_slice(body);
        self.bytes.extend_from_slice(b"\nendobj\n");
    }

    fn stream(&mut self, number: usize, dictionary: &str, data: &[u8]) {
        let mut body = format!("<< {dictionary}/Length {} >>\nstream\n", data.len()).into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        self.object(number, &body);
    }

    /// The cross-reference table and the trailer; `size` is one more than
    /// the highest object number.
    fn finish(mut self, size: usize) -> Vec<u8> {
        self.offsets.sort_unstable();
        let start = self.bytes.len();
        let mut table = format!("xref\n0 {size}\n0000000000 65535 f \n");
        for (_, offset) in &self.offsets {
            let _ = writeln!(table, "{offset:010} 00000 n ");
        }
        let _ = write!(
            table,
            "trailer\n<< /Size {size} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{start}\n%%EOF\n"
        );
        self.bytes.extend_from_slice(table.as_bytes());
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    #[test]
    fn a_long_page_makes_pages_of_a4_with_its_picture() {
        // 100 pixels wide: a page holds 145 rows of it.
        let mut picture = Picture::new(100, 400);
        for (index, byte) in picture.rgba.iter_mut().enumerate() {
            if index % 4 == 0 {
                *byte = (index / 400 % 256) as u8;
            }
        }
        assert_eq!(page_rows(&picture), 145);
        let (file, pages) = write(&picture, "Привет, PDF");
        assert_eq!(pages, 3);
        assert!(file.starts_with(b"%PDF-1.4\n"));
        assert!(file.ends_with(b"%%EOF\n"));
        let text = String::from_utf8_lossy(&file);
        assert!(text.contains("/Count 3"));
        assert!(text.contains("/Kids [4 0 R 7 0 R 10 0 R]"));
        assert!(text.contains("/Width 100 /Height 145"));
        // The title, as UTF-16: "П" is U+041F.
        assert!(text.contains("/Title <FEFF041F"));

        // Each object starts where the table says.
        let start: usize = text
            .rsplit("startxref\n")
            .next()
            .and_then(|tail| tail.lines().next())
            .and_then(|line| line.parse().ok())
            .unwrap();
        assert_eq!(&file[start..start + 5], b"xref\n");
        // The table is ASCII; the images before it are not.
        let table = String::from_utf8_lossy(&file[start..]);
        let entries: Vec<usize> = table
            .lines()
            .skip(3)
            .take_while(|line| line.ends_with(" n "))
            .map(|line| line[..10].parse().unwrap())
            .collect();
        assert_eq!(entries.len(), 12);
        for (index, offset) in entries.iter().enumerate() {
            let head = format!("{} 0 obj\n", index + 1);
            assert_eq!(&file[*offset..offset + head.len()], head.as_bytes());
        }

        // The first page's picture is the first 145 rows, as RGB.
        let image = find(&file, b"/Height 145").unwrap();
        let data = find(&file[image..], b"stream\n").unwrap() + image + 7;
        let length = String::from_utf8_lossy(&file[image..])
            .split("/Length ")
            .nth(1)
            .and_then(|tail| tail.split(' ').next())
            .and_then(|number| number.parse::<usize>().ok())
            .unwrap();
        let rows =
            miniz_oxide::inflate::decompress_to_vec_zlib(&file[data..data + length]).unwrap();
        assert_eq!(rows, picture.rgb_rows(0, 145));

        // And read back whole.
        let pages = pictures(&file);
        assert_eq!(pages.len(), 3);
        assert_eq!(pages[0], (100, 145, picture.rgb_rows(0, 145)));
        assert_eq!(pages[2], (100, 110, picture.rgb_rows(290, 110)));
    }

    #[test]
    fn titles_are_written_safely() {
        assert_eq!(text_string("a)"), "<FEFF00610029>");
        assert_eq!(text_string(""), "<FEFF>");
    }
}
