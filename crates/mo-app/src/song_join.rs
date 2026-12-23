//! The songs to join to the picked one, for the list under "Join a song…" on its Saves tab: the likeliest first (named
//! like it, or made like it), then every song, or only those a search finds.

use chrono::NaiveDateTime;
use mo_formats::case;
use mo_library::songs::{Alike, Likeness};

use crate::songs::{SongRow, Songs, plural};

/// How many songs "Most like it" lists.
pub const LIKELIEST: usize = 4;

/// One line of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    /// The song, by its key: the list may be made again while this one is up.
    pub key: String,
    pub name: String,
    pub daw: String,
    /// "2 saves, nearly the same plugins", or just "4 saves".
    pub about: String,
    /// When it was last saved, short.
    pub date: String,
}

/// The songs offered to join to one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Offers {
    /// The likeliest, best first: none when nothing looks like it, or while something is searched for.
    pub likely: Vec<Offer>,
    /// The rest, last saved first; or what the search finds, the likeliest first.
    pub rest: Vec<Offer>,
}

/// How like the song at `row` each other song is, by place in [`Songs::rows`]: worked out once as the list opens.
pub fn alike(songs: &Songs, row: usize) -> Vec<Alike> {
    let Some(r) = songs.rows.get(row) else { return Vec::new() };
    let like = Likeness::new(&r.song);
    songs.rows.iter().enumerate().map(|(i, o)| if i == row { Alike::default() } else { like.of(&o.song) }).collect()
}

/// The songs to join to the one at `row`, how like it each is as `alike` says ([`alike`]), leaving out those `search`
/// doesn't find (every word of it in the song's name). A pair you said are different is offered with the rest: you may
/// have changed your mind.
pub fn offers(songs: &Songs, row: usize, alike: &[Alike], search: &str, now: NaiveDateTime) -> Offers {
    let words: Vec<String> = search.split_whitespace().map(case::key).collect();
    let score = |i: usize| alike.get(i).map_or(0, |a| a.score);
    let offer = |i: usize| {
        let r = &songs.rows[i];
        Offer {
            key: r.song.key.clone(),
            name: r.song.name.clone(),
            daw: r.song.latest.daw.clone(),
            about: about(r, alike.get(i).copied().unwrap_or_default()),
            date: r.short_date(now),
        }
    };
    let others = (0..songs.rows.len()).filter(|&i| i != row);
    if !words.is_empty() {
        let mut found: Vec<usize> = others
            .filter(|&i| {
                let name = case::key(&songs.rows[i].song.name);
                words.iter().all(|w| name.contains(w.as_str()))
            })
            .collect();
        // Stable: as likely as each other, the one saved last comes first.
        found.sort_by_key(|&i| std::cmp::Reverse(score(i)));
        return Offers { likely: Vec::new(), rest: found.into_iter().map(offer).collect() };
    }
    let mine = songs.rows.get(row).map_or("", |r| r.song.key.as_str());
    let mut likely: Vec<usize> =
        others.clone().filter(|&i| score(i) > 0 && !songs.choices.apart(mine, &songs.rows[i].song.key)).collect();
    likely.sort_by_key(|&i| std::cmp::Reverse(score(i)));
    likely.truncate(LIKELIEST);
    let rest = others.filter(|i| !likely.contains(i)).map(offer).collect();
    Offers { likely: likely.into_iter().map(offer).collect(), rest }
}

/// "2 saves, nearly the same name and plugins".
fn about(r: &SongRow, alike: Alike) -> String {
    let saves = plural(r.song.save_count(), "save");
    match (alike.name, alike.inside) {
        (true, true) => format!("{saves}, nearly the same name and plugins"),
        (true, false) => format!("{saves}, nearly the same name"),
        (false, true) => format!("{saves}, nearly the same plugins"),
        (false, false) => saves,
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;
    use mo_library::songs::Say;
    use mo_library::{Save, SongChoices};

    use super::*;

    fn save(id: i64, name: &str, d: u32, plugins: &[&str]) -> Save {
        let modified = NaiveDate::from_ymd_opt(2025, 3, d).unwrap().and_hms_opt(12, 0, 0).unwrap();
        Save {
            id,
            path: format!("C:\\beats\\{name}.flp"),
            name: name.to_owned(),
            daw: "FL Studio".into(),
            folder: "C:\\beats".into(),
            tempo: Some(140.0),
            plugin_names: plugins.iter().map(|p| (*p).to_owned()).collect(),
            modified,
            mtime: modified.and_utc().timestamp(),
            ..Save::default()
        }
    }

    #[test]
    fn the_likeliest_come_first_and_a_search_finds_the_rest() {
        let kit = ["Serum", "Vital", "Kickstart"];
        let saves = [
            save(1, "Night Drive_14", 20, &kit),
            save(2, "NDrive demo", 2, &kit),
            save(3, "Night Drive bitwig", 3, &[]),
            save(4, "Glass Harbour", 19, &[]),
            save(5, "Slow Orbit", 10, &[]),
        ];
        let mut choices = SongChoices::default();
        let made = |choices: &SongChoices| Songs::from_saves(&saves, choices, Vec::new(), 3, None);
        let songs = made(&choices);
        let now = NaiveDate::from_ymd_opt(2025, 4, 1).unwrap().and_hms_opt(12, 0, 0).unwrap();
        let shown = |songs: &Songs, search: &str| {
            let row = songs.rows.iter().position(|r| r.song.name == "Night Drive").unwrap();
            let o = offers(songs, row, &alike(songs, row), search, now);
            let names = |l: &[Offer]| l.iter().map(|o| o.name.clone()).collect::<Vec<_>>();
            (names(&o.likely), names(&o.rest), o)
        };
        let (likely, rest, o) = shown(&songs, "");
        assert_eq!(likely, ["NDrive demo", "Night Drive bitwig"]);
        assert_eq!(rest, ["Glass Harbour", "Slow Orbit"], "last saved first, and never itself");
        assert_eq!(o.likely[0].about, "1 save, nearly the same plugins");
        assert_eq!(o.likely[1].about, "1 save, nearly the same name");
        assert_eq!((o.rest[0].about.as_str(), o.rest[0].date.as_str()), ("1 save", "19 Mar"));

        let (likely, rest, _) = shown(&songs, "  DRIVE n");
        assert_eq!((likely.len(), rest), (0, vec!["NDrive demo".to_owned(), "Night Drive bitwig".to_owned()]));
        assert!(shown(&songs, "nothing").1.is_empty());

        // One you said is another song isn't among the likeliest any more.
        let key = |name: &str| songs.rows.iter().find(|r| r.song.name == name).unwrap().song.key.clone();
        choices.change(&choices.rows_for(&Say::Different { a: key("Night Drive"), b: key("NDrive demo") }));
        let (likely, rest, _) = shown(&made(&choices), "");
        assert_eq!((likely.len(), rest.len()), (1, 3));
    }
}
