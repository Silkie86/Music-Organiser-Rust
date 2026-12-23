//! Sound files: reading them into samples, and writing WAV files (for kit exports and edited copies). [`edit`] makes
//! light edits to a sound read whole, and [`hits`] finds where its hits are.
//!
//! WAV (PCM, float, and the Microsoft and IMA ADPCM kinds older packs use) and AIFF are read here, byte for byte as the C# app's `Sounds/AudioFile.cs` reads them, with the notes some
//! sample packs keep inside them (an ACID chunk's tempo and loop flag, a sampler chunk's root note). MP3, FLAC, M4A,
//! OGG and AAC are decoded with symphonia, on every system. [`play::Player`] plays one sound at a time through the
//! output chosen, and carries on when that output goes and comes back.
//!
//! Every read is bounded: a damaged or cut-short file gives an error or the part that's there, never a crash.

mod adpcm;
pub mod dsp;
pub mod edit;
#[cfg(feature = "gm")]
pub mod gm;
pub mod hits;
mod other;
mod parts;
#[cfg(feature = "play")]
pub mod play;
mod read;
pub mod record;
#[cfg(feature = "stretch")]
pub mod stretch;
pub mod trim;
mod wma;
mod write;

pub use other::OTHER_EXTENSIONS;
pub use read::{
    EMPTY_FILE, MAX_SECONDS, OGG_IN_WAV, can_read_from, frame_at, read, read_from, read_parts, read_parts_from,
    read_span, reads_exactly,
};
pub use wma::WMA_EXTENSIONS;
pub use write::{write_wav, write_wav_with_root};

/// Which files this reader can read, as a number: raise it by one whenever it learns to read files it couldn't
/// before (a new kind, or a fix that turns an error into sound). The sound library notes the number its unread
/// sounds were last tried with, and tries just those again when this one is higher: files read fine before are left.
///
/// 1: up to November 2026. 2: WAV files that keep Ogg Vorbis inside (FL Studio's own sounds). 3: chained Ogg files
/// (streams joined one after another), and AAC files with a frame damaged into something the decoder doesn't do (the
/// whole-app review of 19 Nov, SN-11 and SN-18). 4: MP3s joined end to end, read whole, and files that say they're
/// shorter than they are (a fragmented M4A) given their whole length (the whole-app review of 26 Nov, AD-2 and AD-4).
/// 5: WAV and AIFF files with a chunk of an odd size and no spare byte after it (the review of 22 Dec, ZK-0), and the
/// sounds an app before this one marked unreadable though they only couldn't be reached for a moment (ZH-1).
pub const READS: i64 = 5;

/// The kinds of file (extensions) a reader since number `reads` ([`READS`]) reads otherwise than it did, so a sound it
/// read before may sound another way now: the sound library listens to those again, once. 4 read more of MP3s joined end
/// to end, and of files that say they're shorter than they are, but what had been listened to by then was left as it
/// was, with the length and the galaxy place of its first part (the review of 22 Dec 2026, ZH-2).
pub fn read_anew_since(reads: i64) -> &'static [&'static str] {
    if reads < 5 { &["mp3", "m4a", "aac"] } else { &[] }
}

/// Whether this computer can decode this sound file (by its extension, ignoring case): WAV, AIFF, MP3, FLAC, M4A,
/// OGG and AAC everywhere, WMA on Windows only. A sound it can't decode can be listed but not played or analysed.
pub fn can_decode(path: &std::path::Path) -> bool {
    can_read_from(path) || other::is_other(path) || (cfg!(windows) && wma::is_wma(path))
}

use std::fmt;

/// Decoded audio: one list of samples (-1 to 1) per channel, plus the loop notes some sample packs keep in the file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioData {
    pub sample_rate: u32,
    /// One list per channel, all the same length.
    pub channels: Vec<Vec<f32>>,
    /// The length of the whole file in seconds (may be longer than what was decoded).
    pub file_seconds: f64,
    /// The tempo an ACID chunk gives, when the pack's maker set one.
    pub embedded_tempo: Option<f64>,
    /// The MIDI root note an ACID or sampler chunk gives.
    pub embedded_root_note: Option<i32>,
    /// `Some(true)` when an ACID chunk marks the file as a loop, `Some(false)` when it marks a one-shot.
    pub embedded_is_loop: Option<bool>,
}

impl AudioData {
    /// Frames decoded (samples per channel).
    pub fn len(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Seconds decoded.
    pub fn seconds(&self) -> f64 {
        if self.sample_rate == 0 { 0.0 } else { self.len() as f64 / f64::from(self.sample_rate) }
    }

    /// Fades the last 5 ms out, for a sound that stops where its read was cut (a sweep reads only a sound's start), so
    /// it doesn't click there.
    pub fn fade_out_end(&mut self) {
        const FADE_SECONDS: f64 = 0.005;
        let frames = self.len();
        if frames == 0 {
            return;
        }
        let n = ((FADE_SECONDS * f64::from(self.sample_rate)).ceil() as usize).clamp(1, frames);
        for channel in &mut self.channels {
            for (i, s) in channel[frames - n..].iter_mut().enumerate() {
                *s *= (n - 1 - i) as f32 / n as f32;
            }
        }
    }

    /// The channels mixed to one, each at an equal share. Borrows the only channel of a mono file rather than copying it.
    pub fn mono(&self) -> std::borrow::Cow<'_, [f32]> {
        match self.channels.as_slice() {
            [only] => std::borrow::Cow::Borrowed(only),
            channels => {
                let mut mono = vec![0f32; self.len()];
                for ch in channels {
                    for (m, s) in mono.iter_mut().zip(ch) {
                        *m += s;
                    }
                }
                let scale = 1.0 / channels.len().max(1) as f32;
                for m in &mut mono {
                    *m *= scale;
                }
                std::borrow::Cow::Owned(mono)
            }
        }
    }
}

/// Why a sound file couldn't be read or written.
#[derive(Debug)]
pub enum AudioError {
    /// The file couldn't be opened, read or written.
    Io(std::io::Error),
    /// It isn't a sound file the app reads, or its header is damaged: says what's wrong.
    Format(String),
    /// A kind of sound this reader doesn't decode ("WAV format 85 isn't PCM", "WMA files"…).
    NotSupported(String),
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AudioError::Io(e) => write!(f, "{e}"),
            AudioError::Format(why) | AudioError::NotSupported(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for AudioError {}

impl From<std::io::Error> for AudioError {
    fn from(e: std::io::Error) -> AudioError {
        AudioError::Io(e)
    }
}

#[cfg(test)]
mod tests {
    use super::AudioData;

    fn sound(frames: usize) -> AudioData {
        AudioData {
            sample_rate: 1000,
            channels: vec![vec![1.0; frames], vec![0.5; frames]],
            file_seconds: 4.0,
            embedded_tempo: None,
            embedded_root_note: None,
            embedded_is_loop: None,
        }
    }

    #[test]
    fn the_end_fades_out_over_5_ms() {
        // 1 s at 1000 frames a second: its last 5 frames go down to silence, the rest stays.
        let mut cut = sound(1000);
        cut.fade_out_end();
        assert_eq!(cut.channels[0][..995], vec![1.0; 995][..]);
        assert_eq!(cut.channels[0][995..], [0.8, 0.6, 0.4, 0.2, 0.0]);
        assert_eq!(cut.channels[1][999], 0.0);
        assert_eq!(cut.channels[1][995], 0.4);
        // Shorter than the fade: all of it fades. Nothing to fade: nothing happens.
        let mut tiny = sound(2);
        tiny.fade_out_end();
        assert_eq!(tiny.channels[0], [0.5, 0.0]);
        sound(0).fade_out_end();
    }
}
