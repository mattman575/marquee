//! Metadata providers other than TMDB (plugins). TMDB stays the built-in provider at
//! priority 0; a provider with a higher priority is asked first for unmatched items
//! it handles. The calls are blocking (a plugin runs on its own thread) — `sync`
//! runs them on tokio's blocking pool.

use std::fmt;

/// Movie or show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    /// A movie.
    Movie,
    /// A TV show.
    Show,
}

impl ItemKind {
    /// "movie" / "show".
    pub fn as_str(self) -> &'static str {
        match self {
            ItemKind::Movie => "movie",
            ItemKind::Show => "show",
        }
    }
}

/// What the library knows about an item that needs matching.
#[derive(Debug, Clone)]
pub struct Query {
    /// Movie or show.
    pub kind: ItemKind,
    /// Title from the scan (or an .nfo).
    pub title: String,
    /// Year, if known.
    pub year: Option<u16>,
    /// A file of the movie / the show's folder.
    pub path: Option<String>,
    /// IMDb id, if an .nfo had one.
    pub imdb_id: Option<String>,
}

/// One search result.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// The provider's id for it.
    pub id: String,
    /// Title.
    pub title: String,
    /// Year.
    pub year: Option<u16>,
    /// How sure the provider is, 0.0–1.0. Matches below `MIN_SCORE` are ignored
    /// by automatic matching.
    pub score: f64,
}

/// Automatic matching only accepts candidates at least this confident.
pub const MIN_SCORE: f64 = 0.8;

/// One episode from a provider.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EpisodeDetails {
    /// Episode number within the season.
    pub number: u32,
    /// Title.
    pub title: Option<String>,
    /// Summary.
    pub overview: Option<String>,
    /// Air date, `YYYY-MM-DD`.
    pub air_date: Option<String>,
    /// Runtime in minutes.
    pub runtime_min: Option<u32>,
    /// Still image URL.
    pub still_url: Option<String>,
}

/// One season from a provider.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SeasonDetails {
    /// Season number (0 = specials).
    pub number: u32,
    /// Season title.
    pub title: Option<String>,
    /// Summary.
    pub overview: Option<String>,
    /// Air date, `YYYY-MM-DD`.
    pub air_date: Option<String>,
    /// Poster URL.
    pub poster_url: Option<String>,
    /// Episodes.
    pub episodes: Vec<EpisodeDetails>,
}

/// Everything a provider knows about an item. Empty fields are filled from TMDB
/// when `tmdb_id` is given.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Details {
    /// Title.
    pub title: Option<String>,
    /// Title in the original language.
    pub original_title: Option<String>,
    /// Year.
    pub year: Option<u16>,
    /// Summary.
    pub overview: Option<String>,
    /// Tagline (movies).
    pub tagline: Option<String>,
    /// Genres.
    pub genres: Vec<String>,
    /// Rating out of 10.
    pub rating: Option<f64>,
    /// Tags / keywords.
    pub tags: Vec<String>,
    /// Runtime in minutes (movies).
    pub runtime_min: Option<u32>,
    /// Age rating ("PG-13").
    pub certification: Option<String>,
    /// Status ("Ended", "Returning Series") for shows.
    pub status: Option<String>,
    /// Release / first-air date, `YYYY-MM-DD`.
    pub release_date: Option<String>,
    /// Poster URL.
    pub poster_url: Option<String>,
    /// Backdrop URL.
    pub fanart_url: Option<String>,
    /// The same item on TMDB, to fill the gaps.
    pub tmdb_id: Option<u32>,
    /// The same item on IMDb (also used for critic scores).
    pub imdb_id: Option<String>,
    /// Seasons and episodes (shows). Empty = take them from TMDB, if `tmdb_id` is set.
    pub seasons: Vec<SeasonDetails>,
}

/// Why a provider call failed.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderError {
    /// The provider is no longer available (plugin disabled after errors).
    Unavailable,
    /// The call failed: a Lua error, a time-out, a bad return value.
    Failed(String),
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderError::Unavailable => write!(f, "provider not available"),
            ProviderError::Failed(e) => write!(f, "{e}"),
        }
    }
}

/// A metadata source other than TMDB. Implementations must be cheap to call from
/// several threads at once; every method may block.
pub trait MetadataProvider: Send + Sync {
    /// Unique name, used in `external_ids` and image-cache paths ("anilist").
    fn name(&self) -> &str;
    /// Higher is asked first. TMDB is 0: providers above it are asked before TMDB,
    /// the others only when TMDB finds nothing.
    fn priority(&self) -> i32;
    /// Movies, shows or both.
    fn handles(&self, kind: ItemKind) -> bool;
    /// Candidates for `q`, best first. An empty list means "not mine / not found":
    /// the next provider (finally TMDB) is asked.
    fn search(&self, q: &Query) -> Result<Vec<Candidate>, ProviderError>;
    /// Full details for an id returned by `search`.
    fn details(&self, kind: ItemKind, id: &str) -> Result<Details, ProviderError>;
    /// Download an image URL from `details` (the provider decides which hosts it may reach).
    fn image(&self, url: &str) -> Result<Vec<u8>, ProviderError>;
}

/// Pick the first candidate that is confident enough.
pub fn best(cands: &[Candidate]) -> Option<&Candidate> {
    cands.iter().find(|c| c.score >= MIN_SCORE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn best_skips_unsure_candidates() {
        let c = |id: &str, score| Candidate { id: id.into(), title: "x".into(), year: None, score };
        assert_eq!(best(&[c("a", 0.5), c("b", 0.9)]).map(|c| c.id.as_str()), Some("b"));
        assert_eq!(best(&[c("a", 0.79)]), None);
    }
}
