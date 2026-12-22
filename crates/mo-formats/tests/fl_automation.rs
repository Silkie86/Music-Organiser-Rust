//! Automation clips and the mixer in FL projects: the C# `ReadSong` tests for them, on the same made-up files.

// Test files may unwrap: a test that stops there has failed, which is what it should do.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use mo_formats::fl::automation::FlControl;
use mo_formats::fl::{events, song};

fn read_song(bytes: &[u8]) -> song::FlSong {
    song::read_song(&events::load(bytes).expect("an FL project"))
}

fn points(song: &song::FlSong, name: &str) -> Vec<(f64, f64)> {
    let a = song.automation.iter().find(|a| a.name == name).expect("the automation clip");
    a.points.iter().map(|p| ((p.beat * 1e4).round() / 1e4, (p.value * 1e4).round() / 1e4)).collect()
}

fn channel<'a>(song: &'a song::FlSong, name: &str) -> &'a song::FlChannel {
    song.channels.iter().find(|c| c.name == name).expect("the channel")
}

#[test]
fn leaves_out_automation_clips_switched_off_in_the_channel_rack() {
    let names = |s: song::FlSong| s.automation.into_iter().map(|a| a.name).collect::<Vec<_>>();
    assert_eq!(names(read_song(&fl_studio_25_automation(false, false))), ["Snare - Channel volume", "Serum - Cutoff"]);
    assert_eq!(names(read_song(&fl_studio_25_automation(false, true))), ["Serum - Cutoff"]);
}

#[test]
fn reads_automation_clips_and_what_they_move() {
    let song = read_song(&fl_studio_25_automation(true, false));
    let volume = song.automation.iter().find(|a| a.name == "Snare - Channel volume").expect("the volume clip");
    assert_eq!((volume.channel, volume.control), (Some(0), FlControl::Volume));
    // Placed in bar 2 and again in bar 4: it holds its last value through the gap, then starts again.
    assert_eq!(
        points(&song, "Snare - Channel volume"),
        [(4.0, 0.0), (8.0, 1.0), (12.0, 1.0), (12.0, 0.0), (16.0, 1.0)]
    );
    let cutoff = song.automation.iter().find(|a| a.name == "Serum - Cutoff").expect("the cutoff clip");
    assert_eq!((cutoff.channel, cutoff.control, cutoff.parameter), (Some(2), FlControl::PluginParameter, 205));
    assert_eq!(points(&song, "Serum - Cutoff"), [(0.0, 0.2), (2.0, 1.0), (4.0, 0.5)]);
    assert_eq!(song.curves[&3].len(), 3);
    let snare = channel(&song, "Snare");
    assert_eq!((snare.root_key, snare.pitch_cents, snare.pan, snare.volume), (57, -200, 0.25, 1.0));
}

#[test]
fn automated_on_off_mutes_what_plays_while_the_channel_is_off() {
    let song = read_song(&fl_studio_25_switched_and_mixer(false));

    // The on/off holds each point's value until the next, and the points just past the clip's end (as FL saves its sums
    // of point gaps) count as at its end, jump and all: off 0-4, on 4-8, off 8-12, then on.
    let on_off = song.automation.iter().find(|a| a.name == "Bass - Mute / solo").expect("the on/off clip");
    assert_eq!((on_off.channel, on_off.control), (Some(0), FlControl::OnOff));
    assert_eq!(points(&song, "Bass - Mute / solo"), [(0.0, 0.0), (4.0, 1.0), (8.0, 0.0), (12.0, 0.0), (12.0, 0.97)]);

    // The bass is switched off in the Channel Rack, but that's only where the automation left it: it plays while it's
    // on. The clip at beats 0-4 is off all the way through, so it's muted; at 4-8 it plays; at 10-14 only its first
    // note (beat 10) starts while it's off.
    let bass = channel(&song, "Bass");
    assert!(bass.enabled);
    assert_eq!(bass.switched_by, ["Bass - Mute / solo"]);
    assert_eq!(
        bass.clips.iter().map(|c| (c.start, c.muted)).collect::<Vec<_>>(),
        [(0, true), (384, false), (960, false)]
    );
    assert_eq!(bass.clips[2].notes.iter().map(|n| n.muted).collect::<Vec<_>>(), [true, false]);
    assert_eq!(bass.notes.iter().map(|n| n.start).collect::<Vec<_>>(), [384, 576, 1152]);

    // The vox is off from beat 2: its clip at 0-4 plays part of the way, the one at 4-6 is muted.
    let vox = channel(&song, "Vox");
    assert_eq!(
        vox.audio_clips.iter().map(|c| (c.muted, c.partly_off)).collect::<Vec<_>>(),
        [(false, true), (true, false)]
    );
}

#[test]
fn follows_every_clip_that_switches_a_channel_and_keeps_automated_effects_on() {
    let song = read_song(&fl_studio_25_switched_and_mixer(true));

    // The first clip leaves the bass on from beat 12; the second switches it off at 16 and on again at 20.
    let bass = channel(&song, "Bass");
    assert_eq!(bass.switched_by, ["Bass - Mute / solo", "Bass - Mute / solo #2"]);
    assert_eq!(
        bass.clips.iter().map(|c| (c.start, c.muted)).collect::<Vec<_>>(),
        [(0, true), (384, false), (960, false), (1536, true), (1920, false)]
    );

    // WOW2 was off when the song was saved, but automation switches it, so it stays on.
    let insert = song.inserts.iter().find(|i| i.index == 1).expect("insert 1");
    assert_eq!(insert.effects.iter().map(|e| e.enabled).collect::<Vec<_>>(), [true, true]);

    // A rise that jumps back down at the clip's end rises each time the clip plays.
    assert_eq!(points(&song, "Bass - Volume"), [(0.0, 0.0), (4.0, 1.0), (4.0, 0.0), (8.0, 1.0), (8.0, 0.0)]);
}

#[test]
fn where_clips_switching_a_channel_meet_the_one_starting_there_decides() {
    for on_linked_first in [false, true] {
        let song = read_song(&fl_studio_25_back_to_back(on_linked_first));

        // "Kick off" in bars 1 and 3, "Kick on" in bar 2, whichever is linked first in the file.
        let kick = channel(&song, "Kick");
        let mut switched = kick.switched_by.clone();
        switched.sort();
        assert_eq!(switched, ["Kick off", "Kick on"]);
        assert_eq!(
            kick.clips.iter().map(|c| (c.start, c.muted)).collect::<Vec<_>>(),
            [(0, true), (384, false), (768, true)],
            "{on_linked_first}"
        );

        // The volume clip placed again over the second half of itself takes over where it starts: halfway up, it starts
        // again.
        assert_eq!(points(&song, "Kick - Volume"), [(0.0, 0.0), (4.0, 0.5), (4.0, 0.0), (12.0, 1.0)]);
        // Placed again inside itself, it plays that stretch, then the longer placement carries on.
        assert_eq!(
            points(&song, "Kick - Pan"),
            [(0.0, 0.0), (2.0, 0.25), (2.0, 0.0), (4.0, 0.25), (4.0, 0.5), (8.0, 1.0)]
        );
        assert_eq!(points(&song, "Kick - Pitch"), [(0.0, 0.0), (4.0, 0.5), (8.0, 1.0)]);
    }
}

#[test]
fn reads_mixer_insert_settings_effect_slots_and_what_automation_moves_on_them() {
    let song = read_song(&fl_studio_25_switched_and_mixer(false));

    // Insert 1's fader is moved and its second effect, in slot 1, is switched off; the master is as FL leaves it.
    let insert = song.inserts.iter().find(|i| i.index == 1).expect("insert 1");
    assert_eq!(
        insert.effects.iter().map(|e| (e.name.as_str(), e.slot, e.enabled)).collect::<Vec<_>>(),
        [("Pro-Q 3", Some(0), true), ("WOW2", Some(1), false)]
    );
    assert_eq!((insert.fader, insert.pan, insert.moved()), (Some(9600), Some(0), true));
    assert_eq!(
        song.inserts.iter().map(|i| (i.index, i.fader, i.moved())).collect::<Vec<_>>(),
        [(0, Some(12800), false), (1, Some(9600), true)]
    );
    // Pattern 1's edit events: the plugin setting's moves play wherever the pattern does; the volume's aren't carried,
    // so the pattern is listed.
    assert_eq!(song.edit_events, [(1, "Bass".to_owned())]);
    let recorded = song.automation.iter().find(|a| a.name.contains("edit events")).expect("edit events");
    assert_eq!(recorded.name, "Bass - setting 2 (edit events)");
    assert_eq!((recorded.channel, recorded.control, recorded.parameter), (Some(0), FlControl::PluginParameter, 2));
    assert_eq!(recorded.starts, [0.5, 4.5, 10.5]);
    // Each placement also on its own, with the moves timed from where it starts, for a DAW with automation clips.
    type Part = (f64, f64, Vec<(f64, f64)>);
    let parts: Vec<Part> = recorded
        .parts
        .iter()
        .map(|p| (p.start, p.length, p.points.iter().map(|q| (q.beat, q.value)).collect()))
        .collect();
    // Each starts at the first move, half a beat in, and runs to the placement's end.
    let moves = vec![(0.0, 0.5), (0.25, 0.75), (0.5, 1.0), (3.5, 1.0)];
    assert_eq!(parts, [(0.5, 3.5, moves.clone()), (4.5, 3.5, moves.clone()), (10.5, 3.5, moves)]);
    // In each placement of the pattern (at beats 0, 4 and 10, four beats long) the setting is left alone until the
    // first edit event half a beat in, then goes 0.5, 0.75 (saved as FL 8 did) and 1, and holds until the next.
    let points: Vec<(f64, f64)> = recorded.points.iter().map(|p| (p.beat, p.value)).collect();
    assert_eq!(
        points,
        [
            (0.5, 0.5),
            (0.75, 0.75),
            (1.0, 1.0),
            (4.0, 1.0),
            (4.5, 1.0),
            (4.5, 0.5),
            (4.75, 0.75),
            (5.0, 1.0),
            (8.0, 1.0),
            (10.5, 1.0),
            (10.5, 0.5),
            (10.75, 0.75),
            (11.0, 1.0),
            (14.0, 1.0)
        ]
    );
    // Where each insert goes: insert 1's slots come before its routes, which still belong to it.
    assert_eq!(song.routes.into_iter().collect::<Vec<_>>(), [(0, vec![]), (1, vec![0, 2]), (2, vec![0])]);

    // Automation of a setting of the effect in insert 1's slot 0, of the tempo and of insert 1's fader.
    let moved: Vec<_> = song
        .automation
        .iter()
        .filter(|a| a.control != FlControl::OnOff)
        .map(|a| (a.name.as_str(), a.control, a.channel, a.insert, a.slot, a.parameter))
        .collect();
    assert_eq!(
        moved,
        [
            ("Pro-Q 3 - Gain", FlControl::InsertEffect, None, Some(1), Some(0), 3),
            ("Tempo", FlControl::Tempo, None, None, None, 5),
            ("Insert 1 - Volume", FlControl::InsertVolume, None, Some(1), Some(0), 0x1fc0),
            ("Bass - setting 2 (edit events)", FlControl::PluginParameter, Some(0), None, None, 2),
        ]
    );
}

#[test]
fn a_sample_on_a_channel_automation_switches_on_is_played() {
    // The bass has no sample, but the vox's channel is switched on by its light and only automated off part of the way.
    let info = mo_formats::fl::read_bytes(&fl_studio_25_switched_and_mixer(false));
    assert!(info.unplayed.is_empty(), "{:?}", info.unplayed);
}

/// The whole-app review of Dec 2026, ZG#5: a line that's bent or stepped in FL is drawn straight, which has to be said.
#[test]
fn an_automation_clip_whose_lines_arent_plain_straight_ones_is_named() {
    let plain = fl_studio_25_automation(false, false);
    assert!(read_song(&plain).shaped_lines.is_empty());
    // The volume clip's points: 0, then 1 four beats on. A tension on the second, then a kind of line of its own.
    let points = automation_points(&[(0.0, 0.0), (4.0, 1.0)]);
    let at = plain.windows(points.len()).position(|w| w == points).expect("the volume clip's points");
    let second = at + 21 + 24;
    let with = |field: usize, bytes: [u8; 4]| {
        let mut save = plain.clone();
        save[second + field..second + field + 4].copy_from_slice(&bytes);
        read_song(&save).shaped_lines
    };
    assert_eq!(with(16, 0.5f32.to_le_bytes()), ["Snare - Channel volume"]);
    assert_eq!(with(20, 0x0200_0002u32.to_le_bytes()), ["Snare - Channel volume"]);
    // What FL 25.2.5 writes on a new clip's last point (recipe save 03) is a plain line.
    assert!(with(20, 0x0200_0000u32.to_le_bytes()).is_empty());
    // The clip switched off in the Channel Rack plays nothing.
    let mut off = fl_studio_25_automation(false, true);
    let at = off.windows(points.len()).position(|w| w == points).expect("the volume clip's points");
    off[at + 21 + 24 + 16..at + 21 + 24 + 20].copy_from_slice(&0.5f32.to_le_bytes());
    assert!(read_song(&off).shaped_lines.is_empty());
}
