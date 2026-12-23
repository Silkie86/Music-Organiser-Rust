//! The small arrangement picture on a song's line in the Songs list ([`mo_formats::sketch::Sketch`], painted): grey, and
//! in its tracks' colours on the line picked. A longer song's picture is longer, so the list shows which are sketches of
//! an idea and which are whole songs.

use mo_formats::sketch::{BLOCKS, Sketch};

/// A song this long, in bars, fills the picture's width; a longer one is drawn as long.
const FULL_BARS: f32 = 160.0;

/// The least of the width a song takes, however short.
const LEAST: f32 = 0.06;

/// How a sketch is painted.
#[derive(Clone, Copy, Debug)]
pub struct Paint {
    /// The size in the screen's own pixels.
    pub width: usize,
    pub height: usize,
    /// The gap between two rows, in the same pixels.
    pub gap: usize,
    /// The theme's words' colour (0xRRGGBB): the grey is this, see-through.
    pub ink: u32,
    /// In the tracks' own colours.
    pub lit: bool,
    /// The theme is a light one: a track's colour is darkened to stand out, not lightened.
    pub light: bool,
}

/// The picture, row by row from its top left: premultiplied red, green, blue and alpha.
pub fn paint(sketch: &Sketch, p: Paint) -> Vec<[u8; 4]> {
    let mut out = vec![[0; 4]; p.width * p.height];
    let rows = sketch.rows.len();
    if out.is_empty() || rows == 0 {
        return out;
    }
    let long = ((sketch.bars / FULL_BARS).clamp(LEAST, 1.0) * p.width as f32).round().max(1.0) as usize;
    for (i, row) in sketch.rows.iter().enumerate() {
        // As tall as the next, to within a pixel; the gap is left out where the rows are too thin for one.
        let (top, end) = (i * p.height / rows, (i + 1) * p.height / rows);
        let bottom = end.saturating_sub(p.gap).max(top + 1).min(p.height);
        let colour = if !p.lit {
            // Every other row a little fainter, so rows playing together still read as rows.
            see_through(p.ink, if i % 2 == 0 { 0.36 } else { 0.27 })
        } else if row.colour == 0 {
            see_through(p.ink, 0.7)
        } else {
            see_through(stands_out(row.colour, p.light), 1.0)
        };
        for line in out.chunks_exact_mut(p.width).take(bottom).skip(top) {
            for (x, pixel) in line.iter_mut().take(long).enumerate() {
                // The block under the pixel's middle; in a picture with fewer pixels than blocks, every block the pixel
                // covers, so a short clip still shows.
                let blocks = BLOCKS as usize;
                let (first, last) = if long < blocks {
                    (x * blocks / long, ((x + 1) * blocks).div_ceil(long) - 1)
                } else {
                    let middle = (2 * x + 1) * blocks / (2 * long);
                    (middle, middle)
                };
                if (first..=last).any(|b| row.blocks >> b & 1 == 1) {
                    *pixel = colour;
                }
            }
        }
    }
    out
}

fn channels(rgb: u32) -> [f32; 3] {
    [16, 8, 0].map(|shift| f32::from((rgb >> shift & 0xFF) as u8))
}

fn see_through(rgb: u32, alpha: f32) -> [u8; 4] {
    let [r, g, b] = channels(rgb).map(|c| (c * alpha).round() as u8);
    [r, g, b, (255.0 * alpha).round() as u8]
}

/// A track's colour, moved towards white (or black, in a light theme) until it can be told from the list behind it.
fn stands_out(rgb: u32, light: bool) -> u32 {
    let c = channels(rgb);
    let bright = (0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]) / 255.0;
    let (towards, share) = if light {
        (0.0, if bright > 0.6 { (bright - 0.6) / bright } else { 0.0 })
    } else {
        (255.0, if bright < 0.45 { (0.45 - bright) / (1.0 - bright) } else { 0.0 })
    };
    c.iter().fold(0, |all, c| all << 8 | (c + (towards - c) * share).round() as u32)
}

#[cfg(test)]
mod tests {
    use mo_formats::sketch::Row;

    use super::*;

    const GREY: Paint = Paint { width: 128, height: 10, gap: 1, ink: 0xFF_FF_FF, lit: false, light: false };

    fn row(colour: u32, blocks: u64) -> Row {
        Row { colour, blocks }
    }

    #[test]
    fn a_picture_shows_where_the_tracks_play_as_long_as_the_song() {
        // Half as long as the full width: 64 pixels, one a block.
        let s = Sketch { bars: 80.0, rows: vec![row(0xFF_00_00, 1), row(0, u64::MAX)] };
        let px = paint(&s, GREY);
        let at = |x: usize, y: usize| px[y * GREY.width + x][3] > 0;
        assert_eq!(px.len(), 1280);
        assert!(at(0, 0) && at(0, 3) && !at(0, 4) && !at(1, 0), "one block, then the gap");
        assert!(at(63, 5) && !at(64, 5) && !at(63, 9), "the song's end, and the gap under the last row");
    }

    #[test]
    fn a_short_clip_shows_in_a_small_picture_too() {
        for width in [4, 12, 48, 63, 64, 200] {
            for block in 0..BLOCKS {
                let s = Sketch { bars: 160.0, rows: vec![row(0, 1 << block)] };
                let px = paint(&s, Paint { width, height: 1, ..GREY });
                assert!(px.iter().any(|p| p[3] > 0), "block {block} at {width}");
            }
        }
    }

    #[test]
    fn it_paints_at_any_size_and_length() {
        let rows = vec![row(1, u64::MAX); mo_formats::sketch::MOST_ROWS];
        for bars in [0.01, 1e9] {
            for (width, height) in [(0, 0), (1, 1), (3, 5), (48, 7)] {
                for lit in [false, true] {
                    let s = Sketch { bars, rows: rows.clone() };
                    let px = paint(&s, Paint { width, height, lit, gap: 2, ..GREY });
                    assert_eq!(px.len(), width * height);
                    assert!(px.first().is_none_or(|p| p[3] > 0), "{bars} {width}x{height}");
                }
            }
        }
    }

    #[test]
    fn a_colour_too_dark_or_too_pale_is_moved_until_it_shows() {
        assert_eq!((stands_out(0xE8_A1_4B, false), stands_out(0x20_40_60, true)), (0xE8_A1_4B, 0x20_40_60));
        assert_eq!(stands_out(0, false), 0x73_73_73);
        assert_eq!(stands_out(0xFF_FF_FF, true), 0x99_99_99);
    }
}
