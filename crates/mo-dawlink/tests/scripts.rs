//! Installing the FL Studio script: into the right folders, keeping the user's setting, never leaving a part file.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use mo_dawlink::scripts::*;

fn fixture(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-dawlink-scripts").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn user_data(at: &Path) {
    for d in ["Settings", "Presets", "Projects"] {
        fs::create_dir_all(at.join(d)).unwrap();
    }
}

#[test]
fn finds_fl_studios_folders_from_documents_and_the_project_folders() {
    let root = fixture("find");
    let documents = root.join("Documents");
    user_data(&documents.join("Image-Line").join("FL Studio"));
    let elsewhere = root.join("I").join("Fl Studio Data").join("FL Studio");
    user_data(&elsewhere);
    let projects = elsewhere.join("Projects").display().to_string();
    let found = fl_user_data_folders(&documents, &[projects.clone(), projects, root.display().to_string()]);
    assert_eq!(found, [documents.join("Image-Line").join("FL Studio"), elsewhere]);
}

#[test]
fn installs_and_keeps_the_users_changes_setting() {
    let root = fixture("install");
    let folders = fl_script_folders(&[root.join("A"), root.join("B")]);
    assert_eq!(fl_state(&folders), ScriptState::NotInstalled);
    // B has an older copy that lets the app make changes, with Windows line endings.
    fs::create_dir_all(&folders[1]).unwrap();
    fs::write(folders[1].join(FL_SCRIPT_NAME), "# old\r\nLET_THE_APP_MAKE_CHANGES = True\r\n").unwrap();
    assert_eq!(fl_state(&folders), ScriptState::Outdated);
    let done = install_fl(&folders);
    assert_eq!(done.went, folders);
    assert!(done.failed.is_empty());
    assert_eq!(fl_state(&folders), ScriptState::Installed);
    let a = fs::read_to_string(folders[0].join(FL_SCRIPT_NAME)).unwrap();
    let b = fs::read_to_string(folders[1].join(FL_SCRIPT_NAME)).unwrap();
    assert_eq!(a, FL_SCRIPT);
    // The script's own line endings stay (a Windows checkout has CRLF), with their setting in place of the app's.
    assert!(b.lines().any(|l| l.trim_end_matches('\r') == "LET_THE_APP_MAKE_CHANGES = True"));
    assert!(!b.contains("LET_THE_APP_MAKE_CHANGES = False"));
    assert_eq!(b.lines().count(), FL_SCRIPT.lines().count());
    // No part file is left behind, and nothing else is written.
    let names: Vec<_> = fs::read_dir(&folders[1]).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, [FL_SCRIPT_NAME]);
}

/// The 19 Nov review's LK-6: the measure's switch, turned on by hand, isn't "out of date", and an update keeps it.
#[test]
fn a_copy_with_the_measure_turned_on_is_the_apps_own_and_keeps_it_through_an_update() {
    let root = fixture("measure");
    let folders = fl_script_folders(&[root.join("A")]);
    fs::create_dir_all(&folders[0]).unwrap();
    let on = FL_SCRIPT.replace("MEASURE_IN_LIVE_TEST = False", "MEASURE_IN_LIVE_TEST = True");
    assert_ne!(on, FL_SCRIPT);
    fs::write(folders[0].join(FL_SCRIPT_NAME), &on).unwrap();
    assert_eq!(fl_state(&folders), ScriptState::Installed);
    // An older copy with both settings on: the update keeps both.
    fs::write(folders[0].join(FL_SCRIPT_NAME), "# old\nLET_THE_APP_MAKE_CHANGES = True\nMEASURE_IN_LIVE_TEST = True\n")
        .unwrap();
    assert_eq!(fl_state(&folders), ScriptState::Outdated);
    assert!(install_fl(&folders).failed.is_empty());
    assert_eq!(fl_state(&folders), ScriptState::Installed);
    let now = fs::read_to_string(folders[0].join(FL_SCRIPT_NAME)).unwrap();
    assert!(now.lines().any(|l| l == "LET_THE_APP_MAKE_CHANGES = True"));
    assert!(now.lines().any(|l| l == "MEASURE_IN_LIVE_TEST = True"));
    assert_eq!(now.lines().count(), FL_SCRIPT.lines().count());
    // A setting mistyped by hand isn't the app's own copy, and the update writes the app's line, not the typo.
    fs::write(
        folders[0].join(FL_SCRIPT_NAME),
        FL_SCRIPT.replace("MEASURE_IN_LIVE_TEST = False", "MEASURE_IN_LIVE_TEST = Ture"),
    )
    .unwrap();
    assert_eq!(fl_state(&folders), ScriptState::Outdated);
    assert!(install_fl(&folders).failed.is_empty());
    assert_eq!(fs::read_to_string(folders[0].join(FL_SCRIPT_NAME)).unwrap(), FL_SCRIPT);
}

#[test]
fn a_folder_that_cant_take_it_doesnt_stop_the_others() {
    let root = fixture("blocked");
    // A file where the folder should be.
    fs::write(root.join("A"), "not a folder").unwrap();
    let folders = vec![root.join("A").join("DAWmate"), root.join("B")];
    let done = install_fl(&folders);
    assert_eq!(done.went, [root.join("B")]);
    assert_eq!(done.failed.len(), 1);
}

#[test]
fn the_shipped_script_has_the_kept_setting_off() {
    assert!(FL_SCRIPT.lines().any(|l| l == "LET_THE_APP_MAKE_CHANGES = False"));
    assert!(FL_SCRIPT.is_ascii());
}

/// A tiny stand-in for the built extension: a zip with a manifest.
fn extension(at: &Path, version: &str) {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(fs::File::create(at).unwrap());
    zip.start_file("META-INF/MANIFEST.MF", zip::write::SimpleFileOptions::default()).unwrap();
    write!(zip, "Manifest-Version: 1.0\r\nImplementation-Version: {version}\r\n").unwrap();
    zip.finish().unwrap();
}

#[test]
fn finds_the_built_extension_beside_the_app_or_in_the_repo() {
    let root = fixture("source");
    let app = root.join("run").join("music-organiser.exe");
    fs::create_dir_all(root.join("run").join("extensions")).unwrap();
    assert_eq!(bitwig_extension_source(&app), None);
    let repo_built = root.join("extensions").join("bitwig-java").join("target");
    fs::create_dir_all(&repo_built).unwrap();
    extension(&repo_built.join(BITWIG_EXTENSION_NAME), "3.18");
    assert_eq!(bitwig_extension_source(&app), Some(repo_built.join(BITWIG_EXTENSION_NAME)));
    let beside = root.join("run").join("extensions").join(BITWIG_EXTENSION_NAME);
    extension(&beside, "3.19");
    assert_eq!(bitwig_extension_source(&app), Some(beside.clone()));
    assert_eq!(extension_version(&beside).as_deref(), Some("3.19"));
}

#[test]
fn installs_the_extension_and_takes_out_the_old_script() {
    let root = fixture("bitwig");
    let documents = root.join("Documents");
    fs::create_dir_all(documents.join("Bitwig Studio")).unwrap();
    let k = root.join("K").join("Bitwig Studio");
    let users = bitwig_user_folders(Some(&k.display().to_string()), std::slice::from_ref(&documents));
    assert_eq!(users, [k.clone(), documents.join("Bitwig Studio")]);
    // Bitwig was seen loading it from a third Extensions folder.
    let seen = root.join("Elsewhere").join("Extensions");
    fs::create_dir_all(&seen).unwrap();
    let folders = bitwig_extension_folders(&users, Some(&seen.join(BITWIG_EXTENSION_NAME).display().to_string()));
    assert_eq!(folders, [k.join("Extensions"), documents.join("Bitwig Studio").join("Extensions"), seen.clone()]);
    // Something Bitwig loaded that isn't in an Extensions folder isn't written to.
    assert_eq!(bitwig_extension_folders(&users, Some("C:\\Temp\\x.bwextension")).len(), 2);

    let source = root.join(BITWIG_EXTENSION_NAME);
    extension(&source, "3.18");
    assert_eq!(bitwig_state(&source, &folders), ScriptState::NotInstalled);
    let old = k.join("Controller Scripts").join("Music Organiser");
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join(BITWIG_SCRIPT_NAME), "// old").unwrap();
    let done = install_bitwig(&source, &folders, &users);
    assert_eq!(done.installed.went, folders);
    assert!(done.installed.failed.is_empty());
    assert_eq!(done.removed, [old.join(BITWIG_SCRIPT_NAME)]);
    assert!(!old.exists() && k.join("Controller Scripts").exists());
    assert_eq!(bitwig_state(&source, &folders), ScriptState::Installed);
    extension(&source, "3.19");
    assert_eq!(bitwig_state(&source, &folders), ScriptState::Outdated);
}

#[test]
fn the_fl_script_from_before_the_rename_comes_out_keeping_its_setting() {
    let root = fixture("fl-renamed");
    user_data(&root);
    let folders = fl_script_folders(std::slice::from_ref(&root));
    let hardware = root.join("Settings").join("Hardware");
    assert_eq!(folders, [hardware.join(FL_FOLDER)]);
    // Only the old copy is there, in the old folder, with changes on, and a file of the user's beside it.
    let first = hardware.join(FIRST_FL_FOLDER);
    fs::create_dir_all(&first).unwrap();
    fs::write(first.join(FIRST_FL_SCRIPT_NAME), "# old\nLET_THE_APP_MAKE_CHANGES = True\n").unwrap();
    fs::write(first.join("notes.txt"), "mine").unwrap();
    assert_eq!(fl_state(&folders), ScriptState::Outdated);
    let done = install_fl(&folders);
    assert_eq!((done.went.as_slice(), done.failed.as_slice()), (folders.as_slice(), &[][..]));
    assert_eq!(done.removed, [first.join(FIRST_FL_SCRIPT_NAME)]);
    let new = fs::read_to_string(folders[0].join(FL_SCRIPT_NAME)).unwrap();
    assert!(new.lines().any(|l| l == "LET_THE_APP_MAKE_CHANGES = True"), "the old copy's setting came over");
    // Only the old script went: the user's file, and so its folder, stay.
    assert!(!first.join(FIRST_FL_SCRIPT_NAME).exists() && first.join("notes.txt").exists());
    assert_eq!(fl_state(&folders), ScriptState::Installed);

    // With nothing else in it, the old folder goes too.
    fs::remove_file(first.join("notes.txt")).unwrap();
    fs::write(first.join(FIRST_FL_SCRIPT_NAME), "# old\n").unwrap();
    assert_eq!(fl_state(&folders), ScriptState::Outdated);
    let done = install_fl(&folders);
    assert_eq!(done.removed.len(), 1);
    assert!(!first.exists() && folders[0].join(FL_SCRIPT_NAME).exists());
}

#[test]
fn a_folder_that_cant_take_the_new_script_keeps_its_old_one() {
    let root = fixture("fl-renamed-blocked");
    user_data(&root);
    let hardware = root.join("Settings").join("Hardware");
    let first = hardware.join(FIRST_FL_FOLDER);
    fs::create_dir_all(&first).unwrap();
    fs::write(first.join(FIRST_FL_SCRIPT_NAME), "# old\n").unwrap();
    // A file where the new folder should be.
    fs::write(hardware.join(FL_FOLDER), "not a folder").unwrap();
    let done = install_fl(&fl_script_folders(std::slice::from_ref(&root)));
    assert!(done.went.is_empty() && done.removed.is_empty() && done.failed.len() == 1);
    assert!(first.join(FIRST_FL_SCRIPT_NAME).exists(), "the link it has keeps working");
}

#[test]
fn the_bitwig_extension_from_before_the_rename_comes_out() {
    let root = fixture("bitwig-renamed");
    let user = root.join("Bitwig Studio");
    let extensions = user.join("Extensions");
    fs::create_dir_all(&extensions).unwrap();
    let source = root.join(BITWIG_EXTENSION_NAME);
    extension(&source, "3.31");
    // Bitwig has the old file (same ID), and was seen loading it.
    extension(&extensions.join(FIRST_BITWIG_EXTENSION_NAME), "3.30");
    let seen = extensions.join(FIRST_BITWIG_EXTENSION_NAME).display().to_string();
    let folders = bitwig_extension_folders(std::slice::from_ref(&user), Some(&seen));
    assert_eq!(folders, std::slice::from_ref(&extensions));
    assert_eq!(bitwig_state(&source, &folders), ScriptState::Outdated);
    let done = install_bitwig(&source, &folders, std::slice::from_ref(&user));
    assert!(done.installed.failed.is_empty());
    assert_eq!(done.removed, [extensions.join(FIRST_BITWIG_EXTENSION_NAME)]);
    let names: Vec<_> = fs::read_dir(&extensions).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, [BITWIG_EXTENSION_NAME], "one copy, so Bitwig lists the controller once");
    assert_eq!(bitwig_state(&source, &folders), ScriptState::Installed);
    // A folder Bitwig was seen loading the old file from, outside the user folders, is updated too.
    let elsewhere = root.join("Elsewhere").join("Extensions");
    fs::create_dir_all(&elsewhere).unwrap();
    let seen = elsewhere.join(FIRST_BITWIG_EXTENSION_NAME).display().to_string();
    assert_eq!(bitwig_extension_folders(std::slice::from_ref(&user), Some(&seen)), [extensions, elsewhere]);
}

#[test]
fn an_older_bitwig_copy_that_cant_be_moved_aside_stops_the_update_in_every_folder() {
    let root = fixture("bitwig-all-or-nothing");
    let (a, b) = (root.join("A").join("Extensions"), root.join("B").join("Extensions"));
    let source = root.join(BITWIG_EXTENSION_NAME);
    extension(&source, "3.31");
    for folder in [&a, &b] {
        fs::create_dir_all(folder).unwrap();
        extension(&folder.join(FIRST_BITWIG_EXTENSION_NAME), "3.30");
    }
    // In B something is in the way where the older copy would be moved aside (as Bitwig holding it open would be).
    let blocked = b.join(format!("{FIRST_BITWIG_EXTENSION_NAME}.mo-old"));
    fs::create_dir_all(blocked.join("in the way")).unwrap();
    let folders = vec![a.clone(), b.clone()];
    let done = install_bitwig(&source, &folders, &[]);
    assert!(done.installed.went.is_empty() && done.removed.is_empty(), "{done:?}");
    assert_eq!(done.installed.failed.len(), 2);
    // Neither folder has the new copy, and each still has its older one, so Bitwig never has two.
    for folder in [&a, &b] {
        assert!(folder.join(FIRST_BITWIG_EXTENSION_NAME).is_file() && !folder.join(BITWIG_EXTENSION_NAME).exists());
    }
    assert!(!a.join(format!("{FIRST_BITWIG_EXTENSION_NAME}.mo-old")).exists());
    assert_eq!(bitwig_state(&source, &folders), ScriptState::Outdated);

    // Once out of the way, it goes through.
    fs::remove_dir_all(&blocked).unwrap();
    let done = install_bitwig(&source, &folders, &[]);
    assert_eq!(done.installed.went, folders);
    assert_eq!(bitwig_state(&source, &folders), ScriptState::Installed);
}

#[test]
fn an_older_bitwig_copy_left_aside_is_taken_out_by_the_next_install() {
    let root = fixture("bitwig-left-aside");
    let extensions = root.join("Extensions");
    fs::create_dir_all(&extensions).unwrap();
    let source = root.join(BITWIG_EXTENSION_NAME);
    extension(&source, "3.31");
    let folders = vec![extensions.clone()];
    install_bitwig(&source, &folders, &[]);
    assert_eq!(bitwig_state(&source, &folders), ScriptState::Installed);
    // An earlier install couldn't delete the copy it had moved aside.
    let aside = extensions.join(format!("{FIRST_BITWIG_EXTENSION_NAME}.mo-old"));
    extension(&aside, "3.30");
    assert_eq!(bitwig_state(&source, &folders), ScriptState::Outdated, "so the row offers Update");
    let done = install_bitwig(&source, &folders, &[]);
    assert!(done.installed.failed.is_empty() && done.installed.left.is_empty());
    let names: Vec<_> = fs::read_dir(&extensions).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, [BITWIG_EXTENSION_NAME]);
    assert_eq!(bitwig_state(&source, &folders), ScriptState::Installed);
}

#[test]
fn a_new_copy_one_folder_cant_take_stops_the_update_everywhere() {
    let root = fixture("bitwig-write-blocked");
    let (a, b) = (root.join("A").join("Extensions"), root.join("B").join("Extensions"));
    let source = root.join(BITWIG_EXTENSION_NAME);
    extension(&source, "3.31");
    for folder in [&a, &b] {
        fs::create_dir_all(folder).unwrap();
        extension(&folder.join(FIRST_BITWIG_EXTENSION_NAME), "3.30");
    }
    // B can't take the new copy: something is in the way of the file it's first written as.
    fs::create_dir_all(b.join(format!("{BITWIG_EXTENSION_NAME}.mo-part")).join("in the way")).unwrap();
    let folders = vec![a.clone(), b.clone()];
    let done = install_bitwig(&source, &folders, &[]);
    assert!(done.installed.went.is_empty() && done.removed.is_empty() && done.installed.failed.len() == 2);
    for folder in [&a, &b] {
        assert!(folder.join(FIRST_BITWIG_EXTENSION_NAME).is_file() && !folder.join(BITWIG_EXTENSION_NAME).exists());
    }
    assert!(!a.join(format!("{BITWIG_EXTENSION_NAME}.mo-part")).exists(), "no part file stays");
}

#[test]
fn an_older_copy_left_aside_by_a_cut_off_install_goes_back_if_this_one_stops() {
    let root = fixture("bitwig-cut-off");
    let extensions = root.join("Extensions");
    fs::create_dir_all(&extensions).unwrap();
    let source = root.join(BITWIG_EXTENSION_NAME);
    extension(&source, "3.31");
    let aside = extensions.join(format!("{FIRST_BITWIG_EXTENSION_NAME}.mo-old"));
    extension(&aside, "3.30");
    fs::create_dir_all(extensions.join(format!("{BITWIG_EXTENSION_NAME}.mo-part")).join("in the way")).unwrap();
    let folders = vec![extensions.clone()];
    let done = install_bitwig(&source, &folders, &[]);
    assert_eq!(done.installed.failed.len(), 1);
    assert!(extensions.join(FIRST_BITWIG_EXTENSION_NAME).is_file() && !aside.exists(), "Bitwig keeps its link");
}

#[test]
fn an_older_copy_left_aside_beside_a_dawmate_copy_stays_aside_if_this_install_stops() {
    let root = fixture("bitwig-cut-off-beside-new");
    let (a, b) = (root.join("A").join("Extensions"), root.join("B").join("Extensions"));
    let source = root.join(BITWIG_EXTENSION_NAME);
    extension(&source, "3.31");
    // A has a DAWmate copy and an older one an earlier install moved aside and couldn't take out.
    fs::create_dir_all(&a).unwrap();
    extension(&a.join(BITWIG_EXTENSION_NAME), "3.30");
    let aside = a.join(format!("{FIRST_BITWIG_EXTENSION_NAME}.mo-old"));
    extension(&aside, "3.29");
    // B can't take the new copy, so the install stops and undoes what it did.
    fs::create_dir_all(&b).unwrap();
    extension(&b.join(FIRST_BITWIG_EXTENSION_NAME), "3.29");
    fs::create_dir_all(b.join(format!("{BITWIG_EXTENSION_NAME}.mo-part")).join("in the way")).unwrap();
    let done = install_bitwig(&source, &[a.clone(), b.clone()], &[]);
    assert!(done.installed.went.is_empty() && done.installed.failed.len() == 2);
    // A never has two copies of the controller (one ID): the older one stays aside, where Bitwig never loads it.
    assert!(!a.join(FIRST_BITWIG_EXTENSION_NAME).exists() && aside.is_file(), "DK-5");
    assert!(a.join(BITWIG_EXTENSION_NAME).is_file());
    // B is as it was.
    assert!(b.join(FIRST_BITWIG_EXTENSION_NAME).is_file() && !b.join(BITWIG_EXTENSION_NAME).exists());
}

#[test]
fn a_folder_whose_copy_cant_be_replaced_at_the_last_step_fails_alone() {
    let root = fixture("bitwig-last-step");
    let (a, b) = (root.join("A").join("Extensions"), root.join("B").join("Extensions"));
    let source = root.join(BITWIG_EXTENSION_NAME);
    extension(&source, "3.31");
    fs::create_dir_all(&a).unwrap();
    extension(&a.join(BITWIG_EXTENSION_NAME), "3.30");
    // B's copy can't be replaced (as when Bitwig has it open on Windows): something is in the way of its name.
    fs::create_dir_all(b.join(BITWIG_EXTENSION_NAME).join("in the way")).unwrap();
    let done = install_bitwig(&source, &[a.clone(), b.clone()], &[]);
    // A went and B didn't: the app keeps the version only when both did (mo_app::daw_links::went_everywhere, DK-1).
    assert_eq!(done.installed.went, std::slice::from_ref(&a));
    assert_eq!(done.installed.failed.len(), 1);
    assert_eq!(done.installed.failed[0].0, b);
    assert_eq!(bitwig_state(&source, std::slice::from_ref(&a)), ScriptState::Installed);
    assert!(!b.join(format!("{BITWIG_EXTENSION_NAME}.mo-part")).exists(), "no part file stays");
}

/// A folder chosen or found after the link went in has no copy of it: that's said, rather than that it's installed,
/// and Install puts it there (ZR-1 of the 21 Dec review).
#[test]
fn a_folder_without_a_copy_beside_one_that_has_it_isnt_installed_everywhere() {
    let root = fixture("some-without");
    let source = root.join(BITWIG_EXTENSION_NAME);
    extension(&source, "3.34");
    let (documents, k) = (root.join("Documents").join("Extensions"), root.join("K").join("Extensions"));
    install_bitwig(&source, std::slice::from_ref(&documents), &[]);
    let folders = vec![k.clone(), documents.clone()];
    assert_eq!(bitwig_state(&source, &folders), ScriptState::SomeWithout);
    assert_eq!(bitwig_without(&folders), std::slice::from_ref(&k));
    install_bitwig(&source, &folders, &[]);
    assert_eq!(bitwig_state(&source, &folders), ScriptState::Installed);
    assert!(bitwig_without(&folders).is_empty());
    // One that's older counts first: Update puts the app's own in all of them.
    extension(&documents.join(BITWIG_EXTENSION_NAME), "3.30");
    fs::remove_file(k.join(BITWIG_EXTENSION_NAME)).unwrap();
    assert_eq!(bitwig_state(&source, &folders), ScriptState::Outdated);

    // FL Studio's script the same.
    let (one, two) = (root.join("FL"), root.join("FL 2"));
    install_fl(std::slice::from_ref(&one));
    let folders = vec![one, two.clone()];
    assert_eq!(fl_state(&folders), ScriptState::SomeWithout);
    assert_eq!(fl_without(&folders), [two]);
    install_fl(&folders);
    assert_eq!(fl_state(&folders), ScriptState::Installed);
}

/// A chosen folder on a drive that isn't plugged in neither makes the link look missing nor stops the install where
/// Bitwig is (the review of 22 Dec, LINKS#3).
#[test]
fn a_bitwig_folder_that_isnt_there_now_is_left_out_while_another_is() {
    let root = fixture("away");
    let source = root.join(BITWIG_EXTENSION_NAME);
    extension(&source, "3.34");
    let documents = root.join("Documents");
    let there = documents.join("Bitwig Studio");
    fs::create_dir_all(&there).unwrap();
    let k = root.join("K").join("Bitwig Studio");
    let look = || {
        let users = bitwig_user_folders(Some(&k.display().to_string()), std::slice::from_ref(&documents));
        let mut folders = bitwig_extension_folders(&users, None);
        let away = leave_out_away(&mut folders);
        (users, folders, away)
    };
    let (users, folders, away) = look();
    assert_eq!((folders.as_slice(), away.as_slice()), (&[there.join("Extensions")][..], &[k.clone()][..]));
    let done = install_bitwig(&source, &folders, &users);
    assert_eq!((done.installed.went.as_slice(), done.installed.failed.len()), (folders.as_slice(), 0));
    assert_eq!(bitwig_state(&source, &folders), ScriptState::Installed);
    assert!(!k.exists(), "nothing is made where the drive would be");
    // Plugged in again: it counts, though its Extensions folder isn't made yet.
    fs::create_dir_all(&k).unwrap();
    let (_, folders, away) = look();
    assert_eq!((folders.len(), away.len()), (2, 0));
    assert_eq!(bitwig_state(&source, &folders), ScriptState::SomeWithout);
    // With neither there, the chosen one stays: it's where the link would go.
    fs::remove_dir_all(&k).unwrap();
    fs::remove_dir_all(&there).unwrap();
    let (_, folders, away) = look();
    assert_eq!((folders.as_slice(), away.len()), (&[k.join("Extensions")][..], 0));
}

#[cfg(unix)]
#[test]
fn a_folder_listed_twice_through_a_link_is_done_once() {
    let root = fixture("bitwig-twice");
    let k = root.join("K").join("Extensions");
    fs::create_dir_all(&k).unwrap();
    std::os::unix::fs::symlink(root.join("K"), root.join("Docs")).unwrap();
    let docs = root.join("Docs").join("Extensions");
    let source = root.join(BITWIG_EXTENSION_NAME);
    extension(&source, "3.31");
    extension(&k.join(FIRST_BITWIG_EXTENSION_NAME), "3.30");
    let folders = vec![k.clone(), docs];
    let done = install_bitwig(&source, &folders, &[]);
    assert_eq!(done.installed.went, folders);
    assert!(done.installed.failed.is_empty() && done.installed.left.is_empty(), "{done:?}");
    assert_eq!(done.removed, [k.join(FIRST_BITWIG_EXTENSION_NAME)]);
    let names: Vec<_> = fs::read_dir(&k).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, [BITWIG_EXTENSION_NAME]);
}

#[test]
fn taking_the_links_out_removes_only_the_apps_own_files_and_folders() {
    let root = fixture("take-out");
    // FL: the script in its own folder, and the one from before the rename beside a file of the user's.
    user_data(&root);
    let fl_folders = fl_script_folders(std::slice::from_ref(&root));
    install_fl(&fl_folders);
    let hardware = root.join("Settings").join("Hardware");
    let first = hardware.join(FIRST_FL_FOLDER);
    fs::create_dir_all(&first).unwrap();
    fs::write(first.join(FIRST_FL_SCRIPT_NAME), "# old\n").unwrap();
    fs::write(first.join("notes.txt"), "mine").unwrap();
    let fl = fl_installed_files(&fl_folders);
    assert_eq!(fl, [fl_folders[0].join(FL_SCRIPT_NAME), first.join(FIRST_FL_SCRIPT_NAME)]);
    let done = take_out(&fl);
    assert_eq!(done.removed, fl);
    assert!(done.failed.is_empty());
    assert!(!fl_folders[0].exists(), "the app's own folder, left empty, goes");
    assert!(first.join("notes.txt").exists(), "the user's file, and so its folder, stay");
    assert_eq!(fl_state(&fl_folders), ScriptState::NotInstalled);
    assert!(fl_installed_files(&fl_folders).is_empty());

    // Bitwig: the extension, the old one, the old one moved aside, and the old script; nothing else of Bitwig's.
    let user = root.join("Bitwig Studio");
    let extensions = user.join("Extensions");
    fs::create_dir_all(&extensions).unwrap();
    for name in [BITWIG_EXTENSION_NAME, FIRST_BITWIG_EXTENSION_NAME, "Another.bwextension"] {
        extension(&extensions.join(name), "1");
    }
    fs::write(extensions.join(format!("{FIRST_BITWIG_EXTENSION_NAME}.mo-old")), "old").unwrap();
    let scripts = user.join("Controller Scripts").join("Music Organiser");
    fs::create_dir_all(&scripts).unwrap();
    fs::write(scripts.join(BITWIG_SCRIPT_NAME), "// old").unwrap();
    let folders = vec![extensions.clone()];
    let users = vec![user.clone()];
    let bw = bitwig_installed_files(&folders, &users);
    assert_eq!(bw.len(), 4);
    let done = take_out(&bw);
    assert_eq!(done.removed.len(), 4);
    let names: Vec<_> = fs::read_dir(&extensions).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, ["Another.bwextension"], "Bitwig's own folder and other extensions stay");
    assert!(!scripts.exists() && user.join("Controller Scripts").exists());
    assert!(bitwig_installed_files(&folders, &users).is_empty());

    // Only the app's own names, whatever list it's given.
    let theirs = extensions.join("Another.bwextension");
    assert!(take_out(std::slice::from_ref(&theirs)).removed.is_empty() && theirs.exists());
}

#[cfg(unix)]
#[test]
fn taking_out_never_goes_through_a_link() {
    let root = fixture("take-out-links");
    // The app's own folder is a link to a folder elsewhere (a development set-up, say).
    let elsewhere = root.join("repo").join("fl-studio");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join(FL_SCRIPT_NAME), "# the repo's own").unwrap();
    let hardware = root.join("Settings").join("Hardware");
    fs::create_dir_all(&hardware).unwrap();
    std::os::unix::fs::symlink(&elsewhere, hardware.join(FL_FOLDER)).unwrap();
    let folders = vec![hardware.join(FL_FOLDER)];
    assert!(fl_installed_files(&folders).is_empty());
    assert!(take_out(&[hardware.join(FL_FOLDER).join(FL_SCRIPT_NAME)]).removed.is_empty());
    assert!(elsewhere.join(FL_SCRIPT_NAME).exists());
    // A file of the app's name that is itself a link stays too, and so does what it leads to.
    let extensions = root.join("Extensions");
    fs::create_dir_all(&extensions).unwrap();
    let real = root.join("kept.bwextension");
    fs::write(&real, "kept").unwrap();
    std::os::unix::fs::symlink(&real, extensions.join(BITWIG_EXTENSION_NAME)).unwrap();
    assert!(bitwig_installed_files(std::slice::from_ref(&extensions), &[]).is_empty());
    assert!(take_out(&[extensions.join(BITWIG_EXTENSION_NAME)]).removed.is_empty() && real.exists());
    // A part file an install cut off left goes with the link.
    let own = root.join("Own").join("Extensions");
    fs::create_dir_all(&own).unwrap();
    extension(&own.join(BITWIG_EXTENSION_NAME), "1");
    fs::write(own.join(format!("{BITWIG_EXTENSION_NAME}.mo-part")), "part").unwrap();
    let files = bitwig_installed_files(std::slice::from_ref(&own), &[]);
    assert_eq!(take_out(&files).removed.len(), 2);
    assert_eq!(fs::read_dir(&own).unwrap().count(), 0);
}

#[test]
fn the_clap_plugin_goes_in_from_beside_the_app_and_is_checked_by_its_bytes() {
    let root = fixture("clap");
    let app = root.join("DAWmate").join("music-organiser.exe");
    assert_eq!(clap_plugin_source(&app), None);
    fs::create_dir_all(root.join("DAWmate").join("plugins")).unwrap();
    let source = root.join("DAWmate").join("plugins").join(CLAP_PLUGIN_NAME);
    fs::write(&source, b"plugin 2").unwrap();
    assert_eq!(clap_plugin_source(&app), Some(source.clone()));

    let folder = root.join("Programs").join("Common").join("CLAP");
    assert_eq!(clap_state(&source, &folder), ScriptState::NotInstalled);
    let done = install_clap(&source, &folder);
    assert_eq!(done.went, std::slice::from_ref(&folder));
    assert_eq!(fs::read(folder.join(CLAP_PLUGIN_NAME)).unwrap(), b"plugin 2");
    assert_eq!(clap_state(&source, &folder), ScriptState::Installed);
    // No part file stays.
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);

    fs::write(&source, b"plugin 3").unwrap();
    assert_eq!(clap_state(&source, &folder), ScriptState::Outdated);
    // A source that's gone: nothing is written, and the copy in place stays.
    let done = install_clap(&root.join("gone.clap"), &folder);
    assert!(done.went.is_empty() && done.failed.len() == 1, "{done:?}");
    assert_eq!(fs::read(folder.join(CLAP_PLUGIN_NAME)).unwrap(), b"plugin 2");
}

/// A Mac app bundle as installer/mac/package.sh makes it: the program, the plugin's bundle in PlugIns, the Bitwig
/// extension in Resources.
fn mac_app(root: &Path, plugin: &[u8]) -> (PathBuf, PathBuf) {
    let contents = root.join("Applications").join("DAWmate.app").join("Contents");
    fs::create_dir_all(contents.join("MacOS")).unwrap();
    let app = contents.join("MacOS").join("music-organiser");
    fs::write(&app, b"app").unwrap();
    let bundle = contents.join("PlugIns").join(CLAP_PLUGIN_NAME);
    fs::create_dir_all(bundle.join("Contents").join("MacOS")).unwrap();
    fs::write(bundle.join("Contents").join("Info.plist"), b"<plist/>").unwrap();
    fs::write(bundle.join("Contents").join("MacOS").join("DAWmate"), plugin).unwrap();
    (app, bundle)
}

#[test]
fn a_mac_app_bundle_brings_its_plugin_and_extension_inside_it() {
    let root = fixture("mac-app");
    let (app, bundle) = mac_app(&root, b"plugin");
    let contents = root.join("Applications").join("DAWmate.app").join("Contents");
    assert_eq!(mac_app_contents(&app), Some(contents.as_path()));
    assert_eq!(clap_plugin_source(&app), Some(bundle));
    assert_eq!(bitwig_extension_source(&app), None);
    let extension = contents.join("Resources").join("extensions").join(BITWIG_EXTENSION_NAME);
    fs::create_dir_all(extension.parent().unwrap()).unwrap();
    fs::write(&extension, b"extension").unwrap();
    assert_eq!(bitwig_extension_source(&app), Some(extension));
    // Only a real bundle counts: a build folder named like one part of it doesn't.
    assert_eq!(mac_app_contents(&root.join("target").join("MacOS").join("music-organiser")), None);
    assert_eq!(mac_app_contents(&root.join("DAWmate").join("Contents").join("MacOS").join("music-organiser")), None);
}

#[test]
fn a_mac_plugin_bundle_goes_in_whole_and_is_checked_file_by_file() {
    let root = fixture("mac-clap");
    let (_, bundle) = mac_app(&root, b"plugin 2");
    let folder = root.join("Library").join("Audio").join("Plug-Ins").join("CLAP");
    // Another plugin in the folder is never touched.
    fs::create_dir_all(folder.join("Other.clap")).unwrap();
    fs::write(folder.join("Other.clap").join("x"), b"theirs").unwrap();
    assert_eq!(clap_state(&bundle, &folder), ScriptState::NotInstalled);

    let done = install_clap(&bundle, &folder);
    assert_eq!(done.went, std::slice::from_ref(&folder), "{done:?}");
    let program = folder.join(CLAP_PLUGIN_NAME).join("Contents").join("MacOS").join("DAWmate");
    assert_eq!(fs::read(&program).unwrap(), b"plugin 2");
    assert_eq!(clap_state(&bundle, &folder), ScriptState::Installed);
    // Nothing beside it is left: no part or old folder.
    let mut names: Vec<_> = fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, ["DAWmate.clap", "Other.clap"]);

    // A newer build: outdated, then updated in place, and a file the old one had that the new one hasn't goes.
    fs::write(folder.join(CLAP_PLUGIN_NAME).join("Contents").join("stale"), b"old").unwrap();
    assert_eq!(clap_state(&bundle, &folder), ScriptState::Outdated);
    fs::write(bundle.join("Contents").join("MacOS").join("DAWmate"), b"plugin 3").unwrap();
    let done = install_clap(&bundle, &folder);
    assert!(done.failed.is_empty(), "{done:?}");
    assert_eq!(fs::read(&program).unwrap(), b"plugin 3");
    assert!(!folder.join(CLAP_PLUGIN_NAME).join("Contents").join("stale").exists());
    assert_eq!(clap_state(&bundle, &folder), ScriptState::Installed);
    assert_eq!(fs::read(folder.join("Other.clap").join("x")).unwrap(), b"theirs");

    // A cut-off install's leftovers are cleared, and the install still goes in.
    fs::create_dir_all(folder.join("DAWmate.clap.mo-part").join("Contents").join("half")).unwrap();
    fs::create_dir_all(folder.join("DAWmate.clap.mo-old")).unwrap();
    let done = install_clap(&bundle, &folder);
    assert!(done.failed.is_empty(), "{done:?}");
    assert!(!folder.join("DAWmate.clap.mo-part").exists() && !folder.join("DAWmate.clap.mo-old").exists());

    // The look clears them too, without an install; a folder of that name holding anything else isn't the app's,
    // so it stays, and so does what's in it.
    fs::create_dir_all(folder.join("DAWmate.clap.mo-old").join("Contents")).unwrap();
    fs::create_dir_all(folder.join("DAWmate.clap.mo-part")).unwrap();
    fs::write(folder.join("DAWmate.clap.mo-part").join("notes.txt"), b"mine").unwrap();
    let left = clear_clap_leftovers(&folder);
    assert!(!folder.join("DAWmate.clap.mo-old").exists());
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].0, folder.join("DAWmate.clap.mo-part"));
    assert_eq!(fs::read(folder.join("DAWmate.clap.mo-part").join("notes.txt")).unwrap(), b"mine");
    // While it's there, an install says why and leaves the plugin in place as it was.
    let done = install_clap(&bundle, &folder);
    assert!(done.went.is_empty() && done.failed.len() == 1, "{done:?}");
    assert_eq!(fs::read(&program).unwrap(), b"plugin 3");
    fs::remove_dir_all(folder.join("DAWmate.clap.mo-part")).unwrap();
    assert!(clear_clap_leftovers(&folder).is_empty());

    // A file where the bundle goes isn't the plugin's: it's left, and the install says why.
    let other = root.join("other-folder");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join(CLAP_PLUGIN_NAME), b"a file").unwrap();
    let done = install_clap(&bundle, &other);
    assert!(done.went.is_empty() && done.failed.len() == 1, "{done:?}");
    assert_eq!(fs::read(other.join(CLAP_PLUGIN_NAME)).unwrap(), b"a file");
}

/// Finder opened on the plugin's folder leaves its `.DS_Store` there (and a drive that can't keep a Mac's marks gets
/// `._` files): the plugin is still the app's own, updates again and again, and can be taken out (MC-5, YD-3).
#[test]
fn a_mac_plugin_bundle_finder_was_opened_on_is_still_the_apps_own() {
    let root = fixture("mac-clap-finder");
    let (_, bundle) = mac_app(&root, b"plugin 1");
    let folder = root.join("CLAP");
    let inside = folder.join(CLAP_PLUGIN_NAME);
    let finder = || {
        fs::write(inside.join(".DS_Store"), b"how it showed").unwrap();
        fs::write(inside.join("._Contents"), b"marks").unwrap();
        fs::write(inside.join("Contents").join(".DS_Store"), b"how it showed").unwrap();
    };
    assert!(install_clap(&bundle, &folder).failed.is_empty());
    finder();
    assert_eq!(clap_state(&bundle, &folder), ScriptState::Installed, "nothing of the plugin changed");
    for version in [&b"plugin 2"[..], b"plugin 3"] {
        fs::write(bundle.join("Contents").join("MacOS").join("DAWmate"), version).unwrap();
        assert_eq!(clap_state(&bundle, &folder), ScriptState::Outdated);
        let done = install_clap(&bundle, &folder);
        assert!(done.failed.is_empty() && done.left.is_empty(), "{done:?}");
        assert_eq!(clap_state(&bundle, &folder), ScriptState::Installed);
        let names: Vec<_> = fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, [CLAP_PLUGIN_NAME], "the old one is gone, nothing is left beside the new one");
        finder();
    }
    take_out_clap_bundle(&folder).unwrap();
    assert!(!clap_plugin_there(&folder));

    // One with something of someone's in it: the new one goes in, and the old one, which stays, is told of.
    assert!(install_clap(&bundle, &folder).failed.is_empty());
    fs::write(inside.join("notes.txt"), b"mine").unwrap();
    let done = install_clap(&bundle, &folder);
    assert_eq!(done.went, std::slice::from_ref(&folder));
    assert_eq!(done.left.len(), 1, "{done:?}");
    assert_eq!(done.left[0].0, folder.join("DAWmate.clap.mo-old"));
    assert_eq!(fs::read(done.left[0].0.join("notes.txt")).unwrap(), b"mine");
}

/// A Mac's CLAP folder that's a link to another drive (or is in one): neither Take out nor the look's clearing removes
/// anything through it (rule 28; MC-6).
#[cfg(unix)]
#[test]
fn a_mac_plugin_bundle_is_never_taken_out_through_a_link() {
    let root = fixture("mac-clap-linked-folder");
    let (_, bundle) = mac_app(&root, b"plugin");
    let theirs = root.join("SSD").join("CLAP");
    assert!(install_clap(&bundle, &theirs).failed.is_empty());
    fs::create_dir_all(theirs.join("DAWmate.clap.mo-old").join("Contents")).unwrap();
    let plug_ins = root.join("Library").join("Plug-Ins");
    fs::create_dir_all(&plug_ins).unwrap();
    std::os::unix::fs::symlink(&theirs, plug_ins.join("CLAP")).unwrap();
    std::os::unix::fs::symlink(root.join("SSD"), root.join("Linked")).unwrap();
    for folder in [plug_ins.join("CLAP"), root.join("Linked").join("CLAP")] {
        assert!(through_a_link(&folder.join(CLAP_PLUGIN_NAME)));
        assert!(clear_clap_leftovers(&folder).is_empty());
        assert!(take_out_clap_bundle(&folder).unwrap_err().to_string().contains("through a link"));
        assert!(theirs.join("DAWmate.clap.mo-old").is_dir() && clap_plugin_there(&theirs), "all still there");
    }
    // By its own path, both go.
    assert!(!through_a_link(&theirs.join(CLAP_PLUGIN_NAME)));
    take_out_clap_bundle(&theirs).unwrap();
    assert!(!theirs.join("DAWmate.clap.mo-old").exists() && !clap_plugin_there(&theirs));
    // Nothing there at all: nothing to take out, and nothing wrong.
    take_out_clap_bundle(&root.join("nowhere").join("CLAP")).unwrap();
}

#[cfg(unix)]
#[test]
fn a_mac_plugin_bundle_keeps_its_program_runnable_and_never_follows_a_link() {
    use std::os::unix::fs::PermissionsExt;
    let root = fixture("mac-clap-unix");
    let (_, bundle) = mac_app(&root, b"plugin");
    let program = bundle.join("Contents").join("MacOS").join("DAWmate");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let folder = root.join("CLAP");
    assert!(install_clap(&bundle, &folder).failed.is_empty());
    let copied = folder.join(CLAP_PLUGIN_NAME).join("Contents").join("MacOS").join("DAWmate");
    assert_eq!(fs::metadata(&copied).unwrap().permissions().mode() & 0o777, 0o755);

    // A link where the bundle goes (to a folder of someone's): left as it is, and what it leads to is untouched.
    let theirs = root.join("theirs");
    fs::create_dir_all(&theirs).unwrap();
    fs::write(theirs.join("keep"), b"keep").unwrap();
    let linked = root.join("linked");
    fs::create_dir_all(&linked).unwrap();
    std::os::unix::fs::symlink(&theirs, linked.join(CLAP_PLUGIN_NAME)).unwrap();
    let done = install_clap(&bundle, &linked);
    assert!(done.went.is_empty() && done.failed.len() == 1, "{done:?}");
    assert_eq!(fs::read(theirs.join("keep")).unwrap(), b"keep");
    assert_eq!(clap_state(&bundle, &linked), ScriptState::Outdated);
}

/// Settings › DAWs' Take out for the CLAP plugin (the 26 Nov review's DK-2): only the app's own DAWmate.clap (and a
/// part file a cut-off install left) goes, never a test plugin put in by hand, nor another plugin, nor the folder.
#[test]
fn taking_the_clap_plugin_out_takes_only_the_apps_own() {
    let root = fixture("clap-take-out");
    let folder = root.join("Common Files").join("CLAP");
    fs::create_dir_all(&folder).unwrap();
    assert!(clap_installed_files(&folder).is_empty(), "nothing there yet");
    fs::write(folder.join(CLAP_PLUGIN_NAME), b"plugin 2").unwrap();
    fs::write(folder.join(format!("{CLAP_PLUGIN_NAME}.mo-part")), b"plugin 3, cut off").unwrap();
    for test in TEST_CLAP_PLUGIN_NAMES {
        fs::write(folder.join(test), b"a test plugin").unwrap();
    }
    fs::write(folder.join("Surge XT.clap"), b"someone else's").unwrap();
    let files = clap_installed_files(&folder);
    assert_eq!(files, vec![folder.join(CLAP_PLUGIN_NAME), folder.join(format!("{CLAP_PLUGIN_NAME}.mo-part"))]);
    let done = take_out(&files);
    assert_eq!(done.removed.len(), 2, "{done:?}");
    assert!(done.failed.is_empty());
    assert!(clap_installed_files(&folder).is_empty());
    // The folder and everything else in it stay.
    let mut left: Vec<String> =
        fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    assert_eq!(left, ["DAWmate (test).clap", "Music Organiser (test).clap", "Surge XT.clap"]);
    // A test plugin named on its own is never taken out.
    let test = folder.join(TEST_CLAP_PLUGIN_NAMES[0]);
    assert!(take_out(std::slice::from_ref(&test)).removed.is_empty() && test.exists());
}

/// A CLAP folder that is a link (or a DAWmate.clap that is one) is never taken out through.
#[cfg(unix)]
#[test]
fn taking_the_clap_plugin_out_never_goes_through_a_link() {
    let root = fixture("clap-take-out-links");
    let elsewhere = root.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join(CLAP_PLUGIN_NAME), b"kept").unwrap();
    let common = root.join("Common Files");
    fs::create_dir_all(&common).unwrap();
    std::os::unix::fs::symlink(&elsewhere, common.join("CLAP")).unwrap();
    assert!(clap_installed_files(&common.join("CLAP")).is_empty());
    let own = root.join("Own").join("CLAP");
    fs::create_dir_all(&own).unwrap();
    std::os::unix::fs::symlink(elsewhere.join(CLAP_PLUGIN_NAME), own.join(CLAP_PLUGIN_NAME)).unwrap();
    assert!(clap_installed_files(&own).is_empty());
    assert!(take_out(&[own.join(CLAP_PLUGIN_NAME)]).removed.is_empty());
    assert!(elsewhere.join(CLAP_PLUGIN_NAME).exists());
}

/// The plugin's state by its size first, then its bytes: a copy of another size is out of date, one of the same size
/// is the app's own only when every byte is.
#[test]
fn the_clap_plugins_state_goes_by_size_then_bytes() {
    let root = fixture("clap-size");
    let source = root.join("plugins").join(CLAP_PLUGIN_NAME);
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(&source, b"plugin 10").unwrap();
    let folder = root.join("CLAP");
    fs::create_dir_all(&folder).unwrap();
    assert!(!clap_plugin_there(&folder));
    fs::write(folder.join(CLAP_PLUGIN_NAME), b"plugin 9").unwrap();
    assert!(clap_plugin_there(&folder));
    assert_eq!(clap_state(&source, &folder), ScriptState::Outdated, "another size");
    fs::write(folder.join(CLAP_PLUGIN_NAME), b"plugin 11").unwrap();
    assert_eq!(clap_state(&source, &folder), ScriptState::Outdated, "the same size, other bytes");
    fs::write(folder.join(CLAP_PLUGIN_NAME), b"plugin 10").unwrap();
    assert_eq!(clap_state(&source, &folder), ScriptState::Installed);
    // The app's own copy gone: the one there can't be told to be the same.
    assert_eq!(clap_state(&root.join("gone.clap"), &folder), ScriptState::Outdated);
}

/// A DAWmate.clap that is a link counts as there (Take out must leave nothing of that name), though it's never one
/// Take out may take out.
#[cfg(unix)]
#[test]
fn a_clap_plugin_that_is_a_link_is_there_but_never_taken_out() {
    let root = fixture("clap-link-there");
    let folder = root.join("CLAP");
    fs::create_dir_all(&folder).unwrap();
    std::os::unix::fs::symlink(root.join("nowhere.clap"), folder.join(CLAP_PLUGIN_NAME)).unwrap();
    assert!(clap_plugin_there(&folder), "a link that leads nowhere is still there");
    assert!(clap_installed_files(&folder).is_empty());
}

/// Settings › DAWs' Take out on a Mac: the app's own plugin bundle goes whole, with what a cut-off copy left; a
/// folder under its name that holds anything else, or a link, is left.
#[cfg(unix)]
#[test]
fn a_mac_plugin_bundle_is_taken_out_whole_and_only_when_its_the_apps() {
    let root = fixture("clap-bundle-take-out");
    let folder = root.join("CLAP");
    let ours = folder.join(CLAP_PLUGIN_NAME);
    fs::create_dir_all(ours.join("Contents").join("MacOS")).unwrap();
    fs::write(ours.join("Contents").join("MacOS").join("DAWmate"), b"program").unwrap();
    fs::create_dir_all(folder.join("DAWmate.clap.mo-part").join("Contents")).unwrap();
    fs::create_dir_all(folder.join("Other.clap").join("Contents")).unwrap();
    take_out_clap_bundle(&folder).unwrap();
    assert!(!clap_plugin_there(&folder));
    assert!(!folder.join("DAWmate.clap.mo-part").exists());
    assert!(folder.join("Other.clap").is_dir(), "another plugin stays");
    // Not shaped as the app makes it: left, and said.
    fs::create_dir_all(&ours).unwrap();
    fs::write(ours.join("notes.txt"), b"mine").unwrap();
    assert!(take_out_clap_bundle(&folder).is_err());
    assert_eq!(fs::read(ours.join("notes.txt")).unwrap(), b"mine");
    // A link under its name is never followed.
    fs::remove_dir_all(&ours).unwrap();
    let elsewhere = root.join("elsewhere.clap");
    fs::create_dir_all(elsewhere.join("Contents")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &ours).unwrap();
    take_out_clap_bundle(&folder).unwrap();
    assert!(elsewhere.join("Contents").is_dir() && clap_plugin_there(&folder));
}
