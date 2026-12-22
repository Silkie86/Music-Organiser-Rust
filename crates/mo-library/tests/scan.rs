//! Walking real folders for project files. The folders are made in the test build's own fixtures folder, under a
//! fixed name, never a random temp one.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use mo_library::scan::{Walked, find_projects, find_projects_until, plan};

/// The test songs, in a folder of the test's own (tests run at the same time).
fn folder(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    for (path, bytes) in [
        ("Night Drive/Night Drive_14.flp", 14),
        ("Night Drive/Night Drive_2.FLP", 2),
        ("Night Drive/Backup/Night Drive_13.flp", 13),
        ("Night Drive/Night Drive (autosave).flp", 1),
        ("Night Drive/._Night Drive_14.flp", 1),
        ("Night Drive/kick.wav", 1),
        ("Glass Harbor/Glass Harbor.bwproject", 7),
        ("Glass Harbor/auto-backups/Glass Harbor 1.bwproject", 1),
        (".hidden/secret.flp", 1),
        ("Studio/Slow Orbit/Slow Orbit.song", 3),
    ] {
        let p = dir.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![0u8; bytes]).unwrap();
    }
    dir
}

#[test]
fn finds_projects_leaving_out_backups_autosaves_and_hidden_folders() {
    let dir = folder("mo-library-scan");
    let root = dir.to_str().unwrap().to_owned();
    let found = find_projects(&[root.clone(), root.to_uppercase(), dir.join("not there").to_str().unwrap().into()]);
    let names: Vec<String> = found.files.iter().map(|f| f.path[root.len() + 1..].replace('\\', "/")).collect();
    assert_eq!(
        names,
        [
            "Glass Harbor/Glass Harbor.bwproject",
            "Night Drive/Night Drive_14.flp",
            "Night Drive/Night Drive_2.FLP",
            "Studio/Slow Orbit/Slow Orbit.song"
        ]
    );
    assert_eq!(found.files[1].size, 14);
    assert!(found.files.iter().all(|f| f.mtime > 0));
    assert!(found.unreadable.is_empty());
    // Nothing known yet: every file is new.
    let p = plan(&found, &[], &[root], &|_| false, false);
    assert_eq!((p.read.len(), p.new), (4, 4));
}

#[test]
fn a_missing_root_keeps_its_saves_and_an_inner_root_is_walked_once() {
    let dir = folder("mo-library-scan-roots");
    let root = dir.to_str().unwrap().to_owned();
    let unplugged = format!("{root} unplugged drive");
    let inner = dir.join("Night Drive").to_str().unwrap().to_owned();
    let found = find_projects(&[inner, root.clone(), unplugged.clone()]);
    assert_eq!(found.files.len(), 4);
    assert_eq!(found.unreadable, std::slice::from_ref(&unplugged));
    let gone = mo_library::scan::KnownFile {
        id: 1,
        path: format!("{unplugged}/Song.flp"),
        size: 1,
        mtime: 1,
        missing: false,
        reread: false,
    };
    assert!(plan(&found, &[gone], &[root, unplugged], &|_| false, false).gone.is_empty());
}

/// Review SS-3: a walk stopped part way (the app closing) counts every folder it didn't look in as unreadable, so the
/// saves in them aren't taken for gone, wherever it stops. One stopped before it starts finds nothing, and holds every
/// root.
#[test]
fn a_walk_stopped_part_way_takes_nothing_it_didnt_look_at_for_gone() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = folder("mo-library-scan-stopped");
    let root = dir.to_str().unwrap().to_owned();
    let roots = std::slice::from_ref(&root);
    let known: Vec<mo_library::scan::KnownFile> = find_projects_until(roots, &[], &Walked::default(), &|| false)
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| mo_library::scan::KnownFile {
            id: i64::try_from(i).unwrap(),
            path: f.path.clone(),
            size: f.size,
            mtime: f.mtime,
            missing: false,
            reread: false,
        })
        .collect();
    assert_eq!(known.len(), 4);
    // Stopped after each number of looks in turn: at the root, or between the folders in it.
    let mut part_way = false;
    for looks in 0..12 {
        let looked = AtomicUsize::new(0);
        let found =
            find_projects_until(roots, &[], &Walked::default(), &|| looked.fetch_add(1, Ordering::SeqCst) >= looks);
        let p = plan(&found, &known, roots, &|_| false, false);
        assert!(p.gone.is_empty(), "stopped after {looks} looks: {:?} taken for gone", p.gone);
        part_way |= !found.files.is_empty() && found.files.len() < known.len();
    }
    assert!(part_way, "some walks stopped between folders");
    // Stopped before it starts.
    let found = find_projects_until(roots, &[], &Walked::default(), &|| true);
    assert!(found.files.is_empty());
    assert_eq!(found.unreadable, roots);
}

#[test]
fn a_root_inside_a_skipped_folder_is_walked_on_its_own() {
    let dir = folder("mo-library-scan-skipped-root");
    let root = dir.to_str().unwrap().to_owned();
    let backup = dir.join("Night Drive").join("Backup").to_str().unwrap().to_owned();
    let found = find_projects(&[root, backup]);
    assert_eq!(found.files.len(), 5);
    assert!(found.files.iter().any(|f| f.path.ends_with("Night Drive_13.flp")));
}

#[cfg(unix)]
#[test]
fn a_folder_link_back_up_its_own_tree_is_walked_once() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-library-scan-link");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("Songs")).unwrap();
    fs::write(dir.join("Songs/Night Drive.flp"), b"x").unwrap();
    std::os::unix::fs::symlink(dir.join("Songs"), dir.join("Songs/loop")).unwrap();
    let elsewhere = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-library-scan-elsewhere");
    let _ = fs::remove_dir_all(&elsewhere);
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("Copper Lines.flp"), b"x").unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.join("Songs/a")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.join("Songs/b")).unwrap();
    let found = find_projects(&[dir.to_str().unwrap().to_owned()]);
    let names: Vec<&str> = found.files.iter().map(|f| f.path.rsplit('/').next().unwrap()).collect();
    assert_eq!(names, ["Copper Lines.flp", "Night Drive.flp"]);
    // The one followed is given, for the folder watch; passed over, it's as if it couldn't be read, and still given.
    let link = dir.join("Songs/a").to_str().unwrap().to_owned();
    assert!(found.links.len() == 1 && found.links[0].starts_with(&link[..link.len() - 1]), "{:?}", found.links);
    let root = [dir.to_str().unwrap().to_owned()];
    let both = [link.clone(), dir.join("Songs/b").to_str().unwrap().to_owned()];
    let mut passed = mo_library::scan::find_projects_until(&root, &both, &Walked::default(), &|| false);
    assert_eq!(passed.files.len(), 1);
    let only = [found.links[0].clone()];
    let one = mo_library::scan::find_projects_until(&root, &only, &Walked::default(), &|| false);
    assert_eq!(one.files.len(), 1, "the other link to that folder isn't followed instead");
    passed.links.sort();
    passed.unreadable.sort();
    assert_eq!((passed.links.as_slice(), passed.unreadable.as_slice()), (both.as_slice(), both.as_slice()));
}

/// The review of the 22 Dec fixes: a walk of one project folder alone followed a link the walk of them all leaves, into
/// another project folder or where a link in another one leads, and listed what's there a second time.
#[cfg(unix)]
#[test]
fn a_link_to_whats_walked_elsewhere_isnt_followed() {
    use std::os::unix::fs::symlink;
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-library-scan-walked");
    let _ = fs::remove_dir_all(&dir);
    let at = |name: &str| dir.join(name).to_str().unwrap().to_owned();
    for (place, song) in [("Bitwig", "Day_1"), ("FL/Old", "Night_1"), ("Outside/Mixes", "Dusk_1")] {
        fs::create_dir_all(dir.join(place)).unwrap();
        fs::write(dir.join(place).join(format!("{song}.flp")), b"x").unwrap();
    }
    symlink(at("FL/Old"), at("Bitwig/Old")).unwrap();
    symlink(at("Outside"), at("Bitwig/Outside")).unwrap();
    symlink(at("Outside"), at("FL/Outside")).unwrap();
    let (bitwig, fl) = ([at("Bitwig")], [at("FL")]);
    let all = find_projects(&[bitwig[0].clone(), fl[0].clone()]);
    assert_eq!(all.files.len(), 3, "each once");
    let [link] = all.links.as_slice() else { panic!("{:?}", all.links) };
    let real = |path: &str| all.places.iter().find(|(p, _)| p == path).map(|(_, real)| real.clone()).unwrap();
    // Alone, knowing where the other one is, and where the link followed leads.
    for alone in [&bitwig, &fl] {
        let other = if alone == &bitwig { &fl[0] } else { &bitwig[0] };
        let links = if link.starts_with(&alone[0]) { Vec::new() } else { vec![real(link)] };
        let walked = Walked { folders: vec![real(other)], links };
        let found = find_projects_until(alone, &[], &walked, &|| false);
        let theirs = all.files.iter().filter(|f| f.path.starts_with(&alone[0])).cloned().collect::<Vec<_>>();
        assert_eq!(found.files, theirs);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_folder_watch_reports_a_new_save_once_things_are_quiet() {
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-library-watch");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("Night Drive")).unwrap();
    let (tx, rx) = mpsc::channel();
    let watch = mo_library::watch::FolderWatch::start(
        &[dir.to_str().unwrap().to_owned(), dir.join("not there").to_str().unwrap().to_owned()],
        mo_library::scan::is_project_file,
        Duration::from_millis(300),
        move |c| {
            let _ = tx.send(c);
        },
    )
    .unwrap();
    assert_eq!(watch.count(), 1);
    // Some systems start hearing changes a moment after the watch begins, and a busy machine can split the writes
    // over two reports: the save is written again until a report names it, for up to 30 seconds.
    let song = dir.join("Night Drive/Night Drive_15.flp");
    fs::write(dir.join("Night Drive/kick.wav"), b"x").unwrap();
    let mut heard: Vec<String> = Vec::new();
    for round in 0..15 {
        fs::write(&song, format!("save {round}")).unwrap();
        if let Ok(changes) = rx.recv_timeout(Duration::from_secs(2)) {
            heard.extend(changes.files);
            if !heard.is_empty() {
                break;
            }
        }
    }
    let names: Vec<&str> = heard.iter().map(|f| f.rsplit(['/', '\\']).next().unwrap()).collect();
    assert_eq!(names, ["Night Drive_15.flp"]);
}

#[cfg(unix)]
#[test]
fn a_folder_link_that_points_nowhere_keeps_the_saves_under_it() {
    // K:\Music\Old Projects as a junction onto a drive that's unplugged: the saves under it aren't taken for gone.
    let dir = folder("mo-library-scan-dangling-link");
    let link = dir.join("Old Projects");
    std::os::unix::fs::symlink(dir.join("unplugged drive/Old Projects"), &link).unwrap();
    let root = dir.to_str().unwrap().to_owned();
    let found = find_projects(std::slice::from_ref(&root));
    assert_eq!(found.files.len(), 4);
    assert_eq!(found.unreadable, [link.to_str().unwrap().to_owned()]);
    assert_eq!(found.links, found.unreadable, "the folder watch waits for it");
    let under = mo_library::scan::KnownFile {
        id: 7,
        path: link.join("Copper Lines.flp").to_str().unwrap().to_owned(),
        size: 1,
        mtime: 1,
        missing: false,
        reread: false,
    };
    // A save beside the link that has really gone still is.
    let really = mo_library::scan::KnownFile { id: 8, path: format!("{root}/Gone.flp"), ..under.clone() };
    assert_eq!(plan(&found, &[under, really], &[root], &|_| false, false).gone, [8]);
}

#[test]
fn an_empty_folder_entry_names_no_folder() {
    let dir = folder("mo-library-scan-empty-entry");
    let root = dir.to_str().unwrap().to_owned();
    let found = find_projects(&[String::new(), root.clone(), "  ".into()]);
    assert_eq!(found.files.len(), 4);
    assert!(found.unreadable.is_empty(), "{:?}", found.unreadable);
    // A save outside every real folder isn't "inside" the empty one.
    let outside = mo_library::scan::KnownFile {
        id: 1,
        path: "/elsewhere/Song.flp".into(),
        size: 1,
        mtime: 1,
        missing: false,
        reread: false,
    };
    assert!(plan(&found, &[outside], &[String::new(), root], &|_| false, false).gone.is_empty());
}

#[test]
fn the_folder_watch_hears_a_root_inside_a_folder_the_outer_one_skips() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-library-watch-inner-root");
    let _ = fs::remove_dir_all(&dir);
    let backup = dir.join("Old").join("Backup");
    fs::create_dir_all(&backup).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let watch = mo_library::watch::FolderWatch::start(
        &[dir.to_str().unwrap().to_owned(), backup.to_str().unwrap().to_owned(), String::new()],
        mo_library::scan::is_project_file,
        std::time::Duration::from_millis(300),
        move |c| {
            let _ = tx.send(c);
        },
    )
    .unwrap();
    assert_eq!(watch.count(), 1, "the inner folder is watched as part of the outer one");
    let song = backup.join("Song_3.flp");
    let mut heard: Vec<String> = Vec::new();
    for round in 0..15 {
        fs::write(&song, format!("save {round}")).unwrap();
        if let Ok(changes) = rx.recv_timeout(std::time::Duration::from_secs(2)) {
            heard.extend(changes.files);
            if !heard.is_empty() {
                break;
            }
        }
    }
    let names: Vec<&str> = heard.iter().map(|f| f.rsplit(['/', '\\']).next().unwrap()).collect();
    assert_eq!(names, ["Song_3.flp"]);
}
