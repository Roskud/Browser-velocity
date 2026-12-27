//! Reading a ZIP archive that came from somewhere else.
//!
//! An extension package is a ZIP archive (inside a `.crx`, or by itself).
//! This reader takes what such packages use and refuses the rest by name:
//! files stored or deflated, listed in one central directory. No encryption,
//! no archive split over several files, no ZIP64 (an extension is not that
//! large). Every number in the archive is somebody else's claim: offsets and
//! sizes are checked against the bytes that are there, what a file unpacks
//! to is limited by what its entry declares and by the limits below, and its
//! checksum is verified.
//!
//! Names are only read here; whether a name may become a file is decided by
//! the caller ([`super::package`]).

/// Why an archive could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ZipError {
    #[error("this is not a ZIP archive")]
    NotAnArchive,
    #[error("the archive is damaged ({0})")]
    Damaged(&'static str),
    #[error("the archive uses {0}, which is not supported")]
    Unsupported(&'static str),
    #[error("the archive holds more than {0} files")]
    TooManyEntries(usize),
    #[error("the archive unpacks to more than {0} bytes")]
    TooLarge(u64),
}

/// What an archive may hold.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_entries: usize,
    /// Of all files together, unpacked.
    pub max_total_bytes: u64,
    /// Of one file, unpacked.
    pub max_file_bytes: u64,
}

/// One file of the archive, as its directory describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// As written in the archive: components separated by `/`.
    pub name: String,
    pub is_directory: bool,
    method: u16,
    crc32: u32,
    compressed_size: u64,
    pub size: u64,
    local_header: u64,
}

const EOCD_SIGNATURE: u32 = 0x0605_4b50;
const CENTRAL_SIGNATURE: u32 = 0x0201_4b50;
const LOCAL_SIGNATURE: u32 = 0x0403_4b50;
const EOCD_LEN: usize = 22;
const CENTRAL_LEN: usize = 46;
const LOCAL_LEN: usize = 30;
const METHOD_STORED: u16 = 0;
const METHOD_DEFLATED: u16 = 8;
const FLAG_ENCRYPTED: u16 = 1;

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// An archive held in memory.
pub struct Archive<'a> {
    bytes: &'a [u8],
    entries: Vec<Entry>,
    limits: Limits,
}

impl<'a> Archive<'a> {
    /// Reads the directory of the archive in `bytes`.
    pub fn open(bytes: &'a [u8], limits: Limits) -> Result<Archive<'a>, ZipError> {
        const DAMAGED: ZipError = ZipError::Damaged("the directory does not fit the file");
        // The record that ends the archive: the last one that fits, looking
        // back over a comment of at most 64 KiB.
        if bytes.len() < EOCD_LEN {
            return Err(ZipError::NotAnArchive);
        }
        let earliest = bytes.len().saturating_sub(EOCD_LEN + usize::from(u16::MAX));
        let eocd = (earliest..=bytes.len() - EOCD_LEN)
            .rev()
            .find(|&at| {
                u32_at(bytes, at) == Some(EOCD_SIGNATURE)
                    && u16_at(bytes, at + 20)
                        .is_some_and(|comment| at + EOCD_LEN + usize::from(comment) == bytes.len())
            })
            .ok_or(ZipError::NotAnArchive)?;
        let field16 = |offset: usize| u16_at(bytes, eocd + offset).ok_or(DAMAGED);
        let field32 = |offset: usize| u32_at(bytes, eocd + offset).ok_or(DAMAGED);
        if field16(4)? != 0 || field16(6)? != 0 {
            return Err(ZipError::Unsupported("an archive in several parts"));
        }
        let count = field16(10)?;
        let directory_size = field32(12)?;
        let directory_offset = field32(16)?;
        if field16(8)? != count {
            return Err(ZipError::Unsupported("an archive in several parts"));
        }
        if count == u16::MAX || directory_size == u32::MAX || directory_offset == u32::MAX {
            return Err(ZipError::Unsupported("the ZIP64 format"));
        }
        let count = usize::from(count);
        if count > limits.max_entries {
            return Err(ZipError::TooManyEntries(limits.max_entries));
        }
        let start = directory_offset as usize;
        let end = start
            .checked_add(directory_size as usize)
            .filter(|&end| end <= eocd)
            .ok_or(DAMAGED)?;
        let directory = &bytes[start..end];
        if count > directory.len() / CENTRAL_LEN {
            return Err(ZipError::Damaged("the directory does not fit the file"));
        }

        let mut entries = Vec::with_capacity(count);
        let mut at = 0usize;
        let mut total = 0u64;
        let mut packed = 0u64;
        for _ in 0..count {
            let header_end = at
                .checked_add(CENTRAL_LEN)
                .ok_or(ZipError::Damaged("an entry of the directory is cut short"))?;
            let header = directory
                .get(at..header_end)
                .ok_or(ZipError::Damaged("an entry of the directory is cut short"))?;
            if u32_at(header, 0) != Some(CENTRAL_SIGNATURE) {
                return Err(ZipError::Damaged("an entry of the directory is not one"));
            }
            let read16 = |offset: usize| u16_at(header, offset).unwrap_or(0);
            let read32 = |offset: usize| u32_at(header, offset).unwrap_or(0);
            let flags = read16(8);
            let method = read16(10);
            let crc32 = read32(16);
            let compressed_size = read32(20);
            let size = read32(24);
            let name_len = usize::from(read16(28));
            let extra_len = usize::from(read16(30));
            let comment_len = usize::from(read16(32));
            let local_header = read32(42);
            let name_start = header_end;
            let name_end = name_start
                .checked_add(name_len)
                .ok_or(ZipError::Damaged("a file name is cut short"))?;
            let name = directory
                .get(name_start..name_end)
                .ok_or(ZipError::Damaged("a file name is cut short"))?;
            at = name_end
                .checked_add(extra_len)
                .and_then(|pos| pos.checked_add(comment_len))
                .ok_or(ZipError::Damaged("an entry of the directory is cut short"))?;
            if at > directory.len() {
                return Err(ZipError::Damaged("an entry of the directory is cut short"));
            }
            if flags & FLAG_ENCRYPTED != 0 {
                return Err(ZipError::Unsupported("encryption"));
            }
            if compressed_size == u32::MAX || size == u32::MAX || local_header == u32::MAX {
                return Err(ZipError::Unsupported("the ZIP64 format"));
            }
            // A name that is not UTF-8 is in the encoding of whoever packed
            // the archive, which nothing here can know.
            let name = std::str::from_utf8(name)
                .map_err(|_| ZipError::Unsupported("file names that are not UTF-8"))?
                .to_string();
            let is_directory = name.ends_with('/');
            if !is_directory {
                if method != METHOD_STORED && method != METHOD_DEFLATED {
                    return Err(ZipError::Unsupported(
                        "a compression method other than deflate",
                    ));
                }
                if method == METHOD_STORED && compressed_size != size {
                    return Err(ZipError::Damaged(
                        "a stored file is not of the size its entry says",
                    ));
                }
                if u64::from(size) > limits.max_file_bytes {
                    return Err(ZipError::TooLarge(limits.max_file_bytes));
                }
                total = total
                    .checked_add(u64::from(size))
                    .ok_or(ZipError::TooLarge(limits.max_total_bytes))?;
                if total > limits.max_total_bytes {
                    return Err(ZipError::TooLarge(limits.max_total_bytes));
                }
                // What is read is limited as well as what comes out: the
                // packed data of all files has to fit into the archive (so
                // no two files share theirs), and packing does not make a
                // file larger by more than a little.
                packed = packed
                    .checked_add(u64::from(compressed_size))
                    .ok_or(ZipError::Damaged("files that share their data"))?;
                if packed > bytes.len() as u64 {
                    return Err(ZipError::Damaged("files that share their data"));
                }
                let roomy = u64::from(size) + u64::from(size) / 8 + 64;
                if u64::from(compressed_size) > roomy {
                    return Err(ZipError::Damaged("a file packed larger than it is"));
                }
            }
            entries.push(Entry {
                name,
                is_directory,
                method,
                crc32,
                compressed_size: u64::from(compressed_size),
                size: u64::from(size),
                local_header: u64::from(local_header),
            });
        }
        Ok(Archive {
            bytes,
            entries,
            limits,
        })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The content of a file of this archive.
    pub fn read(&self, entry: &Entry) -> Result<Vec<u8>, ZipError> {
        if entry.is_directory {
            return Ok(Vec::new());
        }
        let at = usize::try_from(entry.local_header)
            .map_err(|_| ZipError::Damaged("a file lies outside the archive"))?;
        let header = self
            .bytes
            .get(at..at.saturating_add(LOCAL_LEN))
            .ok_or(ZipError::Damaged("a file lies outside the archive"))?;
        if u32_at(header, 0) != Some(LOCAL_SIGNATURE) {
            return Err(ZipError::Damaged(
                "a file does not begin where the directory says",
            ));
        }
        let name_len = usize::from(u16_at(header, 26).unwrap_or(0));
        let extra_len = usize::from(u16_at(header, 28).unwrap_or(0));
        let start = at
            .checked_add(LOCAL_LEN)
            .and_then(|pos| pos.checked_add(name_len))
            .and_then(|pos| pos.checked_add(extra_len))
            .ok_or(ZipError::Damaged("a file lies outside the archive"))?;
        let compressed = usize::try_from(entry.compressed_size)
            .ok()
            .and_then(|length| self.bytes.get(start..start.checked_add(length)?))
            .ok_or(ZipError::Damaged("a file lies outside the archive"))?;
        // Limited by what the directory declared, which `open` has limited.
        let size = usize::try_from(entry.size.min(self.limits.max_file_bytes))
            .map_err(|_| ZipError::TooLarge(self.limits.max_file_bytes))?;
        let content = match entry.method {
            METHOD_STORED => compressed.to_vec(),
            _ => miniz_oxide::inflate::decompress_to_vec_with_limit(compressed, size)
                .map_err(|_| ZipError::Damaged("a file does not unpack"))?,
        };
        if content.len() != size {
            return Err(ZipError::Damaged(
                "a file is not of the size the directory says",
            ));
        }
        if crc32(&content) != entry.crc32 {
            return Err(ZipError::Damaged("a file does not match its checksum"));
        }
        Ok(content)
    }
}

/// CRC-32 as ZIP uses it (the IEEE polynomial, reflected).
pub fn crc32(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut index = 0;
        while index < 256 {
            let mut value = index as u32;
            let mut bit = 0;
            while bit < 8 {
                value = if value & 1 != 0 {
                    0xEDB8_8320 ^ (value >> 1)
                } else {
                    value >> 1
                };
                bit += 1;
            }
            table[index] = value;
            index += 1;
        }
        table
    };
    !bytes.iter().fold(!0u32, |crc, byte| {
        TABLE[usize::from((crc as u8) ^ byte)] ^ (crc >> 8)
    })
}

/// Writes archives for the tests: what packers write, and what they would
/// not.
#[doc(hidden)]
pub mod testkit {
    use super::*;

    #[derive(Clone, Debug)]
    pub struct File {
        pub name: String,
        pub content: Vec<u8>,
        pub deflate: bool,
        /// Written in place of the real values, to make a damaged archive.
        pub declared_size: Option<u32>,
        pub declared_crc: Option<u32>,
        pub flags: u16,
        pub method: Option<u16>,
    }

    impl File {
        pub fn new(name: &str, content: &[u8]) -> File {
            File {
                name: name.to_string(),
                content: content.to_vec(),
                deflate: true,
                declared_size: None,
                declared_crc: None,
                flags: 1 << 11,
                method: None,
            }
        }

        pub fn stored(name: &str, content: &[u8]) -> File {
            File {
                deflate: false,
                ..File::new(name, content)
            }
        }
    }

    /// An archive of `files`, in order.
    pub fn archive(files: &[File]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut directory = Vec::new();
        for file in files {
            let is_directory = file.name.ends_with('/');
            let data = if file.deflate && !is_directory {
                miniz_oxide::deflate::compress_to_vec(&file.content, 6)
            } else {
                file.content.clone()
            };
            let method = file.method.unwrap_or(if file.deflate && !is_directory {
                METHOD_DEFLATED
            } else {
                METHOD_STORED
            });
            let crc = file.declared_crc.unwrap_or_else(|| crc32(&file.content));
            let size = file.declared_size.unwrap_or(file.content.len() as u32);
            let offset = out.len() as u32;
            let mut common = Vec::new();
            common.extend_from_slice(&20u16.to_le_bytes()); // version needed
            common.extend_from_slice(&file.flags.to_le_bytes());
            common.extend_from_slice(&method.to_le_bytes());
            common.extend_from_slice(&[0, 0, 0x21, 0]); // time, date
            common.extend_from_slice(&crc.to_le_bytes());
            common.extend_from_slice(&(data.len() as u32).to_le_bytes());
            common.extend_from_slice(&size.to_le_bytes());
            common.extend_from_slice(&(file.name.len() as u16).to_le_bytes());
            common.extend_from_slice(&0u16.to_le_bytes()); // extra
            out.extend_from_slice(&LOCAL_SIGNATURE.to_le_bytes());
            out.extend_from_slice(&common);
            out.extend_from_slice(file.name.as_bytes());
            out.extend_from_slice(&data);
            directory.extend_from_slice(&CENTRAL_SIGNATURE.to_le_bytes());
            directory.extend_from_slice(&20u16.to_le_bytes()); // version made by
            directory.extend_from_slice(&common);
            directory.extend_from_slice(&[0u8; 2]); // comment
            directory.extend_from_slice(&[0u8; 2]); // disk
            directory.extend_from_slice(&[0u8; 2]); // internal attributes
            directory.extend_from_slice(&[0u8; 4]); // external attributes
            directory.extend_from_slice(&offset.to_le_bytes());
            directory.extend_from_slice(file.name.as_bytes());
        }
        let directory_offset = out.len() as u32;
        out.extend_from_slice(&directory);
        out.extend_from_slice(&EOCD_SIGNATURE.to_le_bytes());
        out.extend_from_slice(&[0u8; 4]); // disks
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(directory.len() as u32).to_le_bytes());
        out.extend_from_slice(&directory_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{
        testkit::{archive, File},
        *,
    };

    const LIMITS: Limits = Limits {
        max_entries: 100,
        max_total_bytes: 1024 * 1024,
        max_file_bytes: 512 * 1024,
    };

    fn open(bytes: &[u8]) -> Result<Archive<'_>, ZipError> {
        Archive::open(bytes, LIMITS)
    }

    #[test]
    fn checksums() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(
            crc32(b"The quick brown fox jumps over the lazy dog"),
            0x414F_A339
        );
    }

    #[test]
    fn files_stored_and_deflated_are_read() {
        let text = "body { color: red }\n".repeat(200);
        let bytes = archive(&[
            File::new("manifest.json", b"{\"name\": \"x\"}"),
            File::new("css/", b""),
            File::new("css/style.css", text.as_bytes()),
            File::stored("icons/16.png", &[0x89, b'P', b'N', b'G', 0, 1, 2, 3]),
            File::new("_locales/ru/messages.json", "{\"имя\": 1}".as_bytes()),
            File::new("empty.txt", b""),
        ]);
        let archive = open(&bytes).unwrap();
        let listed: Vec<(&str, bool, u64)> = archive
            .entries()
            .iter()
            .map(|entry| (entry.name.as_str(), entry.is_directory, entry.size))
            .collect();
        assert_eq!(
            listed,
            [
                ("manifest.json", false, 13),
                ("css/", true, 0),
                ("css/style.css", false, text.len() as u64),
                ("icons/16.png", false, 8),
                ("_locales/ru/messages.json", false, 13),
                ("empty.txt", false, 0),
            ]
        );
        assert_eq!(
            archive.read(&archive.entries()[0]).unwrap(),
            b"{\"name\": \"x\"}"
        );
        assert_eq!(
            archive.read(&archive.entries()[2]).unwrap(),
            text.as_bytes()
        );
        assert_eq!(
            archive.read(&archive.entries()[3]).unwrap()[..4],
            [0x89, b'P', b'N', b'G']
        );
        assert!(archive.read(&archive.entries()[1]).unwrap().is_empty());
        assert!(archive.read(&archive.entries()[5]).unwrap().is_empty());
        // The deflated text really was deflated.
        assert!(bytes.len() < text.len());
    }

    #[test]
    fn an_archive_after_other_data_and_with_a_comment() {
        // A package may carry a header in front of the archive; offsets are
        // then counted from the start of the archive, which the caller cuts
        // out. A comment at the end is the archive's own.
        let mut bytes = archive(&[File::new("a.txt", b"hello")]);
        let comment = b"made by a test";
        let length = bytes.len();
        bytes[length - 2..].copy_from_slice(&(comment.len() as u16).to_le_bytes());
        bytes.extend_from_slice(comment);
        let archive = open(&bytes).unwrap();
        assert_eq!(archive.read(&archive.entries()[0]).unwrap(), b"hello");
    }

    #[test]
    fn what_is_not_an_archive() {
        assert_eq!(open(b"").err(), Some(ZipError::NotAnArchive));
        assert_eq!(
            open(b"PK\x03\x04 but nothing more").err(),
            Some(ZipError::NotAnArchive)
        );
        assert_eq!(open(&[0u8; 4096]).err(), Some(ZipError::NotAnArchive));
        let mut bytes = archive(&[File::new("a.txt", b"hello")]);
        // Cut short: the end record is gone.
        bytes.truncate(bytes.len() - 5);
        assert_eq!(open(&bytes).err(), Some(ZipError::NotAnArchive));
    }

    #[test]
    fn numbers_that_do_not_fit_the_file_are_refused() {
        let good = archive(&[File::new("a.txt", b"hello"), File::new("b.txt", b"world")]);
        let eocd = good.len() - EOCD_LEN;
        // The directory is said to begin beyond the file, to be larger than
        // it is, to hold more entries than it does.
        for (offset, value) in [(16usize, 0x00FF_FFFFu32), (12, 0x00FF_FFFF)] {
            let mut bytes = good.clone();
            bytes[eocd + offset..eocd + offset + 4].copy_from_slice(&value.to_le_bytes());
            assert!(
                matches!(open(&bytes), Err(ZipError::Damaged(_))),
                "{offset}"
            );
        }
        let mut bytes = good.clone();
        bytes[eocd + 8..eocd + 10].copy_from_slice(&3u16.to_le_bytes());
        bytes[eocd + 10..eocd + 12].copy_from_slice(&3u16.to_le_bytes());
        assert!(matches!(open(&bytes), Err(ZipError::Damaged(_))));
        // A file is said to lie beyond the archive.
        let directory = u32_at(&good, eocd + 16).unwrap() as usize;
        let mut bytes = good.clone();
        bytes[directory + 42..directory + 46].copy_from_slice(&0x00FF_FFFFu32.to_le_bytes());
        let archive = open(&bytes).unwrap();
        assert!(matches!(
            archive.read(&archive.entries()[0]),
            Err(ZipError::Damaged(_))
        ));
        // ...or to be longer than what is there.
        let mut bytes = good.clone();
        bytes[directory + 20..directory + 24].copy_from_slice(&0x00FF_FFFFu32.to_le_bytes());
        assert!(matches!(open(&bytes), Err(ZipError::Damaged(_))));
        // The second file is still readable from the good archive.
        let archive = open(&good).unwrap();
        assert_eq!(archive.read(&archive.entries()[1]).unwrap(), b"world");
    }

    #[test]
    fn files_cannot_share_their_data_or_be_packed_larger_than_they_are() {
        // Many entries over one stream that unpacks to nothing: each read
        // would inflate all of it again. The directory is refused.
        let stream: Vec<u8> = [0u8, 0, 0, 0xFF, 0xFF]
            .repeat(4000)
            .into_iter()
            .chain([3, 0])
            .collect();
        let shared = File {
            method: Some(METHOD_DEFLATED),
            declared_size: Some(0),
            declared_crc: Some(0),
            ..File::stored("a.js", &stream)
        };
        let one = archive(std::slice::from_ref(&shared));
        assert!(matches!(open(&one), Err(ZipError::Damaged(_))));
        // The same data named by two entries: more packed data than file.
        let big = vec![7u8; 4096];
        let good = archive(&[File::stored("a.bin", &big), File::stored("b.bin", b"x")]);
        let eocd = good.len() - 22;
        let directory = u32_at(&good, eocd + 16).unwrap() as usize;
        let second = directory + 46 + "a.bin".len();
        let mut bytes = good.clone();
        // The second entry points at the first one's data, 20 times over
        // would not fit; here its packed size alone exceeds what is left.
        bytes[second + 20..second + 24].copy_from_slice(&(good.len() as u32).to_le_bytes());
        bytes[second + 24..second + 28].copy_from_slice(&(good.len() as u32).to_le_bytes());
        assert!(matches!(open(&bytes), Err(ZipError::Damaged(_))));
        assert!(open(&good).is_ok());
    }

    #[test]
    fn a_file_that_is_not_what_its_entry_says_is_refused() {
        let wrong_crc = File {
            declared_crc: Some(0xDEAD_BEEF),
            ..File::new("a.txt", b"hello")
        };
        // Declares less than it unpacks to: unpacking stops at the limit.
        let grows = File {
            declared_size: Some(10),
            ..File::new("bomb.txt", &vec![b'a'; 100_000])
        };
        // Declares more than it unpacks to.
        let shrinks = File {
            declared_size: Some(100),
            ..File::new("short.txt", b"hello")
        };
        let garbage = File {
            method: Some(METHOD_DEFLATED),
            ..File::stored("garbage.bin", &[0xFF; 64])
        };
        for file in [wrong_crc, grows, shrinks, garbage] {
            let bytes = archive(std::slice::from_ref(&file));
            let outcome = open(&bytes).and_then(|archive| archive.read(&archive.entries()[0]));
            assert!(
                matches!(outcome, Err(ZipError::Damaged(_))),
                "{}: {outcome:?}",
                file.name
            );
        }
    }

    #[test]
    fn limits_hold() {
        let many: Vec<File> = (0..=LIMITS.max_entries)
            .map(|index| File::new(&format!("f{index}.txt"), b"x"))
            .collect();
        assert_eq!(
            open(&archive(&many)).err(),
            Some(ZipError::TooManyEntries(LIMITS.max_entries))
        );
        // One file over the limit for a file; several over the limit for all.
        // Highly compressible: the archives themselves are small.
        let big = vec![0u8; LIMITS.max_file_bytes as usize + 1];
        assert_eq!(
            open(&archive(&[File::new("big.bin", &big)])).err(),
            Some(ZipError::TooLarge(LIMITS.max_file_bytes))
        );
        let part = vec![0u8; 400 * 1024];
        let files: Vec<File> = (0..3)
            .map(|index| File::new(&format!("p{index}"), &part))
            .collect();
        let bytes = archive(&files);
        assert!(bytes.len() < 16 * 1024);
        assert_eq!(
            open(&bytes).err(),
            Some(ZipError::TooLarge(LIMITS.max_total_bytes))
        );
        assert!(open(&archive(&files[..2])).is_ok());
    }

    #[test]
    fn what_is_not_supported_is_named() {
        let encrypted = File {
            flags: FLAG_ENCRYPTED,
            ..File::new("a.txt", b"secret")
        };
        assert_eq!(
            open(&archive(&[encrypted])).err(),
            Some(ZipError::Unsupported("encryption"))
        );
        let other_method = File {
            method: Some(12),
            ..File::stored("a.bz2", b"BZh")
        };
        assert!(matches!(
            open(&archive(&[other_method])),
            Err(ZipError::Unsupported(
                "a compression method other than deflate"
            ))
        ));
        let mut bytes = archive(&[File::new("a.txt", b"x")]);
        // A name in some other encoding.
        let name_at = bytes
            .windows(5)
            .position(|window| window == b"a.txt")
            .unwrap();
        bytes[name_at] = 0xFF;
        let directory_name = bytes
            .windows(5)
            .rposition(|window| window == b"a.txt")
            .unwrap();
        bytes[directory_name] = 0xFF;
        assert!(matches!(open(&bytes), Err(ZipError::Unsupported(_))));
    }

    #[test]
    fn forged_entry_count_and_mismatched_stored_size_are_refused() {
        // Minimal 22-byte EOCD claiming 100 entries with a 0-byte directory.
        let mut eocd = [0u8; EOCD_LEN];
        eocd[0..4].copy_from_slice(&EOCD_SIGNATURE.to_le_bytes());
        eocd[8..10].copy_from_slice(&100u16.to_le_bytes());
        eocd[10..12].copy_from_slice(&100u16.to_le_bytes());
        assert_eq!(
            open(&eocd).err(),
            Some(ZipError::Damaged("the directory does not fit the file"))
        );

        // Stored entry declaring a different uncompressed size than its data.
        let bad_stored = File {
            declared_size: Some(10),
            ..File::stored("raw.bin", b"hello")
        };
        assert_eq!(
            open(&archive(&[bad_stored])).err(),
            Some(ZipError::Damaged(
                "a stored file is not of the size its entry says"
            ))
        );
    }

    #[test]
    fn eocd_scan_tolerates_fake_signature_in_comment_and_accepts_data_descriptor_flag() {
        let mut bytes = archive(&[File {
            flags: (1 << 11) | (1 << 3),
            ..File::new("desc.txt", b"descriptor payload")
        }]);
        let mut comment = b"prefix ".to_vec();
        comment.extend_from_slice(&EOCD_SIGNATURE.to_le_bytes());
        comment.extend_from_slice(&[0u8; EOCD_LEN - 4]);
        comment.extend_from_slice(b" tail");
        let len = bytes.len();
        bytes[len - 2..].copy_from_slice(&(comment.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&comment);
        let parsed = open(&bytes).unwrap();
        assert_eq!(
            parsed.read(&parsed.entries()[0]).unwrap(),
            b"descriptor payload"
        );
    }

    #[test]
    fn zip64_sentinel_values_in_eocd_and_entries_are_rejected() {
        let good = archive(&[File::new("a.txt", b"hello")]);
        let eocd = good.len() - EOCD_LEN;
        let mut bad_eocd = good.clone();
        bad_eocd[eocd + 12..eocd + 16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            open(&bad_eocd).err(),
            Some(ZipError::Unsupported("the ZIP64 format"))
        );
        let directory = u32_at(&good, eocd + 16).unwrap() as usize;
        let mut bad_entry = good;
        bad_entry[directory + 24..directory + 28].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            open(&bad_entry).err(),
            Some(ZipError::Unsupported("the ZIP64 format"))
        );
    }

    #[test]
    fn multi_disk_eocd_and_bad_central_signature_are_rejected() {
        let good = archive(&[File::new("a.txt", b"hello")]);
        let eocd = good.len() - EOCD_LEN;
        let mut multi_disk = good.clone();
        multi_disk[eocd + 4..eocd + 6].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(
            open(&multi_disk).err(),
            Some(ZipError::Unsupported("an archive in several parts"))
        );
        let mut mismatched_counts = good.clone();
        mismatched_counts[eocd + 8..eocd + 10].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(
            open(&mismatched_counts).err(),
            Some(ZipError::Unsupported("an archive in several parts"))
        );
        let directory = u32_at(&good, eocd + 16).unwrap() as usize;
        let mut bad_sig = good;
        bad_sig[directory..directory + 4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        assert_eq!(
            open(&bad_sig).err(),
            Some(ZipError::Damaged("an entry of the directory is not one"))
        );
    }

    #[test]
    fn eocd_with_maximum_comment_length_still_opens() {
        let mut bytes = archive(&[File::stored("note.txt", b"ok")]);
        let comment = vec![b'c'; usize::from(u16::MAX)];
        let len = bytes.len();
        bytes[len - 2..].copy_from_slice(&u16::MAX.to_le_bytes());
        bytes.extend_from_slice(&comment);
        let parsed = open(&bytes).unwrap();
        assert_eq!(parsed.read(&parsed.entries()[0]).unwrap(), b"ok");
    }
}
