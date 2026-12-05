//! The picture of an extension's toolbar button, as the interface shows it:
//! a `data:` image. From a file of the extension (its manifest's icon or
//! `setIcon({path})`) or from pixels it drew (`setIcon({imageData})`, which
//! `api.js` sends as `{width, height, rgba}` with the bytes in base64) -
//! those are made into a PNG here.

use std::path::Path;

use base64::Engine as _;
use serde_json::Value;

use super::action::Icon;

/// The largest picture taken, in pixels a side (Chrome's button uses 16-32).
const MOST_PIXELS: u32 = 256;
/// The largest icon file taken.
const MOST_BYTES: u64 = 1024 * 1024;

/// The button's picture for `size` pixels, as a `data:` URL; None if there
/// is none the browser may show.
pub fn data_url(icon: &Icon, files_dir: &Path, size: u32) -> Option<String> {
    match icon {
        Icon::Paths(_) => from_file(files_dir, icon.path_for(size)?),
        Icon::Pixels(value) => {
            let image = pick(value, size)?;
            let png = png_of(image)?;
            Some(format!(
                "data:image/png;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(png)
            ))
        }
    }
}

fn from_file(files_dir: &Path, path: &str) -> Option<String> {
    let mime = match path.rsplit('.').next()?.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        // Not SVG: a picture that can carry scripts and links is not put
        // into the browser's interface.
        _ => return None,
    };
    // The file must be the extension's: inside its folder once links are
    // followed.
    let root = files_dir.canonicalize().ok()?;
    let file = files_dir.join(path).canonicalize().ok()?;
    if !file.starts_with(&root) {
        return None;
    }
    let meta = std::fs::metadata(&file).ok()?;
    if !meta.is_file() || meta.len() > MOST_BYTES {
        return None;
    }
    let bytes = std::fs::read(&file).ok()?;
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

/// One image of `setIcon`'s pixels: the one given, or of those given by
/// size, the smallest not smaller than `size` (else the largest).
fn pick(value: &Value, size: u32) -> Option<&Value> {
    if value.get("width").is_some() {
        return Some(value);
    }
    let sizes: Vec<(u32, &Value)> = value
        .as_object()?
        .iter()
        .filter_map(|(key, image)| Some((key.parse().ok()?, image)))
        .collect();
    sizes
        .iter()
        .filter(|(each, _)| *each >= size)
        .min_by_key(|(each, _)| *each)
        .or_else(|| sizes.iter().max_by_key(|(each, _)| *each))
        .map(|(_, image)| *image)
}

/// `{width, height, rgba}` as a PNG (8-bit RGBA, no interlace).
fn png_of(image: &Value) -> Option<Vec<u8>> {
    let side = |key: &str| {
        image
            .get(key)?
            .as_u64()
            .filter(|n| (1..=u64::from(MOST_PIXELS)).contains(n))
            .map(|n| n as u32)
    };
    let (width, height) = (side("width")?, side("height")?);
    let rgba = base64::engine::general_purpose::STANDARD
        .decode(image.get("rgba")?.as_str()?)
        .ok()?;
    let row = width as usize * 4;
    if rgba.len() != row * height as usize {
        return None;
    }
    let mut raw = Vec::with_capacity((row + 1) * height as usize);
    for line in rgba.chunks(row) {
        raw.push(0); // filter: none
        raw.extend_from_slice(line);
    }
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(
        &mut png,
        b"IDAT",
        &miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6),
    );
    chunk(&mut png, b"IEND", &[]);
    Some(png)
}

fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend_from_slice(kind);
    png.extend_from_slice(data);
    let crc = crate::extensions::zip::crc32(&png[start..]);
    png.extend_from_slice(&crc.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decoded(url: &str) -> Vec<u8> {
        let data = url.split_once(',').unwrap().1;
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .unwrap()
    }

    #[test]
    fn drawn_pixels_become_a_png_the_size_drawn() {
        // 2x1: red, half-transparent blue.
        let rgba =
            base64::engine::general_purpose::STANDARD.encode([255, 0, 0, 255, 0, 0, 255, 128]);
        let icon = Icon::Pixels(json!({"width": 2, "height": 1, "rgba": rgba}));
        let url = data_url(&icon, Path::new("/nowhere"), 16).unwrap();
        assert!(url.starts_with("data:image/png;base64,"));
        let png = decoded(&url);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(&png[16..24], &[0, 0, 0, 2, 0, 0, 0, 1]);
        // The IHDR's CRC, as any PNG reader checks it.
        let crc = u32::from_be_bytes(png[29..33].try_into().unwrap());
        assert_eq!(crc, crate::extensions::zip::crc32(&png[12..29]));
        // The pixels come back out of the zlib stream as they went in.
        let idat_len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&png[41..41 + idat_len]).unwrap();
        assert_eq!(raw, vec![0, 255, 0, 0, 255, 0, 0, 255, 128]);
        assert!(png.ends_with(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]));
    }

    #[test]
    fn of_pixels_by_size_the_nearest_larger_is_taken() {
        let one = |side: u32| {
            let bytes = vec![0u8; (side * side * 4) as usize];
            json!({"width": side, "height": side, "rgba": base64::engine::general_purpose::STANDARD.encode(bytes)})
        };
        let icon = Icon::Pixels(json!({"16": one(16), "32": one(32)}));
        let png = decoded(&data_url(&icon, Path::new("/nowhere"), 20).unwrap());
        assert_eq!(&png[16..24], &[0, 0, 0, 32, 0, 0, 0, 32]);
    }

    #[test]
    fn pixels_that_do_not_add_up_are_not_drawn() {
        let rgba = base64::engine::general_purpose::STANDARD.encode([0u8; 7]);
        let bad = [
            json!({"width": 2, "height": 1, "rgba": rgba}),
            json!({"width": 0, "height": 1, "rgba": ""}),
            json!({"width": 1000, "height": 1000, "rgba": ""}),
            json!({"width": 1, "height": 1, "rgba": "not base64!"}),
            json!({}),
        ];
        for value in bad {
            assert_eq!(
                data_url(&Icon::Pixels(value.clone()), Path::new("/"), 16),
                None,
                "{value}"
            );
        }
    }

    #[test]
    fn a_file_icon_is_read_from_the_extension_only() {
        let dir =
            std::env::temp_dir().join(format!("velocity-button-image-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let files = dir.join("files");
        std::fs::create_dir_all(files.join("icons")).unwrap();
        std::fs::write(files.join("icons/16.png"), b"png bytes").unwrap();
        std::fs::write(files.join("icons/16.svg"), b"<svg/>").unwrap();
        std::fs::write(dir.join("secret.png"), b"not the extension's").unwrap();
        let paths = |path: &str| Icon::Paths(vec![(16, path.to_string())]);
        let url = data_url(&paths("icons/16.png"), &files, 16).unwrap();
        assert_eq!(
            url,
            format!(
                "data:image/png;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(b"png bytes")
            )
        );
        assert_eq!(data_url(&paths("icons/16.svg"), &files, 16), None);
        assert_eq!(data_url(&paths("../secret.png"), &files, 16), None);
        assert_eq!(data_url(&paths("missing.png"), &files, 16), None);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("secret.png"), files.join("link.png")).unwrap();
            assert_eq!(data_url(&paths("link.png"), &files, 16), None);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
