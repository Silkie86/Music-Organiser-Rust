//! The kinds of sound the app sorts samples into, and the clues in a sample's folder and file name used as starting
//! labels before the classifier has learned your library. A port of the C# `Sounds/SoundTypes.cs`, rule for rule.

use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};

use crate::{file_name, music, stem};

/// The type of a sound nothing has named yet.
pub const UNKNOWN: &str = "Unknown";

/// (type, pattern over the lower-cased name, prompt for the CLAP model). Order matters: earlier, more specific types win.
const RULES: [(&str, &str, &str); 23] = [
    ("808", r"\b808s?\b|\bsub ?bass|\bsubs?\b", "an 808 sub bass"),
    ("Kick", r"\bkicks?\b|\bkik\b|\bbd\b|bassdrum|bass drum|\bkck", "a kick drum"),
    ("Snare", r"\bsnares?\b|\bsnr\b|\bsd\b|rimshot|\brim\b", "a snare drum"),
    ("Clap", r"\bclaps?\b|\bclp\b|handclap|\bsnap(s)?\b", "a hand clap"),
    ("Closed hat", r"closed ?(hi ?-?)?hats?|\bchh?\b|\bc ?hat\b", "a closed hi-hat"),
    ("Open hat", r"open ?(hi ?-?)?hats?|\bohh?\b|\bo ?hat\b", "an open hi-hat"),
    ("Hi-hat", r"\bhi ?-?hats?\b|\bhats?\b|\bhh\b", "a hi-hat"),
    ("Cymbal", r"\bcymbals?\b|\bcrash(es)?\b|\brides?\b|\bsplash\b|\bchina\b", "a cymbal crash"),
    ("Tom", r"\btoms?\b|\bfloor ?tom", "a tom drum"),
    (
        "Percussion",
        r"\bperc(ussion)?s?\b|\bshakers?\b|\bconga|\bbongo|tambourine|\bcowbell|\bclave|\bwoodblock|\btriangle|\bblock\b",
        "a percussion hit",
    ),
    (
        "Drum loop",
        r"\bdrum ?loops?\b|\bbeats?\b|\bbreaks?\b|\bbreakbeats?\b|\btop ?loops?\b|\bgrooves?\b|\bdrums?\b.*\bloop",
        "a drum loop",
    ),
    (
        "Vocal",
        r"\bvox\b|\bvocals?\b|\bvoice|\bacapella|\bchops?\b|\bphrase|\bspoken|\bchants?\b|\bad ?libs?\b",
        "a vocal",
    ),
    ("Bass", r"\bbass(es|line)?\b|\breese\b", "a bass synth"),
    ("Pad", r"\bpads?\b|\bdrones?\b", "a synth pad"),
    ("Lead", r"\bleads?\b|\bsynth ?lines?\b", "a synth lead"),
    ("Pluck", r"\bplucks?\b|\bpizz", "a pluck"),
    ("Keys", r"\bkeys\b|\bpiano|\brhodes\b|\bepiano|\borgan\b|\bwurli", "piano keys"),
    ("Chord", r"\bchords?\b|\bstabs?\b|\bprogression", "a chord stab"),
    ("Guitar", r"\bguitars?\b|\bgtr\b", "a guitar"),
    ("Strings & brass", r"\bstrings?\b|\bviolin|\bcello|\bbrass\b|\bhorns?\b|\btrumpet|\bsax", "strings or brass"),
    (
        "FX",
        r"\bfx\b|\bsfx\b|\brisers?\b|\bdownlifters?\b|\buplifters?\b|\bsweeps?\b|\bimpacts?\b|\bwhoosh|\btransitions?\b|\bnoise\b|\bzaps?\b|\breverse",
        "a sound effect riser or impact",
    ),
    ("Texture", r"\btextures?\b|\batmos(phere)?s?\b|\bambien(ce|t)\b|\bfoley\b|\bfield ?rec", "an ambient texture"),
    ("Music loop", r"\bloops?\b|\bmelod(y|ies)\b|\bmusic\b|\bmelodic\b", "a melodic music loop"),
];

/// Drum one-shot types, used by the kit builder.
pub const DRUMS: [&str; 9] =
    ["Kick", "Snare", "Clap", "Closed hat", "Open hat", "Hi-hat", "Cymbal", "Tom", "Percussion"];

/// Types whose pitch matters, so key and root note are worth showing.
pub const TONAL: [&str; 11] =
    ["808", "Bass", "Pad", "Lead", "Pluck", "Keys", "Chord", "Guitar", "Strings & brass", "Music loop", "Vocal"];

/// Builds a pattern written in this file. They're all tested, so one that doesn't build can't ship; if one ever did,
/// it would match nothing rather than stop the app.
fn re(pattern: &str, ignore_case: bool) -> Regex {
    RegexBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .build()
        .unwrap_or_else(|_| Regex::new(r"[^\s\S]").unwrap_or_else(|_| unreachable!()))
}

static PATTERNS: LazyLock<Vec<(&'static str, Regex)>> =
    LazyLock::new(|| RULES.iter().map(|(t, p, _)| (*t, re(p, false))).collect());
static CAMEL: LazyLock<Regex> = LazyLock::new(|| re("([a-z])([A-Z])", false));
static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| re(r"[_\-\.\(\)\[\]&+]+", false));
static DIGITS: LazyLock<Regex> = LazyLock::new(|| re(r"([a-z])(\d)", false));
static ONE_SHOT_WORDS: LazyLock<Regex> =
    LazyLock::new(|| re(r"\bone ?shots?\b|\boneshots?\b|\bhits?\b|\bshots?\b", false));
static LOOP_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"\bloops?\b", false));
/// A tempo makes a loop of a sound too, unless its name says one-shot.
static TEMPO_WORDS: LazyLock<Regex> = LazyLock::new(|| re(r"\bbpm\b|\b\d{2,3} ?bpm", false));
static BPM_TAG: LazyLock<Regex> = LazyLock::new(|| re(r"(\d{2,3}(?:\.\d+)?)\s*-?bpm", true));
static BARE_NUMBER: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[_\s-])(\d{2,3})(?:[_\s-]|$)", false));
/// A key in a name: a note, then "maj", "major", "min" or "minor" in any case ("C Minor", "F#MAJ"), or a lone small
/// "m" ("Am"). The C# app only knew the small words, so it read "Pad C Minor" as C major.
static KEY_TAG: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?:^|[_\s\-\(\[])([A-G])([#b♯♭]?)\s?((?i:maj(?:or)?|min(?:or)?)|m)?(?:[_\s\-\)\]]|$)", false)
});
/// What a lone capital letter is when these come straight before it ("Take B", "Part A"): which one, not a key.
static LETTERED: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(?:takes?|part|pt|version|ver|v|side|section|verse|variation|var|pattern|group|bank|set|type|layer|mic)[_\s\-]*$",
        true,
    )
});
/// What it is when these come straight after it: the name of an instrument or a style ("E-Piano", "E Guitar", "G-Funk").
static ELECTRIC: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[_\s\-]*(?:piano|guitar|gtr|bass|drum|kit|perc|organ|violin)", true));
static FUNK: LazyLock<Regex> = LazyLock::new(|| re(r"^[_\s\-]*funk", true));
/// "A Night Pad": the word, not the key ("A_Pad" and "A - Pad" may well be in A).
static ARTICLE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s+[A-Za-z]", false));

/// Every type, in the order they're tried.
pub fn all() -> impl Iterator<Item = &'static str> {
    RULES.iter().map(|(t, _, _)| *t)
}

/// Whether `sound_type` is one of `types`, matched in any case ("kick" is Kick); none picked is any type. What
/// [`crate::Sound::is_of_types`] and the Sounds page's Type filter both test by.
pub fn is_one_of(sound_type: &str, types: &[String]) -> bool {
    types.is_empty() || types.iter().any(|t| t.eq_ignore_ascii_case(sound_type))
}

/// The text the CLAP model is given for a type ("the sound of a kick drum"), or `None` for a type that isn't one.
pub fn prompt(sound_type: &str) -> Option<String> {
    RULES.iter().find(|(t, _, _)| *t == sound_type).map(|(_, _, p)| format!("the sound of {p}"))
}

/// The type a sample's file name or folders name, or `None`. The file name wins, then folders from the innermost out
/// (four at most).
pub fn from_path(path: &str) -> Option<&'static str> {
    let parts: Vec<&str> = path.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    let last = parts.len().checked_sub(1)?;
    let first = parts.len().saturating_sub(5);
    (first..=last).rev().find_map(|i| {
        let part = parts.get(i).copied().unwrap_or("");
        let text = normalise(if i == last { stem(part) } else { part });
        PATTERNS.iter().find(|(_, p)| p.is_match(&text)).map(|(t, _)| *t)
    })
}

/// Every type whose clues `text` has (a track's name: "Kick & CH" is Kick and Closed hat), in the order they're
/// tried; none for a text with no clue in it. Unlike [`from_path`], not just the first.
pub fn all_named(text: &str) -> Vec<&'static str> {
    let text = normalise(text);
    PATTERNS.iter().filter(|(_, p)| p.is_match(&text)).map(|(t, _)| *t).collect()
}

/// `Some(true)` when the path says it's a loop, `Some(false)` when it says one-shot, else `None`. The file's own name is
/// asked first, then its folders from the innermost out, and the first that says one of the two is taken: a name that
/// says both ("Loops & One Shots") says neither. (The C# app looked at the whole path as one, one-shot words first, so
/// every loop of a pack whose folder says both, or "Drum Hits and Loops", was a one-shot: ZH-3, the review of 22 Dec
/// 2026.)
pub fn loop_from_path(path: &str) -> Option<bool> {
    let mut names = path.rsplit(['\\', '/']).filter(|p| !p.is_empty());
    let file = names.next()?;
    std::iter::once(stem(file)).chain(names).find_map(|name| {
        let t = normalise(name);
        match (ONE_SHOT_WORDS.is_match(&t), LOOP_WORD.is_match(&t)) {
            (true, true) => None,
            (true, false) => Some(false),
            (false, true) => Some(true),
            (false, false) => TEMPO_WORDS.is_match(&t).then_some(true),
        }
    })
}

/// Whether a sound listened to before says something else by its name and folders now that they're read better
/// (`READS` 5: [`loop_from_path`] and [`key_from_name`]): what the library has of it is `is_loop`, and its `key`
/// (tonic, minor) when that came from its name. It's then listened to again, once, as its tempo and key need the sound.
/// A file that says itself whether it loops may answer yes for nothing: it only costs listening to it once more.
pub fn says_otherwise(path: &str, is_loop: bool, key: Option<(i32, bool)>) -> bool {
    if key.is_some_and(|key| key_from_name(path) != Some(key)) {
        return true;
    }
    match loop_from_path(path) {
        Some(says) => says != is_loop,
        // It says nothing now, but its path as one did: one-shot, whatever else was in it.
        None => !is_loop && ONE_SHOT_WORDS.is_match(&normalise(path)),
    }
}

/// A tempo written in the file name ("Loop_128bpm", "128 BPM", "_128_"), if any.
pub fn tempo_from_name(path: &str) -> Option<f64> {
    let name = stem(file_name(path));
    // Only the first of each kind counts, as in the C# app.
    if let Some(bpm) = BPM_TAG.captures(name).and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())
        && (50.0..=220.0).contains(&bpm)
    {
        return Some(bpm);
    }
    BARE_NUMBER
        .captures(name)
        .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())
        .filter(|bpm| (70.0..=200.0).contains(bpm))
}

/// A tempo written in the name of one of the two folders a file is in ("VEE2 Loops 128BPM\\Loop 028.wav"), the
/// nearer first, if any.
pub fn tempo_from_folders(path: &str) -> Option<f64> {
    let mut folders = path.rsplit(['\\', '/']).skip(1);
    folders.by_ref().take(2).find_map(|folder| {
        let folder = folder.trim();
        // A folder's name has no extension: a dot in it ("Vol.2") isn't one.
        BPM_TAG
            .captures(folder)
            .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())
            .filter(|bpm| (50.0..=220.0).contains(bpm))
    })
}

/// A key written in the file name ("Am", "F# minor", "_Cmaj_") as (tonic, minor), if any. The surest in the name: one
/// that says major or minor, then one with a sharp or flat, then a lone letter, the first of each. A lone letter that
/// is part of a name ("E-Piano", "G-Funk", "A Night Pad") or says which one ("Take B") is no key. (The C# app took the
/// first letter whatever it was, so "E-Piano Loop 120 Am" was in E major: ZH-4, the review of 22 Dec 2026.)
pub fn key_from_name(path: &str) -> Option<(i32, bool)> {
    let name = stem(file_name(path));
    let mut best: Option<(u8, String)> = None;
    let mut at = 0;
    while let Some(c) = KEY_TAG.captures_at(name, at) {
        let Some(letter) = c.get(1) else { break };
        let part = |i| c.get(i).map_or("", |m| m.as_str());
        // What ends one may start the next ("E Am"), so it's looked at again.
        let end = [2, 3].into_iter().filter_map(|i| c.get(i)).map(|m| m.end()).fold(letter.end(), usize::max);
        at = end;
        let sure = match (part(2), part(3)) {
            (_, mode) if !mode.is_empty() => 2,
            (sharp, _) if !sharp.is_empty() => 1,
            _ if is_no_key(letter.as_str(), &name[..letter.start()], &name[letter.end()..]) => continue,
            _ => 0,
        };
        if best.as_ref().is_none_or(|(was, _)| sure > *was) {
            best = Some((sure, format!("{}{} {}", part(1), part(2), part(3))));
        }
    }
    music::parse_key(&best?.1)
}

/// Whether a lone capital letter in a name, with what comes `before` and `after` it, is something else than a key.
fn is_no_key(letter: &str, before: &str, after: &str) -> bool {
    LETTERED.is_match(before)
        || (letter == "A" && before.is_empty() && ARTICLE.is_match(after))
        || (letter == "E" && ELECTRIC.is_match(after))
        || (letter == "G" && FUNK.is_match(after))
}

/// Small letters with separators turned into spaces, and camelCase and letters-then-digits split, so "KickHard_01"
/// reads "kick hard 01".
fn normalise(s: &str) -> String {
    let s = CAMEL.replace_all(s, "$1 $2");
    let s = mo_formats::case::to_lower(&s);
    let s = SEPARATORS.replace_all(&s, " ");
    DIGITS.replace_all(&s, "$1 $2").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_type_a_text_names() {
        assert_eq!(all_named("Kick & CH"), ["Kick", "Closed hat"]);
        assert_eq!(all_named("OHH"), ["Open hat"]);
        assert_eq!(all_named("HiHats"), ["Hi-hat"]);
        assert_eq!(all_named("BD_02"), ["Kick"]);
        assert!(all_named("Audio 3").is_empty());
    }

    #[test]
    fn every_pattern_builds() {
        for (t, p, _) in RULES {
            assert!(Regex::new(p).is_ok(), "{t}");
        }
        assert_eq!(all().count(), 23);
    }

    #[test]
    fn types_from_names_and_folders() {
        assert_eq!(from_path(r"D:\Samples\Pack\KickHard_01.wav"), Some("Kick"));
        assert_eq!(from_path(r"D:\Samples\Pack\808s\Boom.wav"), Some("808"));
        // The file name wins over the folder.
        assert_eq!(from_path(r"D:\Samples\Kicks\snare_2.wav"), Some("Snare"));
        assert_eq!(from_path("D:/Samples/Open Hats/oh 1.wav"), Some("Open hat"));
        assert_eq!(from_path(r"D:\Samples\Pack\ClosedHat.wav"), Some("Closed hat"));
        assert_eq!(from_path(r"D:\Samples\Pack\Thing.wav"), None);
        // Only four folders up count.
        assert_eq!(from_path(r"D:\Pads\a\b\c\d\Thing.wav"), None);
        assert_eq!(from_path(r"D:\a\Pads\b\c\d\Thing.wav"), Some("Pad"));
        assert_eq!(from_path(""), None);
        // "bd" is a kick once the digits are split off.
        assert_eq!(from_path(r"D:\x\BD01.wav"), Some("Kick"));
    }

    #[test]
    fn loops_tempos_and_keys() {
        assert_eq!(loop_from_path(r"D:\Loops\Kick One Shot.wav"), Some(false));
        assert_eq!(loop_from_path(r"D:\Stuff\Groove_128bpm.wav"), Some(true));
        assert_eq!(loop_from_path(r"D:\Stuff\Thing.wav"), None);
        // The nearest name that says one of the two, and one that says both says nothing (ZH-3).
        assert_eq!(loop_from_path(r"D:\Loops & One Shots\Drum Loop 128bpm.wav"), Some(true));
        assert_eq!(loop_from_path(r"D:\Drum Hits and Loops\Loops\Break 140bpm.wav"), Some(true));
        assert_eq!(loop_from_path(r"D:\Drum Hits and Loops\One Shots\Kick 01.wav"), Some(false));
        assert_eq!(loop_from_path(r"D:\Loops\Big Hits & Loops\Kick 01.wav"), Some(true));
        assert_eq!(loop_from_path(r"D:\Loops & One Shots\Kick 01.wav"), None);
        // A tempo beside "one shot" doesn't make a loop of it; on its own it does.
        assert_eq!(loop_from_path(r"D:\Loops\Stab One Shot 128bpm.wav"), Some(false));
        assert_eq!(loop_from_path(r"D:\One Shots\Synth 128 BPM.wav"), Some(true));
        // What the library has of a sound that its path says otherwise of now: listened to again.
        let (pack, kick) = (r"D:\Loops & One Shots\Drum Loop 128bpm.wav", r"D:\Loops & One Shots\Kick 01.wav");
        assert!(says_otherwise(pack, false, None) && says_otherwise(kick, false, None));
        assert!(!says_otherwise(pack, true, None) && !says_otherwise(kick, true, None));
        assert!(
            !says_otherwise(r"D:\Kicks\Kick 01.wav", false, None) && !says_otherwise(r"D:\Pads\Pad.wav", true, None)
        );
        assert!(says_otherwise(r"D:\x\E-Piano Loop 120 Am.wav", true, Some((4, false))));
        assert!(!says_otherwise(r"D:\x\E-Piano Loop 120 Am.wav", true, Some((9, true))));
        assert!(says_otherwise(r"D:\x\Vocal Take B.wav", false, Some((11, false))));

        assert_eq!(tempo_from_name(r"D:\x\Loop_128bpm.wav"), Some(128.0));
        assert_eq!(tempo_from_name(r"D:\x\Loop 92.5 BPM.wav"), Some(92.5));
        assert_eq!(tempo_from_name(r"D:\x\Drums_140_Am.wav"), Some(140.0));
        assert_eq!(tempo_from_name(r"D:\x\Drums_40.wav"), None);
        assert_eq!(tempo_from_name(r"D:\x\Drums_300bpm.wav"), None);

        assert_eq!(key_from_name(r"D:\x\Drums_140_Am.wav"), Some((9, true)));
        assert_eq!(key_from_name(r"D:\x\Pad F# minor.wav"), Some((6, true)));
        assert_eq!(key_from_name(r"D:\x\Stab_Cmaj_.wav"), Some((0, false)));
        assert_eq!(key_from_name(r"D:\x\Stab (Eb).wav"), Some((3, false)));
        assert_eq!(key_from_name(r"D:\x\Bass.wav"), None);
        // Capital words too (the C# app read these as major); a lone capital M isn't minor.
        assert_eq!(key_from_name(r"D:\x\Pad C Minor.wav"), Some((0, true)));
        assert_eq!(key_from_name(r"D:\x\Keys Bb MIN.wav"), Some((10, true)));
        assert_eq!(key_from_name(r"D:\x\Lead F#Major.wav"), Some((6, false)));
        assert_eq!(key_from_name(r"D:\x\Pad G Maj.wav"), Some((7, false)));
        // The surest in the name, not the first letter (ZH-4).
        assert_eq!(key_from_name(r"D:\x\E-Piano Loop 120 Am.wav"), Some((9, true)));
        assert_eq!(key_from_name(r"D:\x\E Guitar Riff Fm.wav"), Some((5, true)));
        assert_eq!(key_from_name(r"D:\x\A Night Pad C minor.wav"), Some((0, true)));
        assert_eq!(key_from_name(r"D:\x\Bb Horns D min.wav"), Some((2, true)));
        assert_eq!(key_from_name(r"D:\x\Take C Eb.wav"), Some((3, false)));
        assert_eq!(key_from_name(r"D:\x\C Am.wav"), Some((9, true)));
        // A letter that's no key at all.
        for name in ["G-Funk Bass 95", "Vocal Take B", "E-Piano 01", "Part_A", "A Night Pad", "Verse A 120"] {
            assert_eq!(key_from_name(&format!(r"D:\x\{name}.wav")), None, "{name}");
        }
        // A lone one that may well be.
        assert_eq!(key_from_name(r"D:\x\Reese C Bass.wav"), Some((0, false)));
        assert_eq!(key_from_name(r"D:\x\A_Pad_01.wav"), Some((9, false)));
        assert_eq!(key_from_name(r"D:\x\Loop 120 E.wav"), Some((4, false)));
        assert_eq!(key_from_name(r"D:\x\G.wav"), Some((7, false)));
    }

    #[test]
    fn prompts() {
        assert_eq!(prompt("Kick").as_deref(), Some("the sound of a kick drum"));
        assert_eq!(prompt("Nope"), None);
    }
}
