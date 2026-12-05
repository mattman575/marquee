//! All SQL lives here. Write helpers take a `&Connection` so they work inside a
//! `Transaction` (which derefs to `Connection`); the scanner batches them.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::Result;
use crate::model::{
    CastMember, EpisodeDetail, EpisodeRow, FileRow, MovieDetail, MovieRow, PlaylistDetail, PlaylistItem, PlaylistRow,
    SeasonDetail, ShowDetail, ShowRow, Stats, WatchState,
};
use crate::parse::clean::{normalize, sort_key};
use crate::quality::MediaInfo;

/// Current unix time in seconds.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// ---------------------------------------------------------------- files

/// A file row as the scanner diffs it against disk.
#[derive(Debug, Clone, Copy)]
pub struct KnownFile {
    /// Row id.
    pub id: i64,
    /// Size in bytes.
    pub size: i64,
    /// Modification time (unix seconds).
    pub mtime: i64,
    /// Not seen on disk at the last scan.
    pub missing: bool,
}

/// Fingerprints of every file recorded under `root`, in one query.
pub fn known_files(conn: &Connection, root: &str) -> Result<HashMap<String, KnownFile>> {
    let mut stmt = conn.prepare("SELECT path, id, size, mtime, missing FROM files WHERE library_root = ?1")?;
    let rows = stmt.query_map([root], |r| {
        Ok((r.get::<_, String>(0)?, KnownFile { id: r.get(1)?, size: r.get(2)?, mtime: r.get(3)?, missing: r.get(4)? }))
    })?;
    let mut map = HashMap::new();
    for row in rows {
        let (path, kf) = row?;
        map.insert(path, kf);
    }
    Ok(map)
}

/// Insert or update a file row by path; returns its id.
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

/// Replace the episodes a file holds.
pub fn set_file_episodes(conn: &Connection, file_id: i64, episode_ids: &[i64]) -> Result<()> {
    conn.prepare_cached("DELETE FROM file_episodes WHERE file_id = ?1")?.execute([file_id])?;
    let mut ins = conn.prepare_cached("INSERT OR IGNORE INTO file_episodes (file_id, episode_id) VALUES (?1, ?2)")?;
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

/// Mark files missing (or present again).
pub fn set_missing(conn: &Connection, ids: &[i64], missing: bool) -> Result<()> {
    let mut stmt = conn.prepare_cached("UPDATE files SET missing = ?2 WHERE id = ?1")?;
    for id in ids {
        stmt.execute(params![id, missing])?;
    }
    Ok(())
}

// ---------------------------------------------------------------- movies

/// What the scanner knows about a movie before matching.
#[derive(Debug, Clone, Default)]
pub struct MovieRecord {
    /// Display title.
    pub title: String,
    /// Release / first-air year.
    pub year: Option<u16>,
    /// TMDB id, once known.
    pub tmdb_id: Option<u32>,
    /// IMDb id ("tt0113277"), once known.
    pub imdb_id: Option<String>,
    /// Plot summary.
    pub overview: Option<String>,
    /// Local poster sidecar path, if any.
    pub poster_path: Option<String>,
    /// Local fanart sidecar path, if any.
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
        existing =
            conn.prepare_cached("SELECT id FROM movies WHERE tmdb_id = ?1")?.query_row([t], |r| r.get(0)).optional()?;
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

/// What the scanner knows about a show before matching.
#[derive(Debug, Clone, Default)]
pub struct ShowRecord {
    /// Display title.
    pub title: String,
    /// Release / first-air year.
    pub year: Option<u16>,
    /// Show folder, if the files live in one.
    pub folder_path: Option<String>,
    /// TMDB id, once known.
    pub tmdb_id: Option<u32>,
    /// IMDb id ("tt0113277"), once known.
    pub imdb_id: Option<String>,
    /// Plot summary.
    pub overview: Option<String>,
    /// Local poster sidecar path, if any.
    pub poster_path: Option<String>,
    /// Local fanart sidecar path, if any.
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
        existing =
            conn.prepare_cached("SELECT id FROM shows WHERE tmdb_id = ?1")?.query_row([t], |r| r.get(0)).optional()?;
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

/// Season row id, created if needed.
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

/// Episode row id, created if needed (a title fills an empty one).
pub fn find_or_create_episode(conn: &Connection, season_id: i64, number: u32, title: Option<&str>) -> Result<i64> {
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

/// Record that every file under `root` was read by parser version `v`.
pub fn set_parser_version(conn: &Connection, root: &str, v: u32) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('parser_version:' || ?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![root, v.to_string()],
    )?;
    Ok(())
}

/// Delete file rows (their episode links go with them).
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

/// Delete unmatched items, episodes and seasons that no file or watch state refers to.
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
                m.original_title, m.genres, m.rating, MAX(f.added_at),
                m.favorite, m.certification, m.keywords, m.directors, m.cast_list, m.rt_score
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
            favorite: r.get(15)?,
            certification: r.get(16)?,
            keywords: r.get(17)?,
            people: people(r.get(18)?, r.get(19)?),
            rt_score: opt_u8(r.get(20)?),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Directors and the top-billed cast as one ", "-joined string (for search).
fn people(directors: Option<String>, cast: Option<String>) -> Option<String> {
    let cast = parse_cast(cast.as_deref());
    let names = directors.into_iter().chain(cast.into_iter().take(10).map(|c| c.name)).collect::<Vec<_>>();
    (!names.is_empty()).then(|| names.join(", "))
}

/// `cast_list` column: one "Name<TAB>Character" per line.
pub fn parse_cast(text: Option<&str>) -> Vec<CastMember> {
    text.unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (name, character) = l.split_once('\t').unwrap_or((l, ""));
            let name = name.trim();
            (!name.is_empty()).then(|| CastMember {
                name: name.to_owned(),
                character: Some(character.trim().to_owned()).filter(|c| !c.is_empty()),
            })
        })
        .collect()
}

/// Encode a cast list for the `cast_list` column.
pub fn format_cast(cast: &[CastMember]) -> Option<String> {
    let text = cast
        .iter()
        .map(|c| {
            format!(
                "{}\t{}",
                c.name.replace(['\t', '\n'], " "),
                c.character.as_deref().unwrap_or("").replace(['\t', '\n'], " ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!text.is_empty()).then_some(text)
}

fn opt_u8(v: Option<i64>) -> Option<u8> {
    v.and_then(|x| u8::try_from(x).ok())
}

/// Shows with at least one present episode file, in sort order.
pub fn list_shows(conn: &Connection) -> Result<Vec<ShowRow>> {
    let mut stmt = conn.prepare(
        "SELECT sh.id, sh.title, sh.year, sh.tmdb_id, sh.match_state,
                COUNT(DISTINCT se.id), COUNT(DISTINCT e.id), sh.poster_path, sh.poster_cache,
                COUNT(DISTINCT CASE WHEN COALESCE(w.watched, 0) = 0 THEN e.id END),
                COUNT(DISTINCT CASE WHEN w.watched = 0 AND w.position_s > 0 THEN e.id END),
                sh.original_title, sh.genres, sh.rating, MAX(f.added_at), sh.favorite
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
            favorite: r.get(15)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Episodes of a show with present files.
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
                    w.position_s, w.duration_s, w.watched, w.last_played,
                    certification, directors, writers, studios, cast_list, language, keywords,
                    imdb_id, rt_score, imdb_rating, metascore, favorite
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
                    certification: r.get(18)?,
                    directors: r.get(19)?,
                    writers: r.get(20)?,
                    studios: r.get(21)?,
                    cast: parse_cast(r.get::<_, Option<String>>(22)?.as_deref()),
                    language: r.get(23)?,
                    keywords: r.get(24)?,
                    imdb_id: r.get(25)?,
                    rt_score: opt_u8(r.get(26)?),
                    imdb_rating: r.get(27)?,
                    metascore: opt_u8(r.get(28)?),
                    favorite: r.get(29)?,
                    playlists: Vec::new(),
                })
            },
        )
        .optional()?;
    let Some(mut d) = detail else { return Ok(None) };
    let mut stmt = conn.prepare(
        "SELECT id, path, size, probed_at IS NOT NULL, width, height, video_codec, hdr, audio_codec, audio_channels
         FROM files WHERE movie_id = ?1 AND missing = 0 ORDER BY size DESC",
    )?;
    d.files = stmt
        .query_map([id], |r| {
            let media = match r.get::<_, bool>(3)? {
                true => Some(MediaInfo {
                    width: r.get(4)?,
                    height: r.get(5)?,
                    video_codec: r.get(6)?,
                    hdr: r.get(7)?,
                    audio_codec: r.get(8)?,
                    audio_channels: r.get(9)?,
                }),
                false => None,
            };
            Ok(FileRow { id: r.get(0)?, path: r.get(1)?, size: r.get(2)?, media })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut stmt = conn.prepare(
        "SELECT p.id, p.name FROM playlist_items i JOIN playlists p ON p.id = i.playlist_id
         WHERE i.movie_id = ?1 ORDER BY p.name COLLATE NOCASE",
    )?;
    d.playlists = stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    Ok(Some(d))
}

/// Show with its seasons and the episodes that have present files.
pub fn show_detail(conn: &Connection, id: i64) -> Result<Option<ShowDetail>> {
    let detail = conn
        .query_row(
            "SELECT id, title, original_title, year, overview, status, genres, rating, first_air_date,
                    tmdb_id, match_state, poster_cache, fanart_cache, favorite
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
                    favorite: r.get(13)?,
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
        eps.last_mut().unwrap().files.push(FileRow { id: r.get(11)?, path: r.get(12)?, size: r.get(13)?, media: None });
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

/// Library counts.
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

// ---------------------------------------------------------------- favorites

/// Mark a movie (`show = false`) or show as a favorite or not.
pub fn set_favorite(conn: &Connection, show: bool, id: i64, favorite: bool) -> Result<()> {
    let table = if show { "shows" } else { "movies" };
    conn.execute(&format!("UPDATE {table} SET favorite = ?2 WHERE id = ?1"), params![id, favorite])?;
    Ok(())
}

// ---------------------------------------------------------------- file quality

/// Present files of a movie that ffprobe hasn't read yet.
pub fn unprobed_files(conn: &Connection, movie_id: i64) -> Result<Vec<(i64, String)>> {
    let mut stmt =
        conn.prepare("SELECT id, path FROM files WHERE movie_id = ?1 AND missing = 0 AND probed_at IS NULL")?;
    Ok(stmt.query_map([movie_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
}

/// Store what ffprobe found for a file.
pub fn store_media(conn: &Connection, file_id: i64, m: &MediaInfo) -> Result<()> {
    conn.execute(
        "UPDATE files SET width = ?2, height = ?3, video_codec = ?4, hdr = ?5, audio_codec = ?6,
            audio_channels = ?7, probed_at = ?8
         WHERE id = ?1",
        params![file_id, m.width, m.height, m.video_codec, m.hdr, m.audio_codec, m.audio_channels, now()],
    )?;
    Ok(())
}

// ---------------------------------------------------------------- playlists

/// Every playlist, by name.
pub fn list_playlists(conn: &Connection) -> Result<Vec<PlaylistRow>> {
    let mut stmt = conn.prepare(
        "SELECT p.id, p.name, COUNT(i.movie_id) FROM playlists p
         LEFT JOIN playlist_items i ON i.playlist_id = p.id
         GROUP BY p.id ORDER BY p.name COLLATE NOCASE, p.id",
    )?;
    let mut rows: Vec<PlaylistRow> = stmt
        .query_map([], |r| Ok(PlaylistRow { id: r.get(0)?, name: r.get(1)?, count: r.get(2)?, posters: Vec::new() }))?
        .collect::<rusqlite::Result<_>>()?;
    let mut posters = conn.prepare(
        "SELECT m.poster_cache FROM playlist_items i JOIN movies m ON m.id = i.movie_id
         WHERE i.playlist_id = ?1 AND m.poster_cache IS NOT NULL ORDER BY i.position LIMIT 4",
    )?;
    for p in &mut rows {
        p.posters = posters.query_map([p.id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    }
    Ok(rows)
}

/// A playlist and its movies in order.
pub fn playlist_detail(conn: &Connection, id: i64) -> Result<Option<PlaylistDetail>> {
    let name: Option<String> =
        conn.query_row("SELECT name FROM playlists WHERE id = ?1", [id], |r| r.get(0)).optional()?;
    let Some(name) = name else { return Ok(None) };
    let mut stmt = conn.prepare(
        "SELECT m.id, m.title, m.year, m.runtime_min, m.poster_cache,
                (SELECT f.id FROM files f WHERE f.movie_id = m.id AND f.missing = 0 ORDER BY f.size DESC LIMIT 1),
                COALESCE(w.watched, 0)
         FROM playlist_items i JOIN movies m ON m.id = i.movie_id
         LEFT JOIN watch_state w ON w.movie_id = m.id
         WHERE i.playlist_id = ?1 ORDER BY i.position",
    )?;
    let items = stmt
        .query_map([id], |r| {
            Ok(PlaylistItem {
                movie_id: r.get(0)?,
                title: r.get(1)?,
                year: opt_u16(r.get(2)?),
                runtime_min: opt_u32(r.get(3)?),
                poster_cache: r.get(4)?,
                file_id: r.get(5)?,
                watched: r.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(PlaylistDetail { id, name, items }))
}

fn clean_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(crate::Error::Config("a playlist needs a name".into()));
    }
    Ok(name.chars().take(200).collect())
}

/// New playlist; returns its id. The name must not be blank.
pub fn create_playlist(conn: &Connection, name: &str) -> Result<i64> {
    let name = clean_name(name)?;
    Ok(conn.query_row(
        "INSERT INTO playlists (name, created_at) VALUES (?1, ?2) RETURNING id",
        params![name, now()],
        |r| r.get(0),
    )?)
}

/// Rename a playlist.
pub fn rename_playlist(conn: &Connection, id: i64, name: &str) -> Result<()> {
    conn.execute("UPDATE playlists SET name = ?2 WHERE id = ?1", params![id, clean_name(name)?])?;
    Ok(())
}

/// Delete a playlist (the movies stay).
pub fn delete_playlist(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM playlists WHERE id = ?1", [id])?;
    Ok(())
}

/// Append (no-op if it's already in the playlist).
pub fn add_to_playlist(conn: &Connection, playlist: i64, movie: i64) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO playlist_items (playlist_id, movie_id, position)
         VALUES (?1, ?2, (SELECT COALESCE(MAX(position), 0) + 1 FROM playlist_items WHERE playlist_id = ?1))",
        params![playlist, movie],
    )?;
    Ok(())
}

/// Take a movie out of a playlist.
pub fn remove_from_playlist(conn: &Connection, playlist: i64, movie: i64) -> Result<()> {
    conn.execute("DELETE FROM playlist_items WHERE playlist_id = ?1 AND movie_id = ?2", params![playlist, movie])?;
    Ok(())
}

/// Move a movie `to` a 0-based index in its playlist; the rest shift around it.
pub fn move_in_playlist(conn: &Connection, playlist: i64, movie: i64, to: usize) -> Result<()> {
    let mut order: Vec<i64> = conn
        .prepare("SELECT movie_id FROM playlist_items WHERE playlist_id = ?1 ORDER BY position")?
        .query_map([playlist], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let Some(from) = order.iter().position(|&m| m == movie) else { return Ok(()) };
    order.remove(from);
    order.insert(to.min(order.len()), movie);
    let mut stmt = conn.prepare("UPDATE playlist_items SET position = ?3 WHERE playlist_id = ?1 AND movie_id = ?2")?;
    for (i, m) in order.iter().enumerate() {
        stmt.execute(params![playlist, m, i as i64 + 1])?;
    }
    Ok(())
}
