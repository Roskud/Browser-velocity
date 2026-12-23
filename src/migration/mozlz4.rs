//! The compressed JSON files of Firefox (`recovery.jsonlz4`, the session
//! backups): the magic "mozLz40" and the size the text has once it is
//! unpacked, then one LZ4 block.
//!
//! The file is written by another program and read here as it stands, so
//! every length in it is checked against the bytes that really follow and
//! against [`MAX_OUTPUT`] before anything is allocated for it.

/// The eight bytes every file of this kind starts with.
const MAGIC: &[u8; 8] = b"mozLz40\0";

/// The most text an unpacked file may hold. A session of a few thousand
/// tabs is well below this.
pub const MAX_OUTPUT: usize = 8 * 1024 * 1024;

/// The most compressed bytes a file may have (the same bound as the rest of
/// the import's files, far above any real session).
pub const MAX_INPUT: u64 = 16 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a file of this kind: no magic, or too short for its header.
    NoHeader,
    /// The header announces more text than [`MAX_OUTPUT`].
    TooLarge,
    /// The compressed block ends before its last sequence does.
    Truncated,
    /// A back-reference points before the start of the text, or at nothing.
    BadOffset,
    /// The text does not come to the size the header announced.
    SizeMismatch,
}

/// Unpacks a whole `.jsonlz4` file.
pub fn decompress(file: &[u8]) -> Result<Vec<u8>, Error> {
    let header = file.get(..12).ok_or(Error::NoHeader)?;
    if &header[..8] != MAGIC {
        return Err(Error::NoHeader);
    }
    let size = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
    if size > MAX_OUTPUT {
        return Err(Error::TooLarge);
    }
    let text = lz4_block(&file[12..], size)?;
    if text.len() != size {
        return Err(Error::SizeMismatch);
    }
    Ok(text)
}

/// One LZ4 block, unpacked into at most `size` bytes.
///
/// A block is a run of sequences. Each has a token (the high nibble is the
/// length of its literals, the low nibble the length of the match that
/// follows minus four; 15 means "more bytes follow, 255 each, until one is
/// less"), the literals, and then a two-byte offset and the match. The last
/// sequence has literals only and ends the block.
fn lz4_block(input: &[u8], size: usize) -> Result<Vec<u8>, Error> {
    if input.is_empty() {
        // An empty text is written as an empty block.
        return if size == 0 {
            Ok(Vec::new())
        } else {
            Err(Error::Truncated)
        };
    }
    // The most one input byte can unpack to is 255 bytes, so the space is
    // reserved only as far as the input allows, not as the header claims.
    let mut out: Vec<u8> = Vec::with_capacity(size.min(input.len().saturating_mul(255)));
    let mut pos = 0usize;
    loop {
        let token = *input.get(pos).ok_or(Error::Truncated)?;
        pos += 1;

        let literals = read_length(input, &mut pos, (token >> 4) as usize)?;
        let end = pos.checked_add(literals).ok_or(Error::Truncated)?;
        let run = input.get(pos..end).ok_or(Error::Truncated)?;
        if out.len().saturating_add(literals) > size {
            return Err(Error::SizeMismatch);
        }
        out.extend_from_slice(run);
        pos = end;

        if pos == input.len() {
            // The last sequence: literals only.
            break;
        }

        let offset_bytes = input.get(pos..pos + 2).ok_or(Error::Truncated)?;
        let offset = u16::from_le_bytes([offset_bytes[0], offset_bytes[1]]) as usize;
        pos += 2;
        if offset == 0 || offset > out.len() {
            return Err(Error::BadOffset);
        }
        let matched = read_length(input, &mut pos, (token & 0x0f) as usize)?
            .checked_add(4)
            .ok_or(Error::SizeMismatch)?;
        if out.len().saturating_add(matched) > size {
            return Err(Error::SizeMismatch);
        }
        // Copied byte by byte: a match may overlap the bytes it copies.
        let start = out.len() - offset;
        for index in 0..matched {
            let byte = out[start + index];
            out.push(byte);
        }
    }
    if out.len() != size {
        return Err(Error::SizeMismatch);
    }
    Ok(out)
}

/// A length whose nibble was `nibble`: 15 means that bytes follow, which are
/// added up until one of them is less than 255. Stops early once the length
/// exceeds [`MAX_OUTPUT`] so a crafted run of `0xFF` bytes never overflows or
/// scans needlessly.
fn read_length(input: &[u8], pos: &mut usize, nibble: usize) -> Result<usize, Error> {
    let mut length = nibble;
    if nibble == 15 {
        loop {
            let byte = *input.get(*pos).ok_or(Error::Truncated)?;
            *pos += 1;
            length = length.checked_add(byte as usize).ok_or(Error::TooLarge)?;
            if length > MAX_OUTPUT {
                return Err(Error::TooLarge);
            }
            if byte != 255 {
                break;
            }
        }
    }
    Ok(length)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file with the header for `text` and `block` as its compressed part.
    fn file(size: u32, block: &[u8]) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&size.to_le_bytes());
        bytes.extend_from_slice(block);
        bytes
    }

    #[test]
    fn literals_only_are_copied() {
        // Token 0x50: five literals, and then the block ends.
        let bytes = file(5, b"\x50hello");
        assert_eq!(decompress(&bytes).unwrap(), b"hello");
    }

    #[test]
    fn a_match_repeats_what_came_before_it() {
        // "abc" as literals, then a match of 6 bytes at offset 3: "abcabcabc".
        // Token 0x32: three literals, match nibble 2 (+4 = 6). Then the last
        // sequence: no literals, token 0x00.
        let block = [0x32, b'a', b'b', b'c', 3, 0, 0x00];
        let bytes = file(9, &block);
        assert_eq!(decompress(&bytes).unwrap(), b"abcabcabc");
    }

    #[test]
    fn an_overlapping_match_repeats_one_byte() {
        // "x" then a match of 9 at offset 1: ten x.
        // Token 0x15: one literal, match nibble 5 (+4 = 9).
        let block = [0x15, b'x', 1, 0, 0x00];
        let bytes = file(10, &block);
        assert_eq!(decompress(&bytes).unwrap(), b"xxxxxxxxxx");
    }

    #[test]
    fn long_literal_runs_use_extension_bytes() {
        // 15 + 255 + 2 = 272 literals, then the block ends.
        let text = vec![b'q'; 272];
        let mut block = vec![0xf0, 255, 2];
        block.extend_from_slice(&text);
        let bytes = file(272, &block);
        assert_eq!(decompress(&bytes).unwrap(), text);
    }

    #[test]
    fn a_match_with_a_length_extension_repeats_its_byte() {
        // One literal "a", then a match whose length nibble is 15: 15 + 0
        // extension + 4 = 19 more bytes at offset 1; then the closing token.
        let block = [0x1f, b'a', 1, 0, 0, 0x00];
        let bytes = file(20, &block);
        assert_eq!(decompress(&bytes).unwrap(), vec![b'a'; 20]);
    }

    #[test]
    fn an_empty_text_is_an_empty_block() {
        assert_eq!(decompress(&file(0, b"")).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn a_file_without_the_magic_is_refused() {
        let mut bytes = file(5, b"\x50hello");
        bytes[0] = b'X';
        assert_eq!(decompress(&bytes), Err(Error::NoHeader));
        assert_eq!(decompress(b"mozLz40"), Err(Error::NoHeader));
    }

    #[test]
    fn an_announced_size_above_the_limit_is_refused_before_anything_is_read() {
        let bytes = file(u32::MAX, b"\x50hello");
        assert_eq!(decompress(&bytes), Err(Error::TooLarge));
    }

    #[test]
    fn a_block_that_ends_early_is_refused() {
        // Five literals announced, three present.
        let bytes = file(5, b"\x50hel");
        assert_eq!(decompress(&bytes), Err(Error::Truncated));
        // A match whose offset is cut short.
        let bytes = file(9, &[0x32, b'a', b'b', b'c', 3]);
        assert_eq!(decompress(&bytes), Err(Error::Truncated));
        // An extension run that never ends.
        let bytes = file(300, &[0xf0, 255]);
        assert_eq!(decompress(&bytes), Err(Error::Truncated));
    }

    #[test]
    fn a_back_reference_before_the_text_is_refused() {
        // A match at offset 4 with only three bytes written.
        let bytes = file(9, &[0x32, b'a', b'b', b'c', 4, 0, 0x00]);
        assert_eq!(decompress(&bytes), Err(Error::BadOffset));
        // Offset zero.
        let bytes = file(9, &[0x32, b'a', b'b', b'c', 0, 0, 0x00]);
        assert_eq!(decompress(&bytes), Err(Error::BadOffset));
    }

    #[test]
    fn text_that_does_not_come_to_the_announced_size_is_refused() {
        // Announces 4, holds 5.
        let bytes = file(4, b"\x50hello");
        assert_eq!(decompress(&bytes), Err(Error::SizeMismatch));
        // Announces 3; the match would take the text to 9.
        let bytes = file(3, &[0x32, b'a', b'b', b'c', 3, 0, 0x00]);
        assert_eq!(decompress(&bytes), Err(Error::SizeMismatch));
        // Announces 5 but holds none at all.
        assert_eq!(decompress(&file(5, b"")), Err(Error::Truncated));
    }

    #[test]
    fn a_long_extension_past_the_end_of_the_input_is_truncated() {
        // Extension bytes of 255 that never end in a smaller one, then a
        // closing byte: the claimed run is far longer than the input, so it
        // is refused as truncated before anything is copied.
        let mut block = vec![0xf0];
        block.extend(std::iter::repeat_n(255u8, 1000));
        block.push(1);
        let bytes = file(10, &block);
        assert_eq!(decompress(&bytes), Err(Error::Truncated));
    }

    #[test]
    fn length_extension_exceeding_max_output_fails_early() {
        let mut block = vec![0xf0];
        // Exceed MAX_OUTPUT (8 MiB) without ever terminating the extension run.
        let count = (MAX_OUTPUT / 255) + 4;
        block.extend(std::iter::repeat_n(255u8, count));
        let bytes = file(10, &block);
        assert_eq!(decompress(&bytes), Err(Error::TooLarge));
    }
}
