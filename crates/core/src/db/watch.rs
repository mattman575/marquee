//! Watch state: resume position and watched flag, keyed to the item (movie or
//! episode), not the file — so upgrading a file keeps progress.

use rusqlite::{Connection, OptionalExtension, params};

use super::queries::now;
use crate::Result;

/// Fraction of the runtime after which an item counts as watched.
pub const WATCHED_AT: f64 = 0.90;
/// Don't offer to resume from the first few seconds.
pub const MIN_RESUME_S: f64 = 30.0;

/// What a playback updates. A multi-episode file updates every episode in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchTarget {
    /// A movie row id.
    Movie(i64),
    /// Episode row ids (several for a multi-episode file).
    Episodes(Vec<i64>),
}

pub use crate::model::WatchState;

impl WatchState {
    /// Where to resume from, if anywhere.
    pub fn resume_point(&self) -> Option<f64> {
        let near_end = self.duration.is_some_and(|d| d > 0.0 && self.position >= d * WATCHED_AT);
        (self.position >= MIN_RESUME_S && !near_end).then_some(self.position)
    }

    /// Progress 0..1 for a progress bar, when partially watched.
    pub fn progress(&self) -> Option<f32> {
        self.resume_point()?;
        let d = self.duration.filter(|d| *d > 0.0)?;
        Some((self.position / d).clamp(0.0, 1.0) as f32)
    }
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<WatchState> {
    Ok(WatchState { position: r.get(0)?, duration: r.get(1)?, watched: r.get(2)?, last_played: r.get(3)? })
}

/// State of a movie, or of the first episode of a (multi-episode) file.
pub fn watch_state(conn: &Connection, target: &WatchTarget) -> Result<Option<WatchState>> {
    let (sql, id) = match target {
        WatchTarget::Movie(id) => {
            ("SELECT position_s, duration_s, watched, last_played FROM watch_state WHERE movie_id = ?1", *id)
        }
        WatchTarget::Episodes(ids) => match ids.first() {
            Some(id) => {
                ("SELECT position_s, duration_s, watched, last_played FROM watch_state WHERE episode_id = ?1", *id)
            }
            None => return Ok(None),
        },
    };
    Ok(conn.query_row(sql, [id], row).optional()?)
}

const UPSERT_MOVIE: &str = "INSERT INTO watch_state (movie_id, position_s, duration_s, watched, last_played)
     VALUES (?1, ?2, ?3, ?4, ?5)
     ON CONFLICT(movie_id) DO UPDATE SET
        position_s = excluded.position_s,
        duration_s = COALESCE(excluded.duration_s, duration_s),
        watched = CASE WHEN ?6 THEN excluded.watched ELSE MAX(watched, excluded.watched) END,
        last_played = COALESCE(excluded.last_played, last_played)";
const UPSERT_EPISODE: &str = "INSERT INTO watch_state (episode_id, position_s, duration_s, watched, last_played)
     VALUES (?1, ?2, ?3, ?4, ?5)
     ON CONFLICT(episode_id) DO UPDATE SET
        position_s = excluded.position_s,
        duration_s = COALESCE(excluded.duration_s, duration_s),
        watched = CASE WHEN ?6 THEN excluded.watched ELSE MAX(watched, excluded.watched) END,
        last_played = COALESCE(excluded.last_played, last_played)";

fn upsert(
    conn: &Connection,
    target: &WatchTarget,
    position: f64,
    duration: Option<f64>,
    watched: bool,
    last_played: Option<i64>,
    force_watched: bool,
) -> Result<()> {
    match target {
        WatchTarget::Movie(id) => {
            conn.prepare_cached(UPSERT_MOVIE)?.execute(params![
                id,
                position,
                duration,
                watched,
                last_played,
                force_watched
            ])?;
        }
        WatchTarget::Episodes(ids) => {
            let mut stmt = conn.prepare_cached(UPSERT_EPISODE)?;
            for id in ids {
                stmt.execute(params![id, position, duration, watched, last_played, force_watched])?;
            }
        }
    }
    Ok(())
}

/// Save playback progress. Past `WATCHED_AT` (or `finished`) the item becomes
/// watched and its resume point is cleared. Never un-watches. Returns whether
/// this update completed the item.
pub fn record_progress(
    conn: &Connection,
    target: &WatchTarget,
    position: f64,
    duration: Option<f64>,
    finished: bool,
) -> Result<bool> {
    let duration = match duration.filter(|d| d.is_finite() && *d > 0.0) {
        Some(d) => Some(d),
        None => watch_state(conn, target)?.and_then(|s| s.duration),
    };
    let done = finished || duration.is_some_and(|d| position >= d * WATCHED_AT);
    let position = if done { 0.0 } else { position.max(0.0) };
    upsert(conn, target, position, duration, done, Some(now()), false)?;
    Ok(done)
}

/// Manual "mark (un)watched": also clears the resume point.
pub fn set_watched(conn: &Connection, target: &WatchTarget, watched: bool) -> Result<()> {
    upsert(conn, target, 0.0, None, watched, None, true)
}

/// Which item(s) a file belongs to.
pub fn target_for_file(conn: &Connection, file_id: i64) -> Result<Option<WatchTarget>> {
    let movie: Option<i64> =
        conn.query_row("SELECT movie_id FROM files WHERE id = ?1", [file_id], |r| r.get(0)).optional()?.flatten();
    if let Some(m) = movie {
        return Ok(Some(WatchTarget::Movie(m)));
    }
    let mut stmt = conn.prepare(
        "SELECT fe.episode_id FROM file_episodes fe
         JOIN episodes e ON e.id = fe.episode_id
         WHERE fe.file_id = ?1 ORDER BY e.episode_number",
    )?;
    let eps: Vec<i64> = stmt.query_map([file_id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok((!eps.is_empty()).then_some(WatchTarget::Episodes(eps)))
}

/// What to play for a file: its path, a display title ("Heat (1995)",
/// "Lost – S01E02 – Pilot") and the item(s) it updates.
#[derive(Debug, Clone)]
pub struct Playable {
    /// File row id.
    pub file_id: i64,
    /// Absolute file path.
    pub path: String,
    /// Title for the player window.
    pub title: String,
    /// The movie or episodes being played.
    pub target: WatchTarget,
    /// Current watch state, if it has been played before.
    pub state: Option<WatchState>,
}

/// What playing a file needs: path, title, target and resume state.
pub fn playable(conn: &Connection, file_id: i64) -> Result<Option<Playable>> {
    let path: Option<String> =
        conn.query_row("SELECT path FROM files WHERE id = ?1 AND missing = 0", [file_id], |r| r.get(0)).optional()?;
    let Some(path) = path else { return Ok(None) };
    let Some(target) = target_for_file(conn, file_id)? else { return Ok(None) };
    let title = match &target {
        WatchTarget::Movie(id) => conn.query_row("SELECT title, year FROM movies WHERE id = ?1", [id], |r| {
            let (t, y): (String, Option<i64>) = (r.get(0)?, r.get(1)?);
            Ok(y.map_or(t.clone(), |y| format!("{t} ({y})")))
        })?,
        WatchTarget::Episodes(ids) => conn.query_row(
            "SELECT sh.title, se.season_number, e.episode_number, e.title FROM episodes e
             JOIN seasons se ON se.id = e.season_id JOIN shows sh ON sh.id = se.show_id WHERE e.id = ?1",
            [ids[0]],
            |r| {
                let (show, s, e, t): (String, u32, u32, Option<String>) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                let mut eps = format!("S{s:02}E{e:02}");
                if ids.len() > 1 {
                    eps.push_str(&format!("-E{:02}", e + ids.len() as u32 - 1));
                }
                Ok(match t {
                    Some(t) => format!("{show} – {eps} – {t}"),
                    None => format!("{show} – {eps}"),
                })
            },
        )?,
    };
    let state = watch_state(conn, &target)?;
    Ok(Some(Playable { file_id, path, title, target, state }))
}

/// Resolve a CLI argument: an exact file path, else the best movie whose title
/// contains `query` (its largest present file).
pub fn find_playable(conn: &Connection, query: &str) -> Result<Option<Playable>> {
    let by_path: Option<i64> =
        conn.query_row("SELECT id FROM files WHERE path = ?1 AND missing = 0", [query], |r| r.get(0)).optional()?;
    let file_id = match by_path {
        Some(id) => Some(id),
        None => conn
            .query_row(
                "SELECT f.id FROM movies m JOIN files f ON f.movie_id = m.id AND f.missing = 0
                 WHERE m.title LIKE '%' || ?1 || '%'
                 ORDER BY (lower(m.title) = lower(?1)) DESC, m.sort_title, f.size DESC LIMIT 1",
                [query],
                |r| r.get(0),
            )
            .optional()?,
    };
    match file_id {
        Some(id) => playable(conn, id),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::queries::{self, MovieRecord};

    fn setup() -> (Connection, i64, i64) {
        let conn = crate::db::open_in_memory().unwrap();
        let m = queries::find_or_create_movie(
            &conn,
            &MovieRecord { title: "Heat".into(), year: Some(1995), ..Default::default() },
        )
        .unwrap();
        let f = queries::upsert_file(&conn, "/m/heat.mkv", 1, 1, "/m", Some(m)).unwrap();
        (conn, m, f)
    }

    #[test]
    fn progress_resume_and_watched() {
        let (conn, m, f) = setup();
        let t = target_for_file(&conn, f).unwrap().unwrap();
        assert_eq!(t, WatchTarget::Movie(m));
        let p = find_playable(&conn, "hea").unwrap().unwrap();
        assert_eq!((p.title.as_str(), p.path.as_str()), ("Heat (1995)", "/m/heat.mkv"));
        assert_eq!(find_playable(&conn, "/m/heat.mkv").unwrap().unwrap().file_id, f);
        assert!(find_playable(&conn, "nothing like it").unwrap().is_none());
        assert!(watch_state(&conn, &t).unwrap().is_none());

        // Early quit: stored, but too early to offer resume.
        assert!(!record_progress(&conn, &t, 12.0, Some(6000.0), false).unwrap());
        assert_eq!(watch_state(&conn, &t).unwrap().unwrap().resume_point(), None);

        // Halfway: resumable, with progress.
        record_progress(&conn, &t, 3000.0, Some(6000.0), false).unwrap();
        let s = watch_state(&conn, &t).unwrap().unwrap();
        assert_eq!(s.resume_point(), Some(3000.0));
        assert_eq!(s.progress(), Some(0.5));
        assert!(!s.watched && s.last_played.is_some());

        // 90%: watched, resume cleared.
        assert!(record_progress(&conn, &t, 5450.0, None, false).unwrap()); // duration remembered from before
        let s = watch_state(&conn, &t).unwrap().unwrap();
        assert!(s.watched);
        assert_eq!(s.resume_point(), None);

        // Re-watching part of it keeps it watched but remembers the position.
        record_progress(&conn, &t, 600.0, Some(6000.0), false).unwrap();
        let s = watch_state(&conn, &t).unwrap().unwrap();
        assert!(s.watched);
        assert_eq!(s.resume_point(), Some(600.0));

        set_watched(&conn, &t, false).unwrap();
        let s = watch_state(&conn, &t).unwrap().unwrap();
        assert!(!s.watched);
        assert_eq!(s.position, 0.0);
        assert_eq!(s.duration, Some(6000.0)); // manual toggle keeps the known duration
    }

    #[test]
    fn eof_marks_watched_and_multi_episode_files_update_all() {
        let conn = crate::db::open_in_memory().unwrap();
        let show =
            queries::find_or_create_show(&conn, &queries::ShowRecord { title: "Lost".into(), ..Default::default() })
                .unwrap();
        let season = queries::find_or_create_season(&conn, show, 1).unwrap();
        let e1 = queries::find_or_create_episode(&conn, season, 1, None).unwrap();
        let e2 = queries::find_or_create_episode(&conn, season, 2, None).unwrap();
        let f = queries::upsert_file(&conn, "/tv/lost.s01e01-e02.mkv", 1, 1, "/tv", None).unwrap();
        queries::set_file_episodes(&conn, f, &[e2, e1]).unwrap();

        let t = target_for_file(&conn, f).unwrap().unwrap();
        assert_eq!(t, WatchTarget::Episodes(vec![e1, e2]));
        assert_eq!(playable(&conn, f).unwrap().unwrap().title, "Lost – S01E01-E02");
        assert!(record_progress(&conn, &t, 100.0, Some(5000.0), true).unwrap());
        for e in [e1, e2] {
            assert!(watch_state(&conn, &WatchTarget::Episodes(vec![e])).unwrap().unwrap().watched);
        }
    }
}
