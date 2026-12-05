//! All SQL lives here. Write helpers take a `&Connection` so they work inside a
//! `Transaction` (which derefs to `Connection`); the scanner batches them.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::Result;
use crate::model::{
    EpisodeDetail, EpisodeRow, FileRow, MovieDetail, MovieRow, SeasonDetail, ShowDetail, ShowRow, Stats,
    WatchState,
};
use crate::parse::clean::{normalize, sort_key};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------- files

#[derive(Debug, Clone, Copy)]
pub struct KnownFile {
    pub id: i64,
    pub size: i64,
    pub mtime: i64,
    pub missing: bool,
}

/// Fingerprints of every file recorded under `root`, in one query.
pub fn known_files(conn: &Connection, root: &str) -> Result<HashMap<String, KnownFile>> {
    let mut stmt =
        conn.prepare("SELECT path, id, size, mtime, missing FROM files WHERE library_root = ?1")?;
    let rows = stmt.query_map([root], |r| {
        Ok((
            r.get::<_, String>(0)?,
            KnownFile { id: r.get(1)?, size: r.get(2)?, mtime: r.get(3)?, missing: r.get(4)? },
        ))
    })?;
    let mut map = HashMap::new();
    for row in rows {
        let (path, kf) = row?;
        map.insert(path, kf);
    }
    Ok(map)
}

pub fn upsert_file(
    conn: &Connection,
    path: &str,
    size: i64,
    mtime: i64,
    root: &str,
    movie_id: Option<i64>,
) -> Result<i64> {
    let id = conn
        .prepare_cached(
            "INSERT INTO files (path, size, mtime, library_root, movie_id, missing, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)
             ON CONFLICT(path) DO UPDATE SET
                size = excluded.size, mtime = excluded.mtime,
                library_root = excluded.library_root, movie_id = excluded.movie_id, missing = 0
             RETURNING id",
        )?
        .query_row(params![path, size, mtime, root, movie_id, now()], |r| r.get(0))?;
    Ok(id)
}

pub fn set_file_episodes(conn: &Connection, file_id: i64, episode_ids: &[i64]) -> Result<()> {
    conn.prepare_cached("DELETE FROM file_episodes WHERE file_id = ?1")?.execute([file_id])?;
    let mut ins = conn.prepare_cached(
        "INSERT OR IGNORE INTO file_episodes (file_id, episode_id) VALUES (?1, ?2)",
    )?;
    for ep in episode_ids {
        ins.execute([file_id, *ep])?;
    }
    Ok(())
}

/// A library folder was removed from the config: hide everything under it
/// (rows and watch state stay, so re-adding the folder brings it all back).
pub fn hide_library_root(conn: &Connection, root: &str) -> Result<usize> {
    Ok(conn.execute("UPDATE files SET missing = 1 WHERE library_root = ?1 AND missing = 0", [root])?)
}

pub fn set_missing(conn: &Connection, ids: &[i64], missing: bool) -> Result<()> {
    let mut stmt = conn.prepare_cached("UPDATE files SET missing = ?2 WHERE id = ?1")?;
    for id in ids {
        stmt.execute(params![id, missing])?;
    }
    Ok(())
}

// ---------------------------------------------------------------- movies

#[derive(Debug, Clone, Default)]
pub struct MovieRecord {
    pub title: String,
    pub year: Option<u16>,
    pub tmdb_id: Option<u32>,
    pub imdb_id: Option<String>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub fanart_path: Option<String>,
}

/// Find the movie row for `rec` or create one.
///
/// Lookup order: tmdb_id, then (normalized title, year) — so two versions of the
/// same unmatched movie share one row. Rows that still end up separate but resolve
/// to the same tmdb_id are merged by `matching::apply_movie_match`.
pub fn find_or_create_movie(conn: &Connection, rec: &MovieRecord) -> Result<i64> {
    let norm = normalize(&rec.title);
    let year = rec.year.map(i64::from);
    let tmdb = rec.tmdb_id.map(i64::from);

    let mut existing: Option<i64> = None;
    if let Some(t) = tmdb {
        existing = conn
            .prepare_cached("SELECT id FROM movies WHERE tmdb_id = ?1")?
            .query_row([t], |r| r.get(0))
            .optional()?;
    }
    if existing.is_none() {
        existing = conn
            .prepare_cached(
                "SELECT id FROM movies
                 WHERE norm_title = ?1 AND year IS ?2 AND (tmdb_id IS NULL OR ?3 IS NULL)
                 ORDER BY id LIMIT 1",
            )?
            .query_row(params![norm, year, tmdb], |r| r.get(0))
            .optional()?;
    }

    if let Some(id) = existing {
        conn.prepare_cached(
            "UPDATE movies SET
                tmdb_id = COALESCE(tmdb_id, ?2), imdb_id = COALESCE(imdb_id, ?3),
                overview = COALESCE(overview, ?4), poster_path = COALESCE(poster_path, ?5),
                fanart_path = COALESCE(fanart_path, ?6)
             WHERE id = ?1",
        )?
        .execute(params![id, tmdb, rec.imdb_id, rec.overview, rec.poster_path, rec.fanart_path])?;
        return Ok(id);
    }

    let id = conn
        .prepare_cached(
            "INSERT INTO movies (title, norm_title, sort_title, year, tmdb_id, imdb_id, overview,
                                 poster_path, fanart_path, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) RETURNING id",
        )?
        .query_row(
            params![
                rec.title,
                norm,
                sort_key(&rec.title),
                year,
                tmdb,
                rec.imdb_id,
                rec.overview,
                rec.poster_path,
                rec.fanart_path,
                now()
            ],
            |r| r.get(0),
        )?;
    Ok(id)
}

// ---------------------------------------------------------------- shows

#[derive(Debug, Clone, Default)]
pub struct ShowRecord {
    pub title: String,
    pub year: Option<u16>,
    pub folder_path: Option<String>,
    pub tmdb_id: Option<u32>,
    pub imdb_id: Option<String>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub fanart_path: Option<String>,
}

/// Like movies, but the year is lenient: "Doctor Who" (no year in the filename)
/// joins "Doctor Who (2005)" rather than splitting into a second show.
pub fn find_or_create_show(conn: &Connection, rec: &ShowRecord) -> Result<i64> {
    let norm = normalize(&rec.title);
    let year = rec.year.map(i64::from);
    let tmdb = rec.tmdb_id.map(i64::from);

    // Same folder = same show, even if TMDB has since corrected the year.
    let mut existing: Option<i64> = match &rec.folder_path {
        Some(f) => conn
            .prepare_cached("SELECT id FROM shows WHERE folder_path = ?1 ORDER BY id LIMIT 1")?
            .query_row([f], |r| r.get(0))
            .optional()?,
        None => None,
    };
    if let (None, Some(t)) = (existing, tmdb) {
        existing = conn
            .prepare_cached("SELECT id FROM shows WHERE tmdb_id = ?1")?
            .query_row([t], |r| r.get(0))
            .optional()?;
    }
    if existing.is_none() {
        existing = conn
            .prepare_cached(
                "SELECT id FROM shows
                 WHERE norm_title = ?1 AND (year IS ?2 OR year IS NULL OR ?2 IS NULL)
                   AND (tmdb_id IS NULL OR ?3 IS NULL)
                 ORDER BY (year IS ?2) DESC, id LIMIT 1",
            )?
            .query_row(params![norm, year, tmdb], |r| r.get(0))
            .optional()?;
    }

    if let Some(id) = existing {
        conn.prepare_cached(
            "UPDATE shows SET
                year = COALESCE(year, ?2), folder_path = COALESCE(?3, folder_path),
                tmdb_id = COALESCE(tmdb_id, ?4), imdb_id = COALESCE(imdb_id, ?5),
                overview = COALESCE(overview, ?6), poster_path = COALESCE(poster_path, ?7),
                fanart_path = COALESCE(fanart_path, ?8)
             WHERE id = ?1",
        )?
        .execute(params![
            id,
            year,
            rec.folder_path,
            tmdb,
            rec.imdb_id,
            rec.overview,
            rec.poster_path,
            rec.fanart_path
        ])?;
        // Not matched yet and the files now say a different name (the parser got
        // smarter): take it, and let the matcher try again with it.
        conn.prepare_cached(
            "UPDATE shows SET title = ?2, norm_title = ?3, sort_title = ?4,
                match_state = 'unmatched', match_error = NULL
             WHERE id = ?1 AND match_state IN ('unmatched', 'failed') AND norm_title <> ?3",
        )?
        .execute(params![id, rec.title, norm, sort_key(&rec.title)])?;
        return Ok(id);
    }

    let id = conn
        .prepare_cached(
            "INSERT INTO shows (title, norm_title, sort_title, year, folder_path, tmdb_id, imdb_id,
                                overview, poster_path, fanart_path, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) RETURNING id",
        )?
        .query_row(
            params![
                rec.title,
                norm,
                sort_key(&rec.title),
                year,
                rec.folder_path,
                tmdb,
                rec.imdb_id,
                rec.overview,
                rec.poster_path,
                rec.fanart_path,
                now()
            ],
            |r| r.get(0),
        )?;
    Ok(id)
}

pub fn find_or_create_season(conn: &Connection, show_id: i64, number: u32) -> Result<i64> {
    let id = conn
        .prepare_cached(
            "INSERT INTO seasons (show_id, season_number) VALUES (?1, ?2)
             ON CONFLICT(show_id, season_number) DO UPDATE SET season_number = excluded.season_number
             RETURNING id",
        )?
        .query_row(params![show_id, number], |r| r.get(0))?;
    Ok(id)
}

pub fn find_or_create_episode(
    conn: &Connection,
    season_id: i64,
    number: u32,
    title: Option<&str>,
) -> Result<i64> {
    let id = conn
        .prepare_cached(
            "INSERT INTO episodes (season_id, episode_number, title) VALUES (?1, ?2, ?3)
             ON CONFLICT(season_id, episode_number) DO UPDATE SET title = COALESCE(title, excluded.title)
             RETURNING id",
        )?
        .query_row(params![season_id, number, title], |r| r.get(0))?;
    Ok(id)
}

/// Remove rows left behind when files were re-identified (e.g. renamed). Only
/// touches rows with no files and no watch state; movies/shows also need to be
/// unmatched (episode metadata is cheap to re-fetch).
/// Parser version that last read every file under a library root (0 = never recorded).
pub fn parser_version(conn: &Connection, root: &str) -> Result<u32> {
    let v: Option<String> = conn
        .prepare_cached("SELECT value FROM meta WHERE key = 'parser_version:' || ?1")?
        .query_row([root], |r| r.get(0))
        .optional()?;
    Ok(v.and_then(|v| v.parse().ok()).unwrap_or(0))
}

pub fn set_parser_version(conn: &Connection, root: &str, v: u32) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('parser_version:' || ?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![root, v.to_string()],
    )?;
    Ok(())
}

pub fn delete_files(conn: &Connection, ids: &[i64]) -> Result<()> {
    let mut stmt = conn.prepare_cached("DELETE FROM files WHERE id = ?1")?;
    for id in ids {
        stmt.execute([id])?;
    }
    Ok(())
}

/// A file was regrouped (e.g. moved to another show by a smarter parser): carry the
/// watch progress of the episodes it used to hold over to the ones it holds now.
pub fn carry_watch_state(conn: &Connection, file_id: i64, new_episodes: &[i64]) -> Result<()> {
    let old: Vec<i64> = conn
        .prepare_cached("SELECT episode_id FROM file_episodes WHERE file_id = ?1 ORDER BY episode_id")?
        .query_map([file_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if old.len() != new_episodes.len() || old == new_episodes {
        return Ok(());
    }
    let mut mv = conn.prepare_cached(
        "UPDATE watch_state SET episode_id = ?2 WHERE episode_id = ?1
           AND NOT EXISTS (SELECT 1 FROM watch_state WHERE episode_id = ?2)",
    )?;
    for (o, n) in old.iter().zip(new_episodes) {
        if o != n {
            mv.execute([o, n])?;
        }
    }
    Ok(())
}

/// After a full re-parse: shows and movies nothing points at any more go, whatever
/// their match state (a wrongly split "Show Season 2" may have been matched or failed).
pub fn prune_regrouped(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "DELETE FROM shows WHERE NOT EXISTS (SELECT 1 FROM seasons s WHERE s.show_id = shows.id);
         DELETE FROM movies WHERE NOT EXISTS (SELECT 1 FROM files f WHERE f.movie_id = movies.id)
            AND NOT EXISTS (SELECT 1 FROM watch_state w WHERE w.movie_id = movies.id);",
    )?;
    Ok(())
}

pub fn prune_orphans(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "DELETE FROM movies WHERE match_state = 'unmatched'
            AND NOT EXISTS (SELECT 1 FROM files f WHERE f.movie_id = movies.id)
            AND NOT EXISTS (SELECT 1 FROM watch_state w WHERE w.movie_id = movies.id);
         DELETE FROM episodes WHERE
            NOT EXISTS (SELECT 1 FROM file_episodes fe WHERE fe.episode_id = episodes.id)
            AND NOT EXISTS (SELECT 1 FROM watch_state w WHERE w.episode_id = episodes.id);
         DELETE FROM seasons
            WHERE NOT EXISTS (SELECT 1 FROM episodes e WHERE e.season_id = seasons.id);
         DELETE FROM shows WHERE match_state = 'unmatched'
            AND NOT EXISTS (SELECT 1 FROM seasons s WHERE s.show_id = shows.id);",
    )?;
    Ok(())
}

// ---------------------------------------------------------------- reads

/// Watch state from a LEFT JOIN (all NULL = never played).
fn watch_from(position: Option<f64>, duration: Option<f64>, watched: Option<bool>) -> Option<WatchState> {
    position.map(|p| WatchState { position: p, duration, watched: watched.unwrap_or(false), last_played: None })
}

fn opt_u16(v: Option<i64>) -> Option<u16> {
    v.and_then(|y| u16::try_from(y).ok())
}

fn opt_u32(v: Option<i64>) -> Option<u32> {
    v.and_then(|y| u32::try_from(y).ok())
}

/// Movies with at least one present file, in sort order.
pub fn list_movies(conn: &Connection) -> Result<Vec<MovieRow>> {
    let mut stmt = conn.prepare(
        "SELECT m.id, m.title, m.year, m.tmdb_id, m.match_state, COUNT(f.id), m.poster_path,
                m.poster_cache, w.position_s, w.duration_s, w.watched,
                m.original_title, m.genres, m.rating, MAX(f.added_at)
         FROM movies m JOIN files f ON f.movie_id = m.id AND f.missing = 0
         LEFT JOIN watch_state w ON w.movie_id = m.id
         GROUP BY m.id ORDER BY m.sort_title, m.year",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(MovieRow {
            id: r.get(0)?,
            title: r.get(1)?,
            year: opt_u16(r.get(2)?),
            tmdb_id: opt_u32(r.get(3)?),
            match_state: r.get(4)?,
            file_count: r.get(5)?,
            poster_path: r.get(6)?,
            poster_cache: r.get(7)?,
            watched: r.get::<_, Option<bool>>(10)?.unwrap_or(false),
            progress: watch_from(r.get(8)?, r.get(9)?, None).and_then(|w| w.progress()),
            original_title: r.get(11)?,
            genres: r.get(12)?,
            rating: r.get(13)?,
            added_at: r.get(14)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Shows with at least one present episode file, in sort order.
pub fn list_shows(conn: &Connection) -> Result<Vec<ShowRow>> {
    let mut stmt = conn.prepare(
        "SELECT sh.id, sh.title, sh.year, sh.tmdb_id, sh.match_state,
                COUNT(DISTINCT se.id), COUNT(DISTINCT e.id), sh.poster_path, sh.poster_cache,
                COUNT(DISTINCT CASE WHEN COALESCE(w.watched, 0) = 0 THEN e.id END),
                COUNT(DISTINCT CASE WHEN w.watched = 0 AND w.position_s > 0 THEN e.id END),
                sh.original_title, sh.genres, sh.rating, MAX(f.added_at)
         FROM shows sh
         JOIN seasons se ON se.show_id = sh.id
         JOIN episodes e ON e.season_id = se.id
         JOIN file_episodes fe ON fe.episode_id = e.id
         JOIN files f ON f.id = fe.file_id AND f.missing = 0
         LEFT JOIN watch_state w ON w.episode_id = e.id
         GROUP BY sh.id ORDER BY sh.sort_title, sh.year",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(ShowRow {
            id: r.get(0)?,
            title: r.get(1)?,
            year: opt_u16(r.get(2)?),
            tmdb_id: opt_u32(r.get(3)?),
            match_state: r.get(4)?,
            season_count: r.get(5)?,
            episode_count: r.get(6)?,
            poster_path: r.get(7)?,
            poster_cache: r.get(8)?,
            unwatched_count: r.get(9)?,
            in_progress_count: r.get(10)?,
            original_title: r.get(11)?,
            genres: r.get(12)?,
            rating: r.get(13)?,
            added_at: r.get(14)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn list_episodes(conn: &Connection, show_id: i64) -> Result<Vec<EpisodeRow>> {
    let mut stmt = conn.prepare(
        "SELECT se.show_id, se.season_number, e.episode_number, e.title, COUNT(f.id)
         FROM episodes e
         JOIN seasons se ON se.id = e.season_id
         JOIN file_episodes fe ON fe.episode_id = e.id
         JOIN files f ON f.id = fe.file_id AND f.missing = 0
         WHERE se.show_id = ?1
         GROUP BY e.id ORDER BY se.season_number, e.episode_number",
    )?;
    let rows = stmt.query_map([show_id], |r| {
        Ok(EpisodeRow {
            show_id: r.get(0)?,
            season: r.get(1)?,
            episode: r.get(2)?,
            title: r.get(3)?,
            file_count: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Everything the detail page shows for one movie (present files only).
pub fn movie_detail(conn: &Connection, id: i64) -> Result<Option<MovieDetail>> {
    let detail = conn
        .query_row(
            "SELECT m.id, title, original_title, year, tagline, overview, runtime_min, genres, rating,
                    release_date, tmdb_id, match_state, poster_cache, fanart_cache,
                    w.position_s, w.duration_s, w.watched, w.last_played
             FROM movies m LEFT JOIN watch_state w ON w.movie_id = m.id WHERE m.id = ?1",
            [id],
            |r| {
                Ok(MovieDetail {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    original_title: r.get(2)?,
                    year: opt_u16(r.get(3)?),
                    tagline: r.get(4)?,
                    overview: r.get(5)?,
                    runtime_min: opt_u32(r.get(6)?),
                    genres: r.get(7)?,
                    rating: r.get(8)?,
                    release_date: r.get(9)?,
                    tmdb_id: opt_u32(r.get(10)?),
                    match_state: r.get(11)?,
                    poster_cache: r.get(12)?,
                    fanart_cache: r.get(13)?,
                    files: Vec::new(),
                    watch: watch_from(r.get(14)?, r.get(15)?, r.get(16)?).map(|mut w| {
                        w.last_played = r.get(17).ok().flatten();
                        w
                    }),
                })
            },
        )
        .optional()?;
    let Some(mut d) = detail else { return Ok(None) };
    let mut stmt =
        conn.prepare("SELECT id, path, size FROM files WHERE movie_id = ?1 AND missing = 0 ORDER BY size DESC")?;
    d.files = stmt
        .query_map([id], |r| Ok(FileRow { id: r.get(0)?, path: r.get(1)?, size: r.get(2)? }))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(d))
}

/// Show with its seasons and the episodes that have present files.
pub fn show_detail(conn: &Connection, id: i64) -> Result<Option<ShowDetail>> {
    let detail = conn
        .query_row(
            "SELECT id, title, original_title, year, overview, status, genres, rating, first_air_date,
                    tmdb_id, match_state, poster_cache, fanart_cache
             FROM shows WHERE id = ?1",
            [id],
            |r| {
                Ok(ShowDetail {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    original_title: r.get(2)?,
                    year: opt_u16(r.get(3)?),
                    overview: r.get(4)?,
                    status: r.get(5)?,
                    genres: r.get(6)?,
                    rating: r.get(7)?,
                    first_air_date: r.get(8)?,
                    tmdb_id: opt_u32(r.get(9)?),
                    match_state: r.get(10)?,
                    poster_cache: r.get(11)?,
                    fanart_cache: r.get(12)?,
                    seasons: Vec::new(),
                })
            },
        )
        .optional()?;
    let Some(mut d) = detail else { return Ok(None) };

    // One pass over (season, episode, file) rows, grouped in order.
    let mut stmt = conn.prepare(
        "SELECT se.season_number, se.title, se.overview, se.poster_cache,
                e.id, e.episode_number, e.title, e.overview, e.air_date, e.runtime_min, e.still_cache,
                f.id, f.path, f.size, w.position_s, w.duration_s, w.watched, w.last_played
         FROM seasons se
         JOIN episodes e ON e.season_id = se.id
         JOIN file_episodes fe ON fe.episode_id = e.id
         JOIN files f ON f.id = fe.file_id AND f.missing = 0
         LEFT JOIN watch_state w ON w.episode_id = e.id
         WHERE se.show_id = ?1
         ORDER BY se.season_number, e.episode_number, f.size DESC",
    )?;
    let mut rows = stmt.query([id])?;
    while let Some(r) = rows.next()? {
        let season: u32 = r.get(0)?;
        if d.seasons.last().is_none_or(|s| s.number != season) {
            d.seasons.push(SeasonDetail {
                number: season,
                title: r.get(1)?,
                overview: r.get(2)?,
                poster_cache: r.get(3)?,
                episodes: Vec::new(),
            });
        }
        let eps = &mut d.seasons.last_mut().unwrap().episodes;
        let ep_id: i64 = r.get(4)?;
        if eps.last().is_none_or(|e| e.id != ep_id) {
            eps.push(EpisodeDetail {
                id: ep_id,
                number: r.get(5)?,
                title: r.get(6)?,
                overview: r.get(7)?,
                air_date: r.get(8)?,
                runtime_min: opt_u32(r.get(9)?),
                still_cache: r.get(10)?,
                files: Vec::new(),
                watch: watch_from(r.get(14)?, r.get(15)?, r.get(16)?).map(|mut w| {
                    w.last_played = r.get(17).ok().flatten();
                    w
                }),
            });
        }
        eps.last_mut().unwrap().files.push(FileRow { id: r.get(11)?, path: r.get(12)?, size: r.get(13)? });
    }
    // Specials last, like most players.
    d.seasons.sort_by_key(|s| (s.number == 0, s.number));
    Ok(Some(d))
}

/// Present files the parser couldn't identify.
pub fn list_unknown_files(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT path FROM files f WHERE missing = 0 AND movie_id IS NULL
           AND NOT EXISTS (SELECT 1 FROM file_episodes fe WHERE fe.file_id = f.id)
         ORDER BY path",
    )?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn stats(conn: &Connection) -> Result<Stats> {
    Ok(conn.query_row(
        "SELECT
            (SELECT COUNT(*) FROM movies),
            (SELECT COUNT(*) FROM shows),
            (SELECT COUNT(*) FROM seasons),
            (SELECT COUNT(*) FROM episodes),
            (SELECT COUNT(*) FROM files WHERE missing = 0),
            (SELECT COUNT(*) FROM files WHERE missing = 1),
            (SELECT COUNT(*) FROM files f WHERE missing = 0 AND movie_id IS NULL
                AND NOT EXISTS (SELECT 1 FROM file_episodes fe WHERE fe.file_id = f.id)),
            (SELECT COUNT(*) FROM movies WHERE match_state IN ('unmatched', 'failed')),
            (SELECT COUNT(*) FROM shows WHERE match_state IN ('unmatched', 'failed'))",
        [],
        |r| {
            Ok(Stats {
                movies: r.get(0)?,
                shows: r.get(1)?,
                seasons: r.get(2)?,
                episodes: r.get(3)?,
                files: r.get(4)?,
                missing_files: r.get(5)?,
                unknown_files: r.get(6)?,
                unmatched_movies: r.get(7)?,
                unmatched_shows: r.get(8)?,
            })
        },
    )?)
}
