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
