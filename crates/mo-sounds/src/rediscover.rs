//! "Sounds you haven't used much": learns your taste from the sounds your songs use (plus favourites, ratings and
//! what you play), then digs out unused sounds close to that taste, kept varied so the list isn't ten copies of one
//! kick. A port of the C# app's `Rediscover`, checked by the sounds twin test.
//!
//! Scoring every unused sound is the long part on a big library (spread over rayon's threads): call it on the app's
//! low-priority pool (`mo_app::background::on_pool`), never the window's thread.

use std::borrow::Cow;
use std::collections::HashMap;

use chrono::Datelike;
use mo_formats::case;
use mo_formats::dates::RealDates;
use rayon::prelude::*;

use crate::dotnet_random::DotnetRandom;
use crate::index::{SoundIndex, VectorIndex, dot, unit};
use crate::usage::Usage;
use crate::{Sound, analyse::round_to, directory};

/// What to dig out.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// Only sounds of these types, in any case as the Type filter matches them (any of them: one or many may be
    /// picked, as on the filter); none for any type.
    pub sound_types: Vec<String>,
    /// How many to suggest.
    pub count: usize,
    /// 0 to 1: how much chance counts against fitting your taste.
    pub adventure: f64,
    /// The same seed gives the same list; 0 gives a new list each time (Shuffle).
    pub seed: i32,
    /// Sounds used in up to this many songs count as unused (0, or 1 for "Sounds used once too").
    pub max_uses: u32,
    /// Only sounds whose file is dated in these years, first to last (when the pack was made, or when you got it):
    /// the span picked on the year strip.
    pub years: Option<(i32, i32)>,
}

impl Default for Options {
    fn default() -> Self {
        Options { sound_types: Vec::new(), count: 30, adventure: 0.3, seed: 0, max_uses: 0, years: None }
    }
}

/// One sound suggested, with why in words and its score (to 3 places).
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub id: i64,
    pub reason: String,
    /// The sound the reason says it sounds like, by id, when it names one.
    pub like: Option<i64>,
    pub score: f64,
}

/// A sample folder and how much of it your songs use.
#[derive(Clone, Debug, PartialEq)]
pub struct FolderUse {
    pub folder: String,
    pub sounds: usize,
    pub used: usize,
    /// `used / sounds`, to 3 places.
    pub share: f64,
}

/// How many songs use a sound (a song's saves count once, as the page counts them: [`Usage::songs`]).
pub(crate) fn used_in(usage: &HashMap<i64, Usage>, id: i64) -> u32 {
    usage.get(&id).map_or(0, |u| u.songs)
}

/// The years the sounds' files are dated, newest first, each with how many sounds, for the page's year strip (which
/// leaves out the years no one picks: `mo_app::year_strip::strip`). Hidden copies, silent sounds and those `left_out`
/// (by their place in `sounds`: the folders you hid on the folder tree) are left out, as they're never suggested, and
/// so is a date that isn't real (still to come, or before 1981), which is in no year.
pub fn years(sounds: &[Sound], left_out: impl Fn(usize) -> bool) -> Vec<(i32, usize)> {
    let mut counts: std::collections::BTreeMap<i32, usize> = std::collections::BTreeMap::new();
    let dates = RealDates::now();
    let shown = sounds.iter().enumerate().filter(|&(i, s)| !left_out(i) && !s.hidden && !s.is_silent());
    for (_, s) in shown.filter(|(_, s)| dates.local(s.added)) {
        *counts.entry(s.added.year()).or_default() += 1;
    }
    counts.into_iter().rev().collect()
}

/// `types` in words for the page: "Kick", "Kick or Snare", "Kick, Snare or Hat".
fn types_in_words(types: &[String]) -> String {
    match types {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// Whether a sound's file is dated in `years` (first to last; `None` is any year): a date that isn't real by `dates`
/// is in none.
fn dated_in(s: &Sound, years: Option<(i32, i32)>, dates: &RealDates) -> bool {
    years.is_none_or(|(first, last)| dates.local(s.added) && (first..=last).contains(&s.added.year()))
}

/// Whether a sound can be suggested, or teach your taste, whatever its use and year: not a hidden copy, listened
/// to, not silent, of the types asked for and in the index.
fn may_suggest(s: &Sound, index: &VectorIndex, o: &Options) -> bool {
    !s.hidden && s.analysis.is_some() && !s.is_silent() && s.is_of_types(&o.sound_types) && index.contains(s.id)
}

/// Suggests unused sounds you might like, best first. `sounds` is the whole library (hidden copies and silent sounds
/// are left out here, and so are those `left_out`, by their place in `sounds`: the folders you hid on the folder
/// tree, whose sounds never show), `usage` comes from [`crate::usage::usage`], `index` from [`SoundIndex::build`].
/// The sounds left out don't teach your taste either, and the count is made up from the others (the whole-app review
/// of 26 Nov, ST-1: they were dropped after the pick, so fewer came than asked for).
pub fn suggest(
    sounds: &[Sound],
    usage: &HashMap<i64, Usage>,
    index: &SoundIndex,
    o: &Options,
    left_out: impl Fn(usize) -> bool,
) -> Vec<Suggestion> {
    let mut rng = DotnetRandom::new(if o.seed == 0 { fresh_seed() } else { o.seed });
    let index = index.active();
    let sounds: Vec<&Sound> =
        sounds.iter().enumerate().filter(|&(i, s)| !left_out(i) && may_suggest(s, index, o)).map(|(_, s)| s).collect();

    // Your taste: what you've used, starred, rated or keep playing.
    let taste: Vec<(&Sound, f64)> = sounds
        .iter()
        .filter(|s| used_in(usage, s.id) > 0 || s.favourite || s.rating >= 4 || s.plays >= 3)
        .map(|s| {
            let whole = i64::from(used_in(usage, s.id))
                + if s.favourite { 3 } else { 0 }
                + i64::from(s.rating.saturating_sub(3).max(0)) * 2;
            (*s, whole as f64 + f64::from(s.plays.min(10)) * 0.2)
        })
        .collect();
    // The year narrows what's suggested, not what your taste is learned from.
    let dates = RealDates::now();
    let candidates: Vec<&Sound> =
        sounds.iter().filter(|s| used_in(usage, s.id) <= o.max_uses && dated_in(s, o.years, &dates)).copied().collect();
    if candidates.is_empty() {
        return Vec::new();
    }

    // Each type's taste on its own, so a hat is compared with hats you like: a type in any case, as the sounds were
    // picked ("kick" is Kick). A library has a few dozen types at most, so a list is quicker than lowering each name.
    let mut by_type: Vec<(&str, Vec<(&Sound, f64)>)> = Vec::new();
    for t in &taste {
        match by_type.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(&t.0.sound_type)) {
            Some((_, group)) => group.push(*t),
            None => by_type.push((t.0.sound_type.as_str(), vec![*t])),
        }
    }
    let (centroids, overall) = centroids(index, &taste, &by_type);

    let noise: Vec<f64> = candidates.iter().map(|_| rng.next_double()).collect();
    let ids: Vec<i64> = candidates.iter().map(|c| c.id).collect();
    // How like its type's taste (else everyone's) each is, where there's a taste to compare with.
    // With no taste at all there's nothing to compare any of them with, and nothing to read.
    let likes = if overall.is_none() {
        vec![None; ids.len()]
    } else {
        index.each(&ids, |k, row| {
            let c = candidates[k];
            let centroid = centroids
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&c.sound_type))
                .map(|(_, m)| m)
                .or(overall.as_ref());
            centroid.map(|m| row.dot(m))
        })
    };
    let scored: Vec<(&Sound, f64)> = candidates
        .par_iter()
        .zip(&noise)
        .zip(likes)
        .map(|((c, noise), like)| {
            // A sound the index doesn't have counts as all noughts, as before; so does one with no taste to compare
            // with (each makes a fit of a half).
            let fit = (like.flatten().unwrap_or(0.0) + 1.0) / 2.0;
            let fresh = if c.plays == 0 { 1.0 } else { 1.0 / f64::from(c.plays.saturating_add(1)) };
            (*c, (1.0 - o.adventure) * fit + 0.15 * fresh + o.adventure * noise)
        })
        .collect();

    // Pick for variety (maximal marginal relevance). Each sound's likeness to its closest pick so far is kept up to
    // date as picks are made, rather than compared with every pick each round.
    // The best max(count × 20, 200), best first; equal scores keep the library's order, as C#'s stable sort does.
    // Only the kept ones are sorted: a big library has hundreds of thousands of scores.
    let mut pool: Vec<(usize, &Sound, f64)> = scored.into_iter().enumerate().map(|(i, (s, x))| (i, s, x)).collect();
    let order = |a: &(usize, &Sound, f64), b: &(usize, &Sound, f64)| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0));
    let keep = o.count.saturating_mul(20).max(200);
    if pool.len() > keep {
        pool.select_nth_unstable_by(keep - 1, order);
        pool.truncate(keep);
    }
    pool.sort_unstable_by(order);
    let pool: Vec<(&Sound, f64, Cow<'_, [f32]>)> =
        pool.into_iter().map(|(_, s, score)| (s, score, index.get(s.id).unwrap_or_default())).collect();
    let mut redundancy = vec![0f64; pool.len()];
    let mut taken = vec![false; pool.len()];
    let mut picked: Vec<usize> = Vec::new();
    while picked.len() < o.count && picked.len() < pool.len() {
        let mut best = usize::MAX;
        let mut best_val = f64::MIN;
        for (i, p) in pool.iter().enumerate() {
            if taken[i] {
                continue;
            }
            let val = 0.75 * p.1 - 0.25 * if picked.is_empty() { 0.0 } else { redundancy[i] };
            if val > best_val {
                best_val = val;
                best = i;
            }
        }
        if best == usize::MAX {
            break;
        }
        taken[best] = true;
        picked.push(best);
        let v = &pool[best].2;
        for (i, p) in pool.iter().enumerate() {
            if !taken[i] {
                let d = dot(v, &p.2);
                redundancy[i] = if picked.len() == 1 { d } else { redundancy[i].max(d) };
            }
        }
    }

    let picks: Vec<(&Sound, &[f32])> = picked.iter().map(|&i| (pool[i].0, &*pool[i].2)).collect();
    let liked = most_like(index, &picks, &taste);
    picked
        .into_iter()
        .zip(liked)
        .map(|(i, liked)| {
            let (s, score, _) = &pool[i];
            let (reason, like) = reason(usage, s, liked);
            Suggestion { id: s.id, reason, like, score: round_to(*score, 3) }
        })
        .collect()
}

/// A seed for a new list each time.
pub(crate) fn fresh_seed() -> i32 {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.subsec_nanos());
    (nanos % i32::MAX as u32) as i32 | 1
}

/// The weighted middle of each type's taste, made unit length (in `by_type`'s order, with the type's name), and of
/// everyone's (none without any taste). The taste's fingerprints are asked of the index once, in the taste's order,
/// and each is added to its type's sum and to everyone's as it comes: the same sums, in the same order, as adding up
/// each type's and then everyone's.
#[allow(clippy::type_complexity)]
fn centroids<'a>(
    index: &VectorIndex,
    taste: &[(&Sound, f64)],
    by_type: &[(&'a str, Vec<(&Sound, f64)>)],
) -> (Vec<(&'a str, Vec<f32>)>, Option<Vec<f32>>) {
    let mut sums: Vec<Option<Vec<f32>>> = vec![None; by_type.len()];
    let mut everyone: Option<Vec<f32>> = None;
    let add = |sum: &mut Option<Vec<f32>>, v: &[f32], w: f64| {
        let sum = sum.get_or_insert_with(|| vec![0f32; v.len()]);
        for (x, y) in sum.iter_mut().zip(v) {
            *x += (f64::from(*y) * w) as f32;
        }
    };
    let ids: Vec<i64> = taste.iter().map(|(s, _)| s.id).collect();
    index.in_order(&ids, |k, v| {
        let (s, w) = taste[k];
        add(&mut everyone, v, w);
        if let Some(t) = by_type.iter().position(|(name, _)| name.eq_ignore_ascii_case(&s.sound_type)) {
            add(&mut sums[t], v, w);
        }
    });
    let finish = |sum: Option<Vec<f32>>| {
        let mut c = sum.unwrap_or_default();
        unit(&mut c);
        c
    };
    let each = by_type.iter().zip(sums).map(|((name, _), sum)| (*name, finish(sum))).collect();
    (each, (!taste.is_empty()).then(|| finish(everyone)))
}

/// For each of `picks` (a sound and its fingerprint): the liked sound of its type it's most like, and how like; none
/// when the index has none of them. Not itself: a starred sound you haven't used yet would be "like" itself (C#
/// names it). Every liked sound's fingerprint is asked of the index once, for all the picks together.
fn most_like<'a>(
    index: &VectorIndex,
    picks: &[(&Sound, &[f32])],
    taste: &[(&'a Sound, f64)],
) -> Vec<Option<(&'a Sound, f64)>> {
    let ids: Vec<i64> = taste.iter().map(|(t, _)| t.id).collect();
    // For each liked sound, how like it each pick of its type is.
    let likes = index.each(&ids, |k, row| {
        let t = taste[k].0;
        picks
            .iter()
            .enumerate()
            .filter(|(_, (s, _))| t.sound_type.eq_ignore_ascii_case(&s.sound_type) && t.id != s.id)
            .map(|(p, (_, v))| (p, row.dot(v)))
            .collect::<Vec<(usize, f64)>>()
    });
    let mut nearest: Vec<Option<(&Sound, f64)>> = vec![None; picks.len()];
    for ((t, _), likes) in taste.iter().zip(likes) {
        for (p, sim) in likes.into_iter().flatten() {
            // The first of the closest, as C#'s stable sort keeps it.
            if nearest[p].is_none_or(|(_, best)| sim > best) {
                nearest[p] = Some((t, sim));
            }
        }
    }
    nearest
}

/// Why a sound was suggested: its own use first, then the liked sound it's most like (`nearest`, from [`most_like`],
/// when it's like one), with that sound's id.
fn reason(usage: &HashMap<i64, Usage>, s: &Sound, nearest: Option<(&Sound, f64)>) -> (String, Option<i64>) {
    let used = used_in(usage, s.id);
    let own = if used == 0 {
        "Never used".to_owned()
    } else {
        format!("Used in {used} song{}", if used == 1 { "" } else { "s" })
    };
    if let Some((n, sim)) = nearest
        && sim > 0.5
    {
        let n_used = used_in(usage, n.id);
        let why = if n_used > 0 {
            format!("which is in {n_used} of your songs")
        } else if n.favourite {
            "a favourite".to_owned()
        } else {
            "one you like".to_owned()
        };
        return (format!("{own}. Sounds like {}, {why}", n.name()), Some(n.id));
    }
    (format!("{own}, from {}", s.folder()), None)
}

/// Why [`suggest`] found nothing, in words for the page. Each step says why when no sound gets past it; when only
/// sounds `left_out` (by their place in `sounds`: in folders you hid on the folder tree) would have, that's the reason
/// given instead, as showing their folder again would find them.
pub fn why_nothing(
    sounds: &[Sound],
    usage: &HashMap<i64, Usage>,
    index: &SoundIndex,
    o: &Options,
    left_out: impl Fn(usize) -> bool,
) -> String {
    // Each sound with whether it's in a hidden folder: a step that only those get past says so.
    let visible: Vec<(&Sound, bool)> =
        sounds.iter().enumerate().filter(|(_, s)| !s.hidden).map(|(i, s)| (s, left_out(i))).collect();
    let types = types_in_words(&o.sound_types);
    let kind = if types.is_empty() { String::new() } else { format!("{types} ") };
    let hidden_folders = || {
        format!(
            "The {kind}sounds that would fit are in folders you hid on the folder tree. Show one again from its \
             crossed-out chip under Tiles or List."
        )
    };
    let only_hidden = |left: &[(&Sound, bool)]| !left.is_empty() && left.iter().all(|&(_, out)| out);
    if visible.is_empty() {
        // The Sounds page scans the sample folders at each start.
        return "No sounds yet. Add your sample folders in Settings \u{203a} Folders and let the scan finish."
            .to_owned();
    }
    if only_hidden(&visible) {
        return hidden_folders();
    }
    let analysed: Vec<(&Sound, bool)> = visible.into_iter().filter(|(s, _)| s.analysis.is_some()).collect();
    if analysed.is_empty() || index.active().is_empty() {
        return "None of your sounds have been listened to yet. Let the scan of your sample folders finish, then \
                shuffle again."
            .to_owned();
    }
    if only_hidden(&analysed) {
        return hidden_folders();
    }
    let of_type: Vec<(&Sound, bool)> = analysed.into_iter().filter(|(s, _)| s.is_of_types(&o.sound_types)).collect();
    if of_type.is_empty() {
        return format!("No sounds are sorted as {types} yet. Pick another type, or Any type.");
    }
    if only_hidden(&of_type) {
        return hidden_folders();
    }
    // Silent sounds are never suggested.
    let of_type: Vec<(&Sound, bool)> = of_type.into_iter().filter(|(s, _)| !s.is_silent()).collect();
    if of_type.is_empty() {
        return format!("Every {kind}sound is silent all through: there's none to suggest.");
    }
    if only_hidden(&of_type) {
        return hidden_folders();
    }
    // Only sounds the index has can be suggested (deep listening may not have heard these yet).
    let mut of_type: Vec<(&Sound, bool)> = of_type.into_iter().filter(|(s, _)| index.active().contains(s.id)).collect();
    if of_type.is_empty() {
        // With no type picked there's no other to pick: what's true for now instead. Closely is deep listening
        // (CLAP), which this version doesn't run: the scan's new sounds are measured, but CLAP never hears them.
        let next = if kind.is_empty() {
            "The old app did that as it added them, and this version can't yet."
        } else {
            "Pick another type, or Any type."
        };
        return format!("None of your {kind}sounds have been listened to closely enough to suggest. {next}");
    }
    if only_hidden(&of_type) {
        return hidden_folders();
    }
    if let Some((first, last)) = o.years {
        let dates = RealDates::now();
        of_type.retain(|(s, _)| dated_in(s, o.years, &dates));
        if of_type.is_empty() {
            let when = if first == last { first.to_string() } else { format!("{first} to {last}") };
            return format!("No {kind}sounds are dated {when}. Pick other years on the strip, or clear it.");
        }
        if only_hidden(&of_type) {
            return hidden_folders();
        }
    }
    // The sounds used few enough times to suggest: only ones in hidden folders, or none.
    let unused: Vec<(&Sound, bool)> = of_type.into_iter().filter(|(s, _)| used_in(usage, s.id) <= o.max_uses).collect();
    if only_hidden(&unused) {
        return hidden_folders();
    }
    if o.max_uses == 0 {
        format!(
            "Every {kind}sound is used in a song already. Tick \"Sounds used once too\" to see ones used in one song."
        )
    } else {
        format!("Every {kind}sound is used in more than one song already.")
    }
}

/// Your sample folders by how little of them your songs use, then the biggest first: find forgotten packs.
/// Hidden copies, silent sounds and those `left_out` (by their place in `sounds`: the folders you hid on the folder
/// tree) are left out. A folder spelt two ways (by case) counts once, under the first spelling met.
/// As in C#, a project's use of a hidden copy isn't credited to the copy that's shown.
pub fn folders(sounds: &[Sound], usage: &HashMap<i64, Usage>, left_out: impl Fn(usize) -> bool) -> Vec<FolderUse> {
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<FolderUse> = Vec::new();
    let shown = sounds.iter().enumerate().filter(|&(i, s)| !left_out(i) && !s.hidden && !s.is_silent());
    for (_, s) in shown {
        let dir = directory(&s.path);
        let i = *at.entry(folder_letters(dir).collect()).or_insert_with(|| {
            let dir = if cfg!(windows) { dir.replace('/', "\\") } else { dir.to_owned() };
            out.push(FolderUse { folder: dir, sounds: 0, used: 0, share: 0.0 });
            out.len() - 1
        });
        out[i].sounds += 1;
        if used_in(usage, s.id) > 0 {
            out[i].used += 1;
        }
    }
    for f in &mut out {
        f.share = round_to(f.used as f64 / f.sounds as f64, 3);
    }
    // Stable: equal folders keep the order they were met in, as C#.
    out.sort_by(|a, b| a.share.total_cmp(&b.share).then(b.sounds.cmp(&a.sounds)));
    out
}

/// Whether the file at `path` is right in `folder` (not in a folder inside it), as [`folders`] counts a folder's
/// sounds: the Sounds page lists a forgotten folder clicked on by this.
pub fn in_folder(path: &str, folder: &str) -> bool {
    folder_letters(directory(path)).eq(folder_letters(folder))
}

/// A folder's path letter by letter, as [`folders`] tells folders apart: capitals aside, and on Windows with `/` taken
/// for `\\` (a library can hold paths written either way).
fn folder_letters(dir: &str) -> impl Iterator<Item = char> + '_ {
    dir.chars().map(|c| if cfg!(windows) && c == '/' { '\\' } else { c }).map(case::upper)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SoundAnalysis;
    use crate::learn::Vectors;
    use crate::test_support::sound;

    fn analysed(id: i64, path: &str, kind: &str) -> Sound {
        let mut s = sound(id, path);
        s.analysis = Some(SoundAnalysis::default());
        s.sound_type = kind.into();
        s
    }

    /// Kicks near (1, 0), hats near (0, 1); sound 1 (a kick) is used in 5 songs.
    fn library() -> (Vec<Sound>, HashMap<i64, Usage>, SoundIndex) {
        let mut sounds = Vec::new();
        let mut v = Vectors::new();
        for id in 1..=20 {
            let kick = id <= 10;
            sounds.push(analysed(
                id,
                &format!(r"D:\Packs\{}\{id}.wav", if kick { "Kicks" } else { "Hats" }),
                if kick { "Kick" } else { "Hat" },
            ));
            let a = id as f32 * 0.01;
            v.insert(id, if kick { vec![1.0, a] } else { vec![a, 1.0] });
        }
        let usage = HashMap::from([(1, Usage { projects: 7, songs: 5, ..Usage::default() })]);
        let index = SoundIndex { features: VectorIndex::clap(&v), clap: None, deep: false };
        (sounds, usage, index)
    }

    #[test]
    fn suggests_unused_sounds_like_the_ones_you_use() {
        let (sounds, usage, index) = library();
        let o = Options { sound_types: vec!["Kick".into()], count: 3, seed: 5, ..Options::default() };
        let s = suggest(&sounds, &usage, &index, &o, |_| false);
        assert_eq!(s.len(), 3);
        assert!(s.iter().all(|x| x.id != 1 && x.id <= 10), "{s:?}");
        assert!(s[0].reason.starts_with("Never used. Sounds like 1, which is in 5 of your songs"), "{}", s[0].reason);
        // The one it names, for the card to list its projects.
        assert_eq!(s[0].like, Some(1));
        // The same seed gives the same list.
        assert_eq!(s, suggest(&sounds, &usage, &index, &o, |_| false));
    }

    #[test]
    fn a_silent_sound_is_never_suggested() {
        // Every kick but 1 (the one you use) silent all through: none is left to suggest.
        let (mut sounds, usage, index) = library();
        for s in sounds.iter_mut().filter(|s| s.id > 1 && s.id <= 10) {
            s.analysis = Some(SoundAnalysis { peak_db: -120.0, ..SoundAnalysis::default() });
        }
        let o = Options { sound_types: vec!["Kick".into()], count: 3, seed: 5, ..Options::default() };
        assert_eq!(suggest(&sounds, &usage, &index, &o, |_| false), Vec::new());
        // Nor are they counted in their folder, nor in why there's none: the kick that isn't silent is used.
        let kicks = folders(&sounds, &usage, |_| false).into_iter().find(|f| f.folder.ends_with("Kicks")).unwrap();
        assert_eq!((kicks.sounds, kicks.used), (1, 1));
        assert!(
            why_nothing(&sounds, &usage, &index, &o, |_| false)
                .starts_with("Every Kick sound is used in a song already")
        );
        let mut all_silent = sounds.clone();
        all_silent[0].analysis = Some(SoundAnalysis { peak_db: -120.0, ..SoundAnalysis::default() });
        assert_eq!(
            why_nothing(&all_silent, &usage, &index, &o, |_| false),
            "Every Kick sound is silent all through: there's none to suggest."
        );
        // A sound that only whispers is no silent one.
        sounds[4].analysis = Some(SoundAnalysis { peak_db: -70.0, ..SoundAnalysis::default() });
        let found = suggest(&sounds, &usage, &index, &o, |_| false);
        assert_eq!(found.iter().map(|s| s.id).collect::<Vec<_>>(), [5]);
    }

    #[test]
    fn with_no_taste_the_reason_names_the_folder() {
        let (sounds, _, index) = library();
        let o = Options { sound_types: vec!["Hat".into()], count: 2, seed: 9, ..Options::default() };
        let s = suggest(&sounds, &HashMap::new(), &index, &o, |_| false);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].reason, "Never used, from Hats");
    }

    #[test]
    fn a_starred_unused_sound_is_not_like_itself() {
        let (mut sounds, _, index) = library();
        // Sound 12, a hat, starred but never used: the only hat you like.
        sounds[11].favourite = true;
        let o = Options { sound_types: vec!["Hat".into()], count: 10, seed: 4, ..Options::default() };
        let s = suggest(&sounds, &HashMap::new(), &index, &o, |_| false);
        let twelve = s.iter().find(|x| x.id == 12).unwrap();
        assert_eq!(twelve.reason, "Never used, from Hats");
        assert!(s.iter().any(|x| x.reason == "Never used. Sounds like 12, a favourite"), "{s:?}");
    }

    #[test]
    fn several_types_suggest_sounds_of_each_and_a_type_matches_in_any_case() {
        let (sounds, usage, index) = library();
        // As on the Type filter: Kick and Hat picked is a kick or a hat (the whole-app review of 6 Nov, X3-23).
        let o = Options { sound_types: vec!["Kick".into(), "Hat".into()], count: 19, seed: 3, ..Options::default() };
        let s = suggest(&sounds, &usage, &index, &o, |_| false);
        assert_eq!(s.len(), 19, "every unused kick and hat: {s:?}");
        assert!(s.iter().any(|x| x.id <= 10) && s.iter().any(|x| x.id > 10), "{s:?}");
        // The type in another case is the same type, as the filter's chips count it.
        let o = Options { sound_types: vec!["kICK".into()], count: 30, seed: 3, ..Options::default() };
        let s = suggest(&sounds, &usage, &index, &o, |_| false);
        assert_eq!(s.len(), 9);
        assert!(s.iter().all(|x| x.id <= 10 && x.id != 1), "{s:?}");
        // All the way through: the taste each sound is scored against and the "Sounds like" reason too, not only
        // which sounds are suggested (review of 7cc595f). A starred hat makes the taste of all types differ from the
        // kicks' own.
        let mut liked = sounds.clone();
        liked[11].favourite = true;
        let mut spelt = liked.clone();
        for s in spelt.iter_mut().filter(|s| s.id % 2 == 0) {
            s.sound_type = s.sound_type.to_ascii_lowercase().as_str().into();
        }
        let o = Options { count: 19, seed: 3, ..Options::default() };
        let as_typed = suggest(&liked, &usage, &index, &o, |_| false);
        assert!(as_typed.iter().any(|x| x.id % 2 == 0 && x.reason.contains("Sounds like 1,")), "{as_typed:?}");
        assert_eq!(suggest(&spelt, &usage, &index, &o, |_| false), as_typed);
        // Why nothing names every type picked.
        let o = Options { sound_types: vec!["Snare".into(), "Pad".into(), "Clap".into()], ..Options::default() };
        assert!(suggest(&sounds, &usage, &index, &o, |_| false).is_empty());
        assert_eq!(
            why_nothing(&sounds, &usage, &index, &o, |_| false),
            "No sounds are sorted as Snare, Pad or Clap yet. Pick another type, or Any type."
        );
        let o = Options { sound_types: vec!["Kick".into(), "Hat".into()], ..Options::default() };
        let mut every_one_used = usage.clone();
        every_one_used.extend((2..=20).map(|id| (id, Usage { projects: 3, songs: 1, ..Usage::default() })));
        assert!(suggest(&sounds, &every_one_used, &index, &o, |_| false).is_empty());
        assert!(
            why_nothing(&sounds, &every_one_used, &index, &o, |_| false)
                .starts_with("Every Kick or Hat sound is used in a song already")
        );
    }

    #[test]
    fn why_nothing_says_what_is_missing() {
        let (mut sounds, usage, index) = library();
        let o = Options { sound_types: vec!["Snare".into()], ..Options::default() };
        assert!(suggest(&sounds, &usage, &index, &o, |_| false).is_empty());
        assert_eq!(
            why_nothing(&sounds, &usage, &index, &o, |_| false),
            "No sounds are sorted as Snare yet. Pick another type, or Any type."
        );
        let o = Options { years: Some((1999, 1999)), ..Options::default() };
        assert_eq!(
            why_nothing(&sounds, &usage, &index, &o, |_| false),
            "No sounds are dated 1999. Pick other years on the strip, or clear it."
        );
        let o = Options { years: Some((1997, 1999)), ..Options::default() };
        assert_eq!(
            why_nothing(&sounds, &usage, &index, &o, |_| false),
            "No sounds are dated 1997 to 1999. Pick other years on the strip, or clear it."
        );
        // Pads the index hasn't heard yet.
        sounds.push(analysed(40, r"D:\Packs\Pads\40.wav", "Pad"));
        let o = Options { sound_types: vec!["Pad".into()], ..Options::default() };
        assert!(suggest(&sounds, &usage, &index, &o, |_| false).is_empty());
        assert_eq!(
            why_nothing(&sounds, &usage, &index, &o, |_| false),
            "None of your Pad sounds have been listened to closely enough to suggest. Pick another type, or Any type."
        );
        // With Any type picked already, it isn't offered again (review of 7cc595f).
        let only_the_pad: Vec<Sound> = sounds.iter().filter(|s| s.id == 40).cloned().collect();
        assert_eq!(
            why_nothing(&only_the_pad, &usage, &index, &Options::default(), |_| false),
            "None of your sounds have been listened to closely enough to suggest. The old app did that as it added \
             them, and this version can't yet."
        );
        for s in &mut sounds {
            s.hidden = true;
        }
        assert!(why_nothing(&sounds, &usage, &index, &Options::default(), |_| false).starts_with("No sounds yet"));
        assert!(
            why_nothing(&[], &usage, &SoundIndex::default(), &Options::default(), |_| false)
                .starts_with("No sounds yet")
        );
    }

    /// The folders hidden on the folder tree are left out before digging: the count is made up from the others, the
    /// forgotten folders and the years leave them out, and when only they would fit, that's why nothing is found (the
    /// whole-app review of 26 Nov, ST-1: they were dropped after the pick, so fewer came, or none with no reason).
    #[test]
    fn sounds_in_hidden_folders_are_left_out_before_digging() {
        let (sounds, usage, index) = library();
        // The hats' folder hidden, and kicks 2 to 4.
        let hidden = |i: usize| sounds[i].id > 10 || (2..=4).contains(&sounds[i].id);
        let o = Options { count: 8, seed: 5, ..Options::default() };
        let s = suggest(&sounds, &usage, &index, &o, hidden);
        let ids: Vec<i64> = s.iter().map(|x| x.id).collect();
        assert_eq!(ids.len(), 6, "every kick that isn't hidden or used: {ids:?}");
        assert!(ids.iter().all(|&id| (5..=10).contains(&id)), "{ids:?}");
        // With room to spare, the count is made up from what isn't hidden.
        let few = Options { count: 3, seed: 5, ..Options::default() };
        assert_eq!(suggest(&sounds, &usage, &index, &few, hidden).len(), 3);
        let f = folders(&sounds, &usage, hidden);
        assert_eq!(f.iter().map(|f| (f.folder.as_str(), f.sounds)).collect::<Vec<_>>(), [(r"D:\Packs\Kicks", 7)]);
        let at = |y| chrono::NaiveDate::from_ymd_opt(y, 5, 1).unwrap().into();
        let mut dated = sounds.clone();
        for s in &mut dated {
            s.added = at(if s.id > 10 { 2020 } else { 2019 });
        }
        assert_eq!(years(&dated, hidden), [(2019, 7)]);
        // Only hats asked for, and every hat hidden: that's the reason, not that none are sorted as hats.
        let hats = Options { sound_types: vec!["Hat".into()], ..Options::default() };
        assert!(suggest(&sounds, &usage, &index, &hats, hidden).is_empty());
        assert_eq!(
            why_nothing(&sounds, &usage, &index, &hats, hidden),
            "The Hat sounds that would fit are in folders you hid on the folder tree. Show one again from its \
             crossed-out chip under Tiles or List."
        );
        // Every kick that isn't hidden is used, and the hidden ones aren't: they would fit.
        let kicks = Options { sound_types: vec!["Kick".into()], ..Options::default() };
        let mut used = usage.clone();
        used.extend((5..=10).map(|id| (id, Usage { projects: 1, songs: 1, ..Usage::default() })));
        assert!(suggest(&sounds, &used, &index, &kicks, hidden).is_empty());
        assert!(why_nothing(&sounds, &used, &index, &kicks, hidden).starts_with("The Kick sounds that would fit"));
        // And when the hidden ones are used too, it's that every one is used.
        used.extend((2..=4).map(|id| (id, Usage { projects: 1, songs: 1, ..Usage::default() })));
        assert!(why_nothing(&sounds, &used, &index, &kicks, hidden).starts_with("Every Kick sound is used"));
        // Every sound hidden: not "no sounds yet".
        assert!(why_nothing(&sounds, &usage, &index, &o, |_| true).starts_with("The sounds that would fit"));
    }

    #[test]
    fn folders_least_used_first() {
        let (mut sounds, usage, _) = library();
        sounds.push(analysed(30, r"d:\packs\kicks\30.wav", "Kick"));
        sounds.push(analysed(31, r"E:\x.wav", "Kick"));
        let f = folders(&sounds, &usage, |_| false);
        assert_eq!(
            f.iter().map(|f| f.folder.as_str()).collect::<Vec<_>>(),
            [r"D:\Packs\Hats", r"E:\", r"D:\Packs\Kicks"]
        );
        assert_eq!((f[2].sounds, f[2].used, f[2].share), (11, 1, 0.091));
    }

    #[test]
    fn a_folder_holds_the_sounds_it_counts_and_no_others() {
        let paths = [
            r"I:\Samples\Kicks\a.wav",
            r"i:\samples\KICKS\b.wav",
            r"I:\Samples\Kicks 2\c.wav",
            r"I:\Samples\Kicks\Old\d.wav",
            r"I:\Samples\Kickstarter\e.wav",
            r"I:\Samples\Drum Kit\f.wav",
            r"I:\Samples\Drum Loops\Kit stuff.wav",
            r"D:\top.wav",
        ];
        let sounds: Vec<Sound> = paths.iter().zip(1..).map(|(p, id)| sound(id, p)).collect();
        let found = folders(&sounds, &HashMap::new(), |_| false);
        assert_eq!(found.len(), 7);
        for f in &found {
            assert_eq!(sounds.iter().filter(|s| in_folder(&s.path, &f.folder)).count(), f.sounds, "{}", f.folder);
        }
        // Only the folder's own sounds: not a folder inside it, nor one whose name starts the same way.
        assert!(in_folder(r"i:\samples\KICKS\b.wav", r"I:\Samples\Kicks"));
        for other in [r"I:\Samples\Kicks 2\c.wav", r"I:\Samples\Kicks\Old\d.wav", r"I:\Samples\Kickstarter\e.wav"] {
            assert!(!in_folder(other, r"I:\Samples\Kicks"), "{other}");
        }
        assert!(!in_folder(r"I:\Samples\Drum Loops\Kit stuff.wav", r"I:\Samples\Drum Kit"));
        assert!(in_folder(r"D:\top.wav", r"D:\"));
        assert_eq!(cfg!(windows), in_folder("I:/Samples/Kicks/z.wav", r"I:\Samples\Kicks"));
    }

    #[test]
    fn years_newest_first_with_counts() {
        let (mut sounds, ..) = library();
        let at = |y| chrono::NaiveDate::from_ymd_opt(y, 5, 1).unwrap().into();
        for s in &mut sounds {
            s.added = at(2019);
        }
        sounds[1].added = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap().into();
        sounds[2].added = at(2024);
        sounds[3].added = at(2107);
        // A date still to come (a broken one) and a file with none (1970) are in no year.
        assert_eq!(years(&sounds, |_| false), [(2024, 1), (2019, sounds.len() - 3)]);
        // A span of years lets in each year in it, its ends too.
        let d = RealDates::now();
        assert!(dated_in(&sounds[2], Some((2020, 2024)), &d));
        assert!(!dated_in(&sounds[0], Some((2020, 2024)), &d));
        assert!(dated_in(&sounds[0], None, &d));
        assert!(!dated_in(&sounds[3], Some((1, 9999)), &d) && !dated_in(&sounds[1], Some((1, 9999)), &d));
    }
}
