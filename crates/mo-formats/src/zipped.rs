//! Taking a file out of a project's zip without trusting the size the zip gives it.

use std::io::Read;

/// The most a file in a project's zip may hold: far above any song's XML or plugin state. A damaged or made-up zip
/// can say a small file unpacks to gigabytes, and the app would close when it ran out of memory.
pub const MOST: u64 = 256 * 1024 * 1024;

/// A file's bytes from the zip, or none when they don't come out whole or come to more than [`MOST`].
pub fn read_whole(entry: impl Read) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    entry.take(MOST + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 <= MOST).then_some(data)
}

/// The most memory reading a project's XML may ask for at once: a real Live set of 245 MB needs about 1.5 GB.
const MOST_XML_MEMORY: usize = 2 << 30;

/// Whether reading this XML would ask for more memory than any real project needs ([`MOST_XML_MEMORY`]). roxmltree sets
/// its room aside before it reads anything: 80 bytes for every `<` and 72 for every `=` in the text. A file of a few
/// hundred KB can unpack to 256 MB of them, and the app would end when the system had no 18 GB to give (nothing can
/// catch that).
pub fn too_much_xml(text: &str) -> bool {
    xml_memory(text, MOST_XML_MEMORY) > MOST_XML_MEMORY
}

/// The memory roxmltree sets aside for `text`, in bytes; 0 for one too short to need more than `most` whatever it holds
/// (nearly every project, so its text isn't looked through for this).
fn xml_memory(text: &str, most: usize) -> usize {
    const NODE: usize = 80;
    const ATTRIBUTE: usize = 72;
    if text.len() <= most / NODE {
        return 0;
    }
    text.bytes()
        .map(|b| match b {
            b'<' => NODE,
            b'=' => ATTRIBUTE,
            _ => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_that_would_ask_for_too_much_memory_is_known_before_it_is_read() {
        assert_eq!(xml_memory("<a b=\"1\"/>", 1000), 0, "too short to matter");
        assert_eq!(xml_memory("<a b=\"1\"/><c/>", 1000), 232);
        // 40 MB of equals signs would ask for 2.9 GB; as much ordinary text asks for next to nothing.
        assert!(too_much_xml(&"=".repeat(40 << 20)));
        assert!(!too_much_xml(&"a".repeat(40 << 20)));
    }

    #[test]
    fn a_file_bigger_than_the_most_is_left_out() {
        assert_eq!(read_whole(&b"state"[..]).as_deref(), Some(&b"state"[..]));
        assert!(read_whole(std::io::repeat(0)).is_none(), "it stops just past the most");
    }
}
