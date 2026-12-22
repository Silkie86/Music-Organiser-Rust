//! A Bitwig project pointed back at the Library: Bitwig copies a Library multisample into the project's
//! `multi-samples` folder under a new name ("Kicks 1 Select-3-2-2.multisample") each time it saves, so a project
//! folder fills with byte-identical copies. This writes "<name> (fixed).bwproject" beside the project, with every
//! reference to a listed copy pointing at the Library file instead (Solomon's choice, 2026-10-31). The original and
//! its copies are never changed (rule 3); a copy may only go to the Recycle Bin once Solomon has opened the fixed
//! project and heard it play.
//!
//! A copy is referenced several ways: its bare name, a path relative to the project ("multi-samples/…"), an absolute
//! path where the project was saved (maybe on another drive since), the list of files the project uses in its
//! metadata, and beside them the Library path it was first copied from (maybe gone since). In the fixed project the
//! copy's sample file is written as Bitwig writes a Library file it didn't copy (Solomon's neon rmx 40, 2026-11-11:
//! the first fixed projects put the Library path where Bitwig keeps a path inside the project's folder, so Bitwig
//! showed the multisamples as missing): nothing inside the project's folder, the Library file's name, and every path
//! it's found by the Library file. The used files list only lists files inside the project's folder, so the copy
//! leaves it.
//!
//! While it's at it, the fixed project finds files whose folder has moved since the project was saved (Bitwig
//! Studio's folder moved from I: to K:, or its Library from Documents): each path of a sample file that's gone is
//! pointed at the same file in the moved folder, or in Bitwig's Library now, when one is there with the same name and
//! size (rule 13: the project's and the DAW's own folders only).
//!
//! A copy is only offered for the bin when it's still the same as its Library file and nothing else still names it:
//! not the fixed project (anywhere, plugin settings in the zip at the end included) and no other Bitwig file in the
//! project's folder or below it (Bitwig's auto-backups too). Anything that can't be looked through counts as naming
//! every copy. The original still uses its copies; it's kept as it is, so Solomon can go back to it while the copies
//! are still there.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use memchr::memmem;
use mo_formats::bitwig::{self, Document, ObjId, Text, Value};
use mo_formats::{case, paths};
use rayon::prelude::*;

use crate::save::save_checked_new;

/// A sample file (a multisample, wavetable or sample a device uses): 0x512 its name, 0xd3a where it is inside the
/// project's folder ("" when it isn't in it), 0xd3b its file reference (0x2a, the path in 0x3b) that Bitwig finds it
/// by when it isn't inside, 0x15 the files it was found at before (0xc5b, a list of file references), 0x17 its size.
const SAMPLE_FILE: u32 = 0x4a6;
/// A sample a device plays (0x4a9): its sample file in 0x129e, its own name in 0x129f.
const SAMPLE: u32 = 0x4a9;
const F_SAMPLE_FILE: u32 = 0x129e;
const F_NAME: u32 = 0x512;
const F_IN_PROJECT: u32 = 0xd3a;
const F_FILE: u32 = 0xd3b;
const F_FOUND: u32 = 0x15;
const F_FOUND_FILES: u32 = 0xc5b;
const F_SIZE: u32 = 0x17;
/// A file reference's path.
const F_PATH: u32 = 0x3b;

/// The Bitwig files that can name a multisample.
pub const BITWIG_FILES: [&str; 3] = ["bwproject", "bwclip", "bwpreset"];

/// The most of one zip entry that's looked through (as mo-formats' readers allow): a damaged zip can say a small
/// file unpacks to gigabytes. One that's bigger can't be looked through, so it counts as naming every copy.
const LONGEST_ZIP_ENTRY: u64 = 256 << 20;

/// A copy in a project's `multi-samples` or `samples` folder, and the file it's a byte-identical copy of (a Library
/// multisample, or the sample it was copied from).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relink {
    pub copy: PathBuf,
    pub library: PathBuf,
}

/// A fixed project on disk.
#[derive(Debug)]
pub struct Fixed {
    pub file: PathBuf,
    /// The copies nothing uses any more but the original project: only these may be offered for the Recycle Bin. From
    /// [`fix_bitwig_project_in`], the ones the fixed project no longer names (the other files aren't read): ask
    /// [`still_named`] before any goes.
    pub changed: Vec<Relink>,
    /// Listed copies that are still needed, or that this project doesn't use, said plainly.
    pub left: Vec<String>,
    /// Files the project named in a folder that has moved since (Bitwig Studio's, to another drive), pointed at where
    /// they are now: "Basic Shapes.wt is now at K:\Bitwig Studio\Library\…".
    pub found: Vec<String>,
}

/// A listed copy, as the project's texts are compared with it.
struct Listed {
    /// Where it is, and its file name, as shown.
    copy: PathBuf,
    shown: String,
    /// Its bare name may stand for it: not when the Library file has the same name.
    bare: bool,
    /// [`key`] of its file name, and of "multi-samples/<name>".
    name: String,
    tail: String,
    /// The Library file, in full and its name.
    full: String,
    library_name: String,
    /// What's searched for in a file's bytes (made small in ASCII) to tell whether it still names the copy.
    needles: Vec<Vec<u8>>,
    /// The original's own path in the same forms: a needle found inside it names the original, not the copy
    /// ("samples/Snare.wav" is in "F:/Samples/Snare.wav").
    original: Vec<Vec<u8>>,
    /// A copy of a Library multisample (in `multi-samples`), not of a single sample.
    multisample: bool,
}

/// How a text in the project leads to a file, compared as Windows compares names (case aside, either slash).
fn key(path: &str) -> String {
    case::key(&path.replace('\\', "/"))
}

/// The file name at the end of a text either way round: a project saved on Windows names its files with `\` on every
/// system (unlike `paths::file_name`, which only splits there on Windows).
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The ways a name may be written in a file's bytes: as UTF-8 and either way round as UTF-16, in its own case, small
/// and capital letters, escaped as a URL or XML would, all made small in ASCII as the searched bytes are.
fn needles(forms: &[String]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for form in forms {
        let cases = [form.clone(), case::to_lower(form), case::key(form), form.to_lowercase(), form.to_uppercase()];
        for c in cases {
            let escaped = [c.replace(' ', "%20"), c.replace('&', "&amp;"), c.replace('\\', "\\\\")];
            for t in std::iter::once(c).chain(escaped) {
                out.push(t.as_bytes().to_ascii_lowercase());
                out.push(t.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<u8>>().to_ascii_lowercase());
                out.push(t.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>().to_ascii_lowercase());
            }
        }
    }
    out.retain(|n| !n.is_empty());
    out.sort();
    out.dedup();
    out
}

/// The folders in a project Bitwig keeps its copies in: multisamples in `multi-samples`, single samples (a WAV it
/// copied in when the project was saved with "copy samples") in `samples` (Solomon, 15 Nov 2026: his Selector Grids'
/// snares).
pub const COPY_FOLDERS: [&str; 2] = ["multi-samples", "samples"];

/// [`listed`] for one copy.
fn listed_one(project_dir: &Path, relink: &Relink) -> Result<Listed, String> {
    listed(project_dir, std::slice::from_ref(relink))?.pop().ok_or_else(|| "it wasn't read".to_owned())
}

/// The copies, checked: each must be in one of this project's copy folders ([`COPY_FOLDERS`]), and the file it's a
/// copy of (a Library multisample, or the sample it was copied from) must be there.
fn listed(project_dir: &Path, relinks: &[Relink]) -> Result<Vec<Listed>, String> {
    let folders: Vec<(String, &str)> =
        COPY_FOLDERS.iter().map(|f| (key(&project_dir.join(f).to_string_lossy()), *f)).collect();
    relinks
        .iter()
        .map(|r| {
            let copy = r.copy.to_string_lossy();
            let full = r.library.to_string_lossy().into_owned();
            let shown = r.copy.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if shown.is_empty() {
                return Err(format!("{copy} has no file name, so nothing was written"));
            }
            let parent = r.copy.parent().map(|p| key(&p.to_string_lossy())).unwrap_or_default();
            let Some(&(_, inside)) = folders.iter().find(|(f, _)| *f == parent) else {
                return Err(format!(
                    "{copy} isn't in this project's multi-samples or samples folder, so nothing was written"
                ));
            };
            if !r.library.is_absolute() || !r.library.is_file() {
                return Err(format!("{full} isn't on disk, so nothing was written"));
            }
            let library_name = file_name(&full).to_owned();
            let name = key(&shown);
            let bare = key(&library_name) != name;
            // Where the names match, only a path into the copy's folder is the copy.
            let forms = if bare {
                vec![shown.clone()]
            } else {
                vec![format!("{inside}/{shown}"), format!("{inside}\\{shown}")]
            };
            Ok(Listed {
                copy: r.copy.clone(),
                needles: needles(&forms),
                original: needles(&[full.replace('\\', "/"), full.replace('/', "\\")]),
                multisample: inside == COPY_FOLDERS[0],
                tail: format!("{}/{name}", key(inside)),
                shown,
                bare,
                name,
                full,
                library_name,
            })
        })
        .collect()
}

/// The listed copies, and the project's folder its texts are compared with.
struct Copies<'a> {
    listed: &'a [Listed],
    /// [`key`] of the project's folder now, and of its name alone.
    here: String,
    folder: String,
    /// What [`Copies::another`] found, by copy and path: many sample files share a path, and each is asked of the disk
    /// once.
    asked: RefCell<HashMap<(usize, String), bool>>,
    /// Set as the app closes: no file is read any more ([`Copies::another`]), and what's made is thrown away ([`fix`]).
    stop: &'a AtomicBool,
}

impl<'a> Copies<'a> {
    fn new(project_dir: &Path, listed: &'a [Listed], stop: &'a AtomicBool) -> Self {
        let here = std::path::absolute(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
        Copies {
            listed,
            here: key(&here.to_string_lossy()).trim_end_matches('/').to_owned(),
            folder: key(&project_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            asked: RefCell::default(),
            stop,
        }
    }

    /// Which copy a text leads to: its bare name, "multi-samples/<name>", or a full path ending "<this project's
    /// folder>/multi-samples/<name>" (where it was saved, maybe on another drive since), unless another file is there.
    fn of(&self, text: &str) -> Option<usize> {
        let k = key(text);
        self.listed.iter().enumerate().position(|(at, c)| {
            (c.bare && k == c.name)
                || k == c.tail
                || k.strip_suffix(c.tail.as_str()).and_then(|rest| rest.strip_suffix('/')).is_some_and(|rest| {
                    rest == self.here
                        || (!self.folder.is_empty()
                            && (rest.ends_with(&format!("/{}", self.folder)) || rest == self.folder)
                            && !self.another(at, text))
                })
        })
    }

    /// Whether the file at `path` is there and isn't the copy `at`: another project's folder can have this one's name,
    /// and another sound under the copy's (the whole-app review of 22 Dec, ZC-5: Fix gave it the copy's original's). One
    /// that can't be read counts as another, so it's left alone; one that isn't there says nothing. Nor is one read once
    /// `stop` is set: it's another then too.
    fn another(&self, at: usize, path: &str) -> bool {
        paths::is_absolute(path)
            && *self.asked.borrow_mut().entry((at, path.to_owned())).or_insert_with(|| {
                let (file, copy) = (Path::new(path), &self.listed[at].copy);
                file.is_file() && !same_file_once(file, copy, self.stop)
            })
    }

    /// Whether a file of this size (as the project saved it, if it did) can't be the copy `at`.
    fn another_size(&self, at: usize, size: Option<u64>) -> bool {
        let copy = std::fs::metadata(&self.listed[at].copy).map(|m| m.len());
        size.is_some_and(|s| s > 0 && copy.is_ok_and(|c| c != s))
    }
}

/// Every text a value holds that may name a file: a text, a list of texts, or the text beside an object.
fn texts_mut(value: &mut Value) -> Vec<&mut Text> {
    match value {
        Value::Str(t) | Value::Named(_, t) => vec![t],
        Value::Strings(ts) => ts.iter_mut().collect(),
        _ => Vec::new(),
    }
}

/// The project's bytes with each listed copy pointed at its Library file, and which copies were changed. `project_dir`
/// is the project's folder, which relative paths start from. The encoder lays the file out again, so the zip at the
/// end and the offsets in the header stay right.
pub fn relink(raw: &[u8], project_dir: &Path, relinks: &[Relink]) -> Result<(Vec<u8>, Vec<bool>), String> {
    let listed = listed(project_dir, relinks)?;
    relink_listed(raw, project_dir, &listed, &[], &AtomicBool::new(false)).map(|r| (r.bytes, r.changed))
}

/// A project pointed back at the Library.
struct Relinked {
    bytes: Vec<u8>,
    /// Which listed copies it no longer names where it was changed.
    changed: Vec<bool>,
    /// Files found again in a moved folder, said plainly.
    found: Vec<String>,
}

fn relink_listed(
    raw: &[u8],
    project_dir: &Path,
    listed: &[Listed],
    known_libraries: &[PathBuf],
    stop: &AtomicBool,
) -> Result<Relinked, String> {
    let mut doc = bitwig::decode(raw).map_err(|_| "not a Bitwig project".to_owned())?;
    if let Some(e) = &doc.body_error {
        return Err(format!("the project couldn't be read to the end ({e}), so it's left as it is"));
    }
    let copies = Copies::new(project_dir, listed, stop);
    let mut changed = vec![false; listed.len()];
    // Points a text at the Library file, and says which copy it named.
    let point = |t: &mut Text| -> Option<usize> {
        let c = copies.of(t.as_str())?;
        let to = if t.as_str().contains(['/', '\\']) { &listed[c].full } else { &listed[c].library_name };
        *t = Text::new(to);
        Some(c)
    };
    // The metadata: the list of files the project uses lists only files inside the project's folder, so a copy leaves
    // it (as a Library file Bitwig didn't copy is never in it); a single text is pointed at the Library file.
    for (name, value) in &mut doc.meta {
        if name.as_str() == "used_files"
            && let Value::Strings(ts) = value
        {
            ts.retain(|t| match copies.of(t.as_str()) {
                Some(c) => {
                    changed[c] = true;
                    false
                }
                None => true,
            });
            continue;
        }
        for t in texts_mut(value) {
            if let Some(c) = point(t) {
                changed[c] = true;
            }
        }
    }
    // Each sample file that names a copy (where it is inside the project, its name, or any of its file references)
    // becomes the Library file, written as Bitwig writes a Library file it didn't copy: nothing inside the project's
    // folder (a path there is read from the project's folder, so the Library's would be missing), its file reference
    // and the files it was found at before all the Library file.
    let mut held: Vec<(ObjId, Vec<usize>)> = Vec::new();
    // Sample files left as they are: the general pass below leaves their own texts alone too (their file references,
    // being paths, still lead to a copy only by its place in this project; those of one that plays another file aren't
    // looked at).
    let mut others: HashSet<ObjId> = HashSet::new();
    // The ones of those that play a file that's there, in another folder of this project's name.
    let mut elsewhere: HashSet<ObjId> = HashSet::new();
    for i in 0..doc.objects.len() {
        let id = ObjId(i as u32);
        if doc.obj(id).class != SAMPLE_FILE {
            continue;
        }
        let refs = file_refs(&doc, id);
        let o = doc.obj(id);
        // One kept inside the project that isn't a copy listed here is another file (left as it is).
        if let Some(Value::Str(inside)) = o.get(F_IN_PROJECT)
            && !inside.as_str().is_empty()
            && copies.of(inside.as_str()).is_none()
        {
            others.insert(id);
            continue;
        }
        // One Bitwig keeps outside the project (an empty place inside it) is that file wherever its name: only its own
        // path can make it a copy (a pack's "Clap-2.wav" isn't this project's copy "Clap-2.wav").
        let outside = matches!(o.get(F_IN_PROJECT), Some(Value::Str(t)) if t.as_str().is_empty());
        let fields: &[u32] = if outside { &[] } else { &[F_IN_PROJECT, F_NAME] };
        let texts = fields.iter().filter_map(|&f| match o.get(f) {
            Some(Value::Str(t)) => Some(t.as_str()),
            _ => None,
        });
        let paths = refs.iter().filter_map(|&r| match doc.obj(r).get(F_PATH) {
            Some(Value::Str(t)) => Some(t.as_str()),
            _ => None,
        });
        let Some(c) = texts.chain(paths).find_map(|t| copies.of(t)) else {
            if outside {
                others.insert(id);
            }
            continue;
        };
        // One Bitwig doesn't keep inside the project may lead to the copy only by its name, or by an older place of it
        // in a folder of this project's name, and play another file: the one its path leads to now, or when that isn't
        // there, one of another size. Left as it is, its file references too.
        if !matches!(o.get(F_IN_PROJECT), Some(Value::Str(t)) if !t.as_str().is_empty()) {
            let plays = doc.field_obj(id, F_FILE).and_then(|f| match doc.obj(f).get(F_PATH) {
                Some(Value::Str(t)) => Some(t.as_str()),
                _ => None,
            });
            let there = plays.filter(|p| paths::is_absolute(p) && Path::new(p).is_file());
            let another = match there {
                Some(path) => copies.another(c, path),
                None => copies.another_size(c, integer(o.get(F_SIZE))),
            };
            if another {
                if there.is_some() {
                    elsewhere.insert(id);
                }
                others.insert(id);
                others.extend(refs);
                continue;
            }
        }
        let l = &listed[c];
        let o = doc.obj_mut(id);
        if o.has(F_IN_PROJECT) {
            o.set(F_IN_PROJECT, Value::Str(Text::new("")));
        }
        o.set(F_NAME, Value::Str(Text::new(&l.library_name)));
        for r in refs {
            doc.obj_mut(r).set(F_PATH, Value::Str(Text::new(&l.full)));
        }
        changed[c] = true;
        held.push((id, vec![c]));
    }
    // The objects that hold one of those sample files (a sample, 0x4a9, holds its file in 0x129e and its own name in
    // 0x129f): their texts are that other file's, so a name the same as a copy's there is left too (the whole-app
    // review of 19 Nov, FS-22: another pack's "Clap-2.wav" sampler was renamed to the copy's original's name).
    let holders: HashSet<ObjId> = doc
        .objects
        .iter()
        .enumerate()
        .filter(|(i, o)| {
            o.class == SAMPLE && doc.field_obj(ObjId(*i as u32), F_SAMPLE_FILE).is_some_and(|f| others.contains(&f))
        })
        .map(|(i, _)| ObjId(i as u32))
        .collect();
    // Any other text that names a copy (a layout not known here), and which copies each object held.
    for (i, o) in doc.objects.iter_mut().enumerate() {
        if others.contains(&ObjId(i as u32)) || holders.contains(&ObjId(i as u32)) {
            continue;
        }
        let mut here = Vec::new();
        for field in &mut o.fields {
            for t in texts_mut(&mut field.value) {
                if let Some(c) = point(t) {
                    changed[c] = true;
                    here.push(c);
                }
            }
        }
        if !here.is_empty() {
            held.push((ObjId(i as u32), here));
        }
    }
    // Beside each: where its copy came from (the old Library path, or the same copy in another project or template it
    // was copied from), if that's gone, names that copy's Library file now.
    let children = children(&doc);
    let mut on_disk: HashMap<String, bool> = HashMap::new();
    for (id, copies) in held {
        for near in around(&doc, &children, id) {
            for field in &mut doc.obj_mut(near).fields {
                let Value::Str(t) = &mut field.value else { continue };
                let s = t.as_str();
                let Some(c) = copies.iter().map(|&c| &listed[c]).find(|c| {
                    let name = key(file_name(s));
                    name == key(&c.library_name) || name == c.name
                }) else {
                    continue;
                };
                if !s.contains(['/', '\\']) || key(s) == key(&c.full) {
                    continue;
                }
                let full = paths::full_path(project_dir, s);
                let there = *on_disk.entry(full.clone()).or_insert_with(|| Path::new(&full).is_file());
                if !there {
                    *t = Text::new(&c.full);
                }
            }
        }
    }
    // Bitwig's Library folders now: the ones given (Settings' first), then the ones the copies' Library files are in.
    let mut libraries: Vec<PathBuf> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut add = |at: &Path| {
        let k = key(&at.to_string_lossy());
        if !seen.contains(&k) {
            seen.push(k);
            libraries.push(at.to_path_buf());
        }
    };
    for at in known_libraries {
        if at.is_dir() {
            add(at);
        }
    }
    // Only a multisample's: a single sample's original may be in any folder called Library (a Mac's own, say).
    for l in listed.iter().filter(|l| l.multisample) {
        let at = Path::new(&l.full)
            .ancestors()
            .find(|a| a.file_name().is_some_and(|n| key(&n.to_string_lossy()) == "LIBRARY"));
        if let Some(at) = at {
            add(at);
        }
    }
    let found = found_again(&mut doc, project_dir, &libraries, &elsewhere);
    let bytes = bitwig::encode(&doc, None)?;
    Ok(Relinked { bytes, changed, found })
}

/// A sample file's file references: the one Bitwig finds it by, and the list of where it was found before.
fn file_refs(doc: &Document, file: ObjId) -> Vec<ObjId> {
    let mut out: Vec<ObjId> = doc.field_obj(file, F_FILE).into_iter().collect();
    if let Some(found) = doc.field_obj(file, F_FOUND) {
        out.extend(doc.field_list(found, F_FOUND_FILES));
    }
    out
}

/// A text's folders and name, split at either slash.
fn parts(path: &str) -> Vec<&str> {
    path.split(['/', '\\']).filter(|p| !p.is_empty()).collect()
}

/// Where the project's folder was when it was saved, if that's somewhere else now (Bitwig Studio's folder moved from
/// I: to K:, say): the old start of a path, the folder it went on with, and where that start is now. Learned from the
/// project's own texts: an absolute path through a folder of this project's name that ends the same way as where the
/// project is now. Most seen first.
fn moved_from(doc: &Document, project_dir: &Path) -> Vec<(Vec<String>, PathBuf)> {
    let here = std::path::absolute(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
    let here_text = here.to_string_lossy().into_owned();
    let now: Vec<String> = parts(&here_text).iter().map(|p| key(p)).collect();
    let Some(folder) = now.last() else { return Vec::new() };
    let mut seen: HashMap<Vec<String>, (usize, usize)> = HashMap::new();
    for o in &doc.objects {
        for f in &o.fields {
            let Value::Str(t) = &f.value else { continue };
            let s = t.as_str();
            if !paths::is_absolute(s) {
                continue;
            }
            let was: Vec<String> = parts(s).iter().map(|p| key(p)).collect();
            // The folder of this project's name, with something inside it.
            let Some(at) = (0..was.len().saturating_sub(1)).rev().find(|&i| &was[i] == folder) else { continue };
            let old_dir = &was[..=at];
            let same = old_dir.iter().rev().zip(now.iter().rev()).take_while(|(a, b)| a == b).count();
            if same == old_dir.len() || same == now.len() {
                // The same place, or one start is inside the other: nothing moved.
                continue;
            }
            // The old start, and the first folder both share: only paths through that folder are moved.
            let start = old_dir[..old_dir.len() - same + 1].to_vec();
            let entry = seen.entry(start).or_insert((0, same));
            entry.0 += 1;
        }
    }
    let mut out: Vec<(usize, Vec<String>, PathBuf)> = seen
        .into_iter()
        .filter_map(|(start, (count, same))| Some((count, start, here.ancestors().nth(same)?.to_path_buf())))
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    out.into_iter().map(|(_, start, now)| (start, now)).collect()
}

/// An integer field's value, whatever size Bitwig saved it in.
fn integer(value: Option<&Value>) -> Option<u64> {
    match *value? {
        Value::U8(v) => Some(v.into()),
        Value::I16(v) => u64::try_from(v).ok(),
        Value::I32(v) => u64::try_from(v).ok(),
        Value::I64(v) => u64::try_from(v).ok(),
        _ => None,
    }
}

/// Sample files Bitwig can't find because the folder they were in has moved: with the project's (Bitwig Studio's
/// folder moved to another drive, its Library with it), or Bitwig's Library on its own (from Documents to K:, say).
/// Each file reference that's gone is pointed at the same place in the moved folder, or in Bitwig's Library now (what
/// came after "Library" in the old path), when a file is there with the same name and the size the project saved.
/// Files inside the project's folder that are there are found already and aren't touched, nor are the ones that play a
/// file that's there in another folder of this project's name (`elsewhere`): an older place of theirs isn't in this
/// project's folder. Says which files were found again.
fn found_again(
    doc: &mut Document,
    project_dir: &Path,
    libraries: &[PathBuf],
    elsewhere: &HashSet<ObjId>,
) -> Vec<String> {
    let moves = moved_from(doc, project_dir);
    let mut found = Vec::new();
    if moves.is_empty() && libraries.is_empty() {
        return found;
    }
    let files: Vec<ObjId> =
        (0..doc.objects.len()).map(|i| ObjId(i as u32)).filter(|&i| doc.obj(i).class == SAMPLE_FILE).collect();
    // Each path's size if it's a file, asked of the disk once (many sample files share a folder's files).
    let mut sizes: HashMap<PathBuf, Option<u64>> = HashMap::new();
    let mut size_of = |path: &Path| -> Option<u64> {
        *sizes
            .entry(path.to_path_buf())
            .or_insert_with(|| std::fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| m.len()))
    };
    for file in files.into_iter().filter(|f| !elsewhere.contains(f)) {
        let o = doc.obj(file);
        if let Some(Value::Str(inside)) = o.get(F_IN_PROJECT)
            && !inside.as_str().is_empty()
            && project_dir.join(inside.as_str()).is_file()
        {
            continue;
        }
        let size = integer(o.get(F_SIZE));
        // Each file reference that's gone, and where the first one found again in a moved folder is now. (One that's
        // there already may be another project's copy, so the others aren't pointed at it.)
        let mut gone = Vec::new();
        let mut there: Option<String> = None;
        for r in file_refs(doc, file) {
            let Some(Value::Str(t)) = doc.obj(r).get(F_PATH) else { continue };
            let old = t.as_str().to_owned();
            if !paths::is_absolute(&old) {
                continue;
            }
            if size_of(Path::new(&old)).is_some() {
                continue;
            }
            let was = parts(&old);
            let keys: Vec<String> = was.iter().map(|p| key(p)).collect();
            let mut same = |path: PathBuf| {
                let len = size_of(&path)?;
                size.is_none_or(|s| s == len).then_some(path)
            };
            let moved_with_project = moves.iter().find_map(|(start, now)| {
                if keys.len() <= start.len() || keys[..start.len()] != start[..] {
                    return None;
                }
                let mut path = now.clone();
                for p in &was[start.len() - 1..] {
                    path.push(p);
                }
                same(path)
            });
            let in_library = |same: &mut dyn FnMut(PathBuf) -> Option<PathBuf>| {
                let (_, folders) = keys.split_last()?;
                let at = folders.iter().rposition(|k| k == "LIBRARY")?;
                libraries.iter().find_map(|library| {
                    let mut path = library.clone();
                    for p in &was[at + 1..] {
                        path.push(p);
                    }
                    same(path)
                })
            };
            let new = match moved_with_project {
                Some(new) => Some(new),
                None => in_library(&mut same),
            };
            match new {
                Some(new) => {
                    let new = new.to_string_lossy().into_owned();
                    let said = format!("{} is now at {new}", file_name(&old));
                    if !found.contains(&said) {
                        found.push(said);
                    }
                    doc.obj_mut(r).set(F_PATH, Value::Str(Text::new(&new)));
                    there.get_or_insert(new);
                }
                None => gone.push(r),
            }
        }
        // One that's still gone (the copy in another project it came from, say) names the file where it is, so Bitwig
        // finds it whichever reference it reads first.
        if let Some(there) = there {
            for r in gone {
                doc.obj_mut(r).set(F_PATH, Value::Str(Text::new(&there)));
            }
        }
    }
    found
}

/// Each object's children, found once.
fn children(doc: &Document) -> Vec<Vec<ObjId>> {
    let mut out = vec![Vec::new(); doc.objects.len()];
    for (i, o) in doc.objects.iter().enumerate() {
        if let Some((p, _)) = o.parent
            && let Some(list) = out.get_mut(p.0 as usize)
        {
            list.push(ObjId(i as u32));
        }
    }
    out
}

/// The objects around one: itself, its children, its parent and the parent's other children (where Bitwig keeps a
/// file's name, its location and where it came from).
fn around(doc: &Document, children: &[Vec<ObjId>], of: ObjId) -> Vec<ObjId> {
    let mut ids = vec![of];
    let parent = doc.obj(of).parent.map(|(p, _)| p);
    ids.extend(parent);
    for p in [Some(of), parent].into_iter().flatten() {
        for &c in children.get(p.0 as usize).into_iter().flatten() {
            if !ids.contains(&c) {
                ids.push(c);
            }
        }
    }
    ids
}

/// Where a Bitwig file's zip starts, from its header (the last number in it), if it has one.
fn zip_start(raw: &[u8]) -> Option<usize> {
    let hex = raw.get(24..40).and_then(|h| std::str::from_utf8(h).ok())?;
    let at = usize::from_str_radix(hex, 16).ok()?;
    (at > 0).then_some(at)
}

/// Which copies a Bitwig file's bytes may still name anywhere: its texts (in either text form Bitwig writes), plugin
/// settings, and the zip at the end, unpacked. Only ASCII letters are compared without case, and anything that can't
/// be looked through counts as naming every copy, so this errs towards "still named".
fn named_in(raw: &[u8], listed: &[Listed]) -> Vec<bool> {
    scan(raw, listed, names_copy).unwrap_or_else(|| vec![true; listed.len()])
}

/// How far the zlib streams in a Bitwig file are looked through for a copy's name: every one, and what one cut short
/// gave; smaller than the reader's, as several files are looked through at once.
const PACKED: bitwig::BlobLimits =
    bitwig::BlobLimits { attempts: usize::MAX, each: 64_000_000, all: 256_000_000, thorough: true };

/// For each copy, whether a Bitwig file's bytes, the zlib streams in them (some Bitwig versions keep parts of a project
/// packed: the whole-app review of 19 Nov, FS-24) and its zip's entries hold what `names` looks for. None when it
/// isn't a Bitwig file, its zip can't be read, or its packed parts are too big to look through ([`PACKED`]). Bytes
/// that only look like a zlib header are common in a big file: each is tried, and what doesn't unpack names nothing.
fn scan(raw: &[u8], listed: &[Listed], names: fn(&[u8], &Listed) -> bool) -> Option<Vec<bool>> {
    let mut named = vec![false; listed.len()];
    let mut look = |bytes: &[u8]| {
        let lower = bytes.to_ascii_lowercase();
        for (c, copy) in listed.iter().enumerate() {
            named[c] = named[c] || names(&lower, copy);
        }
    };
    if !bitwig::is_bitwig(raw) {
        return None;
    }
    // Every stream, and what one cut short gave; one too big to look through whole counts as naming every copy.
    if !bitwig::each_blob_within(raw, PACKED, &mut look) {
        return None;
    }
    let Some(start) = zip_start(raw) else { return Some(named) };
    let mut archive = zip::ZipArchive::new(Cursor::new(raw.get(start..)?)).ok()?;
    for i in 0..archive.len() {
        let mut entry = Vec::new();
        archive.by_index(i).ok()?.take(LONGEST_ZIP_ENTRY + 1).read_to_end(&mut entry).ok()?;
        if entry.len() as u64 > LONGEST_ZIP_ENTRY {
            return None;
        }
        look(&entry);
    }
    Some(named)
}

/// Whether bytes (made small in ASCII) name a copy: one of its needles found somewhere that isn't inside its original's
/// own path.
fn names_copy(lower: &[u8], copy: &Listed) -> bool {
    let mut original: Vec<(usize, usize)> = Vec::new();
    let mut looked = false;
    copy.needles.iter().any(|n| {
        memmem::find_iter(lower, n).any(|at| {
            if !looked {
                looked = true;
                for o in &copy.original {
                    original.extend(memmem::find_iter(lower, o).map(|from| (from, from + o.len())));
                }
            }
            !original.iter().any(|&(from, to)| from <= at && at + n.len() <= to)
        })
    })
}

/// A file as [`same_file_once`] knows it: its path, size and time.
type Stamp = (PathBuf, u64, Option<std::time::SystemTime>);

/// The most answers [`same_file_once`] keeps: about a folder's worth of copies several times over; past that it starts
/// again (rule 28).
const SAME_KEPT: usize = 20_000;

/// [`same_file`], with the answer kept while neither file's size or time changes: each ticked save of a folder is
/// fixed with all of the folder's copies, and they were read in full again for each (the whole-app review of 19 Nov,
/// FS-6). Asked again only for a file that changed.
fn same_file_once(a: &Path, b: &Path, stop: &AtomicBool) -> bool {
    static KNOWN: std::sync::Mutex<Option<HashMap<(Stamp, Stamp), bool>>> = std::sync::Mutex::new(None);
    let stamp = |p: &Path| -> Option<Stamp> {
        let m = std::fs::metadata(p).ok()?;
        Some((p.to_path_buf(), m.len(), m.modified().ok()))
    };
    let (Some(sa), Some(sb)) = (stamp(a), stamp(b)) else { return false };
    // Without a time, a change can't be seen: asked each time.
    if sa.2.is_none() || sb.2.is_none() {
        return same_file(a, b, stop) == Some(true);
    }
    let asked = (sa, sb);
    if let Some(&same) =
        KNOWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_or_insert_default().get(&asked)
    {
        return same;
    }
    // A file that couldn't be read (held by a virus scanner, a drive waking up) or a stop isn't an answer to keep.
    let Some(same) = same_file(a, b, stop) else { return false };
    let mut known = KNOWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let known = known.get_or_insert_default();
    if known.len() >= SAME_KEPT {
        known.clear();
    }
    known.insert(asked, same);
    same
}

/// Whether two files hold the same bytes, read a piece at a time. None when one couldn't be read, or `stop` stopped it.
fn same_file(a: &Path, b: &Path, stop: &AtomicBool) -> Option<bool> {
    let (fa, fb) = (std::fs::File::open(a).ok()?, std::fs::File::open(b).ok()?);
    if fa.metadata().ok()?.len() != fb.metadata().ok()?.len() {
        return Some(false);
    }
    let (mut ra, mut rb) = (std::io::BufReader::new(fa), std::io::BufReader::new(fb));
    let (mut ba, mut bb) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        let n = ra.read(&mut ba).ok()?;
        if n == 0 {
            return Some(rb.read(&mut bb[..1]).ok()? == 0);
        }
        match rb.read_exact(&mut bb[..n]) {
            Ok(()) if ba[..n] == bb[..n] => {}
            Ok(()) => return Some(false),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Some(false),
            Err(_) => return None,
        }
    }
}

/// Where the fixed project goes: "<name> (fixed).bwproject" beside it, or "(fixed 2)" and on while that's taken, so
/// nothing already there is replaced. None when all are taken.
pub fn fixed_file(project: &Path) -> Option<PathBuf> {
    fixed_names(project).find(|f| !f.exists())
}

fn fixed_names(project: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    let stem = paths::stem(&project.to_string_lossy()).to_owned();
    (1..1000).map(move |n| {
        let mark = if n == 1 { "fixed".to_owned() } else { format!("fixed {n}") };
        project.with_file_name(format!("{stem} ({mark}).bwproject"))
    })
}

/// Writes the fixed project beside `project` (copy, check, then rename, never over a file that's there), and says
/// which copies nothing uses any more but the original: every other Bitwig file in the project's folder and below it
/// is read to see (a folder that can't be listed keeps them all).
pub fn fix_bitwig_project(project: &Path, relinks: &[Relink]) -> Result<Fixed, String> {
    fix(project, project, relinks, &[], true, &AtomicBool::new(false))
}

/// Writes the fixed project as [`fix_bitwig_project`] does, with Bitwig's Library folders as you have them (your
/// Bitwig Studio folder's in Settings first): a file whose folder moved is looked for in these first, then in the
/// Library the copies' files are in. It doesn't read the other Bitwig files in the folder (the whole-app review of
/// 14 Nov, FX-3: the app's Fix never used the answer, and reading every other save and auto-backup made each Fix
/// slow), so [`Fixed::changed`] only says which copies the fixed project no longer names. Before a copy goes to the
/// Recycle Bin, [`still_named`] asks again of every Bitwig file there.
pub fn fix_bitwig_project_in(project: &Path, relinks: &[Relink], libraries: &[PathBuf]) -> Result<Fixed, String> {
    fix(project, project, relinks, libraries, false, &AtomicBool::new(false))
}

/// [`fix_bitwig_project_in`], stopped by `stop` (the app closing) at any point before the fixed project is written:
/// nothing is written then. Once the write has begun it finishes.
pub fn fix_bitwig_project_until(
    project: &Path,
    relinks: &[Relink],
    libraries: &[PathBuf],
    stop: &AtomicBool,
) -> Result<Fixed, String> {
    fix(project, project, relinks, libraries, false, stop)
}

/// [`fix_bitwig_project_until`], written from `from`, the save's own "(fixed)" project beside it, and named from the
/// save (the next "<save> (fixed N)"): a later look listed copies that fixed project still uses (a sample the Sounds
/// library learned after Fix, or a Library folder added since; the whole-app review of 19 Nov, FS-3). It already uses
/// the Library for the copies that went, so only the ones it still names are pointed. `from` must be in the save's
/// folder.
pub fn fix_bitwig_project_from(
    project: &Path,
    from: &Path,
    relinks: &[Relink],
    libraries: &[PathBuf],
    stop: &AtomicBool,
) -> Result<Fixed, String> {
    if from.parent() != project.parent() {
        return Err(format!("{} isn't beside {}, so nothing was written", from.display(), project.display()));
    }
    // One of this save's own fixed projects, by the names Fix gives them: never another song's.
    let named = |p: &Path| p.file_name().map(|n| key(&n.to_string_lossy()));
    if !fixed_names(project).any(|f| named(&f) == named(from)) {
        return Err(format!(
            "{} isn't a fixed project of {}, so nothing was written",
            from.display(),
            project.display()
        ));
    }
    fix(project, from, relinks, libraries, false, stop)
}

/// How many of these copies the fixed project `fixed` still names that a Fix from it would point at their Library
/// files ([`fix_bitwig_project_from`]): copies a look found after Fix ran (the whole-app review of 19 Nov, FS-3). A
/// copy it names only where Fix doesn't change it (a plugin's own settings) isn't counted. 0 when it can't be read.
pub fn could_point(fixed: &Path, relinks: &[Relink]) -> usize {
    let Some(dir) = fixed.parent() else { return 0 };
    let Ok(raw) = std::fs::read(fixed) else { return 0 };
    if raw.is_empty() {
        return 0;
    }
    // Most fixed projects name none: their bytes are looked through before anything is decoded or compared. Then only
    // copies Fix would point count: in a copy folder, with their original there and still the same as it.
    let (relinks, listed): (Vec<&Relink>, Vec<Listed>) =
        relinks.iter().filter_map(|r| listed_one(dir, r).ok().map(|l| (r, l))).unzip();
    let named = named_in(&raw, &listed);
    let never = AtomicBool::new(false);
    let listed: Vec<Listed> = listed
        .into_iter()
        .zip(relinks)
        .zip(named)
        .filter(|((_, r), named)| *named && same_file_once(&r.copy, &r.library, &never))
        .map(|((l, _), _)| l)
        .collect();
    if listed.is_empty() {
        return 0;
    }
    let Ok(Relinked { bytes, changed, .. }) = relink_listed(&raw, dir, &listed, &[], &never) else { return 0 };
    changed.iter().zip(named_in(&bytes, &listed)).filter(|(c, still)| **c && !still).count()
}

/// How a line of [`Fixed::left`] ends for a copy the project doesn't use.
pub const UNUSED: &str = ": this project doesn't use it, so it's left alone";

/// What a Fix stopped by the app closing says.
const STOPPED: &str = "the app closed before it was written";

/// Writes `project`'s next fixed project from the bytes of `from` (the project itself, or its own fixed project).
fn fix(
    project: &Path,
    from: &Path,
    relinks: &[Relink],
    libraries: &[PathBuf],
    look_around: bool,
    stop: &AtomicBool,
) -> Result<Fixed, String> {
    let stopped = || stop.load(std::sync::atomic::Ordering::Relaxed);
    let dir = match project.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    // What an earlier Fix of this save left half-written when the app closed under it, under any "(fixed N)" name.
    // Only the whole names Fix gives (rule 28), in any letter case only where the disk ignores it (Windows).
    let names: HashSet<String> = fixed_names(project)
        .filter_map(|f| f.file_name().map(|n| n.to_string_lossy().into_owned()))
        .map(|n| if cfg!(windows) { n.to_lowercase() } else { n })
        .collect();
    crate::save::clear_left_behind_of(
        &dir,
        |target| names.contains(&if cfg!(windows) { target.to_lowercase() } else { target.to_owned() }),
        std::time::SystemTime::now(),
    );
    // One whose original is gone now (a drive unplugged, say) is left alone; the others are still fixed.
    let mut left = Vec::new();
    let relinks: Vec<Relink> = relinks
        .iter()
        .filter(|r| {
            let there = !r.library.is_absolute() || r.library.is_file();
            if !there {
                let shown = r.copy.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                left.push(format!("{shown}: {} isn't there now, so it's left alone", r.library.display()));
            }
            there
        })
        .cloned()
        .collect();
    if relinks.is_empty() {
        return Err(format!("nothing was written: {}", left.join("; ")));
    }
    let relinks = relinks.as_slice();
    let listed = listed(&dir, relinks)?;
    // A copy that's no longer the same as its Library file (edited in Bitwig since) is left alone.
    let same: Vec<bool> = relinks.par_iter().map(|r| !stopped() && same_file_once(&r.copy, &r.library, stop)).collect();
    if stopped() {
        return Err(STOPPED.to_owned());
    }
    let mut keep = Vec::new();
    let mut kept_relinks = Vec::new();
    for ((r, l), same) in relinks.iter().zip(listed).zip(same) {
        if same {
            keep.push(l);
            kept_relinks.push(r.clone());
        } else {
            left.push(format!("{}: it isn't the same as its Library file (any more), so it's left alone", l.shown));
        }
    }
    let (listed, relinks) = (keep, kept_relinks);
    if listed.is_empty() {
        return Err(format!("no copy is the same as its Library file, so nothing was written: {}", left.join("; ")));
    }
    let raw = std::fs::read(from).map_err(|e| format!("Couldn't read {}: {e}", from.display()))?;
    let Relinked { bytes, mut changed, found } = relink_listed(&raw, &dir, &listed, libraries, stop)?;
    if stopped() {
        return Err(STOPPED.to_owned());
    }
    if !changed.contains(&true) {
        left.push("the project uses none of the other copies".to_owned());
        return Err(format!("nothing was written: {}", left.join("; ")));
    }
    // Still named in the fixed project somewhere this doesn't change (a plugin's own settings).
    for (c, still) in named_in(&bytes, &listed).into_iter().enumerate() {
        if still {
            let was = if changed[c] {
                "still names it somewhere that isn't changed"
            } else {
                "names it in a way that isn't changed"
            };
            left.push(format!("{}: the project {was}, so it's kept", listed[c].shown));
            changed[c] = false;
        } else if !changed[c] {
            left.push(format!("{}{UNUSED}", listed[c].shown));
        }
    }
    if !changed.contains(&true) {
        return Err(format!("every copy is still needed, so nothing was written: {}", left.join("; ")));
    }
    // Other Bitwig files in the folder and below it may use the same copies. One folder that can't be listed keeps
    // them all, as a file that can't be read does; the fixed project is still written.
    let others = if look_around { other_bitwig_files(project, &dir) } else { Ok(Vec::new()) };
    let others = others.unwrap_or_else(|why| {
        for (c, l) in listed.iter().enumerate() {
            if changed[c] {
                changed[c] = false;
                left.push(format!("{}: {why}, so it's kept", l.shown));
            }
        }
        Vec::new()
    });
    let used: Vec<(String, Vec<bool>)> = others
        .par_iter()
        .map(|p| {
            let shown = p.strip_prefix(&dir).unwrap_or(p).to_string_lossy().into_owned();
            match std::fs::read(p) {
                // An empty file names nothing (a save that was cut short).
                Ok(raw) if raw.is_empty() => (shown, vec![false; listed.len()]),
                Ok(raw) => (shown, named_in(&raw, &listed)),
                // One that can't be read might use any of them.
                Err(_) => (shown, vec![true; listed.len()]),
            }
        })
        .collect();
    for (c, l) in listed.iter().enumerate() {
        if let Some((other, _)) = used.iter().find(|(_, u)| changed[c] && u[c]) {
            changed[c] = false;
            left.push(format!("{}: {other} in the project's folder may still use it, so it's kept", l.shown));
        }
    }

    // The fixed project must read back cleanly (save_checked_new has made sure it holds these bytes, which are
    // already looked through above).
    let problem = |back: &[u8]| match bitwig::decode(back) {
        Ok(doc) => doc.body_error,
        Err(_) => Some("not a Bitwig project".to_owned()),
    };
    if stopped() {
        return Err(STOPPED.to_owned());
    }
    let mut file = None;
    for name in fixed_names(project) {
        if save_checked_new(&name, &bytes, problem)? {
            file = Some(name);
            break;
        }
    }
    let file = file.ok_or("every \"(fixed …)\" name up to 999 is taken, so nothing was written")?;
    let changed = relinks.iter().zip(&changed).filter(|(_, c)| **c).map(|(r, _)| r.clone()).collect();
    Ok(Fixed { file, changed, left, found })
}

/// Asked again just before a copy goes to the Recycle Bin (Solomon may have saved new versions since the fixed project
/// was written): why `relink.copy` is still needed, in plain words, or None when nothing but `original` names it. Every
/// Bitwig file in the project's folder and below it is looked through (the fixed projects and auto-backups too); one
/// that can't be read, a folder that can't be listed, or a Library file that's gone keeps the copy.
pub fn still_named(original: &Path, relink: &Relink) -> Option<String> {
    still_named_except(original, std::slice::from_ref(relink), &|_| false).into_iter().next().flatten()
}

/// [`still_named`] for each of a project's copies at once, in a folder where some Bitwig files may stop finding them:
/// those `left_out` says (the saves of songs you've fixed and checked, and their auto-backups, as Solomon chose on 17
/// Nov 2026) aren't asked. Every other Bitwig file in the folder and below it still keeps a copy while it names it:
/// another song's save, a fixed project, a template or clip saved there. `original` is left out too. Each file is
/// read once for all the copies (rule 12), so ask just before they go. For each copy, in order: why it stays, or None.
pub fn still_named_except(
    original: &Path,
    relinks: &[Relink],
    left_out: &(dyn Fn(&Path) -> bool + Sync),
) -> Vec<Option<String>> {
    let dir = match original.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let shown = |r: &Relink| r.copy.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let everyone = |why: &str| relinks.iter().map(|r| Some(format!("{} stays: {why}.", shown(r)))).collect();
    // Each copy on its own: one whose original is gone (or that isn't in a copy folder) stays, the others are asked.
    let mut listed: Vec<Listed> = Vec::new();
    let each: Vec<Option<String>> = relinks
        .iter()
        .map(|r| match listed_one(&dir, r) {
            Ok(l) => {
                listed.push(l);
                None
            }
            Err(e) => Some(e),
        })
        .collect();
    let others = match other_bitwig_files(original, &dir) {
        Ok(o) => o,
        Err(e) => return everyone(&e),
    };
    let named: Vec<(String, Vec<bool>)> = others
        .par_iter()
        .filter(|p| !left_out(p))
        .map(|p| {
            let named = match std::fs::read(p) {
                Ok(raw) if raw.is_empty() => vec![false; listed.len()],
                Ok(raw) => named_in(&raw, &listed),
                Err(_) => vec![true; listed.len()],
            };
            (p.strip_prefix(&dir).unwrap_or(p).to_string_lossy().into_owned(), named)
        })
        .collect();
    let mut at = 0;
    relinks
        .iter()
        .zip(&each)
        .map(|(r, l)| {
            if let Some(e) = l {
                return Some(format!("{} stays: {e}.", shown(r)));
            }
            let c = at;
            at += 1;
            let (other, _) = named.iter().find(|(_, n)| n[c])?;
            Some(format!("{other} still uses {}, so it stays.", shown(r)))
        })
        .collect()
}

/// Whether each copy's checked fixed projects use the file the page found it the same as now (the whole-app review
/// of 19 Nov, FS-2): for each (save, fixed project) you checked, a copy the save names must be one whose file a sample
/// file of the fixed project finds it by (its file reference's path, the one Bitwig opens; not a "found before" path
/// or any other text). When the file Fix pointed it at has moved, been renamed or deleted since, and the page now finds
/// the same sound somewhere else, the fixed project doesn't use it, so the copy stays (and says to Fix again). A fixed
/// project that can't be read keeps every copy its save names, and says so. For each copy, in order: why it stays, or
/// None.
pub fn fixed_use_originals(checked: &[(PathBuf, PathBuf)], relinks: &[Relink]) -> Vec<Option<String>> {
    let Some(dir) = checked.first().and_then(|(save, _)| save.parent()) else { return vec![None; relinks.len()] };
    let shown = |r: &Relink| r.copy.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut listed: Vec<Listed> = Vec::new();
    let each: Vec<Option<String>> = relinks
        .iter()
        .map(|r| match listed_one(dir, r) {
            Ok(l) => {
                listed.push(l);
                None
            }
            Err(e) => Some(e),
        })
        .collect();
    let read = |p: &Path| std::fs::read(p).ok().filter(|raw| !raw.is_empty());
    // For each pair: the fixed project's name, which copies its save names, and the paths its sample files find their
    // files by (Err when it can't be read).
    type Looked = (String, Vec<bool>, Result<HashSet<String>, ()>);
    let looked: Vec<Looked> = checked
        .par_iter()
        .map(|(save, fixed)| {
            let named = read(save).map_or_else(|| vec![true; listed.len()], |raw| named_in(&raw, &listed));
            let uses = read(fixed).ok_or(()).and_then(|raw| reference_paths(&raw));
            let name = fixed.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            (name, named, uses)
        })
        .collect();
    let bin = if cfg!(windows) { "Recycle Bin" } else { "Trash" };
    let mut at = 0;
    relinks
        .iter()
        .zip(&each)
        .map(|(r, l)| {
            if let Some(e) = l {
                return Some(format!("{} stays: {e}.", shown(r)));
            }
            let c = at;
            at += 1;
            let wanted = path_key(&listed[c].full);
            looked.iter().filter(|(_, named, _)| named[c]).find_map(|(fixed, _, uses)| match uses {
                Err(()) => Some(format!("{fixed} couldn't be read now, so {} stays.", shown(r))),
                Ok(paths) if !paths.contains(&wanted) => Some(format!(
                    "{fixed} doesn't use {} for {} (the file the page finds it the same as now): it has moved or \
                     changed since Fix, so the copy stays. Send {fixed} to the {bin} and Fix it again.",
                    listed[c].full,
                    shown(r)
                )),
                Ok(_) => None,
            })
        })
        .collect()
}

/// Whether the Bitwig file `save` names any of these copies: true when it can't be read (the safe side).
pub fn names_any(save: &Path, relinks: &[Relink]) -> bool {
    let Some(dir) = save.parent() else { return true };
    let listed: Vec<Listed> = relinks.iter().filter_map(|r| listed_one(dir, r).ok()).collect();
    if listed.is_empty() {
        return false;
    }
    match std::fs::read(save) {
        Ok(raw) if !raw.is_empty() => named_in(&raw, &listed).into_iter().any(|n| n),
        _ => true,
    }
}

/// A path as [`fixed_use_originals`] compares them: `/` between folders, letter case aside.
fn path_key(path: &str) -> String {
    key(&path.replace('\\', "/"))
}

/// The paths a Bitwig project's sample files find their files by: each one's own file reference (0xd3b's 0x3b), not
/// the places it was found before. Err when it can't be read as a Bitwig project.
fn reference_paths(raw: &[u8]) -> Result<HashSet<String>, ()> {
    let doc = bitwig::decode(raw).map_err(|_| ())?;
    Ok((0..doc.objects.len())
        .map(|i| ObjId(i as u32))
        .filter(|&i| doc.obj(i).class == SAMPLE_FILE)
        .filter_map(|f| doc.field_obj(f, F_FILE))
        .filter_map(|r| match doc.obj(r).get(F_PATH) {
            Some(Value::Str(t)) => Some(path_key(t.as_str())),
            _ => None,
        })
        .collect())
}

/// Each Bitwig file [`bitwig_files_now`] found, with its size and when it was last saved.
pub type FilesNow = Vec<(PathBuf, u64, Option<std::time::SystemTime>)>;

/// The Bitwig files [`still_named_except`] would read for `original`, each with its size and when it was last saved:
/// cheap to take again (no file is read), so a caller that keeps that check's answers can tell when they're stale.
pub fn bitwig_files_now(original: &Path) -> Result<FilesNow, String> {
    let dir = match original.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let mut files: FilesNow = other_bitwig_files(original, &dir)?
        .into_iter()
        .map(|p| {
            let m = std::fs::metadata(&p).ok();
            let (len, when) = (m.as_ref().map_or(0, |m| m.len()), m.and_then(|m| m.modified().ok()));
            (p, len, when)
        })
        .collect();
    files.sort();
    Ok(files)
}

/// The other Bitwig files in the project's folder and below it (Bitwig's auto-backups, an earlier fixed project, clips
/// and presets saved there), leaving out the project itself and a Mac's "._" shadow files. A folder that can't be
/// listed is said, since a copy can't be offered for the bin without looking.
fn other_bitwig_files(project: &Path, dir: &Path) -> Result<Vec<PathBuf>, String> {
    let itself = key(&std::path::absolute(project).unwrap_or_else(|_| project.to_path_buf()).to_string_lossy());
    let mut out = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let listing = |e: std::io::Error| format!("Couldn't look through {}: {e}", folder.display());
        for entry in std::fs::read_dir(&folder).map_err(listing)? {
            let entry = entry.map_err(listing)?;
            let path = entry.path();
            let kind = entry.file_type().map_err(listing)?;
            if kind.is_dir() {
                folders.push(path);
                continue;
            }
            // A folder moved elsewhere with a link in its place can hold saves that use the copies: not followed (it
            // could lead back in), so the copies stay.
            if kind.is_symlink() && path.is_dir() {
                return Err(format!("{} is a link to another folder, so it can't be looked through", path.display()));
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let bitwig = path.extension().is_some_and(|x| BITWIG_FILES.iter().any(|b| x.eq_ignore_ascii_case(b)));
            let full = std::path::absolute(&path).unwrap_or_else(|_| path.clone());
            if bitwig && !name.starts_with("._") && key(&full.to_string_lossy()) != itself {
                out.push(path);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PLUGINS#3 of the Dec 2026 review's second look: as the app closes, the other folder's file isn't read to the end
    /// first (it may be long, on a slow drive).
    #[test]
    fn no_file_is_compared_once_the_app_is_closing() {
        let root = std::env::temp_dir().join(format!("mo-relink-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |rel: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"RIFF kick").unwrap();
            path
        };
        let (copy, library) = (write("2025/Song/samples/Kick-2.wav"), write("Pack/Kick.wav"));
        let same = write("2024/Song/samples/Kick-2.wav").to_string_lossy().into_owned();
        let project = root.join("2025/Song");
        let listed = listed(&project, &[Relink { copy, library }]).unwrap();
        let (closing, open) = (AtomicBool::new(true), AtomicBool::new(false));
        // Not known to be the same, so nothing is pointed anywhere; and that isn't remembered as the answer.
        assert_eq!(Copies::new(&project, &listed, &closing).of(&same), None);
        assert_eq!(Copies::new(&project, &listed, &open).of(&same), Some(0));
        let _ = std::fs::remove_dir_all(&root);
    }
}
