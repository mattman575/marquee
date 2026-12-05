//! Plain row types returned by library queries.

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
}
