//! What plugins may read and write: user tags, a per-plugin key/value store, and
//! read-only library queries (returned as JSON, which the scripting crate hands to
//! Lua as plain tables). Also the scanner's bookkeeping for plugin parsers and the
//! "new since" queries behind the `ItemsAdded` event.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};

use crate::Result;
use crate::db::queries::{now, parse_cast};
use crate::db::watch::WatchTarget;
use crate::hooks::{ItemInfo, ItemKind};

// ---------------------------------------------------------------- meta

/// A value from the `meta` key/value table.
pub fn meta_get(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0)).optional()?)
}

/// Set a `meta` value.
pub fn meta_set(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

// ---------------------------------------------------------------- new items

/// Highest row ids of movies, shows and episodes (to find what a scan batch created).
pub fn max_ids(conn: &Connection) -> Result<[i64; 3]> {
    let q = |t: &str| -> Result<i64> {
        Ok(conn.query_row(&format!("SELECT COALESCE(MAX(id), 0) FROM {t}"), [], |r| r.get(0))?)
    };
    Ok([q("movies")?, q("shows")?, q("episodes")?])
}

/// Movies, shows and episodes with ids above `since` (from `max_ids`).
pub fn items_since(conn: &Connection, since: [i64; 3]) -> Result<Vec<ItemInfo>> {
    let year = |y: Option<i64>| y.and_then(|y| u16::try_from(y).ok());
    let mut out = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT m.id, m.title, m.year,
                (SELECT f.path FROM files f WHERE f.movie_id = m.id ORDER BY f.size DESC LIMIT 1)
         FROM movies m WHERE m.id > ?1 ORDER BY m.id",
    )?;
    for r in stmt.query_map([since[0]], |r| {
        Ok(ItemInfo {
            kind: ItemKind::Movie,
            id: r.get(0)?,
            title: r.get(1)?,
            year: year(r.get(2)?),
            path: r.get(3)?,
            show_id: None,
            show: None,
            season: None,
            episode: None,
        })
    })? {
        out.push(r?);
    }
    let mut stmt = conn.prepare("SELECT id, title, year, folder_path FROM shows WHERE id > ?1 ORDER BY id")?;
    for r in stmt.query_map([since[1]], |r| {
        Ok(ItemInfo {
            kind: ItemKind::Show,
            id: r.get(0)?,
            title: r.get(1)?,
            year: year(r.get(2)?),
            path: r.get(3)?,
            show_id: None,
            show: None,
            season: None,
            episode: None,
        })
    })? {
        out.push(r?);
    }
    let mut stmt = conn.prepare(
        "SELECT e.id, e.title, sh.id, sh.title, se.season_number, e.episode_number,
                (SELECT f.path FROM file_episodes fe JOIN files f ON f.id = fe.file_id
                 WHERE fe.episode_id = e.id LIMIT 1)
         FROM episodes e JOIN seasons se ON se.id = e.season_id JOIN shows sh ON sh.id = se.show_id
         WHERE e.id > ?1 ORDER BY e.id",
    )?;
    for r in stmt.query_map([since[2]], |r| {
        Ok(ItemInfo {
            kind: ItemKind::Episode,
            id: r.get(0)?,
            title: r.get(1)?,
            year: None,
            path: r.get(6)?,
            show_id: r.get(2)?,
            show: r.get(3)?,
            season: r.get(4)?,
            episode: r.get(5)?,
        })
    })? {
        out.push(r?);
    }
    Ok(out)
}

// ---------------------------------------------------------------- user tags

fn check_kind(kind: &str) -> Result<()> {
    match kind {
        "movie" | "show" | "episode" => Ok(()),
        _ => Err(crate::Error::Config(format!("unknown item kind '{kind}' (movie, show or episode)"))),
    }
}

/// Add a user tag (trimmed; empty tags are refused). Returns false if the item
/// doesn't exist.
pub fn add_tag(conn: &Connection, kind: &str, id: i64, tag: &str) -> Result<bool> {
    check_kind(kind)?;
    let tag = tag.trim();
    if tag.is_empty() || tag.len() > 100 {
        return Err(crate::Error::Config("a tag must be 1–100 characters".into()));
    }
    if !exists(conn, kind, id)? {
        return Ok(false);
    }
    conn.execute(
        "INSERT OR IGNORE INTO user_tags (item_kind, item_id, tag) VALUES (?1, ?2, ?3)",
        params![kind, id, tag],
    )?;
    Ok(true)
}

/// Remove a user tag. Returns whether it was there.
pub fn remove_tag(conn: &Connection, kind: &str, id: i64, tag: &str) -> Result<bool> {
    check_kind(kind)?;
    Ok(conn.execute(
        "DELETE FROM user_tags WHERE item_kind = ?1 AND item_id = ?2 AND tag = ?3",
        params![kind, id, tag.trim()],
    )? > 0)
}

/// An item's user tags, sorted.
pub fn tags(conn: &Connection, kind: &str, id: i64) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT tag FROM user_tags WHERE item_kind = ?1 AND item_id = ?2 ORDER BY tag COLLATE NOCASE",
    )?;
    let rows = stmt.query_map(params![kind, id], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn exists(conn: &Connection, kind: &str, id: i64) -> Result<bool> {
    let table = match kind {
        "movie" => "movies",
        "show" => "shows",
        _ => "episodes",
    };
    Ok(conn.query_row(&format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE id = ?1)"), [id], |r| r.get(0))?)
}

/// The watch target for a movie or episode id (None for shows or unknown ids).
pub fn watch_target(conn: &Connection, kind: &str, id: i64) -> Result<Option<WatchTarget>> {
    if !matches!(kind, "movie" | "episode") || !exists(conn, kind, id)? {
        return Ok(None);
    }
    Ok(Some(if kind == "movie" { WatchTarget::Movie(id) } else { WatchTarget::Episodes(vec![id]) }))
}

// ---------------------------------------------------------------- storage

/// Size limits for `plugin_storage`: per value and per plugin.
pub const STORAGE_VALUE_MAX: usize = 64 * 1024;
/// Total bytes one plugin may keep.
pub const STORAGE_TOTAL_MAX: usize = 1024 * 1024;

/// A stored JSON value.
pub fn storage_get(conn: &Connection, plugin: &str, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM plugin_storage WHERE plugin = ?1 AND key = ?2", params![plugin, key], |r| {
            r.get(0)
        })
        .optional()?)
}

/// Store a JSON value (None deletes the key). Refuses values over the limits.
pub fn storage_set(conn: &Connection, plugin: &str, key: &str, value: Option<&str>) -> Result<()> {
    let Some(value) = value else {
        conn.execute("DELETE FROM plugin_storage WHERE plugin = ?1 AND key = ?2", params![plugin, key])?;
        return Ok(());
    };
    if value.len() + key.len() > STORAGE_VALUE_MAX {
        return Err(crate::Error::Config(format!("storage value too large (max {} KiB)", STORAGE_VALUE_MAX / 1024)));
    }
    let used: i64 = conn.query_row(
        "SELECT COALESCE(SUM(LENGTH(key) + LENGTH(value)), 0) FROM plugin_storage WHERE plugin = ?1 AND key != ?2",
        params![plugin, key],
        |r| r.get(0),
    )?;
    if used as usize + key.len() + value.len() > STORAGE_TOTAL_MAX {
        return Err(crate::Error::Config(format!("plugin storage full (max {} KiB)", STORAGE_TOTAL_MAX / 1024)));
    }
    conn.execute(
        "INSERT INTO plugin_storage (plugin, key, value) VALUES (?1, ?2, ?3)
         ON CONFLICT (plugin, key) DO UPDATE SET value = excluded.value",
        params![plugin, key, value],
    )?;
    Ok(())
}

// ---------------------------------------------------------------- library reads

/// Filters for `movies` (all optional).
#[derive(Debug, Clone, Default)]
pub struct MovieFilter {
    /// Only favorites (true) / non-favorites (false).
    pub favorite: Option<bool>,
    /// Only watched (true) / unwatched (false).
    pub watched: Option<bool>,
    /// Has this tag (user tag or TMDB keyword, case-insensitive).
    pub tag: Option<String>,
    /// Has this genre (case-insensitive).
    pub genre: Option<String>,
    /// At most this many (default and max 10,000).
    pub limit: Option<usize>,
}

const LIMIT_MAX: usize = 10_000;

fn list_contains(col: &str, n: usize) -> String {
    // ", "-joined lists: match whole entries.
    format!("(', ' || LOWER(COALESCE({col}, '')) || ', ') LIKE '%, ' || LOWER(?{n}) || ', %'")
}

/// Movies with at least one present file (at most `limit`, default and max 10,000).
pub fn movies(conn: &Connection, f: &MovieFilter) -> Result<Value> {
    movies_up_to(conn, f, f.limit.unwrap_or(LIMIT_MAX).min(LIMIT_MAX))
}

/// Every movie with a present file, however many (for plugin filters).
pub fn all_movies(conn: &Connection) -> Result<Value> {
    movies_up_to(conn, &MovieFilter::default(), i64::MAX as usize)
}

fn movies_up_to(conn: &Connection, f: &MovieFilter, limit: usize) -> Result<Value> {
    let sql = format!(
        "SELECT m.id, m.title, m.year, m.favorite, COALESCE(w.watched, 0), m.genres, m.rating, m.source, m.tmdb_id,
                m.runtime_min, m.certification, m.keywords, m.language, m.rt_score, m.added_at,
                (SELECT GROUP_CONCAT(t.tag, ', ') FROM user_tags t WHERE t.item_kind = 'movie' AND t.item_id = m.id)
         FROM movies m LEFT JOIN watch_state w ON w.movie_id = m.id
         WHERE EXISTS (SELECT 1 FROM files f WHERE f.movie_id = m.id AND f.missing = 0)
           AND (?1 IS NULL OR m.favorite = ?1)
           AND (?2 IS NULL OR COALESCE(w.watched, 0) = ?2)
           AND (?3 IS NULL OR {} OR EXISTS (SELECT 1 FROM user_tags t WHERE t.item_kind = 'movie'
                                         AND t.item_id = m.id AND t.tag = ?3 COLLATE NOCASE))
           AND (?4 IS NULL OR {})
         ORDER BY m.sort_title LIMIT ?5",
        list_contains("m.keywords", 3),
        list_contains("m.genres", 4),
    );
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![f.favorite, f.watched, f.tag, f.genre, limit], |r| {
        Ok(json!({
            "kind": "movie",
            "id": r.get::<_, i64>(0)?,
            "title": r.get::<_, String>(1)?,
            "year": r.get::<_, Option<i64>>(2)?,
            "favorite": r.get::<_, bool>(3)?,
            "watched": r.get::<_, bool>(4)?,
            "genres": split_list(r.get(5)?),
            "rating": r.get::<_, Option<f64>>(6)?,
            "source": r.get::<_, String>(7)?,
            "tmdb_id": r.get::<_, Option<i64>>(8)?,
            "runtime": r.get::<_, Option<i64>>(9)?,
            "certification": r.get::<_, Option<String>>(10)?,
            "keywords": split_list(r.get(11)?),
            "language": r.get::<_, Option<String>>(12)?,
            "rt_score": r.get::<_, Option<i64>>(13)?,
            "added_at": r.get::<_, i64>(14)?,
            "tags": split_list(r.get(15)?),
        }))
    })?;
    Ok(Value::Array(rows.collect::<rusqlite::Result<_>>()?))
}

/// Shows with at least one present episode file (at most `limit`, default and max 10,000).
pub fn shows(conn: &Connection, favorite: Option<bool>, limit: Option<usize>) -> Result<Value> {
    shows_up_to(conn, favorite, limit.unwrap_or(LIMIT_MAX).min(LIMIT_MAX))
}

/// Every show with a present episode file (for plugin filters).
pub fn all_shows(conn: &Connection) -> Result<Value> {
    shows_up_to(conn, None, i64::MAX as usize)
}

fn shows_up_to(conn: &Connection, favorite: Option<bool>, limit: usize) -> Result<Value> {
    let mut stmt = conn.prepare(
        "SELECT sh.id, sh.title, sh.year, sh.favorite, sh.genres, sh.status, sh.source, sh.tmdb_id, sh.folder_path,
                (SELECT GROUP_CONCAT(t.tag, ', ') FROM user_tags t WHERE t.item_kind = 'show' AND t.item_id = sh.id),
                (SELECT COUNT(*) FROM seasons se JOIN episodes e ON e.season_id = se.id
                 LEFT JOIN watch_state w ON w.episode_id = e.id
                 WHERE se.show_id = sh.id AND se.season_number > 0 AND COALESCE(w.watched, 0) = 0
                   AND EXISTS (SELECT 1 FROM file_episodes fe JOIN files f ON f.id = fe.file_id
                               WHERE fe.episode_id = e.id AND f.missing = 0))
         FROM shows sh
         WHERE EXISTS (SELECT 1 FROM seasons se JOIN episodes e ON e.season_id = se.id
                       JOIN file_episodes fe ON fe.episode_id = e.id JOIN files f ON f.id = fe.file_id
                       WHERE se.show_id = sh.id AND f.missing = 0)
           AND (?1 IS NULL OR sh.favorite = ?1)
         ORDER BY sh.sort_title LIMIT ?2",
    )?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt.query_map(params![favorite, limit], |r| {
        Ok(json!({
            "kind": "show",
            "id": r.get::<_, i64>(0)?,
            "title": r.get::<_, String>(1)?,
            "year": r.get::<_, Option<i64>>(2)?,
            "favorite": r.get::<_, bool>(3)?,
            "genres": split_list(r.get(4)?),
            "status": r.get::<_, Option<String>>(5)?,
            "source": r.get::<_, String>(6)?,
            "tmdb_id": r.get::<_, Option<i64>>(7)?,
            "path": r.get::<_, Option<String>>(8)?,
            "tags": split_list(r.get(9)?),
            "unwatched": r.get::<_, i64>(10)?,
        }))
    })?;
    Ok(Value::Array(rows.collect::<rusqlite::Result<_>>()?))
}

/// A show's episodes that have files, in order.
pub fn episodes(conn: &Connection, show_id: i64) -> Result<Value> {
    let mut stmt = conn.prepare(
        "SELECT e.id, se.season_number, e.episode_number, e.title, e.air_date,
                COALESCE(w.watched, 0), COALESCE(w.position_s, 0), w.duration_s,
                (SELECT f.path FROM file_episodes fe JOIN files f ON f.id = fe.file_id
                 WHERE fe.episode_id = e.id AND f.missing = 0 LIMIT 1)
         FROM episodes e JOIN seasons se ON se.id = e.season_id
         LEFT JOIN watch_state w ON w.episode_id = e.id
         WHERE se.show_id = ?1
         ORDER BY se.season_number = 0, se.season_number, e.episode_number",
    )?;
    let rows = stmt.query_map([show_id], |r| {
        Ok(json!({
            "kind": "episode",
            "id": r.get::<_, i64>(0)?,
            "show_id": show_id,
            "season": r.get::<_, i64>(1)?,
            "episode": r.get::<_, i64>(2)?,
            "title": r.get::<_, Option<String>>(3)?,
            "air_date": r.get::<_, Option<String>>(4)?,
            "watched": r.get::<_, bool>(5)?,
            "position": r.get::<_, f64>(6)?,
            "duration": r.get::<_, Option<f64>>(7)?,
            "path": r.get::<_, Option<String>>(8)?,
        }))
    })?;
    let all: Vec<Value> = rows.collect::<rusqlite::Result<_>>()?;
    Ok(Value::Array(all.into_iter().filter(|e| !e["path"].is_null()).collect()))
}

/// Resume position, duration, watched, last played (None = never played).
pub fn watch_state(conn: &Connection, kind: &str, id: i64) -> Result<Value> {
    let col = match kind {
        "movie" => "movie_id",
        "episode" => "episode_id",
        _ => return Ok(Value::Null),
    };
    Ok(conn
        .query_row(
            &format!("SELECT position_s, duration_s, watched, last_played FROM watch_state WHERE {col} = ?1"),
            [id],
            |r| {
                Ok(json!({
                    "position": r.get::<_, f64>(0)?,
                    "duration": r.get::<_, Option<f64>>(1)?,
                    "watched": r.get::<_, bool>(2)?,
                    "last_played": r.get::<_, Option<i64>>(3)?,
                }))
            },
        )
        .optional()?
        .unwrap_or(Value::Null))
}

/// Everything about one movie / show / episode (Null if there's no such item).
pub fn item(conn: &Connection, kind: &str, id: i64) -> Result<Value> {
    let mut v = match kind {
        "movie" => movie_item(conn, id)?,
        "show" => show_item(conn, id)?,
        "episode" => episode_item(conn, id)?,
        _ => None,
    };
    let Some(obj) = v.as_mut().and_then(Value::as_object_mut) else { return Ok(Value::Null) };
    obj.insert("tags".into(), json!(tags(conn, kind, id)?));
    if kind != "episode" {
        let ids: Map<String, Value> = crate::db::matching::external_ids(conn, kind, id)?
            .into_iter()
            .map(|(p, i)| (p, Value::String(i)))
            .collect();
        obj.insert("external_ids".into(), Value::Object(ids));
    }
    if kind != "show" {
        obj.insert("watch_state".into(), watch_state(conn, kind, id)?);
    }
    Ok(v.unwrap_or(Value::Null))
}

fn movie_item(conn: &Connection, id: i64) -> Result<Option<Value>> {
    let v = conn
        .query_row(
            "SELECT id, title, original_title, year, overview, tagline, runtime_min, genres, rating, certification,
                    directors, writers, studios, cast_list, language, keywords, rt_score, imdb_rating, metascore,
                    favorite, match_state, source, tmdb_id, imdb_id, added_at, release_date
             FROM movies WHERE id = ?1",
            [id],
            |r| {
                let cast: Vec<Value> = parse_cast(r.get::<_, Option<String>>(13)?.as_deref())
                    .into_iter()
                    .map(|c| json!({ "name": c.name, "character": c.character }))
                    .collect();
                Ok(json!({
                    "kind": "movie",
                    "id": r.get::<_, i64>(0)?,
                    "title": r.get::<_, String>(1)?,
                    "original_title": r.get::<_, Option<String>>(2)?,
                    "year": r.get::<_, Option<i64>>(3)?,
                    "overview": r.get::<_, Option<String>>(4)?,
                    "tagline": r.get::<_, Option<String>>(5)?,
                    "runtime": r.get::<_, Option<i64>>(6)?,
                    "genres": split_list(r.get(7)?),
                    "rating": r.get::<_, Option<f64>>(8)?,
                    "certification": r.get::<_, Option<String>>(9)?,
                    "directors": split_list(r.get(10)?),
                    "writers": split_list(r.get(11)?),
                    "studios": split_list(r.get(12)?),
                    "cast": cast,
                    "language": r.get::<_, Option<String>>(14)?,
                    "keywords": split_list(r.get(15)?),
                    "rt_score": r.get::<_, Option<i64>>(16)?,
                    "imdb_rating": r.get::<_, Option<f64>>(17)?,
                    "metascore": r.get::<_, Option<i64>>(18)?,
                    "favorite": r.get::<_, bool>(19)?,
                    "match_state": r.get::<_, String>(20)?,
                    "source": r.get::<_, String>(21)?,
                    "tmdb_id": r.get::<_, Option<i64>>(22)?,
                    "imdb_id": r.get::<_, Option<String>>(23)?,
                    "added_at": r.get::<_, i64>(24)?,
                    "release_date": r.get::<_, Option<String>>(25)?,
                }))
            },
        )
        .optional()?;
    let Some(mut v) = v else { return Ok(None) };
    let mut stmt = conn.prepare(
        "SELECT path, size, width, height, video_codec, hdr, audio_codec, audio_channels
         FROM files WHERE movie_id = ?1 AND missing = 0 ORDER BY size DESC",
    )?;
    let files: Vec<Value> = stmt
        .query_map([id], |r| {
            Ok(json!({
                "path": r.get::<_, String>(0)?,
                "size": r.get::<_, i64>(1)?,
                "width": r.get::<_, Option<i64>>(2)?,
                "height": r.get::<_, Option<i64>>(3)?,
                "video_codec": r.get::<_, Option<String>>(4)?,
                "hdr": r.get::<_, Option<String>>(5)?,
                "audio_codec": r.get::<_, Option<String>>(6)?,
                "audio_channels": r.get::<_, Option<i64>>(7)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    v["files"] = Value::Array(files);
    Ok(Some(v))
}

fn show_item(conn: &Connection, id: i64) -> Result<Option<Value>> {
    Ok(conn
        .query_row(
            "SELECT id, title, original_title, year, overview, genres, rating, status, first_air_date, folder_path,
                    favorite, match_state, source, tmdb_id, imdb_id, added_at
             FROM shows WHERE id = ?1",
            [id],
            |r| {
                Ok(json!({
                    "kind": "show",
                    "id": r.get::<_, i64>(0)?,
                    "title": r.get::<_, String>(1)?,
                    "original_title": r.get::<_, Option<String>>(2)?,
                    "year": r.get::<_, Option<i64>>(3)?,
                    "overview": r.get::<_, Option<String>>(4)?,
                    "genres": split_list(r.get(5)?),
                    "rating": r.get::<_, Option<f64>>(6)?,
                    "status": r.get::<_, Option<String>>(7)?,
                    "first_air_date": r.get::<_, Option<String>>(8)?,
                    "path": r.get::<_, Option<String>>(9)?,
                    "favorite": r.get::<_, bool>(10)?,
                    "match_state": r.get::<_, String>(11)?,
                    "source": r.get::<_, String>(12)?,
                    "tmdb_id": r.get::<_, Option<i64>>(13)?,
                    "imdb_id": r.get::<_, Option<String>>(14)?,
                    "added_at": r.get::<_, i64>(15)?,
                }))
            },
        )
        .optional()?)
}

fn episode_item(conn: &Connection, id: i64) -> Result<Option<Value>> {
    let v = conn
        .query_row(
            "SELECT e.id, e.title, e.overview, e.air_date, e.runtime_min, se.season_number, e.episode_number,
                    sh.id, sh.title
             FROM episodes e JOIN seasons se ON se.id = e.season_id JOIN shows sh ON sh.id = se.show_id
             WHERE e.id = ?1",
            [id],
            |r| {
                Ok(json!({
                    "kind": "episode",
                    "id": r.get::<_, i64>(0)?,
                    "title": r.get::<_, Option<String>>(1)?,
                    "overview": r.get::<_, Option<String>>(2)?,
                    "air_date": r.get::<_, Option<String>>(3)?,
                    "runtime": r.get::<_, Option<i64>>(4)?,
                    "season": r.get::<_, i64>(5)?,
                    "episode": r.get::<_, i64>(6)?,
                    "show_id": r.get::<_, i64>(7)?,
                    "show": r.get::<_, String>(8)?,
                }))
            },
        )
        .optional()?;
    let Some(mut v) = v else { return Ok(None) };
    let mut stmt = conn.prepare(
        "SELECT f.path FROM file_episodes fe JOIN files f ON f.id = fe.file_id
         WHERE fe.episode_id = ?1 AND f.missing = 0 ORDER BY f.size DESC",
    )?;
    let files: Vec<String> = stmt.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    v["files"] = json!(files);
    Ok(Some(v))
}

/// Movies and shows whose title, original title, director or cast contains `q`
/// (case-insensitive), at most 200.
pub fn search(conn: &Connection, q: &str) -> Result<Value> {
    let q = q.trim();
    if q.is_empty() {
        return Ok(Value::Array(Vec::new()));
    }
    let mut stmt = conn.prepare(
        "SELECT 'movie', id, title, year, sort_title FROM movies m
         WHERE (title LIKE '%' || ?1 || '%' OR original_title LIKE '%' || ?1 || '%'
                OR directors LIKE '%' || ?1 || '%' OR cast_list LIKE '%' || ?1 || '%')
           AND EXISTS (SELECT 1 FROM files f WHERE f.movie_id = m.id AND f.missing = 0)
         UNION ALL
         SELECT 'show', id, title, year, sort_title FROM shows
         WHERE title LIKE '%' || ?1 || '%' OR original_title LIKE '%' || ?1 || '%'
         ORDER BY 5 LIMIT 200",
    )?;
    let rows = stmt.query_map([q], |r| {
        Ok(json!({
            "kind": r.get::<_, String>(0)?,
            "id": r.get::<_, i64>(1)?,
            "title": r.get::<_, String>(2)?,
            "year": r.get::<_, Option<i64>>(3)?,
        }))
    })?;
    Ok(Value::Array(rows.collect::<rusqlite::Result<_>>()?))
}

fn split_list(s: Option<String>) -> Vec<String> {
    s.map(|s| s.split(", ").filter(|p| !p.is_empty()).map(str::to_owned).collect()).unwrap_or_default()
}

/// Seconds since the epoch (for plugins' own bookkeeping).
pub fn timestamp() -> i64 {
    now()
}
