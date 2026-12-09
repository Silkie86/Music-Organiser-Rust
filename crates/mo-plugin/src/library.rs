//! The sounds the panel lists: read from the app's sound library, read-only, on a background thread.
//!
//! The plugin never writes the app's files. It opens the app's own sound library (`sounds-rust.db`, beside the old
//! `sounds.db` in the app's data folder, wherever Settings moved that), reads every sound in one read (leaving out the ones
//! hidden as duplicates, as the app's lists do), and closes it again at once: a file left open could stop the app from swapping in a new copy of its library on
//! Windows. If the app hasn't made its library yet, the panel says so.
//!
//! The list is shared by every copy of the plugin in the DAW (one per track): the first to open its panel reads it,
//! and the others use the same one while any panel is open.

use crate::threads::lock;
use mo_app::sounds::{self, Filters, LikeFavourites, Order, SoundChips, SoundCounts, SoundList};
use mo_sounds::Sound;
use mo_sounds::index::SoundIndex;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// A sound's own tempo, as the library knows it.
pub fn own_tempo(sound: &Sound) -> crate::audition::Own {
    use crate::audition::Own;
    match &sound.analysis {
        // Checked against its length: a sound read before the check came in has the tempo it was read with.
        Some(a) if a.is_loop => tempo(sound).map_or(Own::Unknown, Own::Bpm),
        _ => Own::NotALoop,
    }
}

/// A loop's tempo, with a written one that fits its length winning over a tag or a tempo heard that doesn't
/// (`mo_sounds::analyse::checked_tempo`).
pub fn tempo(sound: &Sound) -> Option<f64> {
    let a = sound.analysis.as_ref()?;
    mo_sounds::analyse::checked_tempo(a.seconds, a.bpm, &sound.path)
}

/// The orders the panel offers, as the app names them.
pub const ORDERS: [Order; 4] = [Order::Shuffled, Order::MostLiked, Order::Name, Order::Newest];

/// A file's name in its path.
pub fn name(path: &str) -> &str {
    &path[path.rfind(['\\', '/']).map_or(0, |i| i + 1)..]
}

/// The last two folders a file is in: "Drums\Kicks".
pub fn folder(path: &str) -> &str {
    let folders = path[..path.len() - name(path).len()].trim_end_matches(['\\', '/']);
    let mut cut = folders.len();
    for _ in 0..2 {
        match folders[..cut].rfind(['\\', '/']) {
            Some(i) => cut = i,
            None => return folders,
        }
    }
    &folders[cut + 1..]
}

/// What a line says after the folder: the sound's type, tempo, key and length, as far as the app knows them.
pub fn facts(sound: &Sound) -> String {
    let mut facts: Vec<String> = Vec::new();
    let kind = sound.sound_type.as_str();
    if !kind.is_empty() && !kind.eq_ignore_ascii_case(mo_sounds::types::UNKNOWN) {
        facts.push(kind.to_owned());
    }
    if let Some(analysis) = &sound.analysis {
        if let Some(bpm) = tempo(sound).filter(|_| analysis.is_loop) {
            facts.push(sounds::bpm_text(bpm));
        }
        let key = sounds::key_text(sound);
        if !key.is_empty() {
            facts.push(key);
        }
        facts.push(sounds::length_text(analysis.seconds));
    }
    facts.join("  \u{b7}  ")
}

/// The app's sound library as the app's own Sounds page holds it (`mo_app::sounds::SoundList`), so the plugin filters,
/// searches and orders exactly as the app does.
pub struct Library {
    pub list: SoundList,
    /// The types, the most used first, with how many sounds each has.
    pub types: Vec<(String, usize)>,
    /// Every tag on a sound, sorted.
    pub tags: Vec<String>,
    /// How many sounds were added in each year, newest first: the year strip.
    pub years: Vec<(i32, usize)>,
    /// The app's sound library it was read from (its old `sounds.db` beside it), for the fingerprints read later
    /// ([`Library::read_like`]), and how many sounds CLAP could have heard then (as the app counts them, hidden copies
    /// too), which says whether its fingerprints are the ones to use.
    from: Option<(PathBuf, usize)>,
    /// How close each sound is to your favourites, once worked out (or why it couldn't be).
    like: Mutex<Like>,
    /// This library with the copies the app's Hide duplicates found, once looked up ([`with_known_copies`]): None
    /// when there are none to look up (the app hasn't looked for any), or for the one that has them already.
    copied: OnceLock<Option<Arc<Library>>>,
}

/// Sounds like your favourites, in the plugin: worked out once, the first time they're asked for.
#[derive(Clone, Default)]
pub enum Like {
    #[default]
    NotYet,
    Reading,
    Ready(Arc<LikeFavourites>),
    /// Why it couldn't be, in plain words.
    Not(String),
}

impl Library {
    /// Sounds hidden as duplicates stay out, as in the app's lists (rule 2: their files are still there), and so do
    /// the files programs leave in a temp folder and the tones made for trying the app out, by the app's own rules
    /// (`SoundList::new`, with `mo_sounds::scan::in_temp_folder` and `mo_library::songs::made_for_tests`).
    pub fn new(sounds: Vec<Sound>) -> Library {
        let mut list = SoundList::new(sounds.into_iter().filter(|s| !s.hidden && !s.path.is_empty()).collect());
        // Most liked, until the plugin reads how songs use each sound: favourites first, then the most played.
        list.set_liked(|s| f64::from(u8::from(s.favourite)) * 1000.0 + f64::from(s.plays));
        let types = list.type_counts();
        let tags = list.tags();
        // By the year each sound was added (the plugin doesn't read which songs use a sound).
        let years = list.year_counts(mo_app::sound_dates::DateBy::Changed);
        Library { list, types, tags, years, from: None, like: Mutex::default(), copied: OnceLock::new() }
    }

    /// This library with Hide duplicates' `copies` (of the same sounds, in the same order): what's worked out for its
    /// list is shared, not copied. Sounds like your favourites come along once known; still being worked out, the
    /// new one works them out itself when asked.
    fn with_copies(&self, copies: Arc<mo_app::sounds::Copies>) -> Library {
        let like = match self.like() {
            Like::Reading => Like::NotYet,
            like => like,
        };
        Library {
            list: self.list.with_copies(copies),
            types: self.types.clone(),
            tags: self.tags.clone(),
            years: self.years.clone(),
            from: self.from.clone(),
            like: Mutex::new(like),
            copied: OnceLock::from(None),
        }
    }

    /// The places in the list of the sounds `asked` lets through, in its order, and how many each filter choice would
    /// show. Worked out on the app's low-priority pool (never the DAW's threads). With Favourites on and sounds like
    /// them asked for, those show too once they're known ([`Library::read_like`]).
    pub fn view(&self, asked: &Asked) -> (Vec<usize>, SoundCounts) {
        let (shown, counts, _) = self.view_settled(asked);
        (shown, counts)
    }

    /// [`Library::view`], and whether it's this library's last word on `asked`: not while the sounds like your
    /// favourites are asked for and not known yet (they're left out until then, and the list is worked out again once
    /// they are). How far they've got is read once, for both, so a list worked out just as they became known is never
    /// taken for one with them in (the 26 Nov review's CP-2).
    pub fn view_settled(&self, asked: &Asked) -> (Vec<usize>, SoundCounts, bool) {
        let wanted = asked.filters.wants_like_favourites();
        let (like, settled) = match self.like() {
            Like::Ready(like) if wanted => (Some(like), true),
            Like::NotYet | Like::Reading if wanted => (None, false),
            _ => (None, true),
        };
        let (shown, counts) = mo_app::background::on_pool(|| {
            let list = like.map(|like| self.list.with_like_favourites(like));
            list.as_ref().unwrap_or(&self.list).view_counted(&asked.filters, asked.order, asked.seed)
        });
        (shown, counts, settled)
    }

    /// How far working out the sounds like your favourites has got.
    pub fn like(&self) -> Like {
        lock(&self.like).clone()
    }

    /// Sets how far working out the sounds like your favourites has got, as [`Library::read_like`] does at its end.
    #[cfg(test)]
    pub(crate) fn set_like(&self, like: Like) {
        *lock(&self.like) = like;
    }

    /// Whether the sounds like your favourites should be worked out now for `asked`: they're asked for and haven't
    /// been yet. Says so once: it's then under way ([`Library::read_like`] does it).
    pub fn start_like(&self, asked: &Asked) -> bool {
        let mut like = lock(&self.like);
        let start = asked.filters.wants_like_favourites() && matches!(*like, Like::NotYet);
        if start {
            *like = Like::Reading;
        }
        start
    }

    /// Works out how close each sound is to your favourites, from the sounds' fingerprints in the app's library: read
    /// once (it's opened, read and let go again, as [`read`] does), and let go once it's worked out, so only the
    /// answer (a number for each sound) is kept. Slow: seconds for a big library, and the fingerprints take tens
    /// of megabytes while it works, a few hundred when CLAP's can't come from the app's file (call it off the panel's
    /// thread).
    pub fn read_like(&self) {
        let started = std::time::Instant::now();
        let mut from_file = false;
        let like = match &self.from {
            Some((sounds_db, analysed)) => match fingerprints(sounds_db, *analysed) {
                Ok(index) => {
                    from_file = index.clap_in_file().is_some();
                    Like::Ready(mo_app::background::on_pool(|| self.list.like_favourites_in(&index)))
                }
                Err(why) => Like::Not(why),
            },
            None => Like::Not("No sound library to read".into()),
        };
        let said = match &like {
            Like::Not(why) => format!("Sounds like your favourites not worked out: {why}"),
            _ if from_file => {
                "Worked out the sounds like your favourites (CLAP's numbers read from the app's file)".into()
            }
            _ => "Worked out the sounds like your favourites".to_owned(),
        };
        crate::log::took("Library", &said, started);
        *lock(&self.like) = like;
    }
}

/// Held by the work on the sounds like your favourites ([`Library::read_like`]) from when it's asked for: let go with
/// them still not known (the work stopped part way, a panic, or its thread never started), it says they couldn't be,
/// rather than "Finding…" for good.
pub struct Stopped(pub Arc<Library>);

impl Drop for Stopped {
    fn drop(&mut self) {
        let mut like = lock(&self.0.like);
        if matches!(*like, Like::Reading) {
            *like = Like::Not("it stopped part way".into());
        }
    }
}

/// The sounds' fingerprints in the app's own sound library beside `sounds_db`, made into the index "Sounds like this"
/// searches, as the app makes it.
fn fingerprints(sounds_db: &Path, analysed: usize) -> Result<SoundIndex, String> {
    let copy = mo_sounds::compact::copy_of(sounds_db);
    let db = match mo_sounds::SoundsDb::open_read_only(&copy) {
        Ok(db) if db.is_copy() => db,
        Ok(_) => return Err("the sound library isn't one this plugin can read".into()),
        Err(e) => return Err(format!("couldn't open the sound library: {e}")),
    };
    // CLAP's numbers, the biggest part, from the file the app keeps them in beside the library when it's still
    // exactly the library's (read as they're needed, never held here in the DAW); else read from the library. Only
    // read: the plugin never writes or removes the app's files.
    let (features, clap) = db
        .fingerprints_kept(analysed, sounds_db.parent())
        .map_err(|e| format!("couldn't read the fingerprints: {e}"))?;
    drop(db);
    Ok(mo_app::background::on_pool(|| SoundIndex::from_gathered(features, clap, analysed)))
}

/// What the panel asks of the list: the app's own filters (with the search box's words), and the order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Asked {
    pub filters: Filters,
    pub order: Order,
    /// Picks the shuffled order: a new one each time the panel opens or Shuffled is picked again.
    pub seed: u64,
}

impl Asked {
    /// Whether anything narrows the list: a filter, or words in the search box.
    pub fn any(&self) -> bool {
        self.filters.any() || !self.filters.search.trim().is_empty()
    }

    /// The filter column as the app's Sounds page shows it: each choice with how many sounds it would show
    /// (`counts`, once a list has been worked out), over `library`'s types and tags (none until it's read).
    /// The first `type_lines` types are lines of their own (as many as the column has room for), the rest in the
    /// More types menu.
    pub fn chips(&self, library: Option<&Library>, counts: Option<&SoundCounts>, type_lines: usize) -> SoundChips {
        let (types, tags) = library.map_or((&[][..], &[][..]), |l| (&l.types[..], &l.tags[..]));
        sounds::chips_showing(&self.filters, counts, types, tags, type_lines)
    }
}

/// How reading the library went.
pub enum Read {
    Ready(Arc<Library>),
    /// Nothing to read, or it couldn't be read: why, in plain words.
    Not(String),
}

/// The library read last, kept while the plugin is loaded ([`crate::kept`]).
pub(crate) static KEPT: crate::kept::Kept<Library> = crate::kept::Kept::new();

/// The library kept from the last read, even when the app has changed it since: a window opened again shows it at
/// once while [`read`] reads it again (Solomon, 25 Nov: the app writes to its library as it works, and each window
/// waited 9 to 90 seconds for the read).
pub fn kept() -> Option<Arc<Library>> {
    KEPT.any()
}

/// The sound library, read once for every copy of the plugin, and kept while the plugin is loaded until the app
/// changes it. Slow the first time (call it off the panel's thread).
pub fn read() -> Read {
    let sounds_db = mo_app::paths::data_dir().join("sounds.db");
    let files = [mo_sounds::compact::copy_of(&sounds_db)];
    if let Some(library) = KEPT.get(&files) {
        return Read::Ready(library);
    }
    // One read at a time: a second asker (another copy of the plugin, or a window made again) waits for the first
    // and takes what it read.
    static READING: Mutex<()> = Mutex::new(());
    let _reading = lock(&READING);
    if let Some(library) = KEPT.get(&files) {
        return Read::Ready(library);
    }
    let started = std::time::Instant::now();
    let stamp = crate::kept::Stamp::of(&files);
    let read = read_from(&sounds_db);
    match &read {
        Read::Ready(library) => {
            KEPT.keep(stamp, library);
            crate::log::took("Library", &format!("Read {} sounds", library.list.len()), started);
        }
        Read::Not(why) => crate::log::took("Library", &format!("Not read: {why}"), started),
    }
    read
}

/// `read` with the copies the app's Hide duplicates found among its sounds, as the app found them (the plugin never
/// looks for more), and only where each file is unchanged since: None when there are none to look up, or `read` has
/// them already. Looked up once for each read, whichever window asks (a second asker waits for the first's answer), and
/// kept in its place for the windows opened later.
///
/// Slow: it asks the disk about every sound that may be a copy, seconds for a big library and more for drives not
/// used lately (Solomon, 29 Nov: with it before the list, the list took a minute to show in Bitwig). Off the panel's
/// thread, after the list is on show.
pub fn with_known_copies(read: &Arc<Library>) -> Option<Arc<Library>> {
    let copied = read.copied.get_or_init(|| {
        let (sounds_db, _) = read.from.as_ref()?;
        let started = std::time::Instant::now();
        let kept_at = sounds_db.with_file_name(mo_sounds::copies::FILE_NAME);
        // A pool of its own for work that waits on disks, so the other lists' work isn't held up behind it.
        let copies = mo_app::background::on_bulk_pool(|| {
            let same = mo_sounds::copies::known(read.list.sounds(), &kept_at)?;
            Some(read.list.copies_in(&same))
        })?;
        let library = Arc::new(read.with_copies(copies));
        let found = library.list.copies().unwrap_or(0);
        crate::log::took("Library", &format!("Found the {found} duplicates the app knows"), started);
        Some(library)
    });
    let copied = copied.clone()?;
    KEPT.swap(read, &copied);
    Some(copied)
}

/// Whether the app's Sounds page shows silent sounds (its Hide silent sounds turned off), as its settings file says:
/// read without changing it; hidden when it can't be read, as the app starts. Reads a file: off the panel's thread.
pub fn shows_silent() -> bool {
    let setting = crate::midi::setting(&mo_app::paths::data_dir(), mo_app::sounds::HIDE_SILENT_KEY);
    setting.as_deref() == Some("off")
}

/// Whether the app's Sounds page hides duplicates, as its settings file says: read without changing it; off when it
/// can't be read, as the app starts. Reads a file: off the panel's thread.
pub fn hides_copies() -> bool {
    let setting = crate::midi::setting(&mo_app::paths::data_dir(), mo_app::sounds::HIDE_COPIES_KEY);
    setting.as_deref() == Some("on")
}

/// The Hide duplicates line's words: with how many it leaves out, or that the app hasn't looked for them yet.
pub fn hide_copies_words(copies: Option<usize>) -> String {
    match copies {
        None => "Hide duplicates (the app finds them)".to_owned(),
        Some(0) => "Hide duplicates".to_owned(),
        Some(n) => format!("Hide duplicates \u{b7} {}", mo_app::sounds::short_count(n)),
    }
}

/// The app's own sound library beside `sounds_db` (its copy: the plugin never reads the old file).
pub fn read_from(sounds_db: &Path) -> Read {
    let copy = mo_sounds::compact::copy_of(sounds_db);
    if !copy.is_file() {
        return Read::Not("No sound library yet: open the Sounds page in the app once to make it".into());
    }
    let db = match mo_sounds::SoundsDb::open_read_only(&copy) {
        Ok(db) if db.is_copy() => db,
        Ok(_) => return Read::Not("The sound library isn't one this plugin can read".into()),
        Err(e) => return Read::Not(format!("Couldn't open the sound library: {e}")),
    };
    // One read, then the file is let go (`db` drops here). The copies Hide duplicates leaves out come after, as
    // looking them up asks every drive about each file that may be one ([`with_known_copies`]): the list shows first.
    match db.all(chrono::Local::now().naive_local()) {
        Ok(sounds) => {
            let analysed = mo_sounds::count_clap_could_hear(&sounds, mo_sounds::compact::grow::new_since(&copy));
            let mut library = Library::new(sounds);
            library.from = Some((sounds_db.to_path_buf(), analysed));
            Read::Ready(Arc::new(library))
        }
        Err(e) => Read::Not(format!("Couldn't read the sound library: {e}")),
    }
}

/// The waveforms of the sounds with these ids, for the lines on show: the library is opened, read and let go again,
/// as [`read`] does. Slow (call it off the panel's thread).
pub fn waves(ids: &[i64]) -> Vec<(i64, mo_sounds::Peaks)> {
    waves_from(&mo_app::paths::data_dir().join("sounds.db"), ids)
}

/// [`waves`] from the app's own sound library beside `sounds_db`. None when it can't be read just now (the app may be
/// swapping in a new copy): those lines stay without a waveform.
pub fn waves_from(sounds_db: &Path, ids: &[i64]) -> Vec<(i64, mo_sounds::Peaks)> {
    let copy = mo_sounds::compact::copy_of(sounds_db);
    if ids.is_empty() || !copy.is_file() {
        return Vec::new();
    }
    let started = std::time::Instant::now();
    match mo_sounds::SoundsDb::open_read_only(&copy).and_then(|db| db.waves(ids)) {
        Ok(found) => {
            crate::log::took_if_slow("Waveforms", &format!("Read {} of {} asked for", found.len(), ids.len()), started);
            found
        }
        Err(e) => {
            crate::log::took("Waveforms", &format!("Couldn't read {} from the library: {e}", ids.len()), started);
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn files_in_a_temp_folder_stay_out() {
        // FL Studio's blank render, an older scan's closed hat, stays out; a folder of his own called Temp is his.
        let mut sounds = vec![
            Sound::new(1, r"C:\Users\silki\AppData\Local\Temp\Image-Line\a.wav"),
            Sound::new(2, r"J:\Samples\Temp\Kick.wav"),
        ];
        sounds[0].sound_type = mo_sounds::Word::new("Closed hat");
        let library = Library::new(sounds);
        assert_eq!(library.list.len(), 1);
        assert_eq!(library.list.sound(0).map(|s| s.id), Some(2));
    }

    use super::*;

    fn sound(id: i64, path: &str, kind: &str, favourite: bool) -> Sound {
        let mut s = Sound::new(id, path);
        s.sound_type = mo_sounds::Word::new(kind);
        s.favourite = favourite;
        s
    }

    fn library() -> Library {
        let mut hidden = sound(4, r"D:\Drums\Kick A copy.wav", "Kick", false);
        hidden.hidden = true;
        Library::new(vec![
            sound(1, r"D:\Drums\snare B.wav", "Snare", false),
            sound(2, r"D:\Drums\Kick A.wav", "Kick", true),
            sound(3, r"D:\Bass\sub kick.wav", "Bass", false),
            hidden,
        ])
    }

    fn names(lib: &Library, asked: &Asked) -> Vec<String> {
        let (shown, _) = lib.view(asked);
        shown.iter().filter_map(|&i| lib.list.sound(i)).map(|s| name(&s.path).to_owned()).collect()
    }

    #[test]
    fn names_and_folders() {
        let path = r"D:\Samples\Drums\Kicks\Kick 01.wav";
        assert_eq!((name(path), folder(path)), ("Kick 01.wav", r"Drums\Kicks"));
        assert_eq!(folder("/home/s/kick.wav"), "home/s");
        assert_eq!((name("kick.wav"), folder("kick.wav")), ("kick.wav", ""));
        assert_eq!(folder(r"C:\kick.wav"), "C:");
    }

    #[test]
    fn filtered_searched_and_ordered_as_the_app_does() {
        let lib = library();
        let by_name = Asked { order: Order::Name, ..Asked::default() };
        // The hidden duplicate stays out.
        assert_eq!(names(&lib, &by_name), ["Kick A.wav", "snare B.wav", "sub kick.wav"]);
        assert!(!by_name.any());
        let mut kick = by_name.clone();
        kick.filters.search = "KICK".into();
        assert_eq!(names(&lib, &kick), ["Kick A.wav", "sub kick.wav"]);
        assert!(kick.any());
        let mut typed = by_name.clone();
        typed.filters.pick(sounds::TYPE, "Kick");
        typed.filters.pick(sounds::TYPE, "snare");
        assert_eq!(names(&lib, &typed), ["Kick A.wav", "snare B.wav"]);
        typed.filters.pick(sounds::TYPE, "KICK");
        assert_eq!(names(&lib, &typed), ["snare B.wav"]);
        let mut liked = by_name.clone();
        liked.filters.toggle("favourites");
        assert_eq!(names(&lib, &liked), ["Kick A.wav"]);
        // Most liked: the favourite first.
        assert_eq!(names(&lib, &Asked { order: Order::MostLiked, ..by_name.clone() })[0], "Kick A.wav");
        assert_eq!(lib.types.len(), 3);
    }

    #[test]
    fn the_filter_column_counts_what_each_choice_would_show() {
        let lib = library();
        let mut kick = Asked::default();
        kick.filters.search = "kick".into();
        // Before the library is read: no types, the keys and lengths without numbers.
        let before = kick.chips(None, None, sounds::TYPE_CHIPS);
        assert!(before.types.chips.is_empty() && before.types.more.is_empty());
        assert_eq!(before.tempo.words, "Any tempo");
        let (_, counts) = lib.view(&kick);
        let chips = kick.chips(Some(&lib), Some(&counts), sounds::TYPE_CHIPS);
        let count = |kind: &str| chips.types.chips.iter().find(|c| c.text == kind).map(|c| c.count.clone());
        assert_eq!(
            (count("Kick"), count("Bass"), count("Snare")),
            (Some("1".into()), Some("1".into()), Some("0".into()))
        );
        kick.filters.pick(sounds::TYPE, "Kick");
        assert!(kick.chips(Some(&lib), Some(&counts), 1).types.chips.iter().any(|c| c.text == "Kick" && c.on));
    }

    #[test]
    fn a_line_says_what_the_app_knows() {
        assert_eq!(facts(&sound(1, "a.wav", "Kick", false)), "Kick");
        assert_eq!(facts(&Sound::new(1, "a.wav")), "");
    }

    #[test]
    fn the_copies_the_app_found_come_after_the_list() {
        // Not in the system's temp folder: the list leaves sounds there out.
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../target/tmp/mo-plugin-copies-{}/Samples", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let analysed =
            Some(mo_sounds::SoundAnalysis { seconds: 1.0, sample_rate: 44100, channel_count: 1, ..Default::default() });
        let file = |id: i64, name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            let mut s = Sound::new(id, &path.to_string_lossy());
            s.analysis = analysed.clone();
            s
        };
        let sounds =
            vec![file(1, "a.wav", b"the same"), file(2, "b.wav", b"the same"), file(3, "c.wav", b"another one")];
        let sounds_db = dir.join("sounds.db");
        let kept_at = sounds_db.with_file_name(mo_sounds::copies::FILE_NAME);
        // The app's Hide duplicates has looked for them.
        let found = mo_sounds::copies::find(&sounds, &kept_at, &std::sync::atomic::AtomicBool::new(false), |_| {});
        assert_eq!(found.unwrap().copies(), 1);

        let mut read = Library::new(sounds);
        read.from = Some((sounds_db.clone(), 0));
        let read = Arc::new(read);
        // The list comes without them, then with them, looked up once.
        assert_eq!(read.list.copies(), None);
        let copied = with_known_copies(&read).expect("the copies the app found");
        assert_eq!(copied.list.copies(), Some(1));
        assert_eq!(copied.list.len(), read.list.len());
        assert!(Arc::ptr_eq(&copied, &with_known_copies(&read).unwrap()));
        assert!(with_known_copies(&copied).is_none());

        // Before the app has looked for copies there's nothing to look up.
        let mut none = Library::new(vec![Sound::new(9, "x.wav")]);
        none.from = Some((dir.join("elsewhere").join("sounds.db"), 0));
        assert!(with_known_copies(&Arc::new(none)).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_library_yet_says_so() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("no-such-folder");
        assert!(matches!(read_from(&dir.join("sounds.db")), Read::Not(why) if why.starts_with("No sound library")));
        assert!(waves_from(&dir.join("sounds.db"), &[1, 2]).is_empty());
    }
}
