//! Reading WAV and AIFF files, as the C# `AudioFile` reads them.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::panic::AssertUnwindSafe;
use std::path::Path;

use crate::{AudioData, AudioError, adpcm};

/// The longest stretch decoded for analysis: long files are analysed from their first minute.
pub const MAX_SECONDS: f64 = 60.0;

/// The most bytes one read decodes, as .NET's largest array: past it a file is decoded only so far.
pub(crate) const MOST_BYTES: u64 = 0x7FFF_FFC7;

/// Whether the file's extension is one of `list` (ignoring case).
pub(crate) fn has_extension(path: &Path, list: &[&str]) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| list.iter().any(|w| w.eq_ignore_ascii_case(e)))
}

/// Whether [`read_from`] can start part way into this file: WAV and AIFF (by the extension, ignoring case).
pub fn can_read_from(path: &Path) -> bool {
    has_extension(path, &["wav", "aif", "aiff", "aifc"])
}

/// What a reader says of a file of 0 bytes, whatever its name: a copy that never finished (an old sample CD has a few).
pub const EMPTY_FILE: &str = "The file is empty (0 bytes): there's no sound in it";

/// An error saying the file is empty when it holds 0 bytes, so it isn't taken for a damaged or unknown kind of file.
/// A file whose size can't be read is left to the reader, which says why.
fn no_sound_if_empty(path: &Path) -> Result<(), AudioError> {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() == 0 => Err(AudioError::Format(EMPTY_FILE.into())),
        _ => Ok(()),
    }
}

/// Up to `max_seconds` of a sound file from its start.
pub fn read(path: &Path, max_seconds: f64) -> Result<AudioData, AudioError> {
    read_from(path, max_seconds, 0)
}

/// Up to `max_seconds` of a sound file starting `from_frame` frames in, so a long file can be gone through a part at a
/// time.
pub fn read_from(path: &Path, max_seconds: f64, from_frame: u64) -> Result<AudioData, AudioError> {
    no_sound_if_empty(path)?;
    if !can_read_from(path) {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let wma = crate::wma::is_wma(path);
        if !crate::other::is_other(path) && !wma {
            return Err(AudioError::NotSupported(format!("No decoder for .{ext} files")));
        }
        if from_frame > 0 {
            return Err(AudioError::NotSupported(format!(".{ext} files are only read from the start")));
        }
        return if wma { crate::wma::read_wma(path, max_seconds) } else { crate::other::read_other(path, max_seconds) };
    }
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut magic = [0u8; 4];
    // Too short to say what it is: not a sound file. Any other failure (locked, a drive gone) stays a read error.
    f.read_exact(&mut magic).map_err(|e| match e.kind() {
        std::io::ErrorKind::UnexpectedEof => AudioError::Format("Not a WAV or AIFF file".into()),
        _ => AudioError::Io(e),
    })?;
    f.seek(SeekFrom::Start(0))?;
    match &magic {
        b"RIFF" | b"RF64" => read_wav(&mut f, len, max_seconds, from_frame),
        b"FORM" => read_aiff(&mut f, len, max_seconds, from_frame),
        _ => Err(AudioError::Format("Not a WAV or AIFF file".into())),
    }
}

/// A whole sound file from its start, handed to `each` a part of up to `part_seconds` at a time, in order, with its
/// sample rate: for going through a long file without holding all of its sound (a waveform). `each` says whether to go
/// on. WAV and AIFF are read a part at a time ([`read_from`]); MP3, FLAC, M4A, OGG, AAC, WMA (on Windows) and a WAV
/// that keeps Ogg Vorbis are decoded once, from the start, and handed on as they come (that WAV's Ogg stream is held
/// whole: FL Studio's own sounds, a few megabytes at the most). A damaged stretch part way in ends it, as in [`read`].
/// The file's whole length in seconds. A panic in `each` is logged as a crash and ends the read with an error.
pub fn read_parts(
    path: &Path,
    part_seconds: f64,
    each: &mut dyn FnMut(u32, &[Vec<f32>]) -> bool,
) -> Result<f64, AudioError> {
    read_parts_from(path, 0.0, part_seconds, each)
}

/// `seconds` of a sound file from `from_seconds` in, or as much as there is before its end: a part picked on a
/// waveform, read without the rest of the file however long it is (a WAV or AIFF straight from there, the other kinds
/// decoded from their start, as in [`read_parts_from`]). Its `file_seconds` is how far it got: the end of the part,
/// or the end of the file when the part runs past it. Empty with no rate when it starts past the end. Its root note is
/// the file's; the file's tempo and whether it loops aren't given, as they're of the whole sound.
pub fn read_span(path: &Path, from_seconds: f64, seconds: f64) -> Result<AudioData, AudioError> {
    let mut out = AudioData::default();
    let mut want = 0usize;
    // Parts of a second or so: a WAV opens again for each, and a short span is read in one.
    let part_seconds = seconds.clamp(0.05, 2.0);
    read_parts_from(path, from_seconds, part_seconds, &mut |rate, part| {
        if part.is_empty() {
            // Still on its way there.
            return true;
        }
        if out.channels.is_empty() {
            out.sample_rate = rate;
            want = usize::try_from(frame_at(seconds, rate)).unwrap_or(usize::MAX);
            out.channels = part.iter().map(|_| Vec::with_capacity(want.min(1 << 24))).collect();
        }
        let left = want.saturating_sub(out.len());
        for (all, more) in out.channels.iter_mut().zip(part) {
            all.extend_from_slice(&more[..left.min(more.len())]);
        }
        out.len() < want
    })?;
    // Every channel as long as the shortest.
    let len = out.channels.iter().map(Vec::len).min().unwrap_or(0);
    for channel in &mut out.channels {
        channel.truncate(len);
    }
    out.file_seconds = from_seconds.max(0.0) + out.seconds();
    if can_read_from(path) && !out.is_empty() {
        out.embedded_root_note = root_note(path).unwrap_or_default();
    }
    Ok(out)
}

/// The root note a WAV or AIFF file says it plays at, from its chunks alone (none of its sound is read).
fn root_note(path: &Path) -> Result<Option<i32>, AudioError> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    if matches!(take(&mut f, 4)?.as_slice(), b"RIFF" | b"RF64") {
        return Ok(wav_chunks(&mut f, len)?.root);
    }
    Ok(read_from(path, 0.0, 0)?.embedded_root_note)
}

/// [`read_parts`] from `from_seconds` into the file on (where a long sound plays from): the first part handed on starts
/// at frame [`frame_at`]`(from_seconds, rate)`, and nothing is handed on past the end. A WAV or AIFF is read from there
/// straight away; an MP3, FLAC, M4A, OGG or AAC is gone into there, and decoded from a moment before it. A WMA, a WAV
/// that keeps Ogg Vorbis, or one of the others that can't be gone into that way (a chained Ogg, a place past the length
/// the file says) is decoded from the start, and what comes before the place isn't handed on: on the way there `each`
/// is handed parts with no channels instead, only to say whether to go on.
pub fn read_parts_from(
    path: &Path,
    from_seconds: f64,
    part_seconds: f64,
    each: &mut dyn FnMut(u32, &[Vec<f32>]) -> bool,
) -> Result<f64, AudioError> {
    no_sound_if_empty(path)?;
    let mut skipping = Skipping { from_seconds, left: None, each };
    if can_read_from(path) {
        // A WAV that keeps Ogg Vorbis (FL Studio's own sounds) is decoded once, as an OGG file is: a place part way
        // into it can only be reached by decoding all before it.
        if let Some(stream) = ogg_in_wav(path)? {
            return crate::other::read_ogg_bytes_parts(stream, part_seconds, &mut |r, p| skipping.give(r, p));
        }
        let mut seconds = part_seconds;
        // The file's rate, from its header alone, says which frame to start at.
        let mut at = if from_seconds > 0.0 { frame_at(from_seconds, read_from(path, 0.0, 0)?.sample_rate) } else { 0 };
        let each = skipping.each;
        loop {
            // Each part opens the file again and goes straight to its place. It ends at a part with nothing in it, as
            // the file's length in frames isn't told (an AIFF's rate is rounded in what it says).
            let part = read_from(path, seconds, at)?;
            if part.is_empty() {
                // A part shorter than a frame reads nothing: then a frame or two a part, as for the other kinds.
                let frame = 1.0 / f64::from(part.sample_rate.max(1));
                if seconds < frame && (at as f64) < part.file_seconds * f64::from(part.sample_rate) {
                    seconds = 2.0 * frame;
                    continue;
                }
                return Ok(part.file_seconds);
            }
            if !crate::parts::give(each, part.sample_rate, &part.channels)? {
                return Ok(part.file_seconds);
            }
            at += part.len() as u64;
        }
    }
    if crate::wma::is_wma(path) {
        return crate::wma::read_wma_parts(path, part_seconds, &mut |r, p| skipping.give(r, p));
    }
    if crate::other::is_other(path) {
        if from_seconds > 0.0
            && let Some(seconds) =
                crate::other::read_other_parts_from(path, from_seconds, part_seconds, &mut *skipping.each)?
        {
            return Ok(seconds);
        }
        return crate::other::read_other_parts(path, part_seconds, &mut |r, p| skipping.give(r, p));
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    Err(AudioError::NotSupported(format!("No decoder for .{ext} files")))
}

/// The frame `seconds` into a sound at `rate` frames a second (the first for anything below zero, or NaN).
pub fn frame_at(seconds: f64, rate: u32) -> u64 {
    let frame = (seconds * f64::from(rate)).round();
    if frame > 0.0 { frame as u64 } else { 0 }
}

/// What [`read_parts_from`] hands a sound decoded from its start to: only what comes from `from_seconds` on.
struct Skipping<'a> {
    from_seconds: f64,
    /// Frames still to leave out, once the rate is known.
    left: Option<u64>,
    each: &'a mut dyn FnMut(u32, &[Vec<f32>]) -> bool,
}

impl Skipping<'_> {
    fn give(&mut self, rate: u32, part: &[Vec<f32>]) -> bool {
        let left = self.left.get_or_insert_with(|| frame_at(self.from_seconds, rate));
        if *left == 0 {
            return (self.each)(rate, part);
        }
        let len = part.first().map_or(0, Vec::len) as u64;
        if *left >= len {
            *left -= len;
            // Nothing to hand on yet: only whether to go on.
            return (self.each)(rate, &[]);
        }
        let from = usize::try_from(*left).unwrap_or(usize::MAX);
        *left = 0;
        let rest: Vec<Vec<f32>> = part.iter().map(|c| c.get(from..).unwrap_or_default().to_vec()).collect();
        (self.each)(rate, &rest)
    }
}

/// Whether [`read_from`] gives this WAV or AIFF file's samples exactly as the file holds them, and its sample rate as
/// it is: so two files that read the same hold the same audio. Not for 32-bit whole-number or 64-bit float samples
/// (they're read as 32-bit floats, which lose their last bits), nor an AIFF whose rate isn't a whole number (it's
/// rounded). False too when the file can't be read or isn't a WAV or AIFF. (A 32-bit float that no sound holds, not a
/// number or over 24 dB past full scale, reads as [`sane`] has it: two files that differ only there sound the same.)
pub fn reads_exactly(path: &Path) -> bool {
    exact_layout(path).unwrap_or(false)
}

fn exact_layout(path: &Path) -> Result<bool, AudioError> {
    if !can_read_from(path) {
        return Ok(false);
    }
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let head = take(&mut f, 12)?;
    let (riff, aiff) = match head.get(..4) {
        Some(b"RIFF" | b"RF64") => (true, false),
        Some(b"FORM") => (false, true),
        _ => return Ok(false),
    };
    let mut pos = 12u64;
    for _ in 0..MOST_CHUNKS {
        if pos + 8 > len {
            break;
        }
        f.seek(SeekFrom::Start(pos))?;
        let hdr = take(&mut f, 8)?;
        let id = hdr.get(..4).unwrap_or_default();
        let size = u64::from(if riff { u32_le(&hdr, 4) } else { u32_be(&hdr, 4) }.unwrap_or(0));
        if riff && id == b"fmt " {
            let b = take(&mut f, size.min(40))?;
            let mut format = u16_le(&b, 0).unwrap_or(0);
            if format == 0xFFFE && size >= 40 {
                format = u16_le(&b, 24).unwrap_or(0);
            }
            let bits = u16_le(&b, 14).unwrap_or(0);
            return Ok(match format {
                1 => (1..=24).contains(&bits),
                3 => bits == 32,
                // ADPCM is decoded by the same steps every time.
                f => f == adpcm::MS || f == adpcm::IMA,
            });
        }
        if aiff && id == b"COMM" {
            let c = take(&mut f, size.min(64))?;
            let bits = u16_be(&c, 6).unwrap_or(0);
            let rate = c.get(8..18).map_or(0.0, extended80);
            let float = c.get(18..22).is_some_and(|comp| matches!(comp, b"fl32" | b"FL32" | b"fl64" | b"FL64"));
            let whole_rate = rate > 0.0 && rate.fract() == 0.0;
            return Ok(whole_rate && if float { bits == 32 } else { (1..=24).contains(&bits) });
        }
        pos = after_chunk(&mut f, len, pos + 8, size, riff)?;
    }
    Ok(false)
}

/// How many of a file's chunks are looked at before giving up: a real file has a handful, and a file filled up with
/// zeros has one every 8 bytes.
const MOST_CHUNKS: usize = 4096;

/// Where the chunk after one of `size` bytes from `body` starts, in a file `len` bytes long (`riff`: a WAV, else an
/// AIFF). A chunk of an odd size has a spare byte after it, but some writers leave it out (often after a LIST or bext
/// chunk), and always passing over one landed a byte off: the sound was never found (ZK-0, the review of 22 Dec 2026).
/// So where the place after the spare byte doesn't start a chunk and the place before it does, it's that one, as the
/// converter's reader has it (`mo-convert`'s `sample.rs`).
fn after_chunk(f: &mut File, len: u64, body: u64, size: u64, riff: bool) -> Result<u64, AudioError> {
    let next = body.saturating_add(size);
    if size & 1 == 0 {
        return Ok(next);
    }
    let padded = next.saturating_add(1);
    Ok(if looks_like_chunk(f, len, next, riff)? > looks_like_chunk(f, len, padded, riff)? { next } else { padded })
}

/// The chunks that often come after another in a WAV, and in an AIFF.
const WAV_CHUNKS: [&[u8; 4]; 14] = [
    b"fmt ", b"data", b"LIST", b"smpl", b"inst", b"acid", b"cue ", b"bext", b"fact", b"iXML", b"id3 ", b"ID3 ",
    b"JUNK", b"junk",
];
const AIFF_CHUNKS: [&[u8; 4]; 11] =
    [b"COMM", b"SSND", b"MARK", b"INST", b"NAME", b"AUTH", b"ANNO", b"COMT", b"APPL", b"(c) ", b"ID3 "];

/// What starts at `at` in a file `len` bytes long: a chunk the reader knows (2), what may be another (a printable name,
/// and a size that fits in the file: 1; the last three letters of a known name and the first byte of its size can look
/// like one), or neither (0).
fn looks_like_chunk(f: &mut File, len: u64, at: u64, riff: bool) -> Result<u8, AudioError> {
    if at.saturating_add(8) > len {
        return Ok(0);
    }
    f.seek(SeekFrom::Start(at))?;
    let head = take(f, 8)?;
    let Some(id) = head.get(..4) else { return Ok(0) };
    let known: &[&[u8; 4]] = if riff { &WAV_CHUNKS } else { &AIFF_CHUNKS };
    if known.iter().any(|k| k.as_slice() == id) {
        return Ok(2);
    }
    let size = if riff { u32_le(&head, 4) } else { u32_be(&head, 4) }.map_or(u64::MAX, u64::from);
    let fits = at.saturating_add(8).saturating_add(size) <= len;
    Ok(u8::from(fits && id.iter().all(|c| (0x20..=0x7e).contains(c))))
}

/// Reads up to `n` bytes at the file's position: fewer at its end.
fn take(f: &mut File, n: u64) -> Result<Vec<u8>, AudioError> {
    let mut buf = Vec::new();
    f.by_ref().take(n).read_to_end(&mut buf)?;
    Ok(buf)
}

fn u16_le(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_le(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u16_be(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_be(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

// ---- WAV ----------------------------------------------------------------------------------------------------------

/// What a WAV file's chunks say ([`wav_chunks`]).
struct WavChunks {
    format: u16,
    channels: u16,
    rate: u32,
    bits: u16,
    /// Where the audio starts in the file, and how many bytes of it there are.
    data: Option<(u64, u64)>,
    tempo: Option<f64>,
    root: Option<i32>,
    is_loop: Option<bool>,
    /// The `fmt ` chunk's bytes (an ADPCM file's block layout is in them).
    fmt_bytes: Vec<u8>,
    /// The `fact` chunk's frame count.
    fact: Option<u64>,
}

fn read_wav(f: &mut File, len: u64, max_seconds: f64, from_frame: u64) -> Result<AudioData, AudioError> {
    let WavChunks { format, channels, rate, bits, data, tempo, root, is_loop, fmt_bytes, fact } = wav_chunks(f, len)?;
    let Some((start_byte, length)) = data.filter(|_| channels > 0 && rate > 0) else {
        return Err(AudioError::Format("WAV file has no audio data".into()));
    };
    if format == adpcm::MS || format == adpcm::IMA {
        let layout = adpcm::Layout::from_fmt(format, channels, &fmt_bytes)?;
        // Caught as read_other does, as a backstop: a damaged file gives an error, never a crash (review finding G-1).
        let read = mo_catch::catch(AssertUnwindSafe(|| {
            read_adpcm(f, &layout, rate, start_byte, length, fact, max_seconds, from_frame)
        }))
        .unwrap_or_else(|_| Err(AudioError::Format("This ADPCM WAV couldn't be decoded (it may be damaged)".into())));
        return read.map(|mut a| {
            (a.embedded_tempo, a.embedded_root_note, a.embedded_is_loop) = (tempo, root, is_loop);
            a
        });
    }
    if OGG_IN_WAV.contains(&format) {
        return read_ogg_wav(f, format, start_byte, length, max_seconds, from_frame).map(|mut a| {
            (a.embedded_tempo, a.embedded_root_note, a.embedded_is_loop) = (tempo, root, is_loop);
            a
        });
    }
    // Rounded up, so a 12-bit or 20-bit file is read with the bytes each sample really takes.
    let bytes = usize::from(bits).div_ceil(8);
    if bytes == 0 {
        return Err(AudioError::NotSupported("Unsupported WAV bit depth".into()));
    }
    let float = format == 3;
    if format != 1 && !float {
        return Err(AudioError::NotSupported(format!("WAV format {format} isn't PCM")));
    }
    // Checked before reading, so a kind of sample this can't decode never reads the file's audio first.
    let sample = sample_reader(bytes, float, false)?;
    let channels = usize::from(channels);
    let frame_bytes = (bytes * channels) as u64;
    let total = length / frame_bytes;
    let raw = read_frames(f, len, start_byte, total, from_frame, max_seconds * f64::from(rate), frame_bytes)?;
    Ok(AudioData {
        sample_rate: rate,
        channels: decode(&raw, channels, bytes, sample),
        file_seconds: total as f64 / f64::from(rate),
        embedded_tempo: tempo,
        embedded_root_note: root,
        embedded_is_loop: is_loop,
    })
}

/// Goes through a WAV file's chunks (from just after its "RIFF", size and "WAVE"), for what they say of its audio.
fn wav_chunks(f: &mut File, len: u64) -> Result<WavChunks, AudioError> {
    let (mut format, mut channels, mut rate, mut bits) = (0u16, 0u16, 0u32, 0u16);
    let mut data: Option<(u64, u64)> = None;
    let (mut tempo, mut root, mut is_loop) = (None, None, None);
    let (mut fmt_bytes, mut fact) = (Vec::new(), None);
    // The sound's length in an RF64 file (made for files over 4 GB, and by some programs for every file): the data
    // chunk itself says 0xFFFFFFFF there.
    let mut long_data = None;

    let mut pos = 12u64; // RIFF, size, WAVE
    for _ in 0..MOST_CHUNKS {
        if pos + 8 > len {
            break;
        }
        f.seek(SeekFrom::Start(pos))?;
        let head = take(f, 8)?;
        let id = head.get(..4).unwrap_or_default();
        let mut size = u64::from(u32_le(&head, 4).unwrap_or(0));
        let body = pos + 8;
        match id {
            b"ds64" if size >= 16 => {
                // The RIFF's size, then the sound's, 8 bytes each.
                long_data = take(f, 16)?.get(8..16).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes);
            }
            b"fmt " => {
                // Room for a Microsoft ADPCM file's own coefficient list (7 pairs as a rule, at most 256).
                let b = take(f, size.min(22 + 256 * 4))?;
                format = u16_le(&b, 0).unwrap_or(0);
                channels = u16_le(&b, 2).unwrap_or(0);
                rate = u32_le(&b, 4).unwrap_or(0);
                bits = u16_le(&b, 14).unwrap_or(0);
                // WAVE_FORMAT_EXTENSIBLE: the real format is at the start of the sub-format GUID.
                if format == 0xFFFE && size >= 40 {
                    format = u16_le(&b, 24).unwrap_or(0);
                }
                fmt_bytes = b;
            }
            b"fact" if size >= 4 => {
                fact = u32_le(&take(f, 4)?, 0).map(u64::from);
            }
            b"data" => {
                // With no length told, or one past the file's end (a recorder that stopped before finishing the
                // header), it's all there is.
                let told = if size == 0xFFFF_FFFF { long_data.filter(|&n| n > 0).unwrap_or(u64::MAX) } else { size };
                size = told.min(len - body);
                data = Some((body, size));
            }
            b"acid" if size >= 24 => {
                let b = take(f, 24)?;
                // A chunk the file cuts short is left out rather than read as zeros (which would say "a loop").
                if b.len() == 24 {
                    let flags = u32_le(&b, 0).unwrap_or(0);
                    let root_note = u16_le(&b, 4).unwrap_or(0);
                    let t =
                        f64::from(f32::from_le_bytes(b.get(20..24).and_then(|s| s.try_into().ok()).unwrap_or([0; 4])));
                    is_loop = Some(flags & 1 == 0); // bit 0 marks a one-shot
                    if flags & 2 != 0 && (1..128).contains(&root_note) {
                        root = Some(i32::from(root_note));
                    }
                    if t > 30.0 && t < 400.0 {
                        tempo = Some(t);
                    }
                }
            }
            b"smpl" if size >= 36 => {
                let b = take(f, 16)?;
                let unity = u32_le(&b, 12).map_or(0, |u| u as i32);
                // 60 is the usual "not set".
                if root.is_none() && (1..128).contains(&unity) && unity != 60 {
                    root = Some(unity);
                }
            }
            _ => {}
        }
        pos = after_chunk(f, len, body, size, true)?;
    }
    Ok(WavChunks { format, channels, rate, bits, data, tempo, root, is_loop, fmt_bytes, fact })
}

/// The WAV formats that hold Ogg Vorbis ("Og", "Pg", "Qg" and their "+" twins "og", "pg", "qg"): FL Studio's own
/// sounds are kept this way (0x674F, an ordinary Ogg stream in the data chunk).
pub const OGG_IN_WAV: [u16; 6] = [0x674F, 0x6750, 0x6751, 0x676F, 0x6770, 0x6771];

/// Up to `max_seconds` of a WAV whose audio is an Ogg Vorbis stream, from `from_frame` on. Only the kinds that keep a
/// whole Ogg stream in the data chunk are decoded: the ones that keep the Vorbis headers apart say so.
fn read_ogg_wav(
    f: &mut File,
    format: u16,
    start_byte: u64,
    length: u64,
    max_seconds: f64,
    from_frame: u64,
) -> Result<AudioData, AudioError> {
    crate::other::read_ogg_bytes(ogg_stream(f, format, start_byte, length)?, max_seconds, from_frame)
}

/// The Ogg stream a WAV keeps its audio in ([`read_ogg_wav`]): `length` bytes from `start_byte`.
fn ogg_stream(f: &mut File, format: u16, start_byte: u64, length: u64) -> Result<Vec<u8>, AudioError> {
    f.seek(SeekFrom::Start(start_byte))?;
    let want = length.min(MOST_BYTES);
    let mut stream = Vec::with_capacity(usize::try_from(want).unwrap_or(0));
    f.by_ref().take(want).read_to_end(&mut stream)?;
    if !stream.starts_with(b"OggS") {
        return Err(AudioError::NotSupported(format!(
            "WAV format {format} (Ogg Vorbis kept without its Ogg stream) isn't decoded"
        )));
    }
    Ok(stream)
}

/// The Ogg Vorbis stream of a WAV file that keeps its audio that way (FL Studio's own sounds), or none for any other
/// WAV, or an AIFF. A file that can't be read gives the error [`read_from`] would.
fn ogg_in_wav(path: &Path) -> Result<Option<Vec<u8>>, AudioError> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut magic = [0u8; 4];
    if f.read_exact(&mut magic).is_err() || !matches!(&magic, b"RIFF" | b"RF64") {
        return Ok(None);
    }
    let chunks = wav_chunks(&mut f, len)?;
    match chunks.data {
        Some((start_byte, length)) if chunks.channels > 0 && chunks.rate > 0 && OGG_IN_WAV.contains(&chunks.format) => {
            ogg_stream(&mut f, chunks.format, start_byte, length).map(Some)
        }
        _ => Ok(None),
    }
}

/// Up to `max_seconds` of an ADPCM WAV's audio from `from_frame` on: the blocks that hold them are read and decoded,
/// then cut to the frames asked for. The `fact` chunk's count, when there is one, drops the padding the last block ends
/// with.
#[allow(clippy::too_many_arguments)]
fn read_adpcm(
    f: &mut File,
    layout: &adpcm::Layout,
    rate: u32,
    start_byte: u64,
    length: u64,
    fact: Option<u64>,
    max_seconds: f64,
    from_frame: u64,
) -> Result<AudioData, AudioError> {
    let in_blocks = layout.frames_in(length);
    let total = fact.filter(|&n| n > 0 && n <= in_blocks).unwrap_or(in_blocks);
    let first = from_frame.min(total);
    // `as` saturates: NaN and anything below zero give 0, infinity gives every frame.
    let wanted = (total - first).min((max_seconds * f64::from(rate)) as u64);
    let per_block = layout.frames_per_block as u64;
    let block_bytes = layout.block_bytes as u64;
    let first_block = first / per_block;
    let skip = (first - first_block * per_block) as usize;
    let blocks = (skip as u64 + wanted).div_ceil(per_block).min(MOST_BYTES / block_bytes);
    let at = start_byte.saturating_add(first_block.saturating_mul(block_bytes));
    let end = start_byte.saturating_add(length);
    let want = (blocks * block_bytes).min(end.saturating_sub(at));
    f.seek(SeekFrom::Start(at))?;
    let mut raw = Vec::with_capacity(usize::try_from(want).unwrap_or(0));
    f.by_ref().take(want).read_to_end(&mut raw)?;
    let mut channels = layout.decode(&raw);
    let keep = usize::try_from(wanted).unwrap_or(usize::MAX);
    for ch in &mut channels {
        ch.drain(..skip.min(ch.len()));
        ch.truncate(keep);
    }
    Ok(AudioData { sample_rate: rate, channels, file_seconds: total as f64 / f64::from(rate), ..AudioData::default() })
}

// ---- AIFF ---------------------------------------------------------------------------------------------------------

fn read_aiff(f: &mut File, len: u64, max_seconds: f64, from_frame: u64) -> Result<AudioData, AudioError> {
    let head = take(f, 12)?;
    let aifc = head.get(8..12) == Some(b"AIFC".as_slice());
    let (mut channels, mut bits, mut total, mut rate) = (0i16, 0i16, 0u64, 0f64);
    let (mut float, mut little) = (false, false);
    let mut start: Option<u64> = None;
    let mut root = None;

    let mut pos = 12u64;
    for _ in 0..MOST_CHUNKS {
        if pos + 8 > len {
            break;
        }
        f.seek(SeekFrom::Start(pos))?;
        let hdr = take(f, 8)?;
        let id = hdr.get(..4).unwrap_or_default();
        let size = u64::from(u32_be(&hdr, 4).unwrap_or(0));
        let body = pos + 8;
        match id {
            b"COMM" => {
                let c = take(f, size.min(64))?;
                if c.len() < 18 {
                    return Err(AudioError::Format("AIFF file's COMM chunk is cut short".into()));
                }
                channels = u16_be(&c, 0).unwrap_or(0) as i16;
                total = u64::from(u32_be(&c, 2).unwrap_or(0));
                bits = u16_be(&c, 6).unwrap_or(0) as i16;
                rate = c.get(8..18).map_or(0.0, extended80);
                if aifc && c.len() >= 22 {
                    let comp = c.get(18..22).unwrap_or_default();
                    float = matches!(comp, b"fl32" | b"FL32" | b"fl64" | b"FL64");
                    little = comp == b"sowt";
                    if !float && !matches!(comp, b"NONE" | b"none" | b"sowt" | b"twos") {
                        let name = String::from_utf8_lossy(comp);
                        return Err(AudioError::NotSupported(format!("Compressed AIFF ({name})")));
                    }
                }
            }
            b"SSND" => {
                let off = take(f, 8)?;
                if off.len() == 8 {
                    start = Some(body + 8 + u64::from(u32_be(&off, 0).unwrap_or(0)));
                }
            }
            b"INST" if size >= 1 => {
                let b = take(f, 1)?;
                if let Some(&n) = b.first()
                    && (1..128).contains(&n)
                    && n != 60
                {
                    root = Some(i32::from(n));
                }
            }
            _ => {}
        }
        pos = after_chunk(f, len, body, size, false)?;
    }
    let Some(start_byte) = start.filter(|_| channels > 0 && rate > 0.0) else {
        return Err(AudioError::Format("AIFF file has no audio data".into()));
    };
    let bytes = usize::try_from(bits.max(0)).unwrap_or(0).div_ceil(8);
    if bytes == 0 {
        return Err(AudioError::NotSupported("Unsupported AIFF bit depth".into()));
    }
    let sample = sample_reader(bytes, float, !little)?;
    let channels = usize::try_from(channels).unwrap_or(0);
    let frame_bytes = (bytes * channels) as u64;
    // Never longer than what the file holds, as for a WAV: one cut short said the length it was meant to have, and was
    // taken for a longer sound read only so far (AE-4, the review of 19 Dec 2026).
    let total = total.min(len.saturating_sub(start_byte) / frame_bytes);
    let raw = read_frames(f, len, start_byte, total, from_frame, max_seconds * rate, frame_bytes)?;
    Ok(AudioData {
        // C# rounds half to even (Math.Round).
        sample_rate: rate.round_ties_even().min(f64::from(u32::MAX)) as u32,
        channels: decode(&raw, channels, bytes, sample),
        file_seconds: total as f64 / rate,
        embedded_root_note: root,
        ..AudioData::default()
    })
}

/// An 80-bit IEEE extended float, as AIFF keeps its sample rate.
fn extended80(b: &[u8]) -> f64 {
    let (Some(&b0), Some(&b1), Some(mant)) =
        (b.first(), b.get(1), b.get(2..10).and_then(|m| m.try_into().ok()).map(u64::from_be_bytes))
    else {
        return 0.0;
    };
    let exp = (i32::from(b0 & 0x7F) << 8) | i32::from(b1);
    if exp == 0 && mant == 0 {
        return 0.0;
    }
    let sign = if b0 & 0x80 != 0 { -1.0 } else { 1.0 };
    mant as f64 * 2f64.powi(exp - 16383 - 63) * sign
}

// ---- samples ------------------------------------------------------------------------------------------------------

/// Reads the frames to decode: from `from_frame` of `total`, up to `wanted` (truncated, as C# casts it: below zero or
/// not a number gives none, endless gives all), never more than [`MOST_BYTES`]. A file that ends early gives the whole
/// frames that are there.
fn read_frames(
    f: &mut File,
    len: u64,
    start_byte: u64,
    total: u64,
    from_frame: u64,
    wanted: f64,
    frame_bytes: u64,
) -> Result<Vec<u8>, AudioError> {
    let first = from_frame.min(total);
    // `as` saturates: NaN and anything below zero give 0, infinity gives every frame.
    let wanted = wanted as u64;
    let frames = (total - first).min(wanted).min(MOST_BYTES / frame_bytes);
    let at = start_byte.saturating_add(first.saturating_mul(frame_bytes));
    f.seek(SeekFrom::Start(at))?;
    let want = frames * frame_bytes;
    // Room for it all at once (no more than the file holds), so a big read isn't copied as it grows.
    let mut raw = Vec::with_capacity(usize::try_from(want.min(len.saturating_sub(at))).unwrap_or(0));
    f.by_ref().take(want).read_to_end(&mut raw)?;
    raw.truncate(raw.len() - raw.len() % frame_bytes as usize);
    Ok(raw)
}

/// Splits interleaved samples into one list per channel.
fn decode(raw: &[u8], channels: usize, bytes: usize, sample: fn(&[u8]) -> f32) -> Vec<Vec<f32>> {
    let frames = raw.len() / (bytes * channels).max(1);
    // One `with_capacity` each: `vec![v; n]` clones, and a clone doesn't keep the room set aside.
    let mut out: Vec<Vec<f32>> = (0..channels).map(|_| Vec::with_capacity(frames)).collect();
    for frame in raw.chunks_exact(bytes * channels) {
        for (ch, s) in out.iter_mut().zip(frame.chunks_exact(bytes)) {
            ch.push(sample(s));
        }
    }
    out
}

/// The loudest a sample is taken to be, in full scales (24 dB over): well past any sound that only goes over, which
/// still shows and can be turned down.
const LOUDEST: f32 = 16.0;

/// A float sample as it's played and measured: one that isn't a number or is endless (a bad render, a damaged file) is
/// silence, and an enormous one is held at [`LOUDEST`]. As they were, they went to the sound card, or into the DAW's
/// mix, where a reverb or filter after the plugin never comes back from one (ZK-2, the review of 22 Dec 2026).
pub(crate) fn sane(sample: f32) -> f32 {
    if sample.is_finite() { sample.clamp(-LOUDEST, LOUDEST) } else { 0.0 }
}

/// How one sample of `bytes` bytes turns into a float from -1 to 1.
fn sample_reader(bytes: usize, float: bool, big: bool) -> Result<fn(&[u8]) -> f32, AudioError> {
    fn arr<const N: usize>(b: &[u8]) -> [u8; N] {
        b.try_into().unwrap_or([0; N])
    }
    Ok(match (float, bytes, big) {
        (true, 4, false) => |b| sane(f32::from_le_bytes(arr(b))),
        (true, 4, true) => |b| sane(f32::from_be_bytes(arr(b))),
        (true, 8, false) => |b| sane(f64::from_le_bytes(arr(b)) as f32),
        (true, 8, true) => |b| sane(f64::from_be_bytes(arr(b)) as f32),
        // WAV's 8-bit samples are unsigned, AIFF's signed.
        (false, 1, false) => |b| (f32::from(b.first().copied().unwrap_or(128)) - 128.0) / 128.0,
        (false, 1, true) => |b| f32::from(b.first().copied().unwrap_or(0) as i8) / 128.0,
        (false, 2, false) => |b| f32::from(i16::from_le_bytes(arr(b))) / 32768.0,
        (false, 2, true) => |b| f32::from(i16::from_be_bytes(arr(b))) / 32768.0,
        (false, 3, false) => |b| {
            let [x, y, z] = arr::<3>(b);
            (i32::from_le_bytes([0, x, y, z]) >> 8) as f32 / 8_388_608.0
        },
        (false, 3, true) => |b| {
            let [x, y, z] = arr::<3>(b);
            (i32::from_be_bytes([x, y, z, 0]) >> 8) as f32 / 8_388_608.0
        },
        (false, 4, false) => |b| i32::from_le_bytes(arr(b)) as f32 / 2_147_483_648.0,
        (false, 4, true) => |b| i32::from_be_bytes(arr(b)) as f32 / 2_147_483_648.0,
        _ => return Err(AudioError::NotSupported(format!("{}-bit audio", bytes * 8))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_floats() {
        // 44100 as AIFF writes it.
        assert_eq!(extended80(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]), 44100.0);
        assert_eq!(extended80(&[0; 10]), 0.0);
        assert_eq!(extended80(&[0x40]), 0.0);
    }

    #[test]
    fn samples() {
        let s = sample_reader(3, false, false).unwrap();
        assert_eq!(s(&[0, 0, 0x80]), -1.0);
        assert_eq!(s(&[0xFF, 0xFF, 0x7F]), 8_388_607.0 / 8_388_608.0);
        let s = sample_reader(1, false, false).unwrap();
        assert_eq!(s(&[0]), -1.0);
        let s = sample_reader(1, false, true).unwrap();
        assert_eq!(s(&[0x80]), -1.0);
        assert!(sample_reader(8, false, false).is_err());
        assert!(sample_reader(2, true, false).is_err());
    }
}
