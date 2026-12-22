//! Writing Ableton Live sets, and what the Live and Studio One writers do alike: each copy read back with the app's own
//! reader.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::path::Path;

use mo_formats::ableton::write as live;
use mo_formats::arrangement::{
    self, Arrangement, AudioPart, LaneKind, PreviewClip, PreviewLane, PreviewNote, TimeSignature,
};
use mo_formats::studio_one::write::{self as s1, SampleFormat, Written};

fn unknown(_: &str) -> Option<SampleFormat> {
    None
}

fn note(start: f64, length: f64, key: u8) -> PreviewNote {
    PreviewNote { start, length, key, velocity: 40_000, ..PreviewNote::default() }
}

fn song(lanes: Vec<PreviewLane>) -> Arrangement {
    Arrangement {
        view: "test",
        tempo: 120.0,
        signature: TimeSignature::FOUR_FOUR,
        lanes,
        markers: Vec::new(),
        notes: Vec::new(),
    }
}

/// The song written by both writers, each with what it reads back as.
fn both(song: &Arrangement) -> [(&'static str, Written, Arrangement); 2] {
    let set = live::write(song, &unknown, None);
    let s1 = s1::write(song, "Copy", &unknown);
    let back = |file: &str, bytes: &[u8]| arrangement::read_bytes(Path::new(file), bytes).remove(0);
    let (a, b) = (back("x.als", &set.bytes), back("x.song", &s1.bytes));
    [("Live", set, a), ("Studio One", s1, b)]
}

/// The whole-app review of 22 Dec, ZG-0: a step has no length of its own, and went into a Live set a tick long.
#[test]
fn an_fl_patterns_steps_get_a_length() {
    let mut clip = PreviewClip { length: 4.0, ..PreviewClip::default() };
    for (at, key, part) in [(0.0, 36, 0), (0.125, 36, 0), (3.9, 36, 0), (1.0, 38, 1)] {
        clip.notes.push(PreviewNote { step: true, part, ..note(at, 1.0 / 96.0, key) });
    }
    // One that isn't a step stays as short as it is.
    clip.notes.push(PreviewNote { part: 1, ..note(2.0, 0.03125, 38) });
    clip.parts = vec!["Kick".into(), "Snare".into()];
    let mut lane = PreviewLane::new("Track 1", LaneKind::Instrument);
    lane.clips = vec![clip];
    for (daw, _, back) in both(&song(vec![lane])) {
        let lengths: Vec<(&str, Vec<f64>)> = back
            .lanes
            .iter()
            .filter(|l| l.kind == LaneKind::Instrument)
            .map(|l| (l.name.as_str(), l.clips[0].notes.iter().map(|n| (n.length * 1e6).round() / 1e6).collect()))
            .collect();
        // A sixteenth, or up to the next one on its key, or to the pattern's end.
        assert_eq!(lengths, [("Kick", vec![0.125, 0.25, 0.1]), ("Snare", vec![0.25, 0.031_25])], "{daw}");
    }
}

/// ZG-6: the whole clip was put on the song's start, so everything in it came that much later than the other tracks.
#[test]
fn a_clip_that_starts_before_the_song_keeps_its_notes_where_they_were() {
    let mut keys = PreviewLane::new("Keys", LaneKind::Instrument);
    keys.clips = vec![
        PreviewClip {
            start: -0.05,
            length: 64.05,
            notes: vec![note(0.0, 1.0, 60), note(4.05, 1.0, 62)],
            ..PreviewClip::default()
        },
        // Wholly before the song: nowhere to put it.
        PreviewClip { start: -8.0, length: 4.0, notes: vec![note(0.0, 1.0, 64)], ..PreviewClip::default() },
    ];
    let part = |start: f64, length: f64| AudioPart {
        path: r"C:\Loops\Loop.wav".into(),
        start,
        length,
        from: 0.25,
        seconds_per_beat: Some(0.5),
        ..AudioPart::default()
    };
    let mut loops = PreviewLane::new("Loops", LaneKind::Audio);
    loops.clips = vec![PreviewClip {
        start: -1.0,
        length: 5.0,
        audio: vec![part(0.0, 0.5), part(0.5, 4.5)],
        ..PreviewClip::default()
    }];
    let early = song(vec![keys, loops]);
    for (daw, written, back) in both(&early) {
        let lane = |name: &str| back.lanes.iter().find(|l| l.name == name).unwrap();
        let starts: Vec<f64> = lane("Keys")
            .clips
            .iter()
            .flat_map(|c| c.notes.iter().map(move |n| ((c.start + n.start) * 1e6).round() / 1e6))
            .collect();
        assert_eq!(starts, [0.0, 4.0], "{daw}");
        // The audio that crosses the start is cut there: half a beat, a quarter of a second into the file.
        let audio: Vec<_> =
            lane("Loops").clips.iter().flat_map(|c| c.audio.iter().map(move |p| (c.start, p))).collect();
        assert_eq!(audio.len(), 1, "{daw}: {audio:?}");
        let (at, part) = audio[0];
        assert!(
            at.abs() < 1e-9 && (part.length - 4.0).abs() < 1e-6 && (part.from - 0.5).abs() < 1e-6,
            "{daw} {part:?}"
        );
        // What's written is counted, and what isn't is said.
        assert_eq!((written.notes, written.audio), (2, 1), "{daw}");
        assert_eq!((back.note_count(), back.audio_count()), (2, 1), "{daw}");
        for line in ["Where a note before the song's start plays: on its very start.", "Clips before the song's start."]
        {
            assert!(written.left_out.iter().any(|l| l == line), "{daw}: {line} {:?}", written.left_out);
        }
    }
}

/// ZG-1: a track's other takes are left out, and so aren't counted as written.
#[test]
fn a_tracks_other_takes_are_left_out_and_not_counted() {
    let part = AudioPart {
        path: r"C:\Loops\Vox.wav".into(),
        length: 4.0,
        seconds_per_beat: Some(0.5),
        ..AudioPart::default()
    };
    let clip = PreviewClip { length: 4.0, audio: vec![part], ..PreviewClip::default() };
    let mut vox = PreviewLane::new("Vox", LaneKind::Audio);
    vox.clips = vec![clip];
    let take = PreviewLane { layer: true, muted: true, name: "Layer 2".into(), depth: 1, ..vox.clone() };
    for (daw, written, back) in both(&song(vec![vox, take])) {
        assert_eq!((written.notes, written.audio, back.audio_count()), (0, 1, 1), "{daw}");
        assert!(written.left_out.iter().any(|l| l.starts_with("Takes that don't play")), "{daw}");
    }
}
