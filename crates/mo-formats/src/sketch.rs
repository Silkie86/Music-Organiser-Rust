//! A song's arrangement as a tiny picture: a few rows of blocks, where its tracks play. The Songs list draws one beside
//! every song (Solomon's pick of 23 Dec 2026, "Build it like this"), so you know a song by its look. Made with the save's
//! shape ([`crate::shape`]), from the same read, and kept beside it: at most 92 bytes a song.

use crate::arrangement::{Arrangement, LaneKind, PreviewClip};

/// The most rows a sketch has: a song with more tracks has a few tracks to a row.
pub const MOST_ROWS: usize = 8;

/// How many blocks a row is cut into, however long the song: one bit each in [`Row::blocks`].
pub const BLOCKS: u32 = u64::BITS;

/// One row: the tracks it stands for play in the blocks whose bit is set (bit 0 is the song's start).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    /// The colour of its track that plays most (0xRRGGBB); 0 when the project gives it none.
    pub colour: u32,
    pub blocks: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sketch {
    /// How long the song is, in bars: a short song's picture is drawn shorter.
    pub bars: f32,
    /// Top track first, never more than [`MOST_ROWS`], none of them empty.
    pub rows: Vec<Row>,
}

impl Sketch {
    /// The sketch of an arrangement; `None` when nothing plays on it. What's muted isn't in it, nor automation.
    pub fn of(view: &Arrangement) -> Option<Sketch> {
        let length = view.length();
        if !(length.is_finite() && length > 0.0) {
            return None;
        }
        let tracks: Vec<Row> = view
            .lanes
            .iter()
            .filter(|l| !l.muted && matches!(l.kind, LaneKind::Instrument | LaneKind::Audio))
            .filter_map(|l| {
                let heard = || l.clips.iter().filter(|c| !c.muted && !only_automation(c));
                let blocks = heard().fold(0, |all, c| all | blocks_of(c.start / length, c.end() / length));
                // A lane with no colour of its own takes its first clip's that has one (an FL playlist track).
                let colour = l.colour.or_else(|| heard().find_map(|c| c.colour)).unwrap_or(0) & 0xFF_FF_FF;
                (blocks != 0).then_some(Row { colour, blocks })
            })
            .collect();
        if tracks.is_empty() {
            return None;
        }
        let rows = tracks.len().min(MOST_ROWS);
        let rows = (0..rows)
            .filter_map(|i| {
                // As many tracks to each row as the next, to within one.
                let of = tracks.get(i * tracks.len() / rows..(i + 1) * tracks.len() / rows)?;
                let colour = of.iter().max_by_key(|r| r.blocks.count_ones())?.colour;
                Some(Row { colour, blocks: of.iter().fold(0, |all, r| all | r.blocks) })
            })
            .collect();
        Some(Sketch { bars: view.bars() as f32, rows })
    }

    /// As it's kept: the bars, then each row's colour and blocks, smallest byte first.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.bars.to_le_bytes().to_vec();
        for r in &self.rows {
            out.extend_from_slice(r.colour.to_le_bytes().get(..3).unwrap_or_default());
            out.extend_from_slice(&r.blocks.to_le_bytes());
        }
        out
    }

    /// Back from [`Sketch::to_bytes`]; `None` when they aren't a sketch's.
    pub fn from_bytes(bytes: &[u8]) -> Option<Sketch> {
        let (bars, rows) = bytes.split_first_chunk::<4>()?;
        let bars = f32::from_le_bytes(*bars);
        if !(bars.is_finite() && bars > 0.0) || rows.is_empty() || rows.len() % 11 != 0 || rows.len() / 11 > MOST_ROWS {
            return None;
        }
        let rows = rows
            .as_chunks::<11>()
            .0
            .iter()
            .filter_map(|r| {
                let (colour, blocks) = r.split_first_chunk::<3>()?;
                let [a, b, c] = *colour;
                Some(Row {
                    colour: u32::from_le_bytes([a, b, c, 0]),
                    blocks: u64::from_le_bytes(blocks.try_into().ok()?),
                })
            })
            .collect();
        Some(Sketch { bars, rows })
    }
}

/// A clip that moves a setting and plays nothing (an FL automation clip on a playlist track).
fn only_automation(c: &PreviewClip) -> bool {
    !c.points.is_empty() && c.notes.is_empty() && c.audio.is_empty()
}

/// The blocks from `start` to `end`, each a share of the song (0 to 1): every block the clip fills at least half of, and
/// always the one it starts in, so a short clip still shows.
fn blocks_of(start: f64, end: f64) -> u64 {
    if !(start.is_finite() && end.is_finite() && end > start && end > 0.0 && start < 1.0) {
        return 0;
    }
    let all = f64::from(BLOCKS);
    let first = (start.max(0.0) * all + 1e-6).floor().min(all - 1.0) as u32;
    let last = ((end.min(1.0) * all).round() as u32).clamp(first + 1, BLOCKS);
    // `last - first` blocks, up from `first`.
    (u64::MAX >> (BLOCKS - (last - first))) << first
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::arrangement::{PreviewLane, PreviewPoint, TimeSignature};

    fn clip(start: f64, length: f64) -> PreviewClip {
        PreviewClip { start, length, ..PreviewClip::default() }
    }

    fn lane(kind: LaneKind, colour: u32, clips: Vec<PreviewClip>) -> PreviewLane {
        PreviewLane { colour: Some(colour), clips, ..PreviewLane::new("Track", kind) }
    }

    fn song(lanes: Vec<PreviewLane>) -> Arrangement {
        Arrangement {
            view: "Test",
            tempo: 120.0,
            signature: TimeSignature::FOUR_FOUR,
            lanes,
            markers: Vec::new(),
            notes: Vec::new(),
        }
    }

    #[test]
    fn blocks_cover_what_a_clip_fills_and_a_short_one_still_shows() {
        assert_eq!(blocks_of(0.0, 1.0), u64::MAX);
        assert_eq!(blocks_of(0.0, 0.5), u64::MAX >> 32);
        assert_eq!(blocks_of(0.5, 1.0), u64::MAX << 32);
        assert_eq!(blocks_of(0.5, 0.500_1), 1 << 32);
        assert_eq!(blocks_of(0.999_99, 1.0), 1 << 63);
        assert_eq!(blocks_of(-0.5, 0.25), u64::MAX >> 48);
        assert_eq!((blocks_of(1.0, 2.0), blocks_of(0.3, 0.3), blocks_of(f64::NAN, 1.0)), (0, 0, 0));
    }

    #[test]
    fn a_sketch_leaves_out_what_isnt_heard() {
        let muted = PreviewLane { muted: true, ..lane(LaneKind::Audio, 3, vec![clip(0.0, 64.0)]) };
        let moves = PreviewClip { points: vec![PreviewPoint { beat: 0.0, value: 1.0 }], ..clip(0.0, 64.0) };
        let s = Sketch::of(&song(vec![
            lane(
                LaneKind::Instrument,
                0xAA_BB_CC,
                vec![clip(0.0, 32.0), PreviewClip { muted: true, ..clip(32.0, 32.0) }],
            ),
            lane(LaneKind::Automation, 1, vec![clip(0.0, 64.0)]),
            lane(LaneKind::Group, 2, vec![clip(0.0, 64.0)]),
            muted,
            lane(LaneKind::Instrument, 4, vec![moves]),
        ]))
        .unwrap();
        assert_eq!(s, Sketch { bars: 16.0, rows: vec![Row { colour: 0xAA_BB_CC, blocks: u64::MAX >> 32 }] });
        assert_eq!(Sketch::of(&song(Vec::new())), None);
        assert_eq!(Sketch::of(&song(vec![lane(LaneKind::Automation, 1, vec![clip(0.0, 4.0)])])), None);
    }

    #[test]
    fn many_tracks_share_the_rows_and_the_busiest_gives_its_colour() {
        let lanes = (0..20).map(|i| lane(LaneKind::Audio, i + 1, vec![clip(0.0, if i % 2 == 0 { 8.0 } else { 64.0 })]));
        let s = Sketch::of(&song(lanes.collect())).unwrap();
        assert_eq!(s.rows.len(), MOST_ROWS);
        assert!(s.rows.iter().all(|r| r.blocks == u64::MAX && r.colour % 2 == 0), "{s:?}");
    }

    #[test]
    fn a_sketch_reads_back_as_it_was_kept() {
        let s =
            Sketch { bars: 96.5, rows: vec![Row { colour: 0x12_34_56, blocks: 0xF0F0 }, Row { colour: 0, blocks: 1 }] };
        assert_eq!(s.to_bytes().len(), 4 + 2 * 11);
        assert_eq!(Sketch::from_bytes(&s.to_bytes()), Some(s.clone()));
        let cut = s.to_bytes();
        assert_eq!(Sketch::from_bytes(cut.get(..20).unwrap()), None);
        assert_eq!((Sketch::from_bytes(&[]), Sketch::from_bytes(&[0; 15])), (None, None));
    }
}
