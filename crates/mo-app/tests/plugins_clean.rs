//! The Plugins page's Clean up, from the page's rows to the Recycle Bin and back, on folders made in the test build's
//! own fixtures folder under fixed names. The bin is a folder there too, never the computer's Recycle Bin.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mo_app::space_bin::BIN;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use chrono::{NaiveDate, NaiveDateTime};
use mo_app::plugins::clean::{
    Inputs, Watched, binned_text, check_failed_text, done_text, freed_text, in_the_bin, intro, joined, picked,
    removed_for_good, rows, still_binned, undone_text,
};
use mo_app::plugins::went::Went;
use mo_app::plugins::{Plugins, Read, SaveBrief, SongBrief};
use mo_library::PluginKind;
use mo_library::plugins::{PluginUse, SampleIndex, ScanCounts, StoredFolder, StoredSpace};
use mo_space::admin::Admin;
use mo_space::clean::{Bin, BinRoom, Check, NOT_IN_BIN, NotLooked, Problem, Removed, Room, undo};
use mo_space::key;
use mo_space::plugin_clean::{apply, lines};
use mo_space::size::size_text;

fn at(y: i32, m: u32) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(y, m, 1).unwrap().and_hms_opt(12, 0, 0).unwrap()
}

fn fixtures(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(dir: &Path, rel: &str, bytes: usize) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, vec![0u8; bytes]).unwrap();
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

struct FolderBin {
    dir: PathBuf,
    held: RefCell<Vec<(String, PathBuf)>>,
}

impl Bin for FolderBin {
    fn send(&self, path: &Path) -> Result<(), String> {
        let mut held = self.held.borrow_mut();
        let to = self.dir.join(held.len().to_string());
        fs::create_dir_all(&self.dir).unwrap();
        fs::rename(path, &to).map_err(|e| e.to_string())?;
        held.push((s(path), to));
        Ok(())
    }
    fn find(&self, removed: &mut [Removed]) -> Vec<Problem> {
        for r in removed {
            r.bin_id = self.held.borrow().iter().find(|(p, _)| key(p) == key(&r.real)).map(|(_, at)| s(at));
        }
        Vec::new()
    }
    fn put_back(&self, removed: &[Removed]) -> Vec<Problem> {
        for r in removed {
            let at =
                self.held.borrow().iter().find(|(_, at)| Some(s(at)) == r.bin_id).map(|(_, at)| at.clone()).unwrap();
            fs::rename(at, &r.path).unwrap();
        }
        Vec::new()
    }
}

fn space(name: &str, folders: &[(&Path, u8, u64)]) -> StoredSpace {
    StoredSpace {
        key: mo_library::read::name_key(name),
        name: name.into(),
        vendor: Default::default(),
        folders: folders
            .iter()
            .map(|(p, k, b)| StoredFolder { path: s(p), kind: *k, bytes: *b, shared_with: Vec::new(), added: false })
            .collect(),
        measured: Some(at(2026, 10)),
    }
}

fn uses(save: i64, name: &str) -> PluginUse {
    PluginUse {
        save,
        name: name.into(),
        key: mo_library::read::name_key(name).into(),
        vendor: Default::default(),
        kind: PluginKind::Instrument,
        format: "VST3".into(),
        installed: true,
        daw: "FL Studio".into(),
    }
}

#[test]
fn clean_up_sends_what_may_go_to_the_bin_and_puts_it_back() {
    let dir = fixtures("mo-app-plugins-clean");
    let docs = dir.join("Documents");
    // Arcade: no song uses it. Its presets and its sound library may go; one sound folder holds a sample a song uses,
    // so it stays.
    write(&docs, "Arcade Presets/a.fxp", 1000);
    write(&docs, "Arcade Library/loop.wav", 5000);
    write(&docs, "Arcade Kits/kick.wav", 3000);
    // Serum: a song uses it now. Its presets may only go once none has for two years, and its sounds while any uses it.
    write(&docs, "Serum Presets/b.fxp", 1000);
    let read = Read {
        uses: vec![uses(2, "Serum")],
        saves: vec![SaveBrief {
            id: 2,
            name: "New".into(),
            path: "C:/beats/New.flp".into(),
            daw: "FL Studio".into(),
            modified: at(2026, 9),
        }],
        song_of: HashMap::from([(2, 0)]),
        songs: vec![SongBrief { name: "New".into(), latest: 2 }],
        spaces: vec![
            space(
                "Arcade",
                &[
                    (&docs.join("Arcade Presets"), 1, 1000),
                    (&docs.join("Arcade Library"), 2, 5000),
                    (&docs.join("Arcade Kits"), 2, 3000),
                ],
            ),
            space("Serum", &[(&docs.join("Serum Presets"), 1, 1000)]),
        ],
        installed_names: vec!["Arcade".into(), "Serum".into()],
        scans: ScanCounts::default(),
        looked_for_installed: true,
        unused_years: 2,
        needed_count: 6,
        saved_fixes: Vec::new(),
        gone: Vec::new(),
    };
    let mut plugins = Plugins::new(read, at(2026, 11));
    let arcade = plugins.rows.iter().position(|r| r.name == "Arcade").unwrap();
    let serum = plugins.rows.iter().position(|r| r.name == "Serum").unwrap();
    assert!(plugins.rows[arcade].unused && !plugins.rows[serum].unused);

    let mut samples = SampleIndex::default();
    // Saved on the old PC, on another drive letter: the name still holds the folder.
    samples.add(r"F:\Old PC\Arcade Kits\kick.wav");
    let stop = AtomicBool::new(false);

    // Serum: still used, so nothing may go.
    let ask = plugins.clean_ask(serum).unwrap();
    let inputs = Inputs { ask, protected: vec![], kept: vec![], samples: samples.clone() };
    let found = inputs.with(|lib| lines(&inputs.ask.space, &inputs.ask.all, lib, &stop)).unwrap();
    let shown = rows(&found, &inputs);
    assert_eq!(shown.len(), 1);
    assert!(!shown[0].can && shown[0].why.contains("still use Serum"), "{}", shown[0].why);
    assert_eq!(freed_text(&found, &[false]), "Nothing here can go: each line says why.");
    // Nothing can go, so it doesn't say its presets are safe to remove.
    assert!(!intro(&inputs, &found).contains("safe"), "{}", intro(&inputs, &found));

    // Arcade: the library is ticked (sounds named after it), the presets wait for a tick, the kits stay.
    let ask = plugins.clean_ask(arcade).unwrap();
    let inputs = Inputs { ask, protected: vec![], kept: vec![], samples };
    let found = inputs.with(|lib| lines(&inputs.ask.space, &inputs.ask.all, lib, &stop)).unwrap();
    let shown = rows(&found, &inputs);
    let line = |name: &str| shown.iter().position(|r| r.path.ends_with(name)).unwrap();
    let (library, presets, kits) = (line("Arcade Library"), line("Arcade Presets"), line("Arcade Kits"));
    assert!(shown[library].can && shown[library].ticked && shown[library].kind == "Sounds", "{:?}", shown);
    assert!(shown[presets].can && !shown[presets].ticked);
    assert!(!shown[kits].can && shown[kits].why.contains("kick.wav"), "{}", shown[kits].why);

    // Ticking the presets too: both go, the kits can't be ticked in.
    let mut ticks: Vec<bool> = shown.iter().map(|r| r.ticked).collect();
    ticks[presets] = true;
    ticks[kits] = true;
    assert_eq!(picked(&found, &ticks).len(), 2);
    assert!(freed_text(&found, &ticks).starts_with("Frees "));
    // A clean-up that stops part way on a bug still knows what went, from the bin it went through.
    let counting = Counting(std::sync::Mutex::new(0));
    let watched = Watched::new(&counting);
    watched.send(Path::new(&found[library].folder.path)).unwrap();
    let went = watched.went(&found);
    assert_eq!(went.removed.len(), 1);
    assert_eq!((went.removed[0].path.as_str(), went.removed[0].bytes), (found[library].folder.path.as_str(), 5000));
    assert!(went.removed[0].bin_id.is_some() && *counting.0.lock().unwrap() == 1);

    let bin = FolderBin { dir: dir.join("bin"), held: RefCell::new(Vec::new()) };
    let done = inputs.with(|lib| apply(&picked(&found, &ticks), &inputs.ask.space, &inputs.ask.all, lib, &bin, &stop));
    assert!(done.problems.is_empty(), "{:?}", done.problems);
    assert!(!docs.join("Arcade Library").exists() && !docs.join("Arcade Presets").exists());
    assert!(docs.join("Arcade Kits/kick.wav").exists());
    assert!(done_text(&done).0.starts_with("Sent "), "{}", done_text(&done).0);

    // Read again before the next measure, the page leaves them out; after it, what's there again (installed again,
    // say) shows (the whole-app review of 22 Dec, ZB-1).
    let went: Vec<Went> = Went::all(&done).collect();
    assert_eq!(went.len(), 2);
    let folders_shown = |measured: NaiveDateTime| {
        let mut again = plugins.clone();
        again.measured = Some(measured);
        again.forget_went(&went);
        again.rows[arcade].room.as_ref().unwrap().folders.len()
    };
    assert_eq!(folders_shown(went[0].at - chrono::TimeDelta::days(1)), 1);
    assert_eq!(folders_shown(went[1].at + chrono::TimeDelta::days(1)), 3);

    // The page forgets what it just sent: only the kits are left on its card.
    plugins.forget_removed(&done);
    let left = &plugins.rows[arcade].room.as_ref().unwrap().folders;
    assert_eq!(left.len(), 1);
    assert!(left[0].path.ends_with("Arcade Kits"));

    // Put back.
    assert_eq!(binned_text(&[&done]), format!("Clean up sent 2 folders to the {BIN} ({}).", size_text(6000)));
    let problems = undo(&done, &bin);
    assert!(problems.is_empty());
    assert!(docs.join("Arcade Library/loop.wav").exists() && docs.join("Arcade Presets/a.fxp").exists());
    assert_eq!(undone_text(&done, &problems).0, "Put back 2 folders.");
    assert!(still_binned(&done, &problems).is_none());
}

/// The whole-app review of 22 Dec, ZB-2: the page was read while no song used Arcade, then a save that uses it came in.
/// Its sounds stay, both when the card opens and when they were ticked before the save came in.
#[test]
fn a_song_that_came_in_since_the_page_was_read_keeps_the_plugins_sounds() {
    let dir = fixtures("mo-app-plugins-clean-new-song");
    let sounds = dir.join("Documents/Arcade Library");
    write(&sounds, "loop.wav", 5000);
    let path = dir.join("library.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        r"CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
          CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
              name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER,
              file_missing INTEGER DEFAULT 0);
          CREATE TABLE plugins (project_id INTEGER, name TEXT, name_key TEXT, vendor TEXT, kind INTEGER,
              format TEXT, path TEXT, installed INTEGER);
          CREATE TABLE installed_plugins (name TEXT);
          CREATE TABLE plugin_space (name_key TEXT PRIMARY KEY, name TEXT, vendor TEXT, folders TEXT, measured INTEGER);
          INSERT INTO installed_plugins VALUES ('Arcade');",
    )
    .unwrap();
    let folders = serde_json::json!([
        { "Path": s(&sounds), "Kind": 2, "Bytes": 5000, "SharedWith": [], "Added": false }
    ]);
    conn.execute("INSERT INTO plugin_space VALUES ('arcade', 'Arcade', '', ?1, 1790000000)", [folders.to_string()])
        .unwrap();
    let lib = mo_library::Library::open_read_only(&path).unwrap();
    let plugins = Plugins::new(mo_app::plugins::read(&lib).unwrap(), at(2026, 12));
    let arcade = plugins.rows.iter().position(|r| r.name == "Arcade").unwrap();
    let ask = plugins.clean_ask(arcade).unwrap();
    let stop = AtomicBool::new(false);
    let look = |inputs: &Inputs| inputs.with(|lib| lines(&inputs.ask.space, &inputs.ask.all, lib, &stop)).unwrap();

    // No song uses it: its sounds may go, and are ticked.
    let inputs = ask.clone().read(&lib, vec![]).unwrap();
    let found = look(&inputs);
    let ticked = picked(&found, &[true]);
    assert_eq!((found.len(), ticked.len(), inputs.ask.songs), (1, 1, 0));

    // The new save.
    conn.execute_batch(
        r"INSERT INTO projects VALUES (1, 'C:\beats\New.flp', 'New', 'FL Studio', 'C:\beats', 1, 1796000000, 0);
          INSERT INTO plugins VALUES (1, 'Arcade', 'arcade', 'Output', 1, 'VST3', '', 1);",
    )
    .unwrap();
    let inputs = ask.read(&lib, vec![]).unwrap();
    assert_eq!(inputs.ask.songs, 1);
    let shown = rows(&look(&inputs), &inputs);
    assert!(!shown[0].can && shown[0].why.contains("Sounds stay while a project uses Arcade"), "{}", shown[0].why);
    // Ticked before the save came in: checked again just before, so it stays.
    let bin = FolderBin { dir: dir.join("bin"), held: RefCell::new(Vec::new()) };
    let done = inputs.with(|lib| apply(&ticked, &inputs.ask.space, &inputs.ask.all, lib, &bin, &stop));
    assert!(done.removed.is_empty() && done.problems.len() == 1, "{done:?}");
    assert!(sounds.join("loop.wav").exists());

    // Uninstall's card says it too.
    let mut ask = plugins.uninstall_ask(arcade).unwrap();
    assert_eq!(ask.warning(), "");
    ask.look_again(&lib).unwrap();
    assert_eq!(ask.warning(), "1 song uses it. It'll open with Arcade missing.");
}

#[test]
fn what_didnt_come_back_stays_to_try_again() {
    let removed = |path: &str| Removed {
        path: path.into(),
        real: path.into(),
        bytes: 10,
        what: mo_space::clean::What::Plugin(mo_space::plugin_space::SpaceKind::Sounds),
        when: 0,
        bin_id: None,
        binned: None,
        binned_zone: None,
        stamp: None,
    };
    let a = mo_space::clean::Done { removed: vec![removed("D:/A")], ..Default::default() };
    let b = mo_space::clean::Done {
        removed: vec![removed("D:/B")],
        went_with: vec![("D:/B/inner".into(), "D:/B".into())],
        ..Default::default()
    };
    // Two clean-ups put back as one.
    let both = joined(vec![a, b]);
    assert_eq!(both.removed.len(), 2);
    let problems = vec![Problem { path: "D:/B".into(), why: "Something new has its name now.".into() }];
    let still = still_binned(&both, &problems).unwrap();
    assert_eq!(still.removed.len(), 1);
    assert_eq!(still.removed[0].path, "D:/B");
    assert_eq!(still.went_with.len(), 1);
    assert_eq!(undone_text(&both, &problems).0, "Put back 1 folder.");

    // One removed for good isn't said to be in the Recycle Bin.
    let mut gone = both.clone();
    gone.problems = vec![Problem { path: "D:/A".into(), why: NOT_IN_BIN.into() }];
    assert!(done_text(&gone).0.contains(&format!("1 folder is in the {BIN}")), "{}", done_text(&gone).0);
    assert!(
        done_text(&gone).0.ends_with(" 1 went but wasn't found there: the lines below say why."),
        "{}",
        done_text(&gone).0
    );
    // Review E2-7: only what's in the bin is offered for Put back, without what went inside one that isn't; the rest is
    // still left out of the sizes.
    let mut gone_b = both.clone();
    gone_b.problems = vec![Problem { path: "D:/B".into(), why: "It went to the Recycle Bin as administrator".into() }];
    let in_bin = in_the_bin(&gone_b);
    assert_eq!(in_bin.removed.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(), ["D:/A"]);
    assert!(in_bin.went_with.is_empty() && in_bin.problems.is_empty());
    assert_eq!(removed_for_good(&gone_b).iter().map(|w| w.path.as_str()).collect::<Vec<_>>(), ["D:/B"]);
    assert_eq!(in_the_bin(&both).removed.len(), 2);
    assert!(removed_for_good(&both).is_empty());

    assert_eq!(
        check_failed_text("Arcade", "it stopped on something it didn't expect (the log says what)"),
        "Couldn't check Arcade's folders: it stopped on something it didn't expect (the log says what). Nothing was \
         removed."
    );
    assert_eq!(
        check_failed_text("Arcade", "Stopped."),
        "Couldn't check Arcade's folders: Stopped. Nothing was removed."
    );
}

/// A bin that takes nothing, and finds everything it's asked about.
struct Counting(std::sync::Mutex<usize>);

impl Bin for Counting {
    fn send(&self, _path: &Path) -> Result<(), String> {
        Ok(())
    }
    fn find(&self, removed: &mut [Removed]) -> Vec<Problem> {
        *self.0.lock().unwrap() += removed.len();
        for r in removed {
            r.bin_id = Some(r.real.clone());
        }
        Vec::new()
    }
    fn put_back(&self, _removed: &[Removed]) -> Vec<Problem> {
        Vec::new()
    }
}

/// Clean up and Uninstall send through [`Watched`], so it passes each of the bin's ways on to the bin inside (the 6 Nov
/// review's second look: it left out the room in the bin, so they sent what the Recycle Bin hadn't room for).
#[test]
fn watched_passes_each_way_on_to_its_bin() {
    struct Asks;
    impl Admin for Asks {
        fn can_ask(&self) -> bool {
            true
        }
        fn ask(&self, _: &[String]) -> Result<(), String> {
            Ok(())
        }
    }
    /// Answers each way unlike its default, and notes each it's asked: never the computer's bin.
    #[derive(Default)]
    struct Noting(std::sync::Mutex<Vec<&'static str>>);
    impl Noting {
        fn note(&self, way: &'static str) {
            self.0.lock().unwrap().push(way);
        }
    }
    impl Bin for Noting {
        fn send(&self, _: &Path) -> Result<(), String> {
            self.note("send");
            Ok(())
        }
        fn admin(&self) -> &dyn Admin {
            self.note("admin");
            &Asks
        }
        fn find(&self, removed: &mut [Removed]) -> Vec<Problem> {
            self.note("find");
            vec![Problem { path: removed[0].path.clone(), why: "find".to_owned() }]
        }
        fn put_back(&self, _: &[Removed]) -> Vec<Problem> {
            self.note("put_back");
            vec![Problem { path: "a".to_owned(), why: "put back".to_owned() }]
        }
        fn holds(&self, _: &[Removed]) -> Option<Vec<bool>> {
            self.note("holds");
            Some(vec![true])
        }
        fn look_in(&self, _: &[Removed]) -> Result<Vec<bool>, NotLooked> {
            self.note("look_in");
            Err(NotLooked::Failed("look in".to_owned()))
        }
        fn put_back_checked(&self, _: &[Removed], _: &Check<'_>, each: &mut dyn FnMut(usize, Option<String>)) {
            self.note("put_back_checked");
            each(0, None);
        }
        fn can_look_for(&self, _: &Removed) -> bool {
            self.note("can_look_for");
            false
        }
        fn refuses_quietly(&self, _: &Path, _: u64) -> Option<String> {
            self.note("refuses_quietly");
            Some("quietly".to_owned())
        }
        fn room(&self, _: &Path) -> Option<Result<Room, String>> {
            self.note("room");
            Some(Ok(Room::new(BinRoom { held: 1, most: 2 })))
        }
        fn going(&self, _: &Removed) {
            self.note("going");
        }
    }

    let inner = Noting::default();
    let bin = Watched::new(&inner);
    let one = Removed {
        path: "a".into(),
        real: "a".into(),
        bytes: 1,
        what: mo_space::clean::What::Plugin(mo_space::plugin_space::SpaceKind::Sounds),
        when: 0,
        bin_id: None,
        binned: None,
        binned_zone: None,
        stamp: None,
    };
    assert_eq!(bin.send(Path::new("a")), Ok(()));
    assert!(bin.admin().can_ask());
    assert_eq!(bin.find(&mut [one.clone()])[0].why, "find");
    assert_eq!(bin.put_back(std::slice::from_ref(&one))[0].why, "put back");
    assert_eq!(bin.holds(std::slice::from_ref(&one)), Some(vec![true]));
    // A look that failed just now stays one (the whole-app review of 19 Nov, SB-4), not "can never look".
    assert_eq!(bin.look_in(std::slice::from_ref(&one)), Err(NotLooked::Failed("look in".to_owned())));
    let mut back = Vec::new();
    bin.put_back_checked(std::slice::from_ref(&one), &|_, _| Ok(()), &mut |n, why| back.push((n, why)));
    assert_eq!(back, [(0, None)]);
    assert!(!bin.can_look_for(&one));
    assert_eq!(bin.refuses_quietly(Path::new("a"), 1).as_deref(), Some("quietly"));
    assert_eq!(bin.room(Path::new("a")).map(|r| r.map(|r| r.now())), Some(Ok(BinRoom { held: 1, most: 2 })));
    bin.going(&one);
    // Each way reached the bin inside, none of them a default.
    assert_eq!(
        *inner.0.lock().unwrap(),
        [
            "send",
            "admin",
            "find",
            "put_back",
            "holds",
            "look_in",
            "put_back_checked",
            "can_look_for",
            "refuses_quietly",
            "room",
            "going"
        ]
    );
}

#[test]
fn a_missing_or_unmeasured_plugin_has_nothing_to_clean() {
    let read = Read {
        uses: vec![PluginUse { installed: false, ..uses(1, "Gone Synth") }],
        saves: vec![SaveBrief {
            id: 1,
            name: "A".into(),
            path: "a".into(),
            daw: "FL Studio".into(),
            modified: at(2020, 1),
        }],
        song_of: HashMap::from([(1, 0)]),
        songs: vec![SongBrief { name: "A".into(), latest: 1 }],
        spaces: vec![],
        installed_names: vec![],
        scans: ScanCounts::default(),
        looked_for_installed: true,
        unused_years: 2,
        needed_count: 6,
        saved_fixes: Vec::new(),
        gone: Vec::new(),
    };
    let plugins = Plugins::new(read, at(2026, 11));
    assert!(plugins.clean_ask(0).is_none());
    assert!(plugins.clean_ask(99).is_none());
}

#[test]
fn a_plugin_with_only_its_plugin_files_has_nothing_to_clean() {
    let read = Read {
        uses: vec![uses(1, "Lone")],
        saves: vec![SaveBrief {
            id: 1,
            name: "A".into(),
            path: "a".into(),
            daw: "FL Studio".into(),
            modified: at(2020, 1),
        }],
        song_of: HashMap::from([(1, 0)]),
        songs: vec![SongBrief { name: "A".into(), latest: 1 }],
        spaces: vec![space("Lone", &[(Path::new("C:/VST3/Lone.vst3"), 0, 1000)])],
        installed_names: vec!["Lone".into()],
        scans: ScanCounts::default(),
        looked_for_installed: true,
        unused_years: 2,
        needed_count: 6,
        saved_fixes: Vec::new(),
        gone: Vec::new(),
    };
    let plugins = Plugins::new(read, at(2026, 11));
    let row = plugins.rows.iter().position(|r| r.name == "Lone").unwrap();
    assert!(plugins.rows[row].room.is_some());
    // Its plugin files are Uninstall's: the button and the key agree there's nothing here.
    assert!(!plugins.can_clean(row) && plugins.clean_ask(row).is_none());
    assert_eq!(plugins.row_of(&(plugins.rows[row].key.clone(), plugins.rows[row].own.clone())), Some(row));
}
