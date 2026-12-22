//! The automation clips in a Bitwig project: clips on a setting's automation lane, each with its own points (as
//! Bitwig 6.1.6 saves them, worked out from Solomon's MO Live Test saves, 2026-11-01 and 02). For the curves library:
//! each clip's shape can become a curve file ([`super::curve`]).
//!
//! A clip (class 0xd90) sits in its lane's timeline (lane 0x23d, field 0x2d8c, list 0x21f): 0x2af where it starts and
//! 0x26 its length in beats, 0x2d24 its name (a dropped curve's), and its points in 0x2ae9 . 0x10e9 . 0x48e . 0x21f,
//! each with 0x2af its beat in the clip's content, 0x28f its value and 0xba6 how the line to the next one bends. The
//! lane's 0x2a3 says what it moves: 0x133b the device ("Transport", "Mixer", a plugin) and 0x133a the setting.
//!
//! The content isn't always what plays: a clip split, trimmed or looped keeps every point it had, and its play range
//! (0x2adb) says which of them it plays, by the rule of any other clip ([`super::arrangement`]'s `timing`).

use super::arrangement::{Moved, Timing, moved, timing};
use super::curve::{bend_through, height_along};
use super::format::{Document, ObjId};

/// Goes up by one whenever the clips read from the same files change (rule 7), so the curves library reads every
/// Bitwig project again. 2 (the whole-app review of Dec 2026) gives the part of its content a split, trimmed or looped
/// clip plays, not the content from its start (ZO#1), and says what the lane moves, so the curves library keeps the pan
/// lanes too (ZO#3).
pub const VERSION: u32 = 2;

const CLIP: u32 = 0xd90;
const LANE: u32 = 0x23d;

/// A point of an automation clip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipPoint {
    /// Beats from the clip's start.
    pub beat: f64,
    /// The value as the lane saves it: 0 to 1 for a plugin's setting; the tempo's, a volume's and a pan's are as
    /// [`Moved`] says.
    pub value: f64,
    /// How the line to the next point bends, -1 to 1 (0 straight).
    pub bend: f64,
}

/// An automation clip in a project.
#[derive(Clone, Debug, PartialEq)]
pub struct AutomationClip {
    /// The clip's own name (a dropped curve's), or "".
    pub name: String,
    /// What the lane moves: the device ("Mixer", "Transport", a plugin's name) and the setting ("Volume", "Cutoff").
    pub device: String,
    pub setting: String,
    /// What the lane moves, by the setting's own ID: which values its points hold.
    pub moves: Moved,
    /// Where it starts in the song, in beats.
    pub start: f64,
    /// How long its points run, in beats: as long as the clip, or one round of its loop when it loops.
    pub length: f64,
    pub muted: bool,
    pub points: Vec<ClipPoint>,
    /// The whole of its content and the clip's length, when it plays only part of it: what [`VERSION`] 1 gave as its
    /// points, for the curves library to know the clip's curve by (a name or a hide you gave it then).
    pub content: Option<(Vec<ClipPoint>, f64)>,
}

/// Every automation clip in the project, in the order the file has them. A clip with no points is left out.
pub fn clips(doc: &Document) -> Vec<AutomationClip> {
    (0..doc.objects.len() as u32)
        .map(ObjId)
        .filter(|&o| doc.obj(o).class == CLIP)
        .filter_map(|o| clip(doc, o))
        .collect()
}

fn clip(doc: &Document, o: ObjId) -> Option<AutomationClip> {
    let c = doc.obj(o);
    let content = doc.field_obj(o, 0x2ae9).and_then(|h| doc.field_obj(h, 0x10e9))?;
    let list = doc.field_obj(content, 0x48e)?;
    let mut points: Vec<ClipPoint> = doc
        .field_list(list, 0x21f)
        .into_iter()
        .map(|p| doc.obj(p))
        .filter_map(|p| {
            Some(ClipPoint { beat: p.num(0x2af)?, value: p.num(0x28f)?, bend: p.num(0xba6).unwrap_or(0.0) })
        })
        .filter(|p| p.beat.is_finite() && p.value.is_finite())
        .collect();
    if points.is_empty() {
        return None;
    }
    points.sort_by(|a, b| a.beat.total_cmp(&b.beat));
    let (content, clip_length) = (points.clone(), c.num(0x26).unwrap_or(0.0));
    let (points, length) = played(points, timing(doc, o), clip_length);
    if points.is_empty() {
        return None;
    }
    let target = lane(doc, o).and_then(|l| doc.field_obj(l, 0x2a3));
    let (device, setting) =
        target.map(|t| (doc.obj(t).str(0x133b).to_owned(), doc.obj(t).str(0x133a).to_owned())).unwrap_or_default();
    Some(AutomationClip {
        name: c.str(0x2d24).to_owned(),
        device,
        setting,
        moves: moved(doc, target),
        start: c.num(0x2af).unwrap_or(0.0),
        length,
        muted: c.num(0x10f8).is_some_and(|m| m != 0.0),
        content: (points != content || length != clip_length).then_some((content, clip_length)),
        points,
    })
}

/// The part of a clip's content it plays, from the start of that part, and how long the part is. A clip that loops gives
/// one whole round of its loop once it plays every beat of it; before that, the longer of the run up to the loop's end
/// and the run after it. `points` are in time order. With a damaged length the content is given as it is.
fn played(points: Vec<ClipPoint>, t: Timing, length: f64) -> (Vec<ClipPoint>, f64) {
    if !(length.is_finite() && length > 0.0) {
        return (points, length);
    }
    let (from, to) = if t.looping && t.offset < t.loop_end {
        let run_up = t.loop_end - t.offset;
        let round = t.loop_end - t.loop_start;
        // Play that starts inside the loop has met each of its beats after one round's length; play that starts
        // before it, once it has reached the loop's end.
        let all_heard = if t.offset < t.loop_start { run_up } else { round };
        let after = t.loop_start + (length - run_up);
        if length >= all_heard - SAME_BEAT {
            (t.loop_start, t.loop_end)
        } else if length - run_up > run_up {
            (t.loop_start, after)
        } else {
            (t.offset, t.offset + length.min(run_up))
        }
    } else {
        (t.offset, t.offset + length)
    };
    (between(&points, from, to), to - from)
}

/// Two beats closer than this are one.
const SAME_BEAT: f64 = 1e-6;

/// The points from one beat to another, timed from the first. Where the content goes on past an edge, the line that
/// crosses it is cut there: at the value it has, the piece kept bent as it was. `points` are in time order.
fn between(points: &[ClipPoint], from: f64, to: f64) -> Vec<ClipPoint> {
    let (Some(first), Some(last)) = (points.first(), points.last()) else { return Vec::new() };
    // The points the piece starts and ends with: the one the line across each edge comes from and goes to. Of a jump
    // (two points on one beat) right on an edge, only the side that's played.
    let cut_before = first.beat < from - SAME_BEAT;
    let cut_after = last.beat > to + SAME_BEAT;
    let start = if cut_before { points.partition_point(|p| p.beat <= from + SAME_BEAT).saturating_sub(1) } else { 0 };
    let end = if cut_after { points.partition_point(|p| p.beat < to - SAME_BEAT) } else { points.len() - 1 };
    let mut out = Vec::new();
    for i in start..=end {
        let Some(p) = points.get(i) else { break };
        if p.beat > to + SAME_BEAT {
            let before = i.checked_sub(1).and_then(|b| points.get(b));
            let value = before.map_or(p.value, |b| piece(b, p, to, p.beat).0);
            out.push(ClipPoint { beat: to - from, value, bend: 0.0 });
            break;
        }
        let at = if p.beat < from - SAME_BEAT { from } else { p.beat };
        // The line on to the next point, as far as it's played; a jump, or the last point, has none.
        let (value, bend) = match points.get(i + 1) {
            Some(next) if next.beat > p.beat => {
                piece(p, next, at, if next.beat > to + SAME_BEAT { to } else { next.beat })
            }
            _ => (p.value, p.bend),
        };
        out.push(ClipPoint { beat: (at - from).max(0.0), value, bend });
    }
    out
}

/// The value at beat `at` on the line from `a` to `b`, and the bend of the piece from there to `stop`. How Bitwig itself
/// draws a bend isn't known, so it goes by the app's own drawing ([`height_along`]), as every curve here is shown.
fn piece(a: &ClipPoint, b: &ClipPoint, at: f64, stop: f64) -> (f64, f64) {
    if at <= a.beat && stop >= b.beat {
        return (a.value, a.bend);
    }
    let up = |beat: f64| height_along((beat - a.beat) / (b.beat - a.beat), a.bend);
    let (low, high) = (up(at), up(stop));
    let bend =
        if high - low > 1e-9 { bend_through((up(f64::midpoint(at, stop)) - low) / (high - low)) } else { a.bend };
    (a.value + (b.value - a.value) * low, bend)
}

/// The lane a clip was read inside, going up through the objects that hold it.
fn lane(doc: &Document, mut o: ObjId) -> Option<ObjId> {
    for _ in 0..8 {
        o = doc.obj(o).parent?.0;
        if doc.obj(o).class == LANE {
            return Some(o);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::super::format::{Object, Slot, Text, Value};
    use super::*;

    /// A lane moving `device`'s `setting` (whose own ID is `id`), holding one clip at beat 28 with these points (beat,
    /// value, bend), built as Bitwig saves it. `range`: where its play starts and its loop's start and length, and
    /// whether it loops.
    fn lane_with_clip(
        (device, setting, id): (&str, &str, &str),
        length: f64,
        range: Option<(f64, (f64, f64), bool)>,
        points: &[(f64, f64, f64)],
    ) -> Document {
        let mut doc = decode_empty();
        let point = |doc: &mut Document, beat: f64, value: f64, bend: f64| {
            let mut p = Object::new(0x108);
            p.set(0x2af, Value::F64(beat));
            p.set(0x28f, Value::F64(value));
            p.set(0xba6, Value::F64(bend));
            doc.add(p)
        };
        let ps: Vec<ObjId> = points.iter().map(|&(beat, value, bend)| point(&mut doc, beat, value, bend)).collect();
        let mut list = Object::new(0x6e);
        list.set(0x21f, Value::List(ps.iter().map(|&p| Slot::Obj(p)).collect()));
        let list = doc.add(list);
        let mut content = Object::new(0x3c);
        content.set(0x48e, Value::Obj(Slot::Obj(list)));
        let content = doc.add(content);
        let mut holder = Object::new(0xebc);
        holder.set(0x10e9, Value::Obj(Slot::Obj(content)));
        let holder = doc.add(holder);
        let mut clip = Object::new(CLIP);
        clip.set(0x2af, Value::F64(28.0));
        clip.set(0x26, Value::F64(length));
        clip.set(0x2d24, Value::Str(Text::new("Basic Sequence #1")));
        clip.set(0x2ae9, Value::Obj(Slot::Obj(holder)));
        if let Some((play, (loop_start, loop_length), looping)) = range {
            let mut loop_range = Object::new(0x58);
            loop_range.set(0x2af, Value::F64(loop_start));
            loop_range.set(0x26, Value::F64(loop_length));
            let loop_range = doc.add(loop_range);
            let mut start = Object::new(0x269);
            start.set(0x2af, Value::F64(play));
            let start = doc.add(start);
            let mut range = Object::new(0x267);
            range.set(0x992, Value::Obj(Slot::Obj(loop_range)));
            range.set(0x991, Value::Bool(looping.into()));
            range.set(0x98c, Value::Obj(Slot::Obj(start)));
            let range = doc.add(range);
            clip.set(0x2adb, Value::Obj(Slot::Obj(range)));
        }
        let clip = doc.add(clip);
        let mut target = Object::new(0xf1);
        target.set(0x133b, Value::Str(Text::new(device)));
        target.set(0x133a, Value::Str(Text::new(setting)));
        if !id.is_empty() {
            let mut own = Object::new(0x4c4);
            own.set(0x2bd, Value::Str(Text::new(id)));
            let own = doc.add(own);
            target.set(0x41, Value::Obj(Slot::Obj(own)));
        }
        let target = doc.add(target);
        let mut timeline = Object::new(0xd91);
        timeline.set(0x21f, Value::List(vec![Slot::Obj(clip)]));
        let timeline = doc.add(timeline);
        let mut lane = Object::new(LANE);
        lane.set(0x2a3, Value::Obj(Slot::Obj(target)));
        lane.set(0x2d8c, Value::Obj(Slot::Obj(timeline)));
        let lane = doc.add(lane);
        doc.obj_mut(clip).parent = Some((timeline, 0x21f));
        doc.obj_mut(timeline).parent = Some((lane, 0x2d8c));
        doc
    }

    /// The points of the one clip in a document, rounded, and how long they run.
    fn only(doc: &Document) -> (Vec<(f64, f64, f64)>, f64) {
        let found = clips(doc);
        assert_eq!(found.len(), 1);
        let round = |v: f64| (v * 1e6).round() / 1e6;
        let points = found[0].points.iter().map(|p| (round(p.beat), round(p.value), round(p.bend))).collect();
        (points, found[0].length)
    }

    const CUTOFF: (&str, &str, &str) = ("Acid V", "Cutoff", "");

    #[test]
    fn a_lanes_clip_gives_its_place_points_and_what_it_moves() {
        let doc = lane_with_clip(CUTOFF, 4.0, None, &[(2.0, 1.0, 0.0), (0.0, 0.0, 0.82), (4.0, 0.0, 0.0)]);
        let found = clips(&doc);
        assert_eq!(found.len(), 1);
        let c = &found[0];
        assert_eq!((c.name.as_str(), c.device.as_str(), c.setting.as_str()), ("Basic Sequence #1", "Acid V", "Cutoff"));
        assert_eq!((c.start, c.length, c.muted, c.moves), (28.0, 4.0, false, Moved::Other));
        let beats: Vec<(f64, f64, f64)> = c.points.iter().map(|p| (p.beat, p.value, p.bend)).collect();
        assert_eq!(beats, [(0.0, 0.0, 0.82), (2.0, 1.0, 0.0), (4.0, 0.0, 0.0)]);
        assert_eq!(c.content, None, "it plays all of it");
        // One that plays part of it still says what the whole is.
        let half = &clips(&lane_with_clip(CUTOFF, 2.0, None, &[(0.0, 0.0, 0.82), (2.0, 1.0, 0.0), (4.0, 0.0, 0.0)]))[0];
        assert_eq!((half.points.len(), half.content.clone()), (2, Some((c.points.clone(), 2.0))));
    }

    /// ZO#1: a clip split in two holds the whole content twice; each half plays its own part of it.
    #[test]
    fn each_half_of_a_split_clip_gives_the_part_it_plays() {
        // Up over 8 beats, down over 8: split at 4 and at 10, where no point is.
        let content = [(0.0, 0.0, 0.0), (8.0, 1.0, 0.0), (16.0, 0.0, 0.0)];
        let part =
            |play: f64, length: f64| only(&lane_with_clip(CUTOFF, length, Some((play, (0.0, 16.0), false)), &content));
        assert_eq!(part(0.0, 4.0), (vec![(0.0, 0.0, 0.0), (4.0, 0.5, 0.0)], 4.0));
        assert_eq!(part(4.0, 6.0), (vec![(0.0, 0.5, 0.0), (4.0, 1.0, 0.0), (6.0, 0.75, 0.0)], 6.0));
        assert_eq!(part(10.0, 6.0), (vec![(0.0, 0.75, 0.0), (6.0, 0.0, 0.0)], 6.0));
        // Between two points, both edges cut the one line.
        assert_eq!(part(2.0, 4.0), (vec![(0.0, 0.25, 0.0), (4.0, 0.75, 0.0)], 4.0));
        // The whole of it is as it was saved, and a part past its last point holds one value.
        assert_eq!(part(0.0, 16.0), (content.to_vec(), 16.0));
        assert_eq!(part(20.0, 4.0), (vec![(0.0, 0.0, 0.0)], 4.0));
    }

    #[test]
    fn a_cut_at_a_jump_keeps_only_the_side_that_plays() {
        let steps = [(0.0, 0.2, 0.0), (4.0, 0.2, 0.0), (4.0, 0.9, 0.0), (8.0, 0.4, 0.0), (8.0, 0.0, 0.0)];
        let part =
            |play: f64, length: f64| only(&lane_with_clip(CUTOFF, length, Some((play, (0.0, 8.0), false)), &steps)).0;
        assert_eq!(part(0.0, 4.0), [(0.0, 0.2, 0.0), (4.0, 0.2, 0.0)]);
        // The jump at the content's own end is kept, as it's saved.
        assert_eq!(part(4.0, 4.0), [(0.0, 0.9, 0.0), (4.0, 0.4, 0.0), (4.0, 0.0, 0.0)]);
    }

    /// A bent line cut in two draws the same picture: each piece starts where it was and passes through its own middle.
    #[test]
    fn a_bent_line_that_is_cut_keeps_its_picture() {
        let bent = [(0.0, 0.0, 0.8), (8.0, 1.0, 0.0)];
        let part =
            |play: f64, length: f64| only(&lane_with_clip(CUTOFF, length, Some((play, (0.0, 8.0), false)), &bent)).0;
        let at = |beat: f64| (height_along(beat / 8.0, 0.8) * 1e6).round() / 1e6;
        for (play, length) in [(0.0, 4.0), (4.0, 4.0), (3.0, 2.0)] {
            let found = part(play, length);
            assert_eq!(found.len(), 2, "{found:?}");
            assert_eq!((found[0].1, found[1].1), (at(play), at(play + length)));
            assert!(found[0].2 > 0.0 && found[0].2 < 0.8, "{found:?}");
            let middle = found[0].1 + (found[1].1 - found[0].1) * height_along(0.5, found[0].2);
            assert!((middle - at(play + length / 2.0)).abs() < 1e-5, "{play}: {middle}");
        }
    }

    #[test]
    fn a_looped_clip_gives_one_round_of_its_loop() {
        let content = [(0.0, 0.0, 0.0), (2.0, 1.0, 0.0), (4.0, 0.0, 0.0), (8.0, 1.0, 0.0)];
        let looped = |play: f64, looping: (f64, f64), length: f64| {
            only(&lane_with_clip(CUTOFF, length, Some((play, looping, true)), &content))
        };
        let round = (vec![(0.0, 0.0, 0.0), (2.0, 1.0, 0.0), (4.0, 0.0, 0.0)], 4.0);
        assert_eq!(looped(0.0, (0.0, 4.0), 16.0), round);
        // Its points may be all there are, but over one round, not the clip's whole length: another curve.
        let all = lane_with_clip(CUTOFF, 16.0, Some((0.0, (0.0, 8.0), true)), &content);
        assert_eq!(clips(&all)[0].content.as_ref().map(|c| (c.0.len(), c.1)), Some((4, 16.0)));
        // Split part-way through the loop, or started before it: the loop is still what it plays.
        assert_eq!(looped(3.0, (0.0, 4.0), 13.0), round);
        assert_eq!(looped(0.0, (4.0, 4.0), 16.0), (vec![(0.0, 0.0, 0.0), (4.0, 1.0, 0.0)], 4.0));
        // Too short for a whole round: the longest run of it.
        assert_eq!(looped(0.0, (0.0, 4.0), 2.0), (vec![(0.0, 0.0, 0.0), (2.0, 1.0, 0.0)], 2.0));
        assert_eq!(looped(3.0, (0.0, 4.0), 3.0), (vec![(0.0, 0.0, 0.0), (2.0, 1.0, 0.0)], 2.0));
        assert_eq!(looped(2.0, (0.0, 4.0), 3.0), (vec![(0.0, 1.0, 0.0), (2.0, 0.0, 0.0)], 2.0));
    }

    /// Numbers no clip holds leave the points as the file has them, and nothing hangs or panics.
    #[test]
    fn a_damaged_length_or_play_range_is_lived_through() {
        let content = [(0.0, 0.0, 0.0), (4.0, 1.0, 0.0)];
        for length in [f64::NAN, 0.0, -3.0, f64::INFINITY] {
            let doc = lane_with_clip(CUTOFF, length, None, &content);
            assert_eq!(clips(&doc)[0].points.len(), 2, "{length}");
        }
        for range in [(f64::NAN, (0.0, 4.0), true), (1e300, (1e300, -5.0), true), (-1e300, (0.0, f64::NAN), false)] {
            assert_eq!(only(&lane_with_clip(CUTOFF, 4.0, Some(range), &content)).0, content, "{range:?}");
        }
    }

    #[test]
    fn a_lane_says_what_it_moves_by_the_settings_own_id() {
        let moves = |target| clips(&lane_with_clip(target, 4.0, None, &[(0.0, 0.0, 0.0), (4.0, 1.0, 0.0)]))[0].moves;
        assert_eq!(moves(("Mixer", "Pan", "PANORAMA")), Moved::Pan);
        assert_eq!(moves(("Mixer", "Panorama", "PANORAMA")), Moved::Pan);
        assert_eq!(moves(("Mixer", "Pan", "")), Moved::Pan);
        assert_eq!(moves(("Transport", "Tempo", "TEMPO")), Moved::Tempo);
        assert_eq!(moves(("Mixer", "Volume", "VOLUME")), Moved::Volume);
        // A plugin's own setting by that name is still the plugin's.
        assert_eq!(moves(("Acid V", "Pan", "")), Moved::Other);
    }

    fn decode_empty() -> Document {
        let mut raw = b"BtWg".to_vec();
        raw.extend_from_slice(format!("000200010000{:08x}{:016x}00", 42, 0).as_bytes());
        super::super::format::decode(raw).unwrap()
    }
}
