//! DB side of TMDB matching: which rows need the network, and writing results back.
//! The network code (marquee-meta) only ever sees these plain structs.

use rusqlite::{Connection, OptionalExtension, params};

use super::queries::{find_or_create_episode, find_or_create_season, format_cast, now};
use crate::Result;
use crate::model::CastMember;
use crate::parse::clean::sort_key;

// ---------------------------------------------------------------- jobs

/// An item's id at a metadata provider other than TMDB (e.g. `anilist:21`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExternalRef {
    /// Provider name (a plugin's provider name).
    pub provider: String,
    /// The item's id there.
    pub id: String,
}

impl std::fmt::Display for ExternalRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.provider, self.id)
    }
}

fn external_ref(provider: Option<String>, id: Option<String>) -> Option<ExternalRef> {
    match (provider, id) {
        (Some(provider), Some(id)) if provider != "tmdb" => Some(ExternalRef { provider, id }),
        _ => None,
    }
}

/// A movie that needs the network (see `pending_movies`).
#[derive(Debug, Clone)]
pub struct MovieJob {
    /// Row id.
    pub id: i64,
    /// Display title.
    pub title: String,
    /// Release / first-air year.
    pub year: Option<u16>,
    /// TMDB id, once known.
    pub tmdb_id: Option<u32>,
    /// IMDb id ("tt0113277"), once known.
    pub imdb_id: Option<String>,
    /// Local poster sidecar, if the folder has one.
    pub local_poster: Option<String>,
    /// Local fanart sidecar, if the folder has one.
    pub local_fanart: Option<String>,
    /// Already matched: only the newer details (credits, ratings…) are missing.
    pub matched: bool,
    /// Matched, but credits / certification / keywords were never fetched.
    pub needs_details: bool,
    /// A present file of the movie (the largest), for providers that look at paths.
    pub path: Option<String>,
    /// Matched by a plugin provider: its id there.
    pub source: Option<ExternalRef>,
}

/// A show that needs the network (see `pending_shows`).
#[derive(Debug, Clone)]
pub struct ShowJob {
    /// Row id.
    pub id: i64,
    /// Display title.
    pub title: String,
    /// Release / first-air year.
    pub year: Option<u16>,
    /// TMDB id, once known.
    pub tmdb_id: Option<u32>,
    /// IMDb id ("tt0113277"), once known.
    pub imdb_id: Option<String>,
    /// Local poster sidecar, if the folder has one.
    pub local_poster: Option<String>,
    /// Local fanart sidecar, if the folder has one.
    pub local_fanart: Option<String>,
    /// Fetch show details (+ show art). False when only new episodes need metadata.
    pub fetch_details: bool,
    /// Local seasons to fetch, each with the episode numbers we have files for.
    pub seasons: Vec<(u32, Vec<u32>)>,
    /// The show's folder (or one of its files), for providers that look at paths.
    pub path: Option<String>,
    /// Matched by a plugin provider: its id there.
    pub source: Option<ExternalRef>,
}

/// Movies that need the network and have at least one present file: unmatched
/// ones (and failed ones if asked), and matched ones still missing the details
/// added later (credits, certification, keywords) or, with an OMDb key
/// (`ratings`), their Rotten Tomatoes / IMDb / Metacritic scores.
pub fn pending_movies(conn: &Connection, retry_failed: bool, ratings: bool) -> Result<Vec<MovieJob>> {
    let mut stmt = conn.prepare(
        "SELECT id, title, year, tmdb_id, imdb_id, poster_path, fanart_path,
                match_state IN ('matched', 'manual'), details_fetched_at IS NULL,
                (SELECT f.path FROM files f WHERE f.movie_id = m.id AND f.missing = 0 ORDER BY f.size DESC LIMIT 1),
                m.source, (SELECT x.external_id FROM external_ids x WHERE x.item_kind = 'movie' AND x.item_id = m.id AND x.provider = m.source)
         FROM movies m
         WHERE (match_state = 'unmatched' OR (?1 AND match_state = 'failed')
                OR (match_state IN ('matched', 'manual') AND tmdb_id IS NOT NULL
                    AND (details_fetched_at IS NULL
                         OR (?2 AND ratings_fetched_at IS NULL AND imdb_id IS NOT NULL))))
           AND EXISTS (SELECT 1 FROM files f WHERE f.movie_id = m.id AND f.missing = 0)
         ORDER BY sort_title",
    )?;
    let rows = stmt.query_map(params![retry_failed, ratings], |r| {
        Ok(MovieJob {
            id: r.get(0)?,
            title: r.get(1)?,
            year: r.get::<_, Option<i64>>(2)?.and_then(|y| u16::try_from(y).ok()),
            tmdb_id: r.get::<_, Option<i64>>(3)?.and_then(|t| u32::try_from(t).ok()),
            imdb_id: r.get(4)?,
            local_poster: r.get(5)?,
            local_fanart: r.get(6)?,
            matched: r.get(7)?,
            needs_details: r.get(8)?,
            path: r.get(9)?,
            source: external_ref(r.get(10)?, r.get(11)?),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn show_seasons(conn: &Connection, show_id: i64, only_unfetched: bool) -> Result<Vec<(u32, Vec<u32>)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT se.season_number, e.episode_number FROM seasons se
         JOIN episodes e ON e.season_id = se.id
         WHERE se.show_id = ?1 AND (NOT ?2 OR e.fetched_at IS NULL)
           AND EXISTS (SELECT 1 FROM file_episodes fe JOIN files f ON f.id = fe.file_id
                       WHERE fe.episode_id = e.id AND f.missing = 0)
         ORDER BY se.season_number, e.episode_number",
    )?;
    let mut out: Vec<(u32, Vec<u32>)> = Vec::new();
    let rows = stmt.query_map(params![show_id, only_unfetched], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?)))?;
    for row in rows {
        let (s, e) = row?;
        match out.last_mut() {
            Some((last, eps)) if *last == s => eps.push(e),
            _ => out.push((s, vec![e])),
        }
    }
    Ok(out)
}

fn show_job_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ShowJob> {
    Ok(ShowJob {
        id: r.get(0)?,
        title: r.get(1)?,
        year: r.get::<_, Option<i64>>(2)?.and_then(|y| u16::try_from(y).ok()),
        tmdb_id: r.get::<_, Option<i64>>(3)?.and_then(|t| u32::try_from(t).ok()),
        imdb_id: r.get(4)?,
        local_poster: r.get(5)?,
        local_fanart: r.get(6)?,
        fetch_details: true,
        seasons: Vec::new(),
        path: r.get(7)?,
        source: external_ref(r.get(8)?, r.get(9)?),
    })
}

const SHOW_COLS: &str = "id, title, year, tmdb_id, imdb_id, poster_path, fanart_path,
    COALESCE(folder_path, (SELECT f.path FROM seasons se JOIN episodes e ON e.season_id = se.id
                           JOIN file_episodes fe ON fe.episode_id = e.id JOIN files f ON f.id = fe.file_id
                           WHERE se.show_id = sh.id AND f.missing = 0 LIMIT 1)),
    source, (SELECT x.external_id FROM external_ids x WHERE x.item_kind = 'show' AND x.item_id = sh.id
             AND x.provider = sh.source)";

/// Unmatched shows (full match), plus matched shows with episodes that have no
/// TMDB metadata yet (season fetch only).
pub fn pending_shows(conn: &Connection, retry_failed: bool) -> Result<Vec<ShowJob>> {
    let mut jobs: Vec<ShowJob> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT {SHOW_COLS} FROM shows sh
             WHERE match_state = 'unmatched' OR (?1 AND match_state = 'failed') ORDER BY sort_title"
        ))?;
        let rows = stmt.query_map([retry_failed], show_job_from_row)?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for job in &mut jobs {
        job.seasons = show_seasons(conn, job.id, false)?;
    }
    jobs.retain(|j| !j.seasons.is_empty());

    let mut stmt = conn.prepare(&format!(
        "SELECT {SHOW_COLS} FROM shows sh
         WHERE match_state IN ('matched', 'manual') AND (tmdb_id IS NOT NULL OR source != 'tmdb')
           AND EXISTS (SELECT 1 FROM seasons se JOIN episodes e ON e.season_id = se.id
                       WHERE se.show_id = sh.id AND e.fetched_at IS NULL)
         ORDER BY sort_title"
    ))?;
    let more: Vec<ShowJob> = stmt.query_map([], show_job_from_row)?.collect::<rusqlite::Result<_>>()?;
    for mut job in more {
        job.fetch_details = false;
        job.seasons = show_seasons(conn, job.id, true)?;
        if !job.seasons.is_empty() {
            jobs.push(job);
        }
    }
    Ok(jobs)
}

/// Matched shows to refresh. Without `all`, only ongoing ones (TMDB status
/// "Returning Series" / "In Production" / "Planned" / "Pilot").
pub fn refreshable_shows(conn: &Connection, title_filter: Option<&str>, all: bool) -> Result<Vec<ShowJob>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {SHOW_COLS} FROM shows sh
         WHERE match_state IN ('matched', 'manual') AND (tmdb_id IS NOT NULL OR source != 'tmdb')
           AND (?1 OR status IS NULL OR status IN ('Returning Series', 'In Production', 'Planned', 'Pilot'))
           AND (?2 IS NULL OR title LIKE '%' || ?2 || '%')
         ORDER BY sort_title"
    ))?;
    let mut jobs: Vec<ShowJob> = stmt
        .query_map(params![all || title_filter.is_some(), title_filter], show_job_from_row)?
        .collect::<rusqlite::Result<_>>()?;
    for job in &mut jobs {
        job.seasons = show_seasons(conn, job.id, false)?;
    }
    Ok(jobs)
}

/// Job for re-matching one movie (manual fix), whatever its current state.
pub fn movie_job(conn: &Connection, id: i64) -> Result<Option<MovieJob>> {
    Ok(conn
        .query_row(
            "SELECT id, title, year, tmdb_id, imdb_id, poster_path, fanart_path, (SELECT f.path FROM files f WHERE f.movie_id = m.id AND f.missing = 0 ORDER BY f.size DESC LIMIT 1), m.source, (SELECT x.external_id FROM external_ids x WHERE x.item_kind = 'movie' AND x.item_id = m.id AND x.provider = m.source)
             FROM movies m WHERE id = ?1",
            [id],
            |r| {
                Ok(MovieJob {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    year: r.get::<_, Option<i64>>(2)?.and_then(|y| u16::try_from(y).ok()),
                    tmdb_id: r.get::<_, Option<i64>>(3)?.and_then(|t| u32::try_from(t).ok()),
                    imdb_id: r.get(4)?,
                    local_poster: r.get(5)?,
                    local_fanart: r.get(6)?,
                    matched: false,
                    needs_details: true,
                    path: r.get(7)?,
                    source: external_ref(r.get(8)?, r.get(9)?),
                })
            },
        )
        .optional()?)
}

/// Job for re-matching one show: details plus every local season.
pub fn show_job(conn: &Connection, id: i64) -> Result<Option<ShowJob>> {
    let job = conn
        .query_row(&format!("SELECT {SHOW_COLS} FROM shows sh WHERE id = ?1"), [id], show_job_from_row)
        .optional()?;
    let Some(mut job) = job else { return Ok(None) };
    job.seasons = show_seasons(conn, id, false)?;
    Ok(Some(job))
}

/// A movie or show found by title (see `find_items`).
#[derive(Debug, Clone, PartialEq)]
pub struct ItemRef {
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
}

/// Movies (`shows = false`) or shows whose title matches `query`: exact
/// (case-insensitive) matches if there are any, else substring matches.
pub fn find_items(conn: &Connection, shows: bool, query: &str) -> Result<Vec<ItemRef>> {
    let table = if shows { "shows" } else { "movies" };
    let mut stmt = conn.prepare(&format!(
        "SELECT id, title, year, tmdb_id, match_state, title = ?1 COLLATE NOCASE FROM {table}
         WHERE title LIKE '%' || ?1 || '%' OR original_title LIKE '%' || ?1 || '%'
         ORDER BY sort_title, year"
    ))?;
    let rows: Vec<(ItemRef, bool)> = stmt
        .query_map([query.trim()], |r| {
            Ok((
                ItemRef {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    year: r.get::<_, Option<i64>>(2)?.and_then(|y| u16::try_from(y).ok()),
                    tmdb_id: r.get::<_, Option<i64>>(3)?.and_then(|t| u32::try_from(t).ok()),
                    match_state: r.get(4)?,
                },
                r.get(5)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let exact: Vec<ItemRef> = rows.iter().filter(|(_, e)| *e).map(|(i, _)| i.clone()).collect();
    Ok(if exact.is_empty() { rows.into_iter().map(|(i, _)| i).collect() } else { exact })
}

// ---------------------------------------------------------------- results

/// Everything a metadata lookup (TMDB, a plugin provider, OMDb) gives for a movie.
#[derive(Debug, Clone, Default)]
pub struct MovieMeta {
    /// TMDB id (None for an item only a plugin provider knows).
    pub tmdb_id: Option<u32>,
    /// Set when a plugin provider matched the item (its metadata wins).
    pub source: Option<ExternalRef>,
    /// Display title.
    pub title: String,
    /// Title in the original language, when it differs.
    pub original_title: Option<String>,
    /// Release / first-air year.
    pub year: Option<u16>,
    /// Plot summary.
    pub overview: Option<String>,
    /// Marketing tagline.
    pub tagline: Option<String>,
    /// Runtime in minutes.
    pub runtime_min: Option<u32>,
    /// Genres, ", "-joined.
    pub genres: Option<String>,
    /// TMDB user rating out of 10.
    pub rating: Option<f64>,
    /// Release date, `YYYY-MM-DD`.
    pub release_date: Option<String>,
    /// IMDb id ("tt0113277"), once known.
    pub imdb_id: Option<String>,
    /// TMDB image path of the poster ("/abc.jpg").
    pub tmdb_poster: Option<String>,
    /// TMDB image path of the backdrop.
    pub tmdb_fanart: Option<String>,
    /// "PG-13" (for the configured country).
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
    /// From OMDb. None = not asked (no key, or a network error: ask again next time);
    /// Some with all fields None = asked, OMDb has nothing.
    pub ratings: Option<MovieRatings>,
}

/// Critic and audience scores from OMDb.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MovieRatings {
    /// Rotten Tomatoes Tomatometer, percent.
    pub rt_score: Option<u8>,
    /// IMDb user rating out of 10.
    pub imdb_rating: Option<f64>,
    /// Metacritic score, 0–100.
    pub metascore: Option<u8>,
    /// MPAA rating as OMDb has it; used when TMDB has no certification.
    pub rated: Option<String>,
}

/// Everything a metadata lookup (TMDB or a plugin provider) gives for a show.
#[derive(Debug, Clone, Default)]
pub struct ShowMeta {
    /// TMDB id (None for an item only a plugin provider knows).
    pub tmdb_id: Option<u32>,
    /// Set when a plugin provider matched the item (its metadata wins).
    pub source: Option<ExternalRef>,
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
    /// IMDb id ("tt0113277"), once known.
    pub imdb_id: Option<String>,
    /// TMDB image path of the poster ("/abc.jpg").
    pub tmdb_poster: Option<String>,
    /// TMDB image path of the backdrop.
    pub tmdb_fanart: Option<String>,
}

/// TMDB metadata for one season.
#[derive(Debug, Clone, Default)]
pub struct SeasonMeta {
    /// Season or episode number (season 0 = specials).
    pub number: u32,
    /// Display title.
    pub title: Option<String>,
    /// Plot summary.
    pub overview: Option<String>,
    /// Air date, `YYYY-MM-DD`.
    pub air_date: Option<String>,
    /// TMDB image path of the poster ("/abc.jpg").
    pub tmdb_poster: Option<String>,
    /// Image-cache stem of the poster (see `images`).
    pub poster_cache: Option<String>,
    /// Episodes, in order.
    pub episodes: Vec<EpisodeMeta>,
}

/// TMDB metadata for one episode.
#[derive(Debug, Clone, Default)]
pub struct EpisodeMeta {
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
    /// TMDB image path of the episode still.
    pub tmdb_still: Option<String>,
    /// Image-cache stem of the episode still.
    pub still_cache: Option<String>,
}

/// Image-cache stems written for an item (None = nothing new).
#[derive(Debug, Clone, Default)]
pub struct ArtCache {
    /// Cached poster stem.
    pub poster: Option<String>,
    /// Cached backdrop stem.
    pub fanart: Option<String>,
}

/// Write a successful movie match. If another row already has this tmdb_id
/// (two versions parsed differently), this row is merged into it.
/// Returns the surviving row id.
pub fn apply_movie_match(conn: &Connection, id: i64, m: &MovieMeta, art: &ArtCache) -> Result<i64> {
    let target = match same_item(conn, "movie", id, m.tmdb_id, m.source.as_ref())? {
        Some(keep) => {
            merge_movie(conn, id, keep)?;
            keep
        }
        None => id,
    };
    conn.execute(
        "UPDATE movies SET
            tmdb_id = ?2, title = ?3, sort_title = ?4, original_title = ?5, year = ?6,
            overview = ?7, tagline = ?8, runtime_min = ?9, genres = ?10, rating = ?11,
            release_date = ?12, imdb_id = COALESCE(?13, imdb_id),
            tmdb_poster = ?14, tmdb_fanart = ?15,
            poster_cache = COALESCE(?16, poster_cache), fanart_cache = COALESCE(?17, fanart_cache),
            match_state = CASE WHEN match_state = 'manual' THEN 'manual' ELSE 'matched' END,
            match_attempted_at = ?18, match_error = NULL,
            certification = ?19, directors = ?20, writers = ?21, studios = ?22, cast_list = ?23,
            language = ?24, keywords = ?25, details_fetched_at = ?18, source = ?26
         WHERE id = ?1",
        params![
            target,
            m.tmdb_id,
            m.title,
            sort_key(&m.title),
            m.original_title,
            m.year,
            m.overview,
            m.tagline,
            m.runtime_min,
            m.genres,
            m.rating,
            m.release_date,
            m.imdb_id,
            m.tmdb_poster,
            m.tmdb_fanart,
            art.poster,
            art.fanart,
            now(),
            m.certification,
            m.directors,
            m.writers,
            m.studios,
            format_cast(&m.cast),
            m.language,
            m.keywords,
            m.source.as_ref().map_or("tmdb", |s| s.provider.as_str())
        ],
    )?;
    set_external_ids(conn, "movie", target, m.tmdb_id, m.source.as_ref())?;
    if let Some(r) = &m.ratings {
        apply_movie_ratings(conn, target, r)?;
    }
    Ok(target)
}

/// OMDb scores (asked once per movie; an empty answer is remembered too).
pub fn apply_movie_ratings(conn: &Connection, id: i64, r: &MovieRatings) -> Result<()> {
    conn.execute(
        "UPDATE movies SET rt_score = ?2, imdb_rating = ?3, metascore = ?4, ratings_fetched_at = ?5,
            certification = COALESCE(certification, ?6)
         WHERE id = ?1",
        params![id, r.rt_score, r.imdb_rating, r.metascore, now(), r.rated],
    )?;
    Ok(())
}

/// `state` is 'failed' (nothing matched: don't retry automatically) or
/// 'unmatched' (transient error: retry next run).
pub fn record_movie_failure(conn: &Connection, id: i64, state: &str, error: &str, art: &ArtCache) -> Result<()> {
    conn.execute(
        "UPDATE movies SET match_state = ?2, match_error = ?3, match_attempted_at = ?4,
            poster_cache = COALESCE(?5, poster_cache), fanart_cache = COALESCE(?6, fanart_cache)
         WHERE id = ?1",
        params![id, state, error, now(), art.poster, art.fanart],
    )?;
    Ok(())
}

/// Show version of `record_movie_failure`.
pub fn record_show_failure(conn: &Connection, id: i64, state: &str, error: &str, art: &ArtCache) -> Result<()> {
    conn.execute(
        "UPDATE shows SET match_state = ?2, match_error = ?3, match_attempted_at = ?4,
            poster_cache = COALESCE(?5, poster_cache), fanart_cache = COALESCE(?6, fanart_cache)
         WHERE id = ?1",
        params![id, state, error, now(), art.poster, art.fanart],
    )?;
    Ok(())
}

/// Write show details (if fetched) and season/episode metadata. Returns the surviving row id.
pub fn apply_show_match(
    conn: &Connection,
    id: i64,
    show: Option<&ShowMeta>,
    art: &ArtCache,
    seasons: &[SeasonMeta],
    fetched_seasons: &[u32],
) -> Result<i64> {
    let mut target = id;
    if let Some(m) = show {
        if let Some(keep) = same_item(conn, "show", id, m.tmdb_id, m.source.as_ref())? {
            merge_show(conn, id, keep)?;
            target = keep;
        }
        conn.execute(
            "UPDATE shows SET
                tmdb_id = ?2, title = ?3, sort_title = ?4, original_title = ?5, year = ?6,
                overview = ?7, status = ?8, genres = ?9, rating = ?10, first_air_date = ?11,
                imdb_id = COALESCE(?12, imdb_id), tmdb_poster = ?13, tmdb_fanart = ?14,
                poster_cache = COALESCE(?15, poster_cache), fanart_cache = COALESCE(?16, fanart_cache),
                match_state = CASE WHEN match_state = 'manual' THEN 'manual' ELSE 'matched' END,
                match_attempted_at = ?17, match_error = NULL, last_refreshed = ?17, source = ?18
             WHERE id = ?1",
            params![
                target,
                m.tmdb_id,
                m.title,
                sort_key(&m.title),
                m.original_title,
                m.year,
                m.overview,
                m.status,
                m.genres,
                m.rating,
                m.first_air_date,
                m.imdb_id,
                m.tmdb_poster,
                m.tmdb_fanart,
                art.poster,
                art.fanart,
                now(),
                m.source.as_ref().map_or("tmdb", |s| s.provider.as_str())
            ],
        )?;
        set_external_ids(conn, "show", target, m.tmdb_id, m.source.as_ref())?;
    }

    let mut upd_season = conn.prepare_cached(
        "UPDATE seasons SET title = ?3, overview = ?4, air_date = ?5, tmdb_poster = ?6,
            poster_cache = COALESCE(?7, poster_cache)
         WHERE show_id = ?1 AND season_number = ?2 RETURNING id",
    )?;
    let mut upd_ep = conn.prepare_cached(
        "UPDATE episodes SET title = ?3, overview = ?4, air_date = ?5, runtime_min = ?6,
            tmdb_still = ?7, still_cache = COALESCE(?8, still_cache), fetched_at = ?9
         WHERE season_id = ?1 AND episode_number = ?2",
    )?;
    for s in seasons {
        let season_id: Option<i64> = upd_season
            .query_row(params![target, s.number, s.title, s.overview, s.air_date, s.tmdb_poster, s.poster_cache], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(season_id) = season_id else { continue };
        for e in &s.episodes {
            upd_ep.execute(params![
                season_id,
                e.number,
                e.title,
                e.overview,
                e.air_date,
                e.runtime_min,
                e.tmdb_still,
                e.still_cache,
                now()
            ])?;
        }
    }
    // Episodes TMDB doesn't know (or seasons it 404'd) are marked fetched too,
    // so they don't trigger a network request on every run.
    let mut mark = conn.prepare_cached(
        "UPDATE episodes SET fetched_at = ?3 WHERE fetched_at IS NULL AND season_id =
            (SELECT id FROM seasons WHERE show_id = ?1 AND season_number = ?2)",
    )?;
    for n in fetched_seasons {
        mark.execute(params![target, n, now()])?;
    }
    Ok(target)
}

/// Another row that is already this item: same TMDB id, or same plugin-provider id.
fn same_item(
    conn: &Connection,
    kind: &str,
    id: i64,
    tmdb_id: Option<u32>,
    source: Option<&ExternalRef>,
) -> Result<Option<i64>> {
    let table = if kind == "movie" { "movies" } else { "shows" };
    if let Some(t) = tmdb_id
        && let Some(other) = conn
            .query_row(&format!("SELECT id FROM {table} WHERE tmdb_id = ?1 AND id != ?2"), params![t, id], |r| r.get(0))
            .optional()?
    {
        return Ok(Some(other));
    }
    if let Some(s) = source {
        return Ok(conn
            .query_row(
                "SELECT item_id FROM external_ids
                 WHERE item_kind = ?1 AND provider = ?2 AND external_id = ?3 AND item_id != ?4",
                params![kind, s.provider, s.id, id],
                |r| r.get(0),
            )
            .optional()?);
    }
    Ok(None)
}

/// Record the TMDB id (mirrors the `tmdb_id` column) and the plugin-provider id.
fn set_external_ids(
    conn: &Connection,
    kind: &str,
    id: i64,
    tmdb_id: Option<u32>,
    source: Option<&ExternalRef>,
) -> Result<()> {
    let mut put = conn.prepare_cached(
        "INSERT INTO external_ids (item_kind, item_id, provider, external_id) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (item_kind, item_id, provider) DO UPDATE SET external_id = excluded.external_id",
    )?;
    match tmdb_id {
        Some(t) => {
            put.execute(params![kind, id, "tmdb", t.to_string()])?;
        }
        None => {
            conn.execute(
                "DELETE FROM external_ids WHERE item_kind = ?1 AND item_id = ?2 AND provider = 'tmdb'",
                params![kind, id],
            )?;
        }
    }
    if let Some(s) = source {
        put.execute(params![kind, id, s.provider, s.id])?;
    }
    Ok(())
}

/// Every provider id of an item: `[("tmdb", "949"), ("anilist", "21")]`.
pub fn external_ids(conn: &Connection, kind: &str, id: i64) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT provider, external_id FROM external_ids WHERE item_kind = ?1 AND item_id = ?2 ORDER BY provider",
    )?;
    let rows = stmt.query_map(params![kind, id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// ---------------------------------------------------------------- manual fixes

/// Replace a movie's match with a user-chosen one. Old TMDB data and art are
/// dropped first so nothing of the wrong match survives; the row is marked
/// 'manual'. Merges into another row that already has `m.tmdb_id`.
/// Returns the surviving row id.
pub fn rematch_movie(conn: &Connection, id: i64, m: &MovieMeta, art: &ArtCache) -> Result<i64> {
    conn.execute(
        "UPDATE movies SET tmdb_id = NULL, poster_cache = NULL, fanart_cache = NULL,
            tagline = NULL, original_title = NULL, match_state = 'manual',
            imdb_id = NULL, certification = NULL, rt_score = NULL, imdb_rating = NULL, metascore = NULL,
            ratings_fetched_at = NULL
         WHERE id = ?1",
        [id],
    )?;
    conn.execute("DELETE FROM external_ids WHERE item_kind = 'movie' AND item_id = ?1", [id])?;
    let target = apply_movie_match(conn, id, m, art)?;
    conn.execute("UPDATE movies SET match_state = 'manual' WHERE id = ?1", [target])?;
    Ok(target)
}

/// Show version of `rematch_movie`; season and episode metadata are reset too
/// (episodes the new show doesn't have end up untitled rather than wrong).
pub fn rematch_show(
    conn: &Connection,
    id: i64,
    m: &ShowMeta,
    art: &ArtCache,
    seasons: &[SeasonMeta],
    fetched_seasons: &[u32],
) -> Result<i64> {
    conn.execute(
        "UPDATE shows SET tmdb_id = NULL, poster_cache = NULL, fanart_cache = NULL,
            original_title = NULL, match_state = 'manual'
         WHERE id = ?1",
        [id],
    )?;
    conn.execute("DELETE FROM external_ids WHERE item_kind = 'show' AND item_id = ?1", [id])?;
    conn.execute(
        "UPDATE seasons SET title = NULL, overview = NULL, air_date = NULL, tmdb_poster = NULL,
            poster_cache = NULL WHERE show_id = ?1",
        [id],
    )?;
    conn.execute(
        "UPDATE episodes SET title = NULL, overview = NULL, air_date = NULL, runtime_min = NULL,
            tmdb_still = NULL, still_cache = NULL, fetched_at = NULL
         WHERE season_id IN (SELECT id FROM seasons WHERE show_id = ?1)",
        [id],
    )?;
    let target = apply_show_match(conn, id, Some(m), art, seasons, fetched_seasons)?;
    conn.execute("UPDATE shows SET match_state = 'manual' WHERE id = ?1", [target])?;
    Ok(target)
}

// ---------------------------------------------------------------- merging

/// Move files and watch state from movie `from` into `into`, then delete `from`.
/// If both have watch state, `into`'s wins.
pub fn merge_movie(conn: &Connection, from: i64, into: i64) -> Result<()> {
    conn.execute(
        "UPDATE OR IGNORE external_ids SET item_id = ?2 WHERE item_kind = 'movie' AND item_id = ?1",
        [from, into],
    )?;
    conn.execute(
        "UPDATE OR IGNORE user_tags SET item_id = ?2 WHERE item_kind = 'movie' AND item_id = ?1",
        [from, into],
    )?;
    conn.execute("UPDATE files SET movie_id = ?2 WHERE movie_id = ?1", [from, into])?;
    conn.execute("UPDATE OR IGNORE playlist_items SET movie_id = ?2 WHERE movie_id = ?1", [from, into])?;
    conn.execute(
        "UPDATE movies SET favorite = MAX(favorite, (SELECT favorite FROM movies WHERE id = ?1)) WHERE id = ?2",
        [from, into],
    )?;
    conn.execute("UPDATE OR IGNORE watch_state SET movie_id = ?2 WHERE movie_id = ?1", [from, into])?;
    conn.execute(
        "UPDATE movies SET
            poster_path = COALESCE(poster_path, (SELECT poster_path FROM movies WHERE id = ?1)),
            fanart_path = COALESCE(fanart_path, (SELECT fanart_path FROM movies WHERE id = ?1)),
            poster_cache = COALESCE(poster_cache, (SELECT poster_cache FROM movies WHERE id = ?1)),
            fanart_cache = COALESCE(fanart_cache, (SELECT fanart_cache FROM movies WHERE id = ?1))
         WHERE id = ?2",
        [from, into],
    )?;
    conn.execute("DELETE FROM movies WHERE id = ?1", [from])?;
    Ok(())
}

/// Move every season/episode/file link/watch state of show `from` into `into`.
pub fn merge_show(conn: &Connection, from: i64, into: i64) -> Result<()> {
    conn.execute(
        "UPDATE OR IGNORE external_ids SET item_id = ?2 WHERE item_kind = 'show' AND item_id = ?1",
        [from, into],
    )?;
    conn.execute(
        "UPDATE OR IGNORE user_tags SET item_id = ?2 WHERE item_kind = 'show' AND item_id = ?1",
        [from, into],
    )?;
    let eps: Vec<(i64, u32, u32, Option<String>)> = conn
        .prepare(
            "SELECT e.id, se.season_number, e.episode_number, e.title
             FROM episodes e JOIN seasons se ON se.id = e.season_id WHERE se.show_id = ?1",
        )?
        .query_map([from], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (from_ep, season, number, title) in eps {
        let season_id = find_or_create_season(conn, into, season)?;
        let into_ep = find_or_create_episode(conn, season_id, number, title.as_deref())?;
        conn.execute("UPDATE OR IGNORE file_episodes SET episode_id = ?2 WHERE episode_id = ?1", [from_ep, into_ep])?;
        conn.execute("UPDATE OR IGNORE watch_state SET episode_id = ?2 WHERE episode_id = ?1", [from_ep, into_ep])?;
        conn.execute(
            "UPDATE OR IGNORE user_tags SET item_id = ?2 WHERE item_kind = 'episode' AND item_id = ?1",
            [from_ep, into_ep],
        )?;
    }
    conn.execute(
        "UPDATE shows SET
            folder_path = COALESCE(folder_path, (SELECT folder_path FROM shows WHERE id = ?1)),
            poster_path = COALESCE(poster_path, (SELECT poster_path FROM shows WHERE id = ?1)),
            fanart_path = COALESCE(fanart_path, (SELECT fanart_path FROM shows WHERE id = ?1))
         WHERE id = ?2",
        [from, into],
    )?;
    // Cascades remove the old seasons/episodes and any links that were duplicates.
    conn.execute(
        "UPDATE shows SET favorite = MAX(favorite, (SELECT favorite FROM shows WHERE id = ?1)) WHERE id = ?2",
        [from, into],
    )?;
    conn.execute("DELETE FROM shows WHERE id = ?1", [from])?;
    Ok(())
}

// ---------------------------------------------------------------- reads

/// An item TMDB matching could not resolve (or has not tried yet).
#[derive(Debug, Clone)]
pub struct UnmatchedRow {
    /// "movie" or "show".
    pub kind: &'static str,
    /// Display title.
    pub title: String,
    /// Release / first-air year.
    pub year: Option<u16>,
    /// Match state.
    pub state: String,
    /// Last matching error, if any.
    pub error: Option<String>,
}

/// Unmatched and failed movies and shows, with their last error.
pub fn list_unmatched(conn: &Connection) -> Result<Vec<UnmatchedRow>> {
    let mut stmt = conn.prepare(
        "SELECT 'movie', title, year, match_state, match_error, sort_title FROM movies m
           WHERE match_state IN ('unmatched', 'failed')
             AND EXISTS (SELECT 1 FROM files f WHERE f.movie_id = m.id AND f.missing = 0)
         UNION ALL
         SELECT 'show', title, year, match_state, match_error, sort_title FROM shows
           WHERE match_state IN ('unmatched', 'failed')
         ORDER BY 1, 6",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(UnmatchedRow {
            kind: if r.get::<_, String>(0)? == "movie" { "movie" } else { "show" },
            title: r.get(1)?,
            year: r.get::<_, Option<i64>>(2)?.and_then(|y| u16::try_from(y).ok()),
            state: r.get(3)?,
            error: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::queries::{self, MovieRecord, ShowRecord};

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn external_ids_follow_matches_fixes_and_deletes() {
        let conn = crate::db::open_in_memory().unwrap();
        let rec = |t: &str| MovieRecord { title: t.into(), year: Some(2001), ..Default::default() };
        let id = queries::find_or_create_movie(&conn, &rec("Spirited Away")).unwrap();
        let src = ExternalRef { provider: "anilist".into(), id: "199".into() };
        let m = MovieMeta {
            tmdb_id: Some(129),
            source: Some(src.clone()),
            title: "Spirited Away".into(),
            ..Default::default()
        };
        apply_movie_match(&conn, id, &m, &ArtCache::default()).unwrap();
        assert_eq!(
            external_ids(&conn, "movie", id).unwrap(),
            vec![("anilist".into(), "199".into()), ("tmdb".into(), "129".into())]
        );
        assert_eq!(movie_job(&conn, id).unwrap().unwrap().source, Some(src));

        // A manual fix to a TMDB entry drops the plugin provider's id and source.
        let fixed = MovieMeta { tmdb_id: Some(130), title: "Other".into(), ..Default::default() };
        rematch_movie(&conn, id, &fixed, &ArtCache::default()).unwrap();
        assert_eq!(external_ids(&conn, "movie", id).unwrap(), vec![("tmdb".into(), "130".into())]);
        let source: String = conn.query_row("SELECT source FROM movies WHERE id = ?1", [id], |r| r.get(0)).unwrap();
        assert_eq!(source, "tmdb");

        conn.execute("DELETE FROM movies WHERE id = ?1", [id]).unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM external_ids"), 0);
    }

    #[test]
    fn movie_match_merges_duplicate_tmdb_rows() {
        let conn = crate::db::open_in_memory().unwrap();
        let a = queries::find_or_create_movie(
            &conn,
            &MovieRecord { title: "Se7en".into(), year: Some(1995), ..Default::default() },
        )
        .unwrap();
        let b = queries::find_or_create_movie(
            &conn,
            &MovieRecord { title: "Seven".into(), year: Some(1995), ..Default::default() },
        )
        .unwrap();
        assert_ne!(a, b);
        queries::upsert_file(&conn, "/m/a.mkv", 1, 1, "/m", Some(a)).unwrap();
        queries::upsert_file(&conn, "/m/b.mkv", 1, 1, "/m", Some(b)).unwrap();
        conn.execute("INSERT INTO watch_state (movie_id, position_s) VALUES (?1, 42)", [b]).unwrap();

        assert_eq!(pending_movies(&conn, false, false).unwrap().len(), 2);
        let meta = MovieMeta { tmdb_id: Some(807), title: "Se7en".into(), year: Some(1995), ..Default::default() };
        assert_eq!(apply_movie_match(&conn, a, &meta, &ArtCache::default()).unwrap(), a);
        assert_eq!(apply_movie_match(&conn, b, &meta, &ArtCache::default()).unwrap(), a);

        assert_eq!(count(&conn, "SELECT COUNT(*) FROM movies"), 1);
        assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM files WHERE movie_id = {a}")), 2);
        assert_eq!(count(&conn, &format!("SELECT COUNT(*) FROM watch_state WHERE movie_id = {a}")), 1);
        assert!(pending_movies(&conn, false, false).unwrap().is_empty());

        let d = queries::movie_detail(&conn, a).unwrap().unwrap();
        assert_eq!(d.tmdb_id, Some(807));
        assert_eq!(d.files.len(), 2);
        assert!(queries::movie_detail(&conn, 9999).unwrap().is_none());
    }

    #[test]
    fn movie_details_backfill_ratings_favorites_playlists() {
        let conn = crate::db::open_in_memory().unwrap();
        let rec = |t: &str| MovieRecord { title: t.into(), year: Some(1995), ..Default::default() };
        let heat = queries::find_or_create_movie(&conn, &rec("Heat")).unwrap();
        let dup = queries::find_or_create_movie(&conn, &rec("Heat 1995")).unwrap();
        queries::upsert_file(&conn, "/m/heat.mkv", 1, 1, "/m", Some(heat)).unwrap();
        queries::upsert_file(&conn, "/m/heat2.mkv", 1, 1, "/m", Some(dup)).unwrap();

        // Matched before credits existed: queued once for details, not re-matched.
        let mut meta = MovieMeta {
            tmdb_id: Some(949),
            title: "Heat".into(),
            imdb_id: Some("tt0113277".into()),
            ..Default::default()
        };
        apply_movie_match(&conn, heat, &meta, &ArtCache::default()).unwrap();
        conn.execute("UPDATE movies SET details_fetched_at = NULL", []).unwrap();
        let jobs = pending_movies(&conn, false, false).unwrap();
        let job = jobs.iter().find(|j| j.id == heat).unwrap();
        assert!(job.matched && job.needs_details);

        meta.certification = Some("R".into());
        meta.directors = Some("Michael Mann".into());
        meta.cast = vec![
            CastMember { name: "Al Pacino".into(), character: Some("Lt. Vincent Hanna".into()) },
            CastMember { name: "Robert De Niro".into(), character: None },
        ];
        meta.keywords = Some("heist, los angeles".into());
        apply_movie_match(&conn, heat, &meta, &ArtCache::default()).unwrap();
        assert!(pending_movies(&conn, false, false).unwrap().iter().all(|j| j.id != heat));

        // With an OMDb key the scores are still missing; that job needs no TMDB details.
        let jobs = pending_movies(&conn, false, true).unwrap();
        let job = jobs.iter().find(|j| j.id == heat).unwrap();
        assert!(job.matched && !job.needs_details);
        let r =
            MovieRatings { rt_score: Some(88), imdb_rating: Some(8.3), metascore: Some(76), rated: Some("PG".into()) };
        apply_movie_ratings(&conn, heat, &r).unwrap();
        assert!(pending_movies(&conn, false, true).unwrap().iter().all(|j| j.id != heat));

        queries::set_favorite(&conn, false, dup, true).unwrap();
        let pl = queries::create_playlist(&conn, "  Crime night ").unwrap();
        queries::add_to_playlist(&conn, pl, dup).unwrap();
        queries::add_to_playlist(&conn, pl, dup).unwrap(); // no duplicates
        assert!(queries::create_playlist(&conn, "   ").is_err());

        // The duplicate row merges into Heat: favorite and playlist membership come along.
        apply_movie_match(&conn, dup, &meta, &ArtCache::default()).unwrap();
        let d = queries::movie_detail(&conn, heat).unwrap().unwrap();
        assert_eq!(d.certification.as_deref(), Some("R"), "TMDB certification beats OMDb's");
        assert_eq!(d.rt_score, Some(88));
        assert_eq!(d.cast, meta.cast);
        assert!(d.favorite);
        assert_eq!(d.playlists, vec![(pl, "Crime night".to_owned())]);
        let row = queries::list_movies(&conn).unwrap().into_iter().find(|m| m.id == heat).unwrap();
        assert_eq!(row.people.as_deref(), Some("Michael Mann, Al Pacino, Robert De Niro"));

        let other = queries::find_or_create_movie(&conn, &rec("Ronin")).unwrap();
        queries::add_to_playlist(&conn, pl, other).unwrap();
        queries::move_in_playlist(&conn, pl, other, 0).unwrap();
        let p = queries::playlist_detail(&conn, pl).unwrap().unwrap();
        assert_eq!(p.items.iter().map(|i| i.movie_id).collect::<Vec<_>>(), vec![other, heat]);
        assert_eq!(p.items[0].file_id, None, "Ronin has no file");
        queries::remove_from_playlist(&conn, pl, other).unwrap();
        assert_eq!(queries::list_playlists(&conn).unwrap()[0].count, 1);
        queries::delete_playlist(&conn, pl).unwrap();
        assert!(queries::list_playlists(&conn).unwrap().is_empty());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM movies WHERE title = 'Heat'"), 1, "movies stay");
    }

    #[test]
    fn manual_rematch_replaces_wrong_match_and_sticks() {
        let conn = crate::db::open_in_memory().unwrap();
        let id = queries::find_or_create_movie(
            &conn,
            &MovieRecord { title: "Heat".into(), year: Some(1995), ..Default::default() },
        )
        .unwrap();
        queries::upsert_file(&conn, "/m/heat.mkv", 1, 1, "/m", Some(id)).unwrap();
        let wrong = MovieMeta {
            tmdb_id: Some(1),
            title: "Heat (1986)".into(),
            tagline: Some("x".into()),
            ..Default::default()
        };
        let art = ArtCache { poster: Some("movie/1_poster".into()), fanart: None };
        apply_movie_match(&conn, id, &wrong, &art).unwrap();

        let right = MovieMeta { tmdb_id: Some(949), title: "Heat".into(), year: Some(1995), ..Default::default() };
        assert_eq!(rematch_movie(&conn, id, &right, &ArtCache::default()).unwrap(), id);
        let d = queries::movie_detail(&conn, id).unwrap().unwrap();
        assert_eq!((d.tmdb_id, d.match_state.as_str(), d.poster_cache, d.tagline), (Some(949), "manual", None, None));
        assert!(pending_movies(&conn, true, false).unwrap().is_empty(), "manual matches are never auto-matched");

        // Fixing another row to the same TMDB id merges into the existing one.
        let dup = queries::find_or_create_movie(&conn, &MovieRecord { title: "Heat 4K".into(), ..Default::default() })
            .unwrap();
        queries::upsert_file(&conn, "/m/heat4k.mkv", 1, 1, "/m", Some(dup)).unwrap();
        assert_eq!(rematch_movie(&conn, dup, &right, &ArtCache::default()).unwrap(), id);
        assert_eq!(queries::movie_detail(&conn, id).unwrap().unwrap().files.len(), 2);

        let found = find_items(&conn, false, "heat").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].tmdb_id, Some(949));
        assert!(find_items(&conn, false, "nope").unwrap().is_empty());
    }

    #[test]
    fn manual_show_rematch_resets_episodes() {
        let conn = crate::db::open_in_memory().unwrap();
        let show =
            queries::find_or_create_show(&conn, &ShowRecord { title: "Office".into(), ..Default::default() }).unwrap();
        for ep in [1, 2] {
            let s = queries::find_or_create_season(&conn, show, 1).unwrap();
            let e = queries::find_or_create_episode(&conn, s, ep, None).unwrap();
            let f = queries::upsert_file(&conn, &format!("/tv/{ep}"), 1, 1, "/tv", None).unwrap();
            queries::set_file_episodes(&conn, f, &[e]).unwrap();
        }
        let ep = |n: u32, t: &str| EpisodeMeta { number: n, title: Some(t.into()), ..Default::default() };
        let uk = ShowMeta { tmdb_id: Some(2996), title: "The Office".into(), ..Default::default() };
        let s_uk =
            SeasonMeta { number: 1, episodes: vec![ep(1, "Downsize"), ep(2, "Work Experience")], ..Default::default() };
        apply_show_match(&conn, show, Some(&uk), &ArtCache::default(), &[s_uk], &[1]).unwrap();

        let job = show_job(&conn, show).unwrap().unwrap();
        assert_eq!(job.seasons, vec![(1, vec![1, 2])]);
        let us = ShowMeta { tmdb_id: Some(2316), title: "The Office".into(), year: Some(2005), ..Default::default() };
        let s_us = SeasonMeta { number: 1, episodes: vec![ep(1, "Pilot")], ..Default::default() };
        rematch_show(&conn, show, &us, &ArtCache::default(), &[s_us], &[1]).unwrap();
        let d = queries::show_detail(&conn, show).unwrap().unwrap();
        assert_eq!((d.tmdb_id, d.match_state.as_str()), (Some(2316), "manual"));
        let titles: Vec<_> = d.seasons[0].episodes.iter().map(|e| e.title.clone()).collect();
        assert_eq!(titles, vec![Some("Pilot".into()), None]);
        assert!(pending_shows(&conn, false).unwrap().is_empty());
    }

    #[test]
    fn failed_movies_only_retried_on_request() {
        let conn = crate::db::open_in_memory().unwrap();
        let id =
            queries::find_or_create_movie(&conn, &MovieRecord { title: "zzz".into(), ..Default::default() }).unwrap();
        queries::upsert_file(&conn, "/m/z.mkv", 1, 1, "/m", Some(id)).unwrap();
        record_movie_failure(&conn, id, "failed", "no match", &ArtCache::default()).unwrap();
        assert!(pending_movies(&conn, false, false).unwrap().is_empty());
        assert_eq!(pending_movies(&conn, true, false).unwrap().len(), 1);
    }

    #[test]
    fn show_match_fills_episodes_and_merges() {
        let conn = crate::db::open_in_memory().unwrap();
        let link = |show: i64, season: u32, ep: u32, path: &str| {
            let s = queries::find_or_create_season(&conn, show, season).unwrap();
            let e = queries::find_or_create_episode(&conn, s, ep, None).unwrap();
            let f = queries::upsert_file(&conn, path, 1, 1, "/tv", None).unwrap();
            queries::set_file_episodes(&conn, f, &[e]).unwrap();
        };
        let a =
            queries::find_or_create_show(&conn, &ShowRecord { title: "The Office (US)".into(), ..Default::default() })
                .unwrap();
        let b = queries::find_or_create_show(
            &conn,
            &ShowRecord { title: "The Office".into(), year: Some(2005), ..Default::default() },
        )
        .unwrap();
        link(a, 1, 1, "/tv/a1");
        link(a, 1, 2, "/tv/a2");
        link(b, 1, 2, "/tv/b2"); // same episode, other version
        link(b, 2, 1, "/tv/b3");

        let jobs = pending_shows(&conn, false).unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs.iter().find(|j| j.id == a).unwrap().seasons, vec![(1, vec![1, 2])]);

        let meta = ShowMeta { tmdb_id: Some(2316), title: "The Office".into(), ..Default::default() };
        let s1 = SeasonMeta {
            number: 1,
            episodes: vec![EpisodeMeta { number: 1, title: Some("Pilot".into()), ..Default::default() }],
            ..Default::default()
        };
        apply_show_match(&conn, a, Some(&meta), &ArtCache::default(), &[s1], &[1]).unwrap();
        apply_show_match(&conn, b, Some(&meta), &ArtCache::default(), &[], &[1, 2]).unwrap();

        assert_eq!(count(&conn, "SELECT COUNT(*) FROM shows"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM seasons"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM episodes"), 3);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM file_episodes"), 4);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM episodes WHERE title = 'Pilot'"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM episodes WHERE fetched_at IS NULL"), 0);
        assert!(pending_shows(&conn, false).unwrap().is_empty());

        // Detail view: seasons/episodes grouped, files attached, specials last.
        let show = count(&conn, "SELECT id FROM shows");
        let d = queries::show_detail(&conn, show).unwrap().unwrap();
        assert_eq!(d.seasons.iter().map(|s| s.number).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(d.seasons[0].episodes.len(), 2);
        assert_eq!(d.seasons[0].episodes[1].files.len(), 2); // two versions of S01E02
        assert_eq!(d.seasons[0].episodes[0].title.as_deref(), Some("Pilot"));

        // A new local episode on a matched show only needs a season fetch.
        let show = count(&conn, "SELECT id FROM shows");
        link(show, 2, 5, "/tv/new");
        let jobs = pending_shows(&conn, false).unwrap();
        assert_eq!(jobs.len(), 1);
        assert!(!jobs[0].fetch_details);
        assert_eq!(jobs[0].seasons, vec![(2, vec![5])]);
    }
}
