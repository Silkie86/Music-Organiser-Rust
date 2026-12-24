//! The small picture of a part's notes on its line in the MIDI list, painted: grey, and in its kind's colour on the
//! line picked. The whole part fills the width, so chords, a bassline and an arp are told apart at a glance.

use mo_formats::NoteEvent;
use mo_midi::BAR;

/// How finely a picture tells one key's notes apart: this many steps across the part. Notes of a key that start closer
/// than that are one in it, so a whole song's worth stays small.
const STEPS: u16 = 512;
/// The fewest keys from the picture's foot to its top, so a line on one or two notes doesn't jump about its height.
const LEAST_KEYS: u8 = 12;
/// How much of the width a place in it is told by.
const WHOLE: i64 = u16::MAX as i64;

/// One note: where it starts and ends across the part (0 to [`u16::MAX`]), and its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bar {
    from: u16,
    to: u16,
    key: u8,
}

/// A part's notes, as small as their picture needs them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shape(Box<[Bar]>);

impl Shape {
    /// The shape of these notes (at [`mo_midi::PPQ`]), `bars` long, or as long as the notes when that's longer. Muted
    /// notes don't play, so they aren't in it. A key's notes too close together to be told apart are one.
    pub fn of(notes: &[NoteEvent], bars: i32) -> Shape {
        let heard = || notes.iter().filter(|n| !n.muted && n.length > 0);
        let first = heard().map(|n| n.start).min().unwrap_or(0).min(0);
        let end = heard().map(|n| n.start.saturating_add(n.length)).max().unwrap_or(0);
        let length = (i64::from(bars.max(1)) * BAR).max(end.saturating_sub(first)).max(1);
        let place = |at: i64| {
            let share = (i128::from(at) - i128::from(first)) * i128::from(WHOLE) / i128::from(length);
            share.clamp(0, i128::from(WHOLE)) as u16
        };
        let mut bars: Vec<Bar> = Vec::new();
        // Where each key's last bar is in `bars`.
        let mut last = [None; 256];
        for n in heard() {
            let bar = Bar { from: place(n.start), to: place(n.start.saturating_add(n.length)), key: n.key };
            let last = &mut last[usize::from(n.key)];
            match last.and_then(|i: usize| bars.get_mut(i)) {
                Some(b) if bar.from.abs_diff(b.from) < u16::MAX / STEPS => b.to = b.to.max(bar.to),
                _ => {
                    *last = Some(bars.len());
                    bars.push(bar);
                }
            }
        }
        Shape(bars.into())
    }

    /// Whether there's nothing to show: no notes, or only muted ones.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// How a shape is painted.
#[derive(Clone, Copy, Debug)]
pub struct Paint {
    /// The size in the screen's own pixels.
    pub width: usize,
    pub height: usize,
    /// How thick a note is, at most: thinner where the keys stand closer than that.
    pub line: usize,
    /// The colour (0xRRGGBB) and how much of it shows (0 to 1).
    pub colour: u32,
    pub alpha: f32,
}

/// The picture, row by row from its top left: premultiplied red, green, blue and alpha.
pub fn paint(shape: &Shape, p: Paint) -> Vec<[u8; 4]> {
    let mut out = vec![[0; 4]; p.width * p.height];
    let keys = || shape.0.iter().map(|b| b.key);
    let (Some(low), Some(high)) = (keys().min(), keys().max()) else { return out };
    if out.is_empty() {
        return out;
    }
    let alpha = p.alpha.clamp(0.0, 1.0);
    let [r, g, b] = [16, 8, 0].map(|shift| (f32::from((p.colour >> shift & 0xFF) as u8) * alpha).round() as u8);
    let colour = [r, g, b, (255.0 * alpha).round() as u8];
    // From the lowest key's row to the highest's; a part on fewer keys than the least stands in the middle.
    let span = usize::from((high - low).max(LEAST_KEYS - 1));
    let under = (span - usize::from(high - low)) / 2;
    let tall = (p.height / (span + 1)).clamp(1, p.line.max(1));
    let room = p.height - tall.min(p.height);
    let across = |at: u16| (usize::from(at) * p.width + usize::from(u16::MAX) / 2) / usize::from(u16::MAX);
    for bar in &shape.0 {
        let up = usize::from(bar.key - low) + under;
        let top = room - (up * room + span / 2) / span;
        let from = across(bar.from).min(p.width - 1);
        // A pixel short of its end, so the same note again shows as another; never less than one.
        let to = across(bar.to).saturating_sub(1).clamp(from + 1, p.width);
        for row in out.chunks_exact_mut(p.width).skip(top).take(tall) {
            row[from..to].fill(colour);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use mo_formats::NoteAttribute;

    const P: Paint = Paint { width: 96, height: 24, line: 2, colour: 0xFF_80_00, alpha: 1.0 };

    fn note(start: i64, length: i64, key: u8) -> NoteEvent {
        NoteEvent { start, length, key, velocity: 50_000, muted: false, step: false, attribute: NoteAttribute::NONE }
    }

    /// Where the picture has something: its first and last column and row.
    fn within(px: &[[u8; 4]], p: Paint) -> Option<(usize, usize, usize, usize)> {
        let lit = || (0..px.len()).filter(|&i| px[i][3] > 0);
        let (columns, rows) = (|| lit().map(|i| i % p.width), || lit().map(|i| i / p.width));
        Some((columns().min()?, columns().max()?, rows().min()?, rows().max()?))
    }

    #[test]
    fn the_part_fills_the_width_and_its_highest_note_is_at_the_top() {
        // Two bars: a low note through the first, a high one through the second.
        let shape = Shape::of(&[note(0, BAR, 40), note(BAR, BAR, 64)], 2);
        let px = paint(&shape, P);
        assert_eq!(within(&px, P), Some((0, 94, 0, 23)));
        assert!(px[23 * 96][3] > 0 && px[0][3] == 0, "the low note is first, at the foot");
        assert!(px[48][3] > 0 && px[23 * 96 + 48][3] == 0, "then the high one");
        // Half the part empty after the notes: half the picture is.
        let (_, right, ..) = within(&paint(&Shape::of(&[note(0, BAR, 40)], 2), P), P).unwrap();
        assert_eq!(right, 46);
    }

    #[test]
    fn a_part_on_one_note_stands_in_the_middle() {
        let (_, _, top, foot) = within(&paint(&Shape::of(&[note(0, BAR, 36)], 1), P), P).unwrap();
        assert!((9..=14).contains(&top) && (9..=14).contains(&foot), "{top} to {foot}");
    }

    #[test]
    fn notes_that_dont_play_arent_in_it_and_a_long_part_is_kept_small() {
        let muted = NoteEvent { muted: true, ..note(0, BAR, 60) };
        assert!(Shape::of(&[muted, note(0, 0, 60)], 4).is_empty());
        // Sixteen thousand notes on two keys, played in turn: both stay, no more of them than there's room to show.
        let many: Vec<_> = (0..16_000).map(|i| note(i * 24, 24, 36 + (i % 2) as u8 * 6)).collect();
        let shape = Shape::of(&many, 0);
        let of = |key| shape.0.iter().filter(|b| b.key == key).count();
        assert!((300..=520).contains(&of(36)) && (300..=520).contains(&of(42)), "{} and {}", of(36), of(42));
        // All through it, to its end.
        assert!(shape.0.last().is_some_and(|b| b.from > u16::MAX / 100 * 98));
    }

    #[test]
    fn a_long_note_right_after_a_short_one_on_its_key_isnt_lost() {
        let shape = Shape::of(&[note(0, 10, 60), note(10, 40 * BAR, 60)], 40);
        assert_eq!(*shape.0, [Bar { from: 0, to: u16::MAX, key: 60 }]);
    }

    #[test]
    fn it_paints_at_any_size() {
        let shapes = [
            Shape::default(),
            Shape::of(&[note(0, 1, 0), note(i64::from(i32::MAX), BAR, 127), note(-50, 10, 5)], -3),
            Shape::of(&[note(0, i64::MAX, 60)], 1),
        ];
        for shape in &shapes {
            for (width, height, line) in [(0, 0, 0), (1, 1, 1), (3, 5, 9), (200, 2, 2), (7, 40, 0)] {
                assert_eq!(paint(shape, Paint { width, height, line, ..P }).len(), width * height);
            }
        }
    }
}
