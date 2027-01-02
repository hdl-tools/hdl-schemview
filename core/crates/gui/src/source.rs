//! A source file as a pane shows it, and where a place in that text is in the file.
//!
//! A place is a **1-based line and a 1-based column in UTF-16 units**, which is what a
//! browser counts in. The model has byte offsets and byte columns, so both are converted
//! here, against the bytes that were read: the text shown can't tell how many bytes a
//! character took up if it was not valid UTF-8.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use anyhow::{Context, Result};
use svxprobe_model::{line_starts, Design};

use crate::pick_source_path;

/// Maximum number of source files kept decoded in memory per session (#427).
pub(crate) const SOURCE_CACHE_CAP: usize = 16;

/// Lazy, bounded-LRU cache of [`Source`] handles (#427).
///
/// Replaces the eager `HashMap<u32, Arc<Source>>` that allocated one entry per file in
/// `Design::files()` at load time (10K+ files on large SoCs) and retained every opened
/// file's bytes forever. Entries are created on demand from `Design::file(id)` and
/// evicted LRU once more than `cap` files are resident; [`Source::read`] runs outside
/// the cache mutex so slow I/O never blocks other files or session queries.
pub(crate) struct SourceCache {
    src_root: PathBuf,
    cap: usize,
    /// Ordered oldest (front) → most-recently-used (back). `cap` is tiny (16), so a
    /// `VecDeque` scan is faster and smaller than a hash-indexed doubly-linked list.
    lru: Mutex<VecDeque<(u32, Arc<Source>)>>,
}

impl SourceCache {
    pub(crate) fn new(src_root: &Path) -> Self {
        Self::with_capacity(src_root, SOURCE_CACHE_CAP)
    }

    pub(crate) fn with_capacity(src_root: &Path, cap: usize) -> Self {
        Self {
            src_root: src_root.to_path_buf(),
            cap: cap.max(1),
            lru: Mutex::new(VecDeque::with_capacity(cap.min(SOURCE_CACHE_CAP))),
        }
    }

    /// Return the cached [`Source`] for `file`, or lazily construct one from `design`
    /// and insert it at MRU (evicting the LRU entry if over capacity).
    pub(crate) fn get_or_create(&self, design: &Design, file: u32) -> Result<Arc<Source>> {
        let mut lru = self.lru.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pos) = lru.iter().position(|&(id, _)| id == file) {
            let entry = lru.remove(pos).unwrap();
            let src = Arc::clone(&entry.1);
            lru.push_back(entry);
            return Ok(src);
        }
        let f = design
            .file(file)
            .with_context(|| format!("unknown file id {file}"))?;
        let src = Arc::new(Source::new(&self.src_root, f.path));
        if lru.len() >= self.cap {
            lru.pop_front();
        }
        lru.push_back((file, Arc::clone(&src)));
        Ok(src)
    }

    /// Number of currently cached `Source` entries (for tests).
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.lru
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// A source file of the model. It is apart from the session, so that reading it (from a
/// slow network share, say) does not keep the session busy (#337).
pub struct Source {
    src_root: PathBuf,
    path: String,
    /// Kept once read. The model describes the file as it was when the design was loaded,
    /// so a place in the text must not move when somebody edits the file later.
    text: OnceLock<SourceText>,
}

impl Source {
    pub(crate) fn new(src_root: &Path, path: &str) -> Self {
        Source {
            src_root: src_root.to_path_buf(),
            path: path.to_string(),
            text: OnceLock::new(),
        }
    }

    /// The file's text, with U+FFFD for whatever is not UTF-8. Only the first call that
    /// succeeds reads the file.
    pub fn read(&self) -> Result<String> {
        if self.text.get().is_none() {
            let text = SourceText::new(self.read_bytes()?);
            let _ = self.text.set(text); // or keep what another thread has just read
        }
        self.text().map(SourceText::decode)
    }

    /// The text that [`read`](Self::read) returned. Reads nothing itself.
    pub(crate) fn text(&self) -> Result<&SourceText> {
        let text = self.text.get();
        text.with_context(|| format!("source file {} has not been read", self.path))
    }

    fn read_bytes(&self) -> Result<Vec<u8>> {
        let full = pick_source_path(&self.src_root, Path::new(&self.path), |p| p.exists());
        let context = || format!("reading {}", full.display());
        // Checked before opening: opening a named pipe waits for a writer that may never
        // come. `metadata` follows symlinks.
        let meta = std::fs::metadata(&full).with_context(context)?;
        anyhow::ensure!(meta.is_file(), "{} is not a regular file", full.display());
        std::fs::read(&full).with_context(context)
    }
}

pub(crate) struct SourceText {
    bytes: Vec<u8>,
    /// Byte offset of each line.
    line_starts: Vec<usize>,
    /// For each character that is not ASCII, where it ends and by how much the bytes up to
    /// there outnumber the UTF-16 units. A name's column is then a lookup, however long the line.
    surplus: Vec<(usize, usize)>,
}

impl SourceText {
    fn new(bytes: Vec<u8>) -> Self {
        let line_starts = line_starts(&bytes);
        let surplus = surplus(&bytes);
        SourceText {
            bytes,
            line_starts,
            surplus,
        }
    }

    fn decode(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    /// The bytes from the start of `line` on.
    fn tail(&self, line: u32) -> Option<(usize, &[u8])> {
        let start = *self.line_starts.get((line as usize).checked_sub(1)?)?;
        Some((start, &self.bytes[start..]))
    }

    /// The byte offset of a place in the text. A column past the end of the line is the
    /// end of the line; `None` if there is no such line.
    pub(crate) fn offset_at(&self, line: u32, col: u32) -> Option<usize> {
        let (mut offset, rest) = self.tail(line)?;
        let mut units = (col as usize).saturating_sub(1);
        for chunk in rest.utf8_chunks() {
            for c in chunk.valid().chars() {
                if units < c.len_utf16() || matches!(c, '\r' | '\n') {
                    return Some(offset);
                }
                units -= c.len_utf16();
                offset += c.len_utf8();
            }
            // Shown as a single U+FFFD, however many bytes it is.
            if !chunk.invalid().is_empty() {
                if units == 0 {
                    return Some(offset);
                }
                units -= 1;
                offset += chunk.invalid().len();
            }
        }
        Some(offset)
    }

    /// The column and length in the text of `len` bytes at the byte column `col`. `None`
    /// if the file has no such place, because it is not the one the model was made from.
    pub(crate) fn columns(&self, line: u32, col: u32, len: u32) -> Option<(u32, u32)> {
        let line = *self.line_starts.get((line as usize).checked_sub(1)?)?;
        let start = line + (col as usize).checked_sub(1)?;
        let end = start + len as usize;
        (end <= self.bytes.len()).then(|| {
            let units = |from, to| (self.units(to) - self.units(from)) as u32;
            (units(line, start) + 1, units(start, end))
        })
    }

    /// How many UTF-16 units the first `offset` bytes have once decoded.
    fn units(&self, offset: usize) -> usize {
        let wide = self.surplus.partition_point(|&(end, _)| end <= offset);
        offset - wide.checked_sub(1).map_or(0, |i| self.surplus[i].1)
    }
}

/// [`SourceText::surplus`]. A part of a character that is not UTF-8 is one U+FFFD.
fn surplus(bytes: &[u8]) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let (mut at, mut surplus) = (0, 0);
    for chunk in bytes.utf8_chunks() {
        let valid = chunk.valid();
        for (i, c) in valid.char_indices().filter(|(_, c)| !c.is_ascii()) {
            surplus += c.len_utf8() - c.len_utf16();
            found.push((at + i + c.len_utf8(), surplus));
        }
        at += valid.len();
        if !chunk.invalid().is_empty() {
            at += chunk.invalid().len();
            surplus += chunk.invalid().len() - 1;
            found.push((at, surplus));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every place in `bytes` as (line, column), with the character that a browser finds
    /// there in the decoded text.
    fn places(bytes: &[u8]) -> Vec<(u32, u32, char)> {
        let text = String::from_utf8_lossy(bytes);
        let (mut line, mut col) = (1, 1);
        let mut chars = text.chars().peekable();
        let mut places = Vec::new();
        while let Some(c) = chars.next() {
            places.push((line, col, c));
            col += c.len_utf16() as u32;
            if matches!(c, '\r' | '\n') {
                chars.next_if(|&next| matches!(next, '\r' | '\n') && next != c);
                (line, col) = (line + 1, 1);
            }
        }
        places
    }

    #[test]
    fn a_place_in_the_text_is_the_same_character_in_the_file() {
        let texts: [&[u8]; 8] = [
            b"",
            b"ab\ncd\r\nef\rgh\n\n\n\rij\r\r\nk",
            "\u{feff}\u{a9} a\n\u{1f600}b\u{e9}\r\nc".as_bytes(),
            "a\u{2028}b\u{2029}c\u{85}d\x0be\x0cf\0g\nh".as_bytes(),
            b"\xa9 Andr\xe9\ncaf\xe9\r\n\xe9",     // Latin-1
            b"a\xe9\xb1b\xf0\x9f\x98c\xe9\xb1\nd", // a part of a character is one U+FFFD
            b"\xff\xfea\0\n\0\xf0",
            b"\xed\xa0\x80\xc0\x80x\n\xe9\r\xe9",
        ];
        for bytes in texts {
            let text = SourceText::new(bytes.to_vec());
            let mut end = 0;
            for (line, col, c) in places(bytes) {
                let at = text.offset_at(line, col).unwrap();
                let decoded = String::from_utf8_lossy(&bytes[at..]).chars().next();
                assert_eq!(decoded, Some(c), "{line}:{col} of {bytes:x?}");
                // The next place, or the one after it if a line end is a pair.
                assert!((end..=end + 1).contains(&at), "{line}:{col} of {bytes:x?}");
                let size = if c == '\u{fffd}' {
                    bytes[at..].utf8_chunks().next().unwrap().invalid().len()
                } else {
                    c.len_utf8()
                };
                end = at + size;
            }
        }
    }

    #[test]
    fn a_place_outside_the_text() {
        let text = SourceText::new("a\u{1f600}b\r\n\r\nc".into());
        assert_eq!(text.offset_at(1, 3), Some(1), "inside a surrogate pair");
        assert_eq!(text.offset_at(1, 5), Some(6), "the end of the line");
        assert_eq!(text.offset_at(1, 9), Some(6), "past the end of the line");
        assert_eq!(text.offset_at(2, 3), Some(8), "past an empty line");
        assert_eq!(text.offset_at(3, 9), Some(11), "past the end of the file");
        assert_eq!(text.offset_at(4, 1), None);
        assert_eq!(text.offset_at(0, 1), None);
    }

    #[test]
    fn byte_columns_become_columns_of_the_text() {
        let text = SourceText::new(b"x\n\xc3\xa9\xe9 ab\xf0\x9f\x98\x80c d".to_vec());
        assert_eq!(text.columns(1, 1, 1), Some((1, 1)));
        assert_eq!(text.columns(2, 5, 2), Some((4, 2)));
        assert_eq!(text.columns(2, 5, 7), Some((4, 5)));
        assert_eq!(text.columns(2, 13, 1), Some((10, 1)));
        // The model was made from another file.
        assert_eq!(text.columns(2, 13, 2), None);
        assert_eq!(text.columns(2, 30, 1), None);
        assert_eq!(text.columns(3, 1, 1), None);
        assert_eq!(text.columns(0, 0, 1), None);
    }

    /// Generated code can have all of a module's names on one line. Counting up to each
    /// from the start of the line took a minute for this one.
    #[test]
    fn the_columns_of_a_long_line_are_found_quickly() {
        let text = SourceText::new("\u{e9}+a,".repeat(200_000).into());
        let started = std::time::Instant::now();
        for i in 0..200_000 {
            assert_eq!(text.columns(1, i * 5 + 4, 1), Some((i * 4 + 3, 1)));
        }
        assert!(started.elapsed().as_secs() < 5);
    }
}
