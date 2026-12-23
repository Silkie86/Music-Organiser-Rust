//! Writing 16- or 24-bit PCM WAV files (kit exports), as the C# `WavWriter` writes them, and 32-bit float ones (an
//! edited sound that goes over full scale keeps what's over, rather than being clipped).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use crate::AudioError;

/// Writes `channels` (all the same length, samples from -1 to 1) to a new WAV file at `path`.
///
/// The file is written beside its final name first and then renamed, so a stopped or failed export never leaves half
/// a file, under the real name or beside it. `bits` is 16 or 24 (whole numbers, louder samples clipped), or 32 (floats,
/// kept as they are, except that a sample that isn't a number is written as silence and an endless one as full
/// scale).
pub fn write_wav(path: &Path, channels: &[Vec<f32>], sample_rate: u32, bits: u16) -> Result<(), AudioError> {
    write_wav_with_root(path, channels, sample_rate, bits, None)
}

/// [`write_wav`], with the MIDI note the sound plays at its own pitch (`root`, 0 to 127) kept in the file the way
/// samplers read it, when it's known: a sampler given an edited copy puts it on the same key as the original.
pub fn write_wav_with_root(
    path: &Path,
    channels: &[Vec<f32>],
    sample_rate: u32,
    bits: u16,
    root: Option<i32>,
) -> Result<(), AudioError> {
    let tail = root.and_then(|r| u8::try_from(r).ok()).filter(|r| *r < 128).map(|r| sampler_chunk(sample_rate, r));
    let tail = tail.as_deref().unwrap_or_default();
    let (head, frames) = head(channels, sample_rate, bits, tail.len())?;
    let part = path.with_extension("wav.part");
    let written = File::create(&part)
        .and_then(|file| write_part(file, &head, channels, frames, bits, tail))
        .and_then(|()| std::fs::rename(&part, path));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&part);
        return Err(e.into());
    }
    Ok(())
}

/// [`write_wav`]'s samples, written into `file`, a file the caller has made (and so claimed: a take's part file,
/// `crate::record::save`) and renames once this is done.
pub(crate) fn write_wav_into(file: File, channels: &[Vec<f32>], sample_rate: u32, bits: u16) -> Result<(), AudioError> {
    let (head, frames) = head(channels, sample_rate, bits, 0)?;
    write_part(file, &head, channels, frames, bits, &[]).map_err(AudioError::from)
}

/// The `smpl` chunk that says a sound plays at its own pitch on MIDI note `root`, and nothing else (no loop points).
fn sampler_chunk(sample_rate: u32, root: u8) -> Vec<u8> {
    // The time between two samples, in nanoseconds, as the chunk asks for.
    let period = 1_000_000_000u32.checked_div(sample_rate).unwrap_or(0);
    let mut chunk = Vec::with_capacity(SAMPLER_CHUNK);
    chunk.extend_from_slice(b"smpl");
    chunk.extend_from_slice(&36u32.to_le_bytes());
    // Its maker, product, sample period, note, fine tuning, SMPTE format and offset, how many loops, and extra bytes.
    for field in [0, 0, period, u32::from(root), 0, 0, 0, 0, 0] {
        chunk.extend_from_slice(&field.to_le_bytes());
    }
    chunk
}

/// The size of [`sampler_chunk`], its name and length counted.
const SAMPLER_CHUNK: usize = 44;

/// A WAV file's header for `channels` (all the same length) at `sample_rate`, `bits` 16, 24 or 32 (floats), and how
/// many frames follow it. `after` is how many bytes of other chunks come after the sound ([`SAMPLER_CHUNK`] or none).
fn head(channels: &[Vec<f32>], sample_rate: u32, bits: u16, after: usize) -> Result<(Vec<u8>, usize), AudioError> {
    if bits != 16 && bits != 24 && bits != 32 {
        return Err(AudioError::NotSupported(format!("Writing {bits}-bit WAV files")));
    }
    let Some(frames) = channels.first().map(Vec::len) else {
        return Err(AudioError::Format("No channels to write".into()));
    };
    if channels.iter().any(|c| c.len() != frames) {
        return Err(AudioError::Format("The channels aren't all the same length".into()));
    }
    let bytes = usize::from(bits / 8);
    let too_many = || AudioError::Format("Too many channels for a WAV file".into());
    let n = u16::try_from(channels.len()).map_err(|_| too_many())?;
    // Worked out in usize first: 21,846 or more 24-bit channels don't fit a WAV's block size.
    let block = u16::try_from(channels.len() * bytes).map_err(|_| too_many())?;
    let too_big = || AudioError::Format("Too long for a WAV file".into());
    let data_bytes = frames.checked_mul(usize::from(block)).ok_or_else(too_big)?;
    let after = u32::try_from(after).ok().filter(|n| *n <= 1 << 20).ok_or_else(too_big)?;
    let data_size = u32::try_from(data_bytes).ok().filter(|n| *n <= u32::MAX - 59 - after).ok_or_else(too_big)?;

    let float = bits == 32;
    // A float file's `fmt ` chunk carries an empty extension size, and a `fact` chunk follows it with the frame count,
    // as the WAV rules ask of anything that isn't whole numbers.
    let (fmt_size, fact) = if float { (18u32, 12u32) } else { (16, 0) };
    let frames32 = u32::try_from(frames).map_err(|_| too_big())?;
    let mut head = Vec::with_capacity(58);
    head.extend_from_slice(b"RIFF");
    // RIFF chunks are padded to an even length; the pad counts in the file's size but not the data's.
    let pad = data_size & 1;
    head.extend_from_slice(&(4 + 8 + fmt_size + fact + 8 + data_size + pad + after).to_le_bytes());
    head.extend_from_slice(b"WAVEfmt ");
    head.extend_from_slice(&fmt_size.to_le_bytes());
    head.extend_from_slice(&(if float { 3u16 } else { 1u16 }).to_le_bytes());
    head.extend_from_slice(&n.to_le_bytes());
    head.extend_from_slice(&sample_rate.to_le_bytes());
    head.extend_from_slice(&sample_rate.wrapping_mul(u32::from(block)).to_le_bytes());
    head.extend_from_slice(&block.to_le_bytes());
    head.extend_from_slice(&bits.to_le_bytes());
    if float {
        head.extend_from_slice(&0u16.to_le_bytes());
        head.extend_from_slice(b"fact");
        head.extend_from_slice(&4u32.to_le_bytes());
        head.extend_from_slice(&frames32.to_le_bytes());
    }
    head.extend_from_slice(b"data");
    head.extend_from_slice(&data_size.to_le_bytes());
    Ok((head, frames))
}

/// Streams the header, the samples and the chunks after them (`tail`) to `part`, a little at a time, so a long export
/// isn't held in memory twice.
fn write_part(
    part: File,
    head: &[u8],
    channels: &[Vec<f32>],
    frames: usize,
    bits: u16,
    tail: &[u8],
) -> std::io::Result<()> {
    let mut out = BufWriter::new(part);
    out.write_all(head)?;
    for i in 0..frames {
        for ch in channels {
            let v = ch.get(i).copied().unwrap_or(0.0);
            if bits == 32 {
                // Not a number: silence. Endless: full scale, as 16 and 24 bits clip it.
                let v = if v.is_nan() {
                    0.0
                } else if v.is_infinite() {
                    v.signum()
                } else {
                    v
                };
                out.write_all(&v.to_le_bytes())?;
                continue;
            }
            let v = v.clamp(-1.0, 1.0);
            // C# rounds half to even (Math.Round).
            if bits == 16 {
                out.write_all(&((v * 32767.0).round_ties_even() as i16).to_le_bytes())?;
            } else {
                let x = (v * 8_388_607.0).round_ties_even() as i32;
                out.write_all(&x.to_le_bytes()[..3])?;
            }
        }
    }
    if (frames * channels.len() * usize::from(bits / 8)) % 2 == 1 {
        out.write_all(&[0])?;
    }
    out.write_all(tail)?;
    out.into_inner().map_err(std::io::IntoInnerError::into_error)?.sync_all()
}
