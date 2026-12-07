//! Shrinking DAW saves on the backup without changing what they are.
//!
//! A Bitwig save is mostly an uncompressed document (Solomon's 10.5 MB "neon rmx 40" is 8.5 MB of it, which zip
//! shrinks to 0.6 MB), and an FL save is much the same, so saves are the biggest thing a backup copies that shrinks a
//! lot. The zip format already deflates them (`pack`). In plain folders, on Windows, each new copy of such a file is
//! marked for the drive's own compression (NTFS's "Compress contents to save disk space"), which keeps it an ordinary
//! file: Explorer, a DAW and a restore read it exactly as it was, and the check reads it back the same way. Measured on
//! his saves (Dec 2026), a Bitwig save takes about a third of its size this way.
//!
//! Only a help: a drive that can't (exFAT, FAT32, a network share, a Mac or Linux drive) keeps the copy as usual, and
//! nothing else changes. Sounds (WAV, FLAC, multisamples, sample libraries) barely shrink, so they're left as they are.

use std::fs::File;

use mo_formats::paths::has_extension;
use mo_formats::{bitwig, fl};
use mo_space::size::is_sound;

/// Smaller files take little room anyway: the drive compresses in 64 KB pieces.
const SHRINK_FROM: u64 = 64 << 10;

/// Whether a file is worth shrinking on the backup: a Bitwig or FL save (any size: big saves are the point), or
/// anything else that isn't a sound (presets, MIDI, settings), from 64 KB up.
pub fn shrinks(path: &str, size: u64) -> bool {
    if size < SHRINK_FROM {
        return false;
    }
    if is_save(path) {
        return true;
    }
    // A Bitwig multisample is a zip of WAVs: a sound.
    !is_sound(path, size) && !has_extension(path, &["multisample"])
}

/// Whether a file is a Bitwig or FL save: big ones shrink a lot too, though a big file otherwise counts as a sound.
pub fn is_save(path: &str) -> bool {
    has_extension(path, &bitwig::EXTENSIONS) || has_extension(path, &fl::EXTENSIONS)
}

/// Asks the drive to compress a new, still empty, file as it's written. False when it can't (see the module notes).
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn compress(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_COMPRESSION;
    // COMPRESSION_FORMAT_DEFAULT: the drive's usual way (LZNT1 on NTFS).
    let format: u16 = 1;
    let mut returned: u32 = 0;
    // SAFETY: the handle is the open file's own, alive for the call; the input is a u16 two bytes long, as
    // FSCTL_SET_COMPRESSION takes; there's no output, and no OVERLAPPED (the file isn't opened for that).
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_COMPRESSION,
            std::ptr::from_ref(&format).cast(),
            2,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    ok != 0
}

/// Only Windows drives are asked (see the module notes).
#[cfg(not(windows))]
pub(crate) fn compress(_file: &File) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_shrink_and_sounds_stay_as_they_are() {
        let mb = 1 << 20;
        // A big save still shrinks, though a big file otherwise counts as a sound.
        assert!(shrinks(r"K:\Projects\TEKA TEK\TEKA TEK dubstep 24.bwproject", 45 * mb));
        assert!(shrinks(r"I:\FL\Projects\blue funk.FLP", 20 * mb));
        assert!(shrinks("/music/Presets/Pad.bwpreset", 200 << 10));
        assert!(!shrinks(r"K:\Projects\garage roar\samples\kick.wav", 2 * mb));
        assert!(!shrinks(r"K:\Projects\garage roar\multi-samples\Chh 1 Select.multisample", 11 * mb));
        assert!(!shrinks(r"K:\Projects\stems.zip", 40 * mb));
        // Too small to be worth it.
        assert!(!shrinks(r"K:\Projects\a\a.bwproject", 60 << 10));
    }
}
