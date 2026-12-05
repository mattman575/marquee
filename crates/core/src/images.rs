//! Image cache layout, shared by the downloader (marquee-meta) and the UI.
//!
//! `{cache_dir}/images/{stem}_{width}.webp`. Stems:
//!   movie/{tmdb}_poster, movie/{tmdb}_fanart, tv/{tmdb}_poster, tv/{tmdb}_fanart,
//!   tv/{tmdb}_s{n}_poster, tv/{tmdb}_s{n}e{m}_still, local/{movie|show}_{rowid}_{poster|fanart}
//! (TMDB movie and TV ids are separate id spaces, hence the movie/ and tv/ prefixes.)

use std::path::{Path, PathBuf};

use crate::Result;
use crate::config::project_dirs;

/// Cached poster widths (pixels).
pub const POSTER_WIDTHS: &[u32] = &[200, 400, 780];
/// Cached backdrop widths.
pub const FANART_WIDTHS: &[u32] = &[640, 1280];
/// Cached season poster widths.
pub const SEASON_POSTER_WIDTHS: &[u32] = &[200, 400];
/// Cached episode still widths.
pub const STILL_WIDTHS: &[u32] = &[300];

/// `~/.cache/marquee/images`.
pub fn images_dir() -> Result<PathBuf> {
    Ok(project_dirs()?.cache_dir().join("images"))
}

/// File of one cached size: `{dir}/{stem}_{width}.webp`.
pub fn image_path(dir: &Path, stem: &str, width: u32) -> PathBuf {
    dir.join(format!("{stem}_{width}.webp"))
}

/// Smallest cached width >= `want` (or the largest available).
pub fn best_width(widths: &[u32], want: u32) -> u32 {
    widths.iter().copied().find(|&w| w >= want).unwrap_or_else(|| *widths.last().expect("non-empty widths"))
}

/// Cache stem for a movie's TMDB art (`role` = "poster" / "fanart").
pub fn movie_stem(tmdb_id: u32, role: &str) -> String {
    format!("movie/{tmdb_id}_{role}")
}

/// Cache stem for a show's TMDB art.
pub fn show_stem(tmdb_id: u32, role: &str) -> String {
    format!("tv/{tmdb_id}_{role}")
}

/// Cache stem for a season poster.
pub fn season_stem(tmdb_id: u32, season: u32) -> String {
    format!("tv/{tmdb_id}_s{season}_poster")
}

/// Cache stem for an episode still.
pub fn still_stem(tmdb_id: u32, season: u32, episode: u32) -> String {
    format!("tv/{tmdb_id}_s{season}e{episode}_still")
}

/// Cache stem for art from a plugin metadata provider: `kind` = "movie" / "show",
/// `role` = "poster", "fanart", "s1_poster", "s1e2_still". The provider name and
/// id are reduced to `[A-Za-z0-9_-]` so they can't escape the cache folder.
pub fn provider_stem(provider: &str, kind: &str, id: &str, role: &str) -> String {
    let safe = |s: &str| -> String {
        s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).take(64).collect()
    };
    format!("p_{}/{kind}_{}_{role}", safe(provider), safe(id))
}

/// Local sidecar art is keyed by row id so it works for unmatched items too.
pub fn local_stem(kind: &str, row_id: i64, role: &str) -> String {
    format!("local/{kind}_{row_id}_{role}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn provider_stems_stay_in_the_cache() {
        assert_eq!(super::provider_stem("anilist", "show", "21", "poster"), "p_anilist/show_21_poster");
        assert_eq!(super::provider_stem("../x", "movie", "a/../../b", "fanart"), "p____x/movie_a_______b_fanart");
    }

    use super::*;

    #[test]
    fn widths_and_paths() {
        assert_eq!(best_width(POSTER_WIDTHS, 150), 200);
        assert_eq!(best_width(POSTER_WIDTHS, 201), 400);
        assert_eq!(best_width(POSTER_WIDTHS, 5000), 780);
        assert_eq!(
            image_path(Path::new("/c"), &movie_stem(603, "poster"), 400),
            Path::new("/c/movie/603_poster_400.webp")
        );
    }
}
