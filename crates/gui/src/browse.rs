//! Search / filter / sort for the poster grid. Pure functions over the rows the
//! backend already loaded — no DB round-trip, so typing filters instantly. The
//! result (a list of row indices) is cached by the app until an input changes.

use std::collections::HashSet;

use marquee_core::model::{MovieRow, ShowRow};
use marquee_core::parse::clean::normalize;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Filter {
    #[default]
    All,
    Unwatched,
    InProgress,
    Watched,
    Favorites,
    /// No TMDB match (not found, or not fetched yet).
    Unmatched,
}

impl Filter {
    pub const ALL: [Filter; 6] =
        [Filter::All, Filter::Unwatched, Filter::InProgress, Filter::Watched, Filter::Favorites, Filter::Unmatched];

    pub fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::Unwatched => "Unwatched",
            Filter::InProgress => "In progress",
            Filter::Watched => "Watched",
            Filter::Favorites => "Favorites",
            Filter::Unmatched => "Unmatched",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Sort {
    #[default]
    Title,
    Year,
    Added,
    Rating,
    /// Rotten Tomatoes (movies with an OMDb key).
    Critics,
}

impl Sort {
    pub const ALL: [Sort; 5] = [Sort::Title, Sort::Year, Sort::Added, Sort::Rating, Sort::Critics];

    pub fn label(self) -> &'static str {
        match self {
            Sort::Title => "Title",
            Sort::Year => "Newest",
            Sort::Added => "Recently added",
            Sort::Rating => "Rating",
            Sort::Critics => "Rotten Tomatoes",
        }
    }
}

/// What the user picked for one tab.
#[derive(Clone, PartialEq, Default, Debug)]
pub struct Browse {
    pub query: String,
    pub filter: Filter,
    pub genre: Option<String>,
    /// A TMDB keyword picked on a movie page.
    pub tag: Option<String>,
    /// Age rating ("PG-13").
    pub rated: Option<String>,
    /// A plugin filter's id (the plugin decides which items pass).
    pub plugin_filter: Option<String>,
    pub sort: Sort,
}

impl Browse {
    pub fn is_default(&self) -> bool {
        self.query.trim().is_empty()
            && self.filter == Filter::All
            && self.genre.is_none()
            && self.tag.is_none()
            && self.rated.is_none()
            && self.plugin_filter.is_none()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    Unwatched,
    InProgress,
    Watched,
}

/// The fields filtering/sorting looks at, borrowed from a movie or show row.
pub struct Entry<'a> {
    pub id: i64,
    pub title: &'a str,
    pub original_title: Option<&'a str>,
    pub year: Option<u16>,
    pub genres: Option<&'a str>,
    pub rating: Option<f64>,
    pub added_at: i64,
    pub progress: Seen,
    pub match_state: &'a str,
    pub favorite: bool,
    pub keywords: Option<&'a str>,
    pub people: Option<&'a str>,
    pub certification: Option<&'a str>,
    pub rt_score: Option<u8>,
}

impl<'a> From<&'a MovieRow> for Entry<'a> {
    fn from(m: &'a MovieRow) -> Self {
        Entry {
            id: m.id,
            title: &m.title,
            original_title: m.original_title.as_deref(),
            year: m.year,
            genres: m.genres.as_deref(),
            rating: m.rating,
            added_at: m.added_at,
            progress: match (m.watched, m.progress) {
                (_, Some(_)) => Seen::InProgress,
                (true, None) => Seen::Watched,
                (false, None) => Seen::Unwatched,
            },
            match_state: &m.match_state,
            favorite: m.favorite,
            keywords: m.keywords.as_deref(),
            people: m.people.as_deref(),
            certification: m.certification.as_deref(),
            rt_score: m.rt_score,
        }
    }
}

impl<'a> From<&'a ShowRow> for Entry<'a> {
    fn from(s: &'a ShowRow) -> Self {
        Entry {
            id: s.id,
            title: &s.title,
            original_title: s.original_title.as_deref(),
            year: s.year,
            genres: s.genres.as_deref(),
            rating: s.rating,
            added_at: s.added_at,
            // A show is "in progress" once some (not all) of it is watched.
            progress: if s.unwatched_count == 0 {
                Seen::Watched
            } else if s.unwatched_count < s.episode_count || s.in_progress_count > 0 {
                Seen::InProgress
            } else {
                Seen::Unwatched
            },
            match_state: &s.match_state,
            favorite: s.favorite,
            keywords: None,
            people: None,
            certification: None,
            rt_score: None,
        }
    }
}

/// `normalize` plus accent folding for Latin letters, so "leon" finds "Léon".
fn fold(s: &str) -> String {
    normalize(s)
        .chars()
        .map(|c| match c {
            'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'è'..='ë' | 'ē' | 'ė' | 'ę' | 'ě' => 'e',
            'ì'..='ï' | 'ī' | 'į' | 'ı' => 'i',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò'..='ö' | 'ø' | 'ō' | 'ő' => 'o',
            'ù'..='ü' | 'ū' | 'ů' | 'ű' => 'u',
            'ý' | 'ÿ' => 'y',
            'š' | 'ś' | 'ş' => 's',
            'ž' | 'ź' | 'ż' => 'z',
            'ł' => 'l',
            'đ' | 'ď' => 'd',
            'ř' => 'r',
            'ť' => 't',
            'ß' => 's',
            c => c,
        })
        .collect()
}

fn genres<'a>(e: &Entry<'a>) -> impl Iterator<Item = &'a str> + use<'a> {
    list(e.genres)
}

/// Items of a ", "-joined column.
pub fn list(v: Option<&str>) -> impl Iterator<Item = &str> {
    v.into_iter().flat_map(|g| g.split(", ")).filter(|g| !g.is_empty())
}

/// Every age rating in `items`, most common first.
pub fn all_ratings<'a, T: 'a>(items: &'a [T]) -> Vec<String>
where
    &'a T: Into<Entry<'a>>,
{
    let mut counts: Vec<(String, usize)> = Vec::new();
    for item in items {
        if let Some(c) = item.into().certification {
            match counts.iter_mut().find(|(x, _)| x == c) {
                Some((_, n)) => *n += 1,
                None => counts.push((c.to_owned(), 1)),
            }
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts.into_iter().map(|(c, _)| c).collect()
}

/// Every genre that occurs in `items`, sorted.
pub fn all_genres<'a, T: 'a>(items: &'a [T]) -> Vec<String>
where
    &'a T: Into<Entry<'a>>,
{
    let mut out: Vec<String> = Vec::new();
    for item in items {
        for g in genres(&item.into()) {
            if !out.iter().any(|o| o == g) {
                out.push(g.to_owned());
            }
        }
    }
    out.sort();
    out
}

fn matches(e: &Entry<'_>, b: &Browse, words: &[String]) -> bool {
    let progress_ok = match b.filter {
        Filter::All => true,
        Filter::Unwatched => e.progress != Seen::Watched,
        Filter::InProgress => e.progress == Seen::InProgress,
        Filter::Watched => e.progress == Seen::Watched,
        Filter::Favorites => e.favorite,
        Filter::Unmatched => matches!(e.match_state, "unmatched" | "failed"),
    };
    if !progress_ok {
        return false;
    }
    if let Some(g) = &b.genre
        && !genres(e).any(|x| x == g)
    {
        return false;
    }
    if let Some(t) = &b.tag
        && !list(e.keywords).any(|x| x == t)
    {
        return false;
    }
    if b.rated.is_some() && e.certification != b.rated.as_deref() {
        return false;
    }
    if words.is_empty() {
        return true;
    }
    // Every word must appear (as a word prefix) in the title, original title, year,
    // or the names of the directors and main cast.
    let hay = format!(
        " {} {} {} {}",
        fold(e.title),
        e.original_title.map(fold).unwrap_or_default(),
        e.year.map(|y| y.to_string()).unwrap_or_default(),
        e.people.map(fold).unwrap_or_default()
    );
    words.iter().all(|w| hay.contains(&format!(" {w}")))
}

/// Indices into `items` that pass `b`, in `b.sort` order. `items` must already
/// be in title order (as the backend returns them); sorts are stable.
#[cfg(test)]
pub fn select<'a, T: 'a>(items: &'a [T], b: &Browse) -> Vec<usize>
where
    &'a T: Into<Entry<'a>>,
{
    select_in(items, b, None)
}

/// Like `select`, keeping only ids in `only` (a plugin filter's matches).
pub fn select_in<'a, T: 'a>(items: &'a [T], b: &Browse, only: Option<&HashSet<i64>>) -> Vec<usize>
where
    &'a T: Into<Entry<'a>>,
{
    let words: Vec<String> = fold(&b.query).split(' ').filter(|w| !w.is_empty()).map(str::to_owned).collect();
    let entries: Vec<Entry<'a>> = items.iter().map(Into::into).collect();
    let mut idx: Vec<usize> = (0..entries.len())
        .filter(|&i| only.is_none_or(|o| o.contains(&entries[i].id)) && matches(&entries[i], b, &words))
        .collect();
    match b.sort {
        Sort::Title => {}
        Sort::Year => idx.sort_by_key(|&i| std::cmp::Reverse(entries[i].year)),
        Sort::Added => idx.sort_by_key(|&i| std::cmp::Reverse(entries[i].added_at)),
        Sort::Rating => idx.sort_by(|&a, &b| {
            let r = |i: usize| entries[i].rating.unwrap_or(-1.0);
            r(b).total_cmp(&r(a))
        }),
        Sort::Critics => idx.sort_by_key(|&i| std::cmp::Reverse(entries[i].rt_score)),
    }
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movie(id: i64, title: &str, year: u16, genres: &str, watched: bool, progress: Option<f32>) -> MovieRow {
        MovieRow {
            id,
            title: title.into(),
            year: Some(year),
            tmdb_id: None,
            match_state: if id == 4 { "failed".into() } else { "matched".into() },
            file_count: 1,
            poster_path: None,
            poster_cache: None,
            watched,
            progress,
            original_title: (id == 3).then(|| "Léon".into()),
            genres: Some(genres.into()),
            rating: Some(id as f64),
            added_at: 100 - id,
            favorite: id == 2,
            certification: Some(if id == 3 { "R" } else { "PG-13" }.into()),
            keywords: (id == 2).then(|| "dc comics, joker".into()),
            people: (id == 3).then(|| "Luc Besson, Jean Reno, Natalie Portman".into()),
            rt_score: [None, Some(92), Some(94), Some(73), None][id as usize],
        }
    }

    fn lib() -> Vec<MovieRow> {
        vec![
            movie(1, "2001: A Space Odyssey", 1968, "Science Fiction, Mystery", true, None),
            movie(2, "The Dark Knight", 2008, "Action, Crime", false, Some(0.4)),
            movie(3, "Léon: The Professional", 1994, "Crime, Drama", false, None),
            movie(4, "random clip", 2020, "", false, None),
        ]
    }

    fn q(query: &str) -> Browse {
        Browse { query: query.into(), ..Default::default() }
    }

    #[test]
    fn search_words_prefixes_accents_years() {
        let l = lib();
        assert_eq!(select(&l, &q("")), vec![0, 1, 2, 3]);
        assert_eq!(select(&l, &q("dark")), vec![1]);
        assert_eq!(select(&l, &q("knight dark")), vec![1]);
        assert_eq!(select(&l, &q("kni")), vec![1], "word prefix");
        assert_eq!(select(&l, &q("night")), Vec::<usize>::new(), "not mid-word");
        assert_eq!(select(&l, &q("LÉON")), vec![2]);
        assert_eq!(select(&l, &q("leon pro")), vec![2], "accents folded");
        assert_eq!(select(&l, &q("2001")), vec![0]);
        assert_eq!(select(&l, &q("1994")), vec![2], "year");
        assert_eq!(select(&l, &q("space: odyssey!")), vec![0], "punctuation ignored");
    }

    #[test]
    fn filters_genres_and_sorts() {
        let l = lib();
        let f = |filter| select(&l, &Browse { filter, ..Default::default() });
        assert_eq!(f(Filter::Watched), vec![0]);
        assert_eq!(f(Filter::InProgress), vec![1]);
        assert_eq!(f(Filter::Unwatched), vec![1, 2, 3]);
        assert_eq!(f(Filter::Unmatched), vec![3]);

        assert_eq!(all_genres(&l), vec!["Action", "Crime", "Drama", "Mystery", "Science Fiction"]);
        let crime = Browse { genre: Some("Crime".into()), ..Default::default() };
        assert_eq!(select(&l, &crime), vec![1, 2]);

        let s = |sort| select(&l, &Browse { sort, ..Default::default() });
        assert_eq!(s(Sort::Year), vec![3, 1, 2, 0]);
        assert_eq!(s(Sort::Added), vec![0, 1, 2, 3]);
        assert_eq!(s(Sort::Rating), vec![3, 2, 1, 0]);
        assert_eq!(s(Sort::Critics), vec![1, 0, 2, 3]);
    }

    #[test]
    fn favorites_tags_ratings_people() {
        let l = lib();
        assert_eq!(select(&l, &Browse { filter: Filter::Favorites, ..Default::default() }), vec![1]);
        assert_eq!(select(&l, &Browse { tag: Some("joker".into()), ..Default::default() }), vec![1]);
        assert_eq!(select(&l, &Browse { tag: Some("jok".into()), ..Default::default() }), Vec::<usize>::new());
        assert_eq!(select(&l, &Browse { rated: Some("R".into()), ..Default::default() }), vec![2]);
        assert_eq!(all_ratings(&l), vec!["PG-13", "R"]);
        assert_eq!(select(&l, &q("natalie")), vec![2], "cast is searchable");
        assert_eq!(select(&l, &q("besson")), vec![2], "director is searchable");
    }

    #[test]
    fn plugin_filter_keeps_only_its_ids() {
        let l = lib();
        let only: HashSet<i64> = [l[0].id, l[2].id].into_iter().collect();
        assert_eq!(select_in(&l, &Browse::default(), Some(&only)), vec![0, 2]);
        assert_eq!(select_in(&l, &Browse::default(), Some(&HashSet::new())), Vec::<usize>::new());
        assert!(!Browse { plugin_filter: Some("p/movie/x".into()), ..Default::default() }.is_default());
    }
}
