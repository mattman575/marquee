//! Filename → identity. Pure functions, no I/O.

pub mod clean;
mod movie;
mod tv;

#[cfg(test)]
mod tests;

use std::path::{Component, Path, PathBuf};

use tv::Layout;
pub use tv::{loose_episode_number, season_from_dir, season_in_dir};

/// Bump when parsing changes in a way that should regroup files already in the
/// library: the next scan re-parses every file once.
pub const VERSION: u32 = 2;

use crate::config::LibraryKind;

/// What a file path was recognised as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    /// A movie.
    Movie(MovieGuess),
    /// One or more TV episodes.
    Episode(EpisodeGuess),
    /// Not recognised (listed by `marquee list unknown`).
    Unknown,
}

/// A movie as the file name describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovieGuess {
    /// Cleaned title.
    pub title: String,
    /// Year, if the name has one.
    pub year: Option<u16>,
    /// From a `[tmdbid-N]`-style tag in the file or folder name.
    pub tmdb_id: Option<u32>,
}

/// Episodes as the path describes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeGuess {
    /// Show title.
    pub show: String,
    /// Show year, if the folder or name has one.
    pub show_year: Option<u16>,
    /// TMDB id from a `[tmdbid-N]` tag.
    pub show_tmdb_id: Option<u32>,
    /// Show folder, relative to the library root (None for loose files).
    pub show_dir: Option<PathBuf>,
    /// Season number (0 = specials).
    pub season: u32,
    /// Usually one; several for multi-episode files (S01E01-E02).
    pub episodes: Vec<u32>,
    /// Cleaned title.
    pub title: Option<String>,
    /// The season came from this folder (relative to the library root) and the
    /// episode number from a bare "- 26"-style name: it may be absolute numbering.
    pub season_dir: Option<PathBuf>,
}

const TV_FOLDERS: &[&str] = &["tv", "tv shows", "tv series", "shows", "series", "television", "anime", "cartoons"];
const MOVIE_FOLDERS: &[&str] = &["movies", "movie", "films", "film", "cinema"];

/// Leading category folders ("Shows", "TV/Anime"): how many, and whether the last says TV.
fn categories(dirs: &[String]) -> (usize, Option<bool>) {
    let mut n = 0;
    let mut tv = None;
    for d in dirs {
        let d = d.trim().to_lowercase();
        if TV_FOLDERS.contains(&d.as_str()) {
            tv = Some(true);
        } else if MOVIE_FOLDERS.contains(&d.as_str()) {
            tv = Some(false);
        } else {
            break;
        }
        n += 1;
    }
    (n, tv)
}

/// Parse a path relative to its library root.
pub fn parse(rel: &Path, kind: LibraryKind) -> Parsed {
    let Some(stem) = rel.file_stem().map(|s| s.to_string_lossy()) else {
        return Parsed::Unknown;
    };
    let dirs: Vec<String> = rel
        .parent()
        .into_iter()
        .flat_map(Path::components)
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();

    let as_movie = || movie::parse(dirs.last().map(String::as_str), &stem).map_or(Parsed::Unknown, Parsed::Movie);
    let (base, tv_folder) = categories(&dirs);
    let episode = |layout| tv::parse(&dirs, &stem, layout);
    match (kind, tv_folder) {
        (LibraryKind::Movies, _) => as_movie(),
        (LibraryKind::Tv, _) | (LibraryKind::Mixed, Some(true)) => {
            episode(Layout::Shows { base }).map_or(Parsed::Unknown, Parsed::Episode)
        }
        (LibraryKind::Mixed, _) => match episode(Layout::Loose) {
            Some(ep) => Parsed::Episode(ep),
            None => as_movie(),
        },
    }
}
