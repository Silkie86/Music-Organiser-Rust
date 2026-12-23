//! The small waveform on a sound's line in the Sounds list, painted: grey, and in its type's colour on the line picked.
//! A longer sound's waveform is longer, so the list shows which are short hits and which are loops and pads.

/// How long a sound fills the picture's width, and how short one takes the least of it ([`LEAST`]), in seconds. Between
/// them each doubling adds as much again: hits differ by tenths of a second, loops by whole ones.
const FULL_SECONDS: f64 = 8.0;
const SHORT_SECONDS: f64 = 0.1;
const LEAST: f64 = 0.16;

/// How a waveform is painted.
#[derive(Clone, Copy, Debug)]
pub struct Paint {
    /// The size in the screen's own pixels.
    pub width: usize,
    pub height: usize,
    /// How wide each line is, and each gap between two.
    pub line: usize,
    pub gap: usize,
    /// The colour (0xRRGGBB) and how much of it shows (0 to 1).
    pub colour: u32,
    pub alpha: f32,
}

/// The share of the width a sound of `seconds` takes.
fn share(seconds: f64) -> f64 {
    let at = (seconds.max(SHORT_SECONDS) / SHORT_SECONDS).log2() / (FULL_SECONDS / SHORT_SECONDS).log2();
    // A length that isn't a number takes the least.
    if at.is_finite() { LEAST + (1.0 - LEAST) * at.min(1.0) } else { LEAST }
}

/// The picture, row by row from its top left: premultiplied red, green, blue and alpha. Each line is as tall as the
/// loudest of the peaks it stands for, next to the loudest of all.
pub fn paint(peaks: &[f32], seconds: f64, p: Paint) -> Vec<[u8; 4]> {
    let mut out = vec![[0; 4]; p.width * p.height];
    if out.is_empty() || peaks.is_empty() {
        return out;
    }
    let step = (p.line + p.gap).max(1);
    let long = ((share(seconds) * p.width as f64).round() as usize).clamp(1, p.width);
    let lines = long.div_ceil(step);
    let loudest = peaks.iter().fold(0.0f32, |m, v| m.max(v.abs())).max(f32::EPSILON);
    let alpha = p.alpha.clamp(0.0, 1.0);
    let [r, g, b] = [16, 8, 0].map(|shift| (f32::from((p.colour >> shift & 0xFF) as u8) * alpha).round() as u8);
    let colour = [r, g, b, (255.0 * alpha).round() as u8];
    for i in 0..lines {
        let from = i * peaks.len() / lines;
        let to = ((i + 1) * peaks.len()).div_ceil(lines).clamp(from + 1, peaks.len());
        let loud = peaks[from..to].iter().fold(0.0f32, |m, v| m.max(v.abs())) / loudest;
        // At least a pixel or two, and about the middle.
        let tall = ((loud * p.height as f32).round() as usize).clamp(1 + (p.height + 1) % 2, p.height);
        let top = (p.height - tall) / 2;
        for row in out.chunks_exact_mut(p.width).skip(top).take(tall) {
            for pixel in row.iter_mut().skip(i * step).take(p.line.max(1)) {
                *pixel = colour;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: Paint = Paint { width: 100, height: 28, line: 2, gap: 2, colour: 0xFF_80_00, alpha: 1.0 };

    fn columns(px: &[[u8; 4]], p: Paint) -> Vec<usize> {
        (0..p.width).map(|x| (0..p.height).filter(|y| px[y * p.width + x][3] > 0).count()).collect()
    }

    #[test]
    fn a_line_is_as_tall_as_the_loudest_peak_it_stands_for() {
        // 25 lines for 50 peaks, two each: loud at the start, half as loud after.
        let mut peaks = vec![0.25; 50];
        peaks[1] = -0.5;
        let tall = columns(&paint(&peaks, 60.0, P), P);
        assert_eq!((tall[0], tall[1], tall[2], tall[3], tall[4]), (28, 28, 0, 0, 14));
    }

    #[test]
    fn a_longer_sound_is_longer_and_the_shortest_still_shows() {
        let long =
            |seconds| columns(&paint(&[1.0; 300], seconds, P), P).iter().rposition(|&n| n > 0).map_or(0, |x| x + 1);
        assert!(long(0.01) >= 14 && long(0.01) == long(0.1));
        assert!(long(0.1) < long(0.4) && long(0.4) < long(2.0) && long(2.0) < long(8.0));
        assert!(long(8.0) >= 98 && long(8.0) == long(600.0));
        assert_eq!(long(f64::NAN), long(0.1));
    }

    #[test]
    fn it_paints_at_any_size() {
        for (width, height) in [(0, 0), (1, 1), (3, 5), (48, 2), (7, 28)] {
            for peaks in [&[][..], &[0.0], &[1.0, 0.0, f32::NAN]] {
                for (line, gap) in [(0, 0), (2, 2)] {
                    let p = Paint { width, height, line, gap, ..P };
                    assert_eq!(paint(peaks, 1.0, p).len(), width * height);
                }
            }
        }
    }
}
