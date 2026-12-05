//! Plain row types returned by library queries.

/// Resume position / watched flag of one item (see `db::watch`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WatchState {
    /// Playback position in seconds.
    pub position: f64,
    /// Length in seconds, once known.
    pub duration: Option<f64>,
    /// Watched to the end (or marked watched).
    pub watched: bool,
    /// When it was last played (unix seconds).
    pub last_played: Option<i64>,
}

/// A movie in the library grid.
#[derive(Debug, Clone)]
pub struct MovieRow {
    /// Row id.
    pub id: i64,
    /// Display title.
    pub title: String,
    /// Release / first-air year.
    pub year: Option<u16>,
    /// TMDB id, once known.
    pub tmdb_id: Option<u32>,
    /// `unmatched`, `matched`, `manual` or `failed`.
    pub match_state: String,
    /// Number of present files.
    pub file_count: i64,
    /// Local poster sidecar path, if any.
    pub poster_path: Option<String>,
    /// Image-cache stem (see `images`).
    pub poster_cache: Option<String>,
    /// Watched to the end (or marked watched).
    pub watched: bool,
    /// 0..1 when partially watched.
    pub progress: Option<f32>,
    /// Title in the original language, when it differs.
    pub original_title: Option<String>,
    /// Genres, ", "-joined.
    pub genres: Option<String>,
    /// TMDB user rating out of 10.
    pub rating: Option<f64>,
    /// Newest file's `added_at` (unix seconds).
    pub added_at: i64,
    /// Marked as a favorite.
    pub favorite: bool,
    /// Age rating, e.g. "PG-13".
    pub certification: Option<String>,
    /// ", "-joined TMDB keywords.
    pub keywords: Option<String>,
    /// Directors and top-billed cast, ", "-joined (for search).
    pub people: Option<String>,
    /// Rotten Tomatoes Tomatometer, percent (needs an OMDb key).
    pub rt_score: Option<u8>,
}

/// A show in the library grid.
#[derive(Debug, Clone)]
pub struct ShowRow {
    /// Row id.
    pub id: i64,
    /// Display title.
    pub title: String,
    /// Release / first-air year.
    pub year: Option<u16>,
    /// TMDB id, once known.
    pub tmdb_id: Option<u32>,
    /// `unmatched`, `matched`, `manual` or `failed`.
    pub match_state: String,
    /// Seasons with present episodes.
    pub season_count: i64,
    /// Episodes with present files.
    pub episode_count: i64,
    /// Local poster sidecar path, if any.
    pub poster_path: Option<String>,
    /// Image-cache stem of the poster (see `images`).
    pub poster_cache: Option<String>,
    /// Episodes not watched yet.
    pub unwatched_count: i64,
    /// Episodes with a resume point (started, not finished).
    pub in_progress_count: i64,
    /// Title in the original language, when it differs.
    pub original_title: Option<String>,
    /// Genres, ", "-joined.
    pub genres: Option<String>,
    /// TMDB user rating out of 10.
    pub rating: Option<f64>,
    /// Newest episode file's `added_at` (unix seconds).
    pub added_at: i64,
    /// Marked as a favorite.
    pub favorite: bool,
}

/// An episode with present files (CLI listing).
#[derive(Debug, Clone)]
pub struct EpisodeRow {
    /// Show row id.
    pub show_id: i64,
    /// Season number.
    pub season: u32,
    /// Episode number.
    pub episode: u32,
    /// Display title.
    pub title: Option<String>,
    /// Number of present files.
    pub file_count: i64,
}

/// Library counts (`marquee stats`).
#[derive(Debug, Clone, Default)]
pub struct Stats {
    /// Movies.
    pub movies: i64,
    /// Shows.
    pub shows: i64,
    /// Seasons, specials first.
    pub seasons: i64,
    /// Episodes, in order.
    pub episodes: i64,
    /// Files, largest first.
    pub files: i64,
    /// Files marked missing.
    pub missing_files: i64,
    /// Files the parser could not identify.
    pub unknown_files: i64,
    /// Movies without TMDB metadata.
    pub unmatched_movies: i64,
    /// Shows without TMDB metadata.
    pub unmatched_shows: i64,
}

/// One video file of a movie or episode.
#[derive(Debug, Clone)]
pub struct FileRow {
    /// Row id.
    pub id: i64,
    /// Absolute file path.
    pub path: String,
    /// Size in bytes.
    pub size: i64,
    /// What ffprobe found (None until the file has been probed).
    pub media: Option<crate::quality::MediaInfo>,
}

/// An actor and their role.
#[derive(Debug, Clone, PartialEq)]
pub struct CastMember {
    /// Name.
    pub name: String,
    /// Character played.
    pub character: Option<String>,
}

/// A playlist in the playlists grid.
#[derive(Debug, Clone)]
pub struct PlaylistRow {
    /// Row id.
    pub id: i64,
    /// Name.
    pub name: String,
    /// Number of movies in it.
    pub count: i64,
    /// Posters of the first few movies, for a collage.
    pub posters: Vec<String>,
}

/// A playlist with its movies.
#[derive(Debug, Clone)]
pub struct PlaylistDetail {
    /// Row id.
    pub id: i64,
    /// Name.
    pub name: String,
    /// Movies in playlist order.
    pub items: Vec<PlaylistItem>,
}

/// One movie in a playlist.
#[derive(Debug, Clone)]
pub struct PlaylistItem {
    /// Movie row id.
    pub movie_id: i64,
    /// Display title.
    pub title: String,
    /// Release / first-air year.
    pub year: Option<u16>,
    /// Runtime in minutes.
    pub runtime_min: Option<u32>,
    /// Image-cache stem of the poster (see `images`).
    pub poster_cache: Option<String>,
    /// Largest present file (None if every file is missing).
    pub file_id: Option<i64>,
    /// Watched to the end (or marked watched).
    pub watched: bool,
}

/// Everything the movie page shows.
#[derive(Debug, Clone)]
pub struct MovieDetail {
    /// Row id.
    pub id: i64,
    /// Display title.
    pub title: String,
    /// Title in the original language, when it differs.
    pub original_title: Option<String>,
    /// Release / first-air year.
    pub year: Option<u16>,
    /// Marketing tagline.
    pub tagline: Option<String>,
    /// Plot summary.
    pub overview: Option<String>,
    /// Runtime in minutes.
    pub runtime_min: Option<u32>,
    /// Genres, ", "-joined.
    pub genres: Option<String>,
    /// TMDB user rating out of 10.
    pub rating: Option<f64>,
    /// Release date, `YYYY-MM-DD`.
    pub release_date: Option<String>,
    /// TMDB id, once known.
    pub tmdb_id: Option<u32>,
    /// `unmatched`, `matched`, `manual` or `failed`.
    pub match_state: String,
    /// Image-cache stem of the poster (see `images`).
    pub poster_cache: Option<String>,
    /// Image-cache stem of the backdrop.
    pub fanart_cache: Option<String>,
    /// Files, largest first.
    pub files: Vec<FileRow>,
    /// Resume / watched state.
    pub watch: Option<WatchState>,
    /// Age rating, e.g. "PG-13".
    pub certification: Option<String>,
    /// Directors, ", "-joined.
    pub directors: Option<String>,
    /// Writers, ", "-joined.
    pub writers: Option<String>,
    /// Production companies, ", "-joined.
    pub studios: Option<String>,
    /// Cast in billing order.
    pub cast: Vec<CastMember>,
    /// Original language (English name).
    pub language: Option<String>,
    /// TMDB keywords (shown as tags), ", "-joined.
    pub keywords: Option<String>,
    /// IMDb id ("tt0113277"), once known.
    pub imdb_id: Option<String>,
    /// Rotten Tomatoes Tomatometer, percent (needs an OMDb key).
    pub rt_score: Option<u8>,
    /// IMDb user rating out of 10.
    pub imdb_rating: Option<f64>,
    /// Metacritic score, 0–100.
    pub metascore: Option<u8>,
    /// Marked as a favorite.
    pub favorite: bool,
    /// Playlists this movie is in: (id, name).
    pub playlists: Vec<(i64, String)>,
}

/// Everything the show page shows.
#[derive(Debug, Clone)]
pub struct ShowDetail {
    /// Row id.
    pub id: i64,
    /// Display title.
    pub title: String,
    /// Title in the original language, when it differs.
    pub original_title: Option<String>,
    /// Release / first-air year.
    pub year: Option<u16>,
    /// Plot summary.
    pub overview: Option<String>,
    /// TMDB status ("Returning Series", "Ended"…).
    pub status: Option<String>,
    /// Genres, ", "-joined.
    pub genres: Option<String>,
    /// TMDB user rating out of 10.
    pub rating: Option<f64>,
    /// First air date, `YYYY-MM-DD`.
    pub first_air_date: Option<String>,
    /// TMDB id, once known.
    pub tmdb_id: Option<u32>,
    /// `unmatched`, `matched`, `manual` or `failed`.
    pub match_state: String,
    /// Image-cache stem of the poster (see `images`).
    pub poster_cache: Option<String>,
    /// Image-cache stem of the backdrop.
    pub fanart_cache: Option<String>,
    /// Seasons, specials first.
    pub seasons: Vec<SeasonDetail>,
    /// Marked as a favorite.
    pub favorite: bool,
}

/// A season with its present episodes.
#[derive(Debug, Clone)]
pub struct SeasonDetail {
    /// Season or episode number (season 0 = specials).
    pub number: u32,
    /// Display title.
    pub title: Option<String>,
    /// Plot summary.
    pub overview: Option<String>,
    /// Image-cache stem of the poster (see `images`).
    pub poster_cache: Option<String>,
    /// Episodes, in order.
    pub episodes: Vec<EpisodeDetail>,
}

/// An episode with its files and watch state.
#[derive(Debug, Clone)]
pub struct EpisodeDetail {
    /// Row id.
    pub id: i64,
    /// Season or episode number (season 0 = specials).
    pub number: u32,
    /// Display title.
    pub title: Option<String>,
    /// Plot summary.
    pub overview: Option<String>,
    /// Air date, `YYYY-MM-DD`.
    pub air_date: Option<String>,
    /// Runtime in minutes.
    pub runtime_min: Option<u32>,
    /// Image-cache stem of the episode still.
    pub still_cache: Option<String>,
    /// Files, largest first.
    pub files: Vec<FileRow>,
    /// Resume / watched state.
    pub watch: Option<WatchState>,
}
