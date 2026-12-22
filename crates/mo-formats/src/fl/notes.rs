//! Pattern notes (event 224): records of u32 position, u16 flags, u16 channel, u32 length, u16 key, and more.
//! FL 8.5 onwards writes 24 bytes a note, with the velocity at 21; FL 4 to 8.0 20 bytes, with the velocity at 17
//! (checked on Solomon's saves from FL 4 to FL 26; a census of 17,316 of them found FL 3.5 to 8.0 always 20 and 8.5 on
//! always 24, 2026-11-02).

use std::collections::HashSet;

use super::events::{EV_PATTERN_NOTES, Flp, byte_at, u16_at, u32_at};
use crate::model::{NoteAttribute, NoteEvent, velocity};

/// The size of the note records in an event, by FL's version (major, minor; rule 9): 24 bytes from FL 8.5, 20 bytes
/// in FL 3.5 to 8.0, whatever the event's length (damaged notes are read at that size, up to the damage). Notes the
/// reader made from old step sequencer dots are always 24. Without a version, or in a save from before FL 3.5 (the
/// census has none) whose notes divide into 24 bytes but not 20, the size is told from the notes themselves;
/// `channels` are the song's channels, when known, which a right reading only ever names.
pub fn note_size(data: &[u8], version: (u32, u32), made_here: bool, channels: Option<&HashSet<u32>>) -> usize {
    match version {
        _ if made_here => 24,
        (9.., _) => 24,
        (8, 5..) => 24,
        (4..=8, _) | (3, 5..) => 20,
        (1.., _) if data.len().is_multiple_of(20) => 20,
        // Damaged notes that divide by neither size are read at the version's size, up to the damage.
        (1.., _) if !data.len().is_multiple_of(24) => 20,
        _ => size_from_notes(data, channels),
    }
}

/// MIDI's top key, G10 in FL's names (127). FL's piano roll goes on to B10 (131).
pub const TOP_MIDI_KEY: u16 = 127;
/// FL's top key, B10.
const TOP_FL_KEY: u16 = 131;

/// A note on one of FL's keys above MIDI's (G#10 to B10), which [`decode`] leaves out.
fn above_midi(r: &[u8]) -> bool {
    (TOP_MIDI_KEY + 1..=TOP_FL_KEY).contains(&u16_at(r, 12))
}

/// What's wrong with a song's notes, for its warnings: a playlist that couldn't be read, or not all of it
/// ([`super::song::PLAYLIST_UNREAD`]), notes above MIDI's top key, left out, and damaged note events, read up to the
/// damage (rule 9). Empty when nothing is.
pub fn trouble(flp: &Flp<'_>) -> Vec<String> {
    let known = super::channels(flp);
    let (mut above, mut damaged) = (0, 0);
    for e in flp.events.iter().filter(|e| e.id == EV_PATTERN_NOTES) {
        let size = note_size(&e.data, (flp.major, flp.minor), e.offset.is_none(), Some(&known));
        above += e.data.chunks_exact(size).filter(|r| above_midi(r)).count();
        damaged += usize::from(!e.data.len().is_multiple_of(size));
    }
    let mut said: Vec<String> = super::song::playlist_trouble(flp).map(str::to_owned).into_iter().collect();
    if above > 0 {
        let notes = if above == 1 { "1 note is".to_owned() } else { format!("{above} notes are") };
        said.push(format!("{notes} above G10, the top of MIDI's keys, so they're left out."));
    }
    if damaged > 0 {
        let patterns = if damaged == 1 { "A pattern's notes end" } else { "Some patterns' notes end" };
        said.push(format!("{patterns} part-way through a note (damaged there); the notes before that were read."));
    }
    said
}

/// The record size that reads the notes in time order (as FL keeps them) on known channels, else the one that divides
/// them (on known channels), 24 when both or neither do. Read as 24-byte notes, Solomon's FL 7 "i dont know_8" got
/// notes at jumbled times lasting 2^31 ticks: its patterns were 120 and 240 bytes long, a whole number of either size.
fn size_from_notes(data: &[u8], channels: Option<&HashSet<u32>>) -> usize {
    let known = |size: usize| {
        data.len().is_multiple_of(size)
            && channels.is_none_or(|known| data.chunks_exact(size).all(|r| known.contains(&(u16_at(r, 6) as u32))))
    };
    let in_order =
        |size: usize| !data.is_empty() && known(size) && data.chunks_exact(size).map(|r| u32_at(r, 0)).is_sorted();
    if in_order(24) {
        24
    } else if in_order(20) || (known(20) && !known(24)) {
        20
    } else {
        24
    }
}

/// The notes in an event, each with its channel. A note muted in the piano roll (24-byte records: bit 0x20 of byte 19)
/// is marked muted; a length of 0 is a step from the step sequencer, kept 1 tick long and marked. A note above MIDI's
/// top key (FL's keys 128 to 131) is left out: it can't be written to MIDI, and cutting it down to 7 bits would move it
/// to the bottom of the keyboard (see [`trouble`]). A key past FL's own is damage, cut to 7 bits as before.
pub fn decode(data: &[u8], size: usize) -> Vec<(u32, NoteEvent)> {
    let velocity_at = size - 3;
    data.chunks_exact(size)
        .filter(|r| !above_midi(r))
        .map(|r| {
            let length = u32_at(r, 8);
            // FL's velocity is 0 to 128 (100 by default), kept in MIDI 2.0's 16 bits.
            let velocity = velocity::from_unit(byte_at(r, velocity_at) as f64 / 128.0);
            let note = NoteEvent {
                start: u32_at(r, 0) as i64,
                length: length.max(1) as i64,
                key: (u16_at(r, 12) & 0x7F) as u8,
                velocity,
                muted: size == 24 && byte_at(r, 19) & 0x20 != 0,
                step: length == 0,
                attribute: NoteAttribute::NONE,
            };
            (u16_at(r, 6) as u32, note)
        })
        .collect()
}

/// The channels with a note the song keeps (not muted, not above MIDI's top key) whose fine pitch or pan was moved in
/// the piano roll (24-byte records: byte 16 is the fine pitch, 120 in tune; byte 20 the pan, 64 the middle). The app
/// doesn't keep either yet, so a converter can say so. Only asked of saves from FL 20 on (`version`): the two bytes
/// are as PyFLP has them (worked out on FL 20 and 21 saves), and every FL 25 recipe save's notes hold 120 and 64
/// there. What older 24-byte notes hold there hasn't been counted, and no save with one moved has been read.
pub fn moved_pitch_or_pan(data: &[u8], size: usize, version: (u32, u32)) -> impl Iterator<Item = u32> + '_ {
    const IN_TUNE: u8 = 120;
    const MIDDLE: u8 = 64;
    let asked = size == 24 && version.0 >= 20;
    data.chunks_exact(size.max(1))
        .filter(move |r| asked && !above_midi(r) && byte_at(r, 19) & 0x20 == 0)
        .filter(|r| byte_at(r, 16) != IN_TUNE || byte_at(r, 20) != MIDDLE)
        .map(|r| u16_at(r, 6) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(pos: u32, channel: u16, length: u32, key: u16, velocity: u8, size: usize) -> Vec<u8> {
        let mut r = vec![0u8; size];
        r[..4].copy_from_slice(&pos.to_le_bytes());
        r[6..8].copy_from_slice(&channel.to_le_bytes());
        r[8..12].copy_from_slice(&length.to_le_bytes());
        r[12..14].copy_from_slice(&key.to_le_bytes());
        r[size - 3] = velocity;
        r
    }

    /// Whole-app review CN-4 (19 Nov 2026).
    #[test]
    fn channels_with_a_note_panned_or_finely_pitched_are_found() {
        let as_saved = |channel: u16, fine: u8, pan: u8| {
            let mut r = note(0, channel, 96, 60, 100, 24);
            (r[16], r[20]) = (fine, pan);
            r
        };
        let data: Vec<u8> =
            [as_saved(0, 120, 64), as_saved(1, 90, 64), as_saved(2, 120, 0), as_saved(3, 120, 64)].concat();
        assert_eq!(moved_pitch_or_pan(&data, 24, (25, 2)).collect::<Vec<_>>(), [1, 2]);
        // A note muted in the piano roll doesn't play, so it doesn't count.
        let mut muted = as_saved(4, 90, 0);
        muted[19] = 0x20;
        assert_eq!(moved_pitch_or_pan(&muted, 24, (25, 2)).count(), 0);
        // Older, 20-byte notes have neither, and what a save from before FL 20 holds there isn't known.
        assert_eq!(moved_pitch_or_pan(&note(0, 0, 96, 60, 100, 20), 20, (7, 0)).count(), 0);
        assert_eq!(moved_pitch_or_pan(&data, 24, (12, 5)).count(), 0);
    }

    #[test]
    fn fl_4_to_8_notes_are_20_bytes_even_when_they_also_divide_into_24() {
        // Six 20-byte notes are 120 bytes: five 24-byte ones too.
        let data: Vec<u8> = (0..6).flat_map(|i| note(i * 96, 0, 96, 60 + i as u16, 100, 20)).collect();
        assert_eq!(note_size(&data, (7, 0), false, None), 20);
        let notes = decode(&data, 20);
        assert_eq!(
            notes.iter().map(|(_, n)| (n.start, n.key)).collect::<Vec<_>>(),
            [(0, 60), (96, 61), (192, 62), (288, 63), (384, 64), (480, 65)]
        );
        // Without a version, time order tells: read as 24 bytes these would jump about.
        assert_eq!(note_size(&data, (0, 0), false, Some(&HashSet::from([0]))), 20);
    }

    #[test]
    fn a_damaged_fl_4_to_8_event_is_still_read_as_20_byte_notes() {
        // 130 bytes: six 20-byte notes and the start of a seventh.
        let mut data: Vec<u8> = (0..6).flat_map(|i| note(i * 96, 0, 96, 60, 100, 20)).collect();
        data.extend([0; 10]);
        assert_eq!(note_size(&data, (7, 0), false, None), 20);
        assert_eq!(decode(&data, 20).len(), 6);
    }

    #[test]
    fn fl_8_5_writes_24_byte_notes_and_8_0_20() {
        // Five 24-byte notes are 120 bytes: six 20-byte ones too.
        let data: Vec<u8> = (0..5).flat_map(|i| note(i * 96, 0, 96, 60, 100, 24)).collect();
        assert_eq!(note_size(&data, (8, 5), false, None), 24);
        assert_eq!(note_size(&data, (8, 0), false, None), 20);
    }

    #[test]
    fn from_fl_9_notes_are_always_24_bytes() {
        let mut data = note(0, 0, 96, 60, 100, 24);
        data.extend([0; 4]);
        assert_eq!(note_size(&data, (21, 0), false, None), 24, "a damaged event isn't read as 20-byte notes");
        assert_eq!(decode(&data, 24).len(), 1);
    }

    #[test]
    fn fl_3_5_to_8_notes_are_20_bytes_even_when_only_24_divides_them() {
        // 48 bytes: two 20-byte notes and 8 bytes of damage, which 24 also divides.
        let mut data: Vec<u8> = (0..2).flat_map(|i| note(i * 96, 0, 96, 60 + i as u16, 100, 20)).collect();
        data.extend([0; 8]);
        for version in [(3, 5), (4, 0), (7, 0), (8, 0)] {
            assert_eq!(note_size(&data, version, false, None), 20, "FL {version:?}");
        }
        let notes = decode(&data, 20);
        assert_eq!(notes.iter().map(|(_, n)| (n.start, n.key)).collect::<Vec<_>>(), [(0, 60), (96, 61)]);
        // Before 3.5 (no save in the census) the notes still tell.
        assert_eq!(note_size(&data, (3, 0), false, None), 24);
    }

    #[test]
    fn keys_above_midi_are_left_out_not_wrapped_to_the_bottom() {
        let data: Vec<u8> = [60, 127, 128, 131, 0x80 | 64].iter().flat_map(|&k| note(0, 0, 96, k, 100, 24)).collect();
        // Past FL's B10 (131) is damage: cut to 7 bits as before.
        assert_eq!(decode(&data, 24).iter().map(|(_, n)| n.key).collect::<Vec<_>>(), [60, 127, 64]);
    }

    #[test]
    fn velocity_steps_and_muted_notes() {
        let mut data = note(0, 2, 0, 64, 128, 24);
        data[19] = 0x20;
        let (channel, n) = decode(&data, 24)[0];
        assert_eq!((channel, n.key, n.velocity7(), n.length, n.step, n.muted), (2, 64, 127, 1, true, true));
        assert_eq!(decode(&note(0, 0, 10, 60, 64, 24), 24)[0].1.velocity, 32768, "half of 128 is half of 16 bits");
        assert_eq!(decode(&note(0, 0, 10, 60, 64, 24), 24)[0].1.velocity7(), 64, "63.5 rounds to the even 64");
        assert_eq!(decode(&note(0, 0, 10, 60, 0, 24), 24)[0].1.velocity7(), 1);
    }
}
