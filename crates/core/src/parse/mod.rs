//! Filename → identity. Pure functions, no I/O.

pub mod clean;
mod movie;
mod tv;

#[cfg(test)]
mod tests;

use std::path::{Component, Path, PathBuf};

pub use tv::season_from_dir;

use crate::config::LibraryKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    Movie(MovieGuess),
    Episode(EpisodeGuess),
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovieGuess {
    pub title: String,
    pub year: Option<u16>,
    /// From a `[tmdbid-N]`-style tag in the file or folder name.
    pub tmdb_id: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeGuess {
    pub show: String,
    pub show_year: Option<u16>,
    pub show_tmdb_id: Option<u32>,
    /// Show folder, relative to the library root (None for loose files).
    pub show_dir: Option<PathBuf>,
    pub season: u32,
    /// Usually one; several for multi-episode files (S01E01-E02).
    pub episodes: Vec<u32>,
    pub title: Option<String>,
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

    let as_movie = || {
        movie::parse(dirs.last().map(String::as_str), &stem).map_or(Parsed::Unknown, Parsed::Movie)
    };
    match kind {
        LibraryKind::Movies => as_movie(),
        LibraryKind::Tv => tv::parse(&dirs, &stem, kind).map_or(Parsed::Unknown, Parsed::Episode),
        LibraryKind::Mixed => match tv::parse(&dirs, &stem, kind) {
            Some(ep) => Parsed::Episode(ep),
            None => as_movie(),
        },
    }
}
