//! Whether a save looks spoilt: a crash or a power cut can leave a save at its full size with nothing but zeros in it, or
//! with bytes that aren't the DAW's. The copy on the backup may then be the last good one, so it's kept whatever its
//! size when such a save takes its place (the whole-app review of 22 Dec, ZA#3).

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// How much of a file's beginning is looked at.
pub(crate) const HEAD: usize = 4096;

/// The beginning of anything that can be read, up to [`HEAD`] bytes.
pub(crate) fn head(from: impl Read) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(HEAD);
    from.take(HEAD as u64).read_to_end(&mut out)?;
    Ok(out)
}

/// The beginning of a file.
pub(crate) fn head_of(path: &Path) -> io::Result<Vec<u8>> {
    head(File::open(path)?)
}

/// Whether the save named `name`, which now begins with `new`, looks spoilt beside its copy on the backup, which begins
/// with `old`: nothing but zeros where there was something, or it no longer begins as its DAW writes it and the old one
/// does. Files that aren't a DAW's saves are only looked at for zeros.
pub(crate) fn looks_spoilt(name: &Path, new: &[u8], old: &[u8]) -> bool {
    let zeros = |b: &[u8]| !b.is_empty() && b.iter().all(|&b| b == 0);
    if zeros(new) && !zeros(old) {
        return true;
    }
    begins_as_its_daw_writes(name, old) == Some(true) && begins_as_its_daw_writes(name, new) == Some(false)
}

/// Whether a file is a DAW's save, by its name.
pub(crate) fn is_save(name: &Path) -> bool {
    begins_as_its_daw_writes(name, b"").is_some()
}

/// Whether a save begins as its DAW writes it; `None` for a file that isn't a save this knows.
fn begins_as_its_daw_writes(name: &Path, head: &[u8]) -> Option<bool> {
    let extension = name.extension()?.to_string_lossy().to_lowercase();
    match extension.as_str() {
        "flp" => Some(head.starts_with(b"FLhd")),
        "bwproject" => Some(head.starts_with(b"BtWg")),
        // Zipped (gzip) as Live writes it, or plain XML as some tools leave it.
        "als" => {
            let text = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
            Some(head.starts_with(&[0x1f, 0x8b]) || text.trim_ascii_start().starts_with(b"<"))
        }
        "song" => Some(head.starts_with(b"PK")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_of_zeros_or_of_another_kind_looks_spoilt() {
        let flp = Path::new("Song.flp");
        assert!(looks_spoilt(flp, &[0; 64], b"FLhd1234"));
        assert!(looks_spoilt(flp, b"garbage!", b"FLhd1234"));
        assert!(!looks_spoilt(flp, b"FLhd9999", b"FLhd1234"));
        // The old one didn't begin that way either: nothing to say.
        assert!(!looks_spoilt(flp, b"garbage!", b"rubbish"));
        assert!(looks_spoilt(Path::new("A.bwproject"), b"\0\0\0\0", b"BtWg0003"));
        assert!(!looks_spoilt(Path::new("A.als"), b"\xEF\xBB\xBF<?xml", &[0x1f, 0x8b, 8]));
        assert!(looks_spoilt(Path::new("A.song"), b"<xml", b"PK\x03\x04"));
        // Another kind of file: only zeros count, and an empty one is caught by its size.
        assert!(!looks_spoilt(Path::new("a.mid"), b"other", b"MThd"));
        assert!(looks_spoilt(Path::new("a.mid"), &[0; 9], b"MThd"));
        assert!(!looks_spoilt(Path::new("a.mid"), b"", b"MThd"));
    }
}
