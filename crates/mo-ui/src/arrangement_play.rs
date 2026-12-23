//! Plays the song's MIDI from the arrangement on the Songs page, each instrument with a General MIDI sound
//! (`mo_app::arrangement_play`), through the one player Sounds plays through ([`crate::sounds::player`]). The synth
//! makes the song as it plays (`mo_audio::gm::SongSound`), so it starts at once from wherever the playhead is,
//! however long the song is. Playing it stops what plays elsewhere, and a play there stops it.
//!
//! The playhead: Play starts from it, a click on the ruler moves it (and the song with it while it plays), and while
//! it plays the view follows it a page at a time. Stop puts it back where the play started, as a DAW does.
//!
//! The Sounds panel lists the song's instruments with the sound each plays with; a click on one opens General MIDI's
//! families and their sounds to pick another, remembered for the song. A pick while it plays is heard at once.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use mo_app::arrangement_play::{self as play, PickedFor, Sound, Voice, YourSounds};
use mo_app::{background, log};
use mo_formats::arrangement::Arrangement;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::{AppWindow, ArrChoice, ArrSound, ArrangementData};

/// The keys of these plays with the player start with this.
const PLAY_KEY: &str = "arrangement:";

/// Counts the plays asked for (and stops), so a play that gets going after a newer one or a stop stays quiet (newest
/// wins, rule 12).
static ASKED: AtomicU64 = AtomicU64::new(0);

/// Counts the arrangements shown, so instruments matched for an older one are dropped.
static SHOWN: AtomicU64 = AtomicU64::new(0);

/// How far ahead of where the song is a new sound is made to start, in seconds: time enough to make its start before
/// the song gets there ([`play_song`]).
const NEW_SOUND_AHEAD: f64 = 0.5;

#[derive(Default)]
struct State {
    /// The song as the song library knows it, which your sounds are kept for (its key "": they're not kept).
    song: PickedFor,
    arrangement: Option<Arc<Arrangement>>,
    /// The song's instruments, once matched.
    voices: Option<Arc<Vec<Voice>>>,
    /// The sounds you picked for the song's instruments.
    yours: HashMap<String, Sound>,
    /// Where the playhead is, in beats, and where the play under way started; whether it's been put anywhere (it
    /// shows once it has, or while playing).
    at: f64,
    from: f64,
    placed: bool,
    /// A play is asked for (it may still be getting going), and the player's key for it once it has it.
    playing: bool,
    key: Option<String>,
    /// The player's key for a play asked for that it hasn't got yet. With a new sound picked, the play under `key` goes
    /// on meanwhile, and the playhead with it.
    coming: Option<String>,
    /// Play was pressed before the instruments were matched: it plays once they are.
    waiting: bool,
    /// The panel line whose sounds are shown to pick from, and the family shown there.
    open: Option<usize>,
    family: usize,
}

impl State {
    /// The play that was coming is the one under way, once the player has it (`playing`, its key now).
    fn arrived(&mut self, playing: Option<&str>) {
        if self.coming.is_some() && self.coming.as_deref() == playing {
            self.key = self.coming.take();
        }
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static ROWS: Rc<VecModel<ArrSound>> = Rc::new(VecModel::default());
    static CHOICES: Rc<VecModel<ArrChoice>> = Rc::new(VecModel::default());
    static WINDOW: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
}

/// Play's key, from the one shortcut list (rule 15): again after a key is changed in Settings.
pub fn show_keys(app: &AppWindow, shortcuts: &mo_app::shortcuts::Shortcuts) {
    app.global::<ArrangementData>().set_play_key(shortcuts.shown_key("app.play").into());
}

pub fn connect(app: &AppWindow) {
    let data = app.global::<ArrangementData>();
    ROWS.with(|rows| data.set_sounds(ModelRc::from(rows.clone())));
    CHOICES.with(|c| data.set_family_sounds(ModelRc::from(c.clone())));
    data.set_families(ModelRc::new(VecModel::from(
        play::FAMILIES.iter().map(|f| SharedString::from(*f)).collect::<Vec<_>>(),
    )));
    WINDOW.with(|w| *w.borrow_mut() = Some(app.as_weak()));
    let weak = app.as_weak();
    data.on_toggle_play(move || {
        if let Some(app) = weak.upgrade() {
            toggle_play(&app);
        }
    });
    let weak = app.as_weak();
    data.on_tick(move || {
        if let Some(app) = weak.upgrade() {
            tick(&app);
        }
    });
    let weak = app.as_weak();
    data.on_pick_line(move |i| {
        if let Some(app) = weak.upgrade() {
            pick_line(&app, usize::try_from(i).ok());
        }
    });
    let weak = app.as_weak();
    data.on_show_family(move |f| {
        if let Some(app) = weak.upgrade() {
            STATE.with(|s| s.borrow_mut().family = usize::try_from(f).unwrap_or(0).min(play::DRUMS));
            show_choices(&app);
        }
    });
    let weak = app.as_weak();
    data.on_pick_sound(move |k| {
        if let Some(app) = weak.upgrade() {
            let family = STATE.with(|s| s.borrow().family);
            if let Some(sound) = usize::try_from(k).ok().and_then(|k| play::family_sounds(family).get(k).copied()) {
                pick_sound(&app, Some(sound));
            }
        }
    });
    let weak = app.as_weak();
    data.on_matched_sound(move || {
        if let Some(app) = weak.upgrade() {
            pick_sound(&app, None);
        }
    });
}

/// The song whose arrangement is shown next, as the song library knows it, which your sounds are kept for.
pub fn for_song(song: PickedFor) {
    STATE.with(|s| s.borrow_mut().song = song);
}

/// The arrangement on show changed (another song, or another of its views), or there's none now: what plays of the
/// one before stops, and the new one's instruments are matched.
pub fn shown(app: &AppWindow, arrangement: Option<Arc<Arrangement>>) {
    let same = STATE.with(|s| match (&s.borrow().arrangement, &arrangement) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    });
    if same {
        return;
    }
    stop(app);
    let shown = SHOWN.fetch_add(1, Ordering::SeqCst) + 1;
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.arrangement = arrangement.clone();
        s.voices = None;
        s.at = 0.0;
        s.from = 0.0;
        s.placed = false;
        s.open = None;
        s.waiting = false;
        s.yours = YourSounds::from_setting(crate::settings::value(play::SOUNDS_KEY).as_deref()).of(&s.song);
    });
    let data = app.global::<ArrangementData>();
    data.set_play_note(SharedString::new());
    data.set_sound_open(-1);
    show_voices(app);
    let Some(a) = arrangement else { return };
    // Matched off the window's thread (rule 12), but for the screenshots, which have no event loop to post to.
    if crate::arrangement::drawing_here() {
        voices_matched(app, shown, Arc::new(play::voices(&a)));
        return;
    }
    let weak = app.as_weak();
    let started = background::spawn("Match the song's instruments to sounds", move || {
        if SHOWN.load(Ordering::SeqCst) != shown {
            return;
        }
        // Always answered: Play may be waiting for it.
        let voices = mo_catch::catch_crash(std::panic::AssertUnwindSafe(|| Arc::new(play::voices(&a))));
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = weak.upgrade() else { return };
            match voices {
                Ok(voices) => voices_matched(&app, shown, voices),
                Err(_) => not_matched(&app, shown),
            }
        });
    });
    if let Err(e) = started {
        log::warning("Arrangement", &format!("Couldn't match the song's instruments to sounds: {e}"));
        not_matched(app, shown);
    }
}

/// The instruments of the arrangement shown as `shown` couldn't be matched (the log says why): there's nothing to play,
/// and a Play pressed meanwhile stops rather than waiting for ever.
fn not_matched(app: &AppWindow, shown: u64) {
    if SHOWN.load(Ordering::SeqCst) != shown {
        return;
    }
    let waiting = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.voices = Some(Arc::default());
        std::mem::take(&mut s.waiting)
    });
    show_voices(app);
    if waiting {
        stopped(app, Some("This song's MIDI couldn't be made ready to play.".into()));
    }
}

/// The instruments of the arrangement shown as `shown` are matched: shown in the panel, and played if Play was
/// pressed meanwhile.
fn voices_matched(app: &AppWindow, shown: u64, voices: Arc<Vec<Voice>>) {
    if SHOWN.load(Ordering::SeqCst) != shown {
        return;
    }
    let waiting = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.voices = Some(voices);
        std::mem::take(&mut s.waiting)
    });
    show_voices(app);
    if waiting {
        start(app);
    }
}

/// The panel's lines, the Sounds chip and Play's tooltip, as the instruments and your sounds are now.
fn show_voices(app: &AppWindow) {
    let data = app.global::<ArrangementData>();
    let (rows, badge, count, open) = STATE.with(|s| {
        let s = s.borrow();
        let voices = s.voices.as_deref().map(Vec::as_slice).unwrap_or_default();
        let rows: Vec<ArrSound> = voices
            .iter()
            .map(|v| {
                let sound = play::sound_of(v, &s.yours);
                ArrSound {
                    name: v.name.as_str().into(),
                    sound: sound.name().into(),
                    tip: play::sound_tip(v, sound).into(),
                    yours: sound != v.matched,
                    colour: v.colour.map(colour).unwrap_or_default(),
                    has_colour: v.colour.is_some(),
                }
            })
            .collect();
        (rows, play::sounds_badge(voices, &s.yours), voices.len(), s.open)
    });
    ROWS.with(|model| {
        // Line by line, so the panel keeps its place as a sound is picked.
        if model.row_count() == rows.len() {
            for (i, row) in rows.into_iter().enumerate() {
                if model.row_data(i).as_ref() != Some(&row) {
                    model.set_row_data(i, row);
                }
            }
        } else {
            model.set_vec(rows);
        }
    });
    data.set_sounds_badge(badge.into());
    let known = STATE.with(|s| s.borrow().voices.is_some());
    data.set_can_play(count > 0 || !known && STATE.with(|s| s.borrow().arrangement.is_some()));
    data.set_play_tip(play::play_tip(known.then_some(count)).into());
    if count == 0 {
        data.set_sounds_open(false);
    }
    data.set_sound_open(open.and_then(|o| i32::try_from(o).ok()).unwrap_or(-1));
    show_choices(app);
}

/// A track's colour (0xRRGGBB) for the panel's dot.
fn colour(rgb: u32) -> slint::Color {
    slint::Color::from_rgb_u8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// The sounds of the family shown under the open line, the one it plays with lit.
fn show_choices(app: &AppWindow) {
    let (family, playing) = STATE.with(|s| {
        let s = s.borrow();
        let playing = s.open.and_then(|o| s.voices.as_ref()?.get(o).map(|v| play::sound_of(v, &s.yours)));
        (s.family, playing)
    });
    let choices: Vec<ArrChoice> = play::family_sounds(family)
        .into_iter()
        .map(|sound| ArrChoice { name: sound.name().into(), on: Some(sound) == playing })
        .collect();
    CHOICES.with(|model| model.set_vec(choices));
    app.global::<ArrangementData>().set_family_shown(i32::try_from(family).unwrap_or(0));
}

/// A click on a panel line: its sounds open under it, on the family of the sound it plays with; on the open line,
/// they close.
fn pick_line(app: &AppWindow, line: Option<usize>) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.open == line {
            s.open = None;
            return;
        }
        s.open = line;
        let sound = line.and_then(|l| s.voices.as_ref()?.get(l).map(|v| play::sound_of(v, &s.yours)));
        if let Some(sound) = sound {
            s.family = play::family_of(sound);
        }
    });
    show_voices(app);
}

/// Picks `sound` for the open line's instrument (none: back to the one matched to it), keeps it for the song, and
/// while the song plays, plays on with it from where it is.
fn pick_sound(app: &AppWindow, sound: Option<Sound>) {
    let picked = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let voice = s.open.and_then(|o| s.voices.as_ref()?.get(o).cloned())?;
        // The matched one isn't kept as yours: it's what plays anyway.
        let sound = sound.filter(|sound| *sound != voice.matched);
        match sound {
            Some(sound) => s.yours.insert(voice.name.clone(), sound),
            None => s.yours.remove(&voice.name),
        };
        Some((s.song.clone(), voice.name, sound, s.playing))
    });
    let Some((song, name, sound, playing)) = picked else { return };
    if !song.key.is_empty() {
        let mut yours = YourSounds::from_setting(crate::settings::value(play::SOUNDS_KEY).as_deref());
        yours.pick(&song, &name, sound);
        if !crate::settings::remember(play::SOUNDS_KEY, &yours.setting()) {
            log::warning("Arrangement", "The sound picked is used until the app closes: the settings can't be kept");
        }
    }
    show_voices(app);
    if playing {
        // Heard at once: the song plays on from where it is with the new sound.
        let (at, from) = STATE.with(|s| {
            let s = s.borrow();
            (s.at, s.from)
        });
        start_at(app, at, from, true);
    }
}

/// Whether the arrangement is playing now.
pub fn playing() -> bool {
    STATE.with(|s| s.borrow().playing)
}

/// Space and the Play button: plays the song's MIDI from the playhead, or stops it. False when no arrangement is
/// shown (so the key goes on).
pub fn toggle_play(app: &AppWindow) -> bool {
    let (shown, playing) = STATE.with(|s| {
        let s = s.borrow();
        (s.arrangement.is_some(), s.playing)
    });
    if !shown {
        return false;
    }
    if playing {
        stop(app);
    } else {
        start(app);
    }
    true
}

/// Plays from the playhead, the view going there with it.
fn start(app: &AppWindow) {
    crate::arrangement::follow_again();
    let at = STATE.with(|s| s.borrow().at);
    start_at(app, at, at, false);
}

/// Plays from `at` (beats), the play having started at `from` (where Stop puts the playhead back). Going on
/// (`going_on`, for a new sound), the play under way is heard until the new one takes its place where it is by then;
/// `at` is only for when there's none.
fn start_at(app: &AppWindow, at: f64, from: f64, going_on: bool) {
    let data = app.global::<ArrangementData>();
    // What plays elsewhere would be cut off by it, or start over it later.
    crate::sounds::stop_for_another(app);
    crate::midi::stop_for_another(app);
    crate::curve_editor::call_off_tone();
    crate::song_player::stop_for_another(app);
    let id = ASKED.fetch_add(1, Ordering::SeqCst) + 1;
    // Asked after the count: a play asked for before this one is in the player by now, or never will be.
    let now = crate::sounds::player().playing();
    let ready = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.arrived(now.as_deref());
        s.playing = true;
        s.key = s.key.take().filter(|key| going_on && now.as_deref() == Some(key.as_str()));
        s.coming = Some(format!("{PLAY_KEY}{id}"));
        s.at = at;
        s.from = from;
        let a = s.arrangement.clone()?;
        match s.voices.clone() {
            Some(voices) => Some((a, voices, s.yours.clone(), s.key.clone())),
            None => {
                s.waiting = true;
                None
            }
        }
    });
    data.set_playing(true);
    data.set_play_note(SharedString::new());
    let Some((a, voices, yours, before)) = ready else { return };
    if voices.is_empty() {
        stopped(app, Some("This song has no MIDI to play.".into()));
        return;
    }
    let chosen = crate::settings::value(mo_app::midi::SOUNDFONT_KEY);
    let found = crate::midi::soundfont_found();
    let weak = app.as_weak();
    let started = background::spawn("Play the song's MIDI", move || {
        let wanted = move || ASKED.load(Ordering::SeqCst) == id;
        // Always answered, so Play can't stay lit with nothing playing.
        let played = mo_catch::catch_crash(std::panic::AssertUnwindSafe(|| {
            play_song(&a, &voices, &yours, at, before.as_deref(), found, chosen.as_deref(), id, &wanted)
        }))
        .unwrap_or_else(|_| Err("Something went wrong making its sound.".into()));
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = weak.upgrade() else { return };
            if !wanted() {
                return;
            }
            match played {
                Ok(key) => STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    s.key = Some(key);
                    s.coming = None;
                }),
                Err(why) => {
                    log::warning("Arrangement", &format!("The song's MIDI couldn't play: {why}"));
                    // Nor does the play it was to take the place of go on, as the page says it's stopped.
                    let player = crate::sounds::player();
                    if player.playing().is_some_and(|key| key.starts_with(PLAY_KEY)) {
                        player.stop();
                    }
                    stopped(&app, Some(why));
                }
            }
        });
    });
    if let Err(e) = started {
        stopped(app, Some(format!("Couldn't start playing: {e}")));
    }
}

/// Makes the song's MIDI into sound from `at` (beats) and plays it, unless a newer play or a stop came meanwhile.
/// Gives the player's key for it. Off the window's thread: the SoundFont may be read here the first time, and it may
/// wait.
///
/// While the player still has this page's play `before` (a new sound was picked as it plays), it's made from a little
/// ahead of where that is, and takes its place as it gets there, so the song goes on without a jump: made from where
/// it was when the sound was picked, it went back by as long as the making took (the 19 December 2026 review's GM-6).
#[allow(clippy::too_many_arguments)]
fn play_song(
    a: &Arrangement,
    voices: &[Voice],
    yours: &HashMap<String, Sound>,
    at: f64,
    before: Option<&str>,
    found: Option<PathBuf>,
    chosen: Option<&str>,
    id: u64,
    wanted: &dyn Fn() -> bool,
) -> Result<String, String> {
    let path = found
        .or_else(|| crate::midi::soundfont_on_disk(chosen, &mo_app::paths::data_dir()))
        .ok_or("To hear the song's MIDI, choose a General MIDI SoundFont (.sf2) on the MIDI page first.")?;
    let font = crate::midi::font_at(&path)?;
    let tempo = play::bpm(a);
    let played: Vec<(Vec<mo_audio::gm::Note>, u8, bool)> = voices
        .iter()
        .map(|v| {
            let (notes, program, drums) = v.plays(play::sound_of(v, yours));
            let notes = notes
                .iter()
                .map(|n| mo_audio::gm::Note { start: n.start, length: n.length, key: n.key, velocity: n.velocity7() })
                .collect();
            (notes, program, drums)
        })
        .collect();
    let parts: Vec<mo_audio::gm::Part> = played
        .iter()
        .map(|(notes, program, drums)| mo_audio::gm::Part {
            notes,
            ppq: mo_midi::PPQ,
            length: 0,
            tempo,
            program: *program,
            drums: *drums,
        })
        .collect();
    let song = Arc::new(mo_audio::gm::SongSound::new(&font, &parts));
    drop(parts);
    drop(played);
    let player = crate::sounds::player();
    let going_on = || before.is_some_and(|before| player.playing().as_deref() == Some(before));
    let last = song.seconds();
    let seconds = match player.position().filter(|_| going_on()) {
        Some(now) => (now + NEW_SOUND_AHEAD).min(last),
        None => play::seconds_at(a, at),
    };
    let stream = mo_audio::play::Stream::made(song, seconds, wanted).map_err(|e| e.to_string())?;
    // At once when it took longer to make than that. Never waited for long: an output that's gone stands still.
    let longest = Instant::now() + Duration::from_secs_f64(2.0 * NEW_SOUND_AHEAD);
    while wanted() && going_on() && Instant::now() < longest && player.position().is_some_and(|now| now < seconds) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let key = format!("{PLAY_KEY}{id}");
    player.play_stream_if(stream, key.clone(), || if wanted() { Ok(()) } else { Err(String::new()) }).map(|()| key)
}

/// While it plays: the playhead where the player is, the view following it. When the player has something else now
/// (a sound played another way), it's stopped.
fn tick(app: &AppWindow) {
    let player = crate::sounds::player();
    let now = player.playing();
    let (key, a) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.arrived(now.as_deref());
        (s.key.clone(), s.arrangement.clone())
    });
    let (Some(key), Some(a)) = (key, a) else { return };
    if now.as_deref() != Some(key.as_str()) {
        stopped(app, None);
        return;
    }
    let Some(seconds) = player.position() else { return };
    let beat = play::beat_at(&a, seconds);
    STATE.with(|s| s.borrow_mut().at = beat);
    crate::arrangement::place_playhead(app, Some(beat), true);
}

/// A press on the ruler at `beat`: the playhead goes there, and the song with it while it plays.
pub fn ruler(app: &AppWindow, beat: f64) {
    let now = crate::sounds::player().playing();
    let (playing, key, a) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.arrived(now.as_deref());
        s.at = beat;
        s.placed = true;
        if !s.playing {
            s.from = beat;
        }
        // With another play coming to take its place, a move of this one would be undone by it.
        (s.playing, s.key.clone().filter(|_| s.coming.is_none()), s.arrangement.clone())
    });
    crate::arrangement::place_playhead(app, Some(beat), false);
    if !playing {
        return;
    }
    match (key, a) {
        (Some(key), Some(a)) if now.as_deref() == Some(key.as_str()) => {
            crate::sounds::player().seek(play::seconds_at(&a, beat));
            // Stop goes back to where you moved it to.
            STATE.with(|s| s.borrow_mut().from = beat);
        }
        // Still getting going: started again from there.
        _ => start_at(app, beat, beat, false),
    }
}

/// The view moved: the playhead keeps to its beat.
pub fn view_moved(app: &AppWindow) {
    let (at, shown) = STATE.with(|s| {
        let s = s.borrow();
        (s.at, s.playing || s.placed)
    });
    crate::arrangement::place_playhead(app, shown.then_some(at), false);
}

/// Stops the song's MIDI, the playhead back where the play started. Whatever of this page's the player has stops:
/// also one whose key isn't known here yet (it got going just as a newer play or this stop was asked for), and the
/// one still playing while a new sound's play gets going.
fn stop(app: &AppWindow) {
    ASKED.fetch_add(1, Ordering::SeqCst);
    let player = crate::sounds::player();
    if player.playing().is_some_and(|key| key.starts_with(PLAY_KEY)) {
        player.stop();
    }
    stopped(app, None);
}

/// It's no longer playing (stopped, ended, or another sound took its place): the button and playhead say so, and
/// `why` when it couldn't play. A play still on its way doesn't start after it.
fn stopped(app: &AppWindow, why: Option<String>) {
    ASKED.fetch_add(1, Ordering::SeqCst);
    let at = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let was = s.playing;
        s.playing = false;
        s.key = None;
        s.coming = None;
        s.waiting = false;
        if was {
            s.at = s.from;
        }
        (s.placed || s.at > 0.0).then_some(s.at)
    });
    let data = app.global::<ArrangementData>();
    data.set_playing(false);
    data.set_play_note(why.unwrap_or_default().into());
    crate::arrangement::place_playhead(app, at, false);
}

/// The player says the sound under `key` reached its end: if it's this page's, it's stopped.
pub fn ended(key: &str) {
    let ours = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.arrived(Some(key));
        s.key.as_deref() == Some(key)
    });
    if !ours {
        return;
    }
    WINDOW.with(|w| {
        if let Some(app) = w.borrow().as_ref().and_then(slint::Weak::upgrade) {
            stopped(&app, None);
        }
    });
}

/// Another page is about to play: the song's MIDI stops.
pub fn stop_for_another(app: &AppWindow) {
    if STATE.with(|s| s.borrow().playing) {
        stop(app);
    }
}

/// Esc: stops the song's MIDI when it plays. Whether it did.
pub fn stop_on_escape(app: &AppWindow) -> bool {
    let playing = STATE.with(|s| s.borrow().playing);
    if playing {
        stop(app);
    }
    playing
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 19 December 2026 review's GM-6: while a new sound is made, the play under way is still this page's, and so is
    /// the new one from the moment the player has it (before the window's thread hears of it).
    #[test]
    fn a_new_sounds_play_takes_the_place_of_the_one_under_way() {
        let mut s =
            State { key: Some("arrangement:1".into()), coming: Some("arrangement:2".into()), ..State::default() };
        s.arrived(Some("arrangement:1"));
        assert_eq!((s.key.as_deref(), s.coming.as_deref()), (Some("arrangement:1"), Some("arrangement:2")));
        s.arrived(Some("arrangement:2"));
        assert_eq!((s.key.as_deref(), s.coming.as_deref()), (Some("arrangement:2"), None));
        // Nothing coming, and nothing playing: nothing is taken for it.
        s.arrived(None);
        assert_eq!(s.key.as_deref(), Some("arrangement:2"));
    }
}
