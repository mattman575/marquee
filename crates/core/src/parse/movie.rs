use std::sync::LazyLock;

use regex_lite::Regex;

use super::MovieGuess;
use super::clean::{clean_title, tmdb_hint};

/// "Movie (2010) - cd1", "Movie.part2", "Movie disc 1".
static PART_SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[ ._-]*[\[(]?(?:cd|dvd|disc|disk|part|pt)[ ._-]?\d{1,2}[\])]?$").unwrap()
});

/// `dir` is the folder directly containing the file (None if it sits in the library root).
pub fn parse(dir: Option<&str>, stem: &str) -> Option<MovieGuess> {
    let stem = PART_SUFFIX.replace(stem, "");
    let (file_title, file_year) = clean_title(&stem);
    let from_dir = dir.map(clean_title);

    // A folder with a year is the most curated name we have (Jellyfin layout, or a
    // scene release folder). Otherwise trust the filename: an un-yeared folder is
    // probably a category ("Action/Die Hard.mkv").
    let (title, year) = match from_dir {
        Some((t, Some(y))) if !t.is_empty() => (t, Some(y)),
        _ if !file_title.is_empty() => (file_title, file_year),
        Some((t, y)) if !t.is_empty() => (t, y),
        _ => return None,
    };

    let tmdb_id = tmdb_hint(&stem).or_else(|| dir.and_then(tmdb_hint));
    Some(MovieGuess { title, year, tmdb_id })
}
