//! Plain row types returned by library queries.

/// Resume position / watched flag of one item (see `db::watch`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WatchState {
    pub position: f64,
    pub duration: Option<f64>,
    pub watched: bool,
    pub last_played: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct MovieRow {
    pub id: i64,
    pub title: String,
    pub year: Option<u16>,
    pub tmdb_id: Option<u32>,
    pub match_state: String,
    pub file_count: i64,
    pub poster_path: Option<String>,
    /// Image-cache stem (see `images`).
    pub poster_cache: Option<String>,
    pub watched: bool,
    /// 0..1 when partially watched.
    pub progress: Option<f32>,
    pub original_title: Option<String>,
    pub genres: Option<String>,
    pub rating: Option<f64>,
    /// Newest file's `added_at` (unix seconds).
    pub added_at: i64,
    pub favorite: bool,
    pub certification: Option<String>,
    /// ", "-joined TMDB keywords.
    pub keywords: Option<String>,
    /// Directors and top-billed cast, ", "-joined (for search).
    pub people: Option<String>,
    pub rt_score: Option<u8>,
}

#[derive(Debug, Clone)]
pub struct ShowRow {
    pub id: i64,
    pub title: String,
    pub year: Option<u16>,
    pub tmdb_id: Option<u32>,
    pub match_state: String,
    pub season_count: i64,
    pub episode_count: i64,
    pub poster_path: Option<String>,
    pub poster_cache: Option<String>,
    pub unwatched_count: i64,
    /// Episodes with a resume point (started, not finished).
    pub in_progress_count: i64,
    pub original_title: Option<String>,
    pub genres: Option<String>,
    pub rating: Option<f64>,
    /// Newest episode file's `added_at` (unix seconds).
    pub added_at: i64,
    pub favorite: bool,
}

#[derive(Debug, Clone)]
pub struct EpisodeRow {
    pub show_id: i64,
    pub season: u32,
    pub episode: u32,
    pub title: Option<String>,
    pub file_count: i64,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub movies: i64,
    pub shows: i64,
    pub seasons: i64,
    pub episodes: i64,
    pub files: i64,
    pub missing_files: i64,
    pub unknown_files: i64,
    pub unmatched_movies: i64,
    pub unmatched_shows: i64,
}

#[derive(Debug, Clone)]
pub struct FileRow {
    pub id: i64,
    pub path: String,
    pub size: i64,
    /// What ffprobe found (None until the file has been probed).
    pub media: Option<crate::quality::MediaInfo>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CastMember {
    pub name: String,
    pub character: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PlaylistRow {
    pub id: i64,
    pub name: String,
    pub count: i64,
    /// Posters of the first few movies, for a collage.
    pub posters: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PlaylistDetail {
    pub id: i64,
    pub name: String,
    /// Movies in playlist order.
    pub items: Vec<PlaylistItem>,
}

#[derive(Debug, Clone)]
pub struct PlaylistItem {
    pub movie_id: i64,
    pub title: String,
    pub year: Option<u16>,
    pub runtime_min: Option<u32>,
    pub poster_cache: Option<String>,
    /// Largest present file (None if every file is missing).
    pub file_id: Option<i64>,
    pub watched: bool,
}

#[derive(Debug, Clone)]
pub struct MovieDetail {
    pub id: i64,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<u16>,
    pub tagline: Option<String>,
    pub overview: Option<String>,
    pub runtime_min: Option<u32>,
    pub genres: Option<String>,
    pub rating: Option<f64>,
    pub release_date: Option<String>,
    pub tmdb_id: Option<u32>,
    pub match_state: String,
    pub poster_cache: Option<String>,
    pub fanart_cache: Option<String>,
    pub files: Vec<FileRow>,
    pub watch: Option<WatchState>,
    pub certification: Option<String>,
    pub directors: Option<String>,
    pub writers: Option<String>,
    pub studios: Option<String>,
    pub cast: Vec<CastMember>,
    pub language: Option<String>,
    pub keywords: Option<String>,
    pub imdb_id: Option<String>,
    pub rt_score: Option<u8>,
    pub imdb_rating: Option<f64>,
    pub metascore: Option<u8>,
    pub favorite: bool,
    /// Playlists this movie is in: (id, name).
    pub playlists: Vec<(i64, String)>,
}

#[derive(Debug, Clone)]
pub struct ShowDetail {
    pub id: i64,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<u16>,
    pub overview: Option<String>,
    pub status: Option<String>,
    pub genres: Option<String>,
    pub rating: Option<f64>,
    pub first_air_date: Option<String>,
    pub tmdb_id: Option<u32>,
    pub match_state: String,
    pub poster_cache: Option<String>,
    pub fanart_cache: Option<String>,
    pub seasons: Vec<SeasonDetail>,
    pub favorite: bool,
}

#[derive(Debug, Clone)]
pub struct SeasonDetail {
    pub number: u32,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub poster_cache: Option<String>,
    pub episodes: Vec<EpisodeDetail>,
}

#[derive(Debug, Clone)]
pub struct EpisodeDetail {
    pub id: i64,
    pub number: u32,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub runtime_min: Option<u32>,
    pub still_cache: Option<String>,
    pub files: Vec<FileRow>,
    pub watch: Option<WatchState>,
}
