//! Manual "fix match": search TMDB for candidates, then re-match one item to the
//! chosen id. Unlike the background sync this is all-or-nothing: the network
//! work happens first and the DB is only touched if it all succeeded.

use std::sync::Arc;

use marquee_core::db::matching;
use marquee_core::rusqlite::Connection;
use marquee_core::{Error, Result};

use crate::sync::{Ctx, Done, movie_meta, movie_task, show_meta, show_task};
use crate::tmdb::{TmdbError, non_empty, year_of};

/// One search candidate.
#[derive(Debug, Clone)]
pub struct Hit {
    pub tmdb_id: u32,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<u16>,
    pub overview: Option<String>,
}

fn meta_err(e: TmdbError) -> Error {
    Error::Metadata(e.to_string())
}

/// A TMDB id typed or pasted instead of a title: `tmdb:603`,
/// `https://www.themoviedb.org/movie/603-the-matrix`. A bare number is a title
/// ("1917", "2012").
pub fn tmdb_ref(query: &str) -> Option<u32> {
    let q = query.trim();
    if let Some(id) = q.strip_prefix("tmdb:").or_else(|| q.strip_prefix("tmdbid-")) {
        return id.trim().parse().ok();
    }
    let (_, rest) = q.split_once("themoviedb.org/")?;
    let rest = rest.split_once('/')?.1; // skip "movie" / "tv"
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Candidates for `query` (title, or a TMDB id/URL which is looked up directly).
pub async fn search(ctx: &Ctx, shows: bool, query: &str, year: Option<u16>) -> Result<Vec<Hit>> {
    let t = &ctx.tmdb;
    if let Some(id) = tmdb_ref(query) {
        let hit = if shows {
            let m = show_meta(t.tv(id).await.map_err(meta_err)?);
            Hit {
                tmdb_id: m.tmdb_id,
                title: m.title,
                original_title: m.original_title,
                year: m.year,
                overview: m.overview,
            }
        } else {
            let m = movie_meta(t.movie(id).await.map_err(meta_err)?, &ctx.region);
            Hit {
                tmdb_id: m.tmdb_id,
                title: m.title,
                original_title: m.original_title,
                year: m.year,
                overview: m.overview,
            }
        };
        return Ok(vec![hit]);
    }
    let original = |o: Option<String>, title: &str| non_empty(o).filter(|o| o != title);
    Ok(if shows {
        t.search_tv(query, year)
            .await
            .map_err(meta_err)?
            .into_iter()
            .map(|h| Hit {
                tmdb_id: h.id,
                original_title: original(h.original_name, &h.name),
                title: h.name,
                year: year_of(h.first_air_date.as_deref()),
                overview: non_empty(h.overview),
            })
            .collect()
    } else {
        t.search_movie(query, year)
            .await
            .map_err(meta_err)?
            .into_iter()
            .map(|h| Hit {
                tmdb_id: h.id,
                original_title: original(h.original_title, &h.title),
                title: h.title,
                year: year_of(h.release_date.as_deref()),
                overview: non_empty(h.overview),
            })
            .collect()
    })
}

/// Re-match movie `id` to `tmdb_id`. Returns the surviving row id (different
/// if it was merged into a row that already had that TMDB id).
pub async fn fix_movie(conn: &mut Connection, ctx: &Arc<Ctx>, id: i64, tmdb_id: u32) -> Result<i64> {
    let mut job = matching::movie_job(conn, id)?.ok_or_else(|| Error::Metadata(format!("no movie with id {id}")))?;
    job.tmdb_id = Some(tmdb_id);
    job.imdb_id = None;
    let Done::Movie(_, art, result) = movie_task(Arc::clone(ctx), job).await else {
        unreachable!("a fresh job always fetches details")
    };
    let meta = result.map_err(meta_err)?;
    let tx = conn.transaction()?;
    let kept = matching::rematch_movie(&tx, id, &meta, &art)?;
    tx.commit()?;
    Ok(kept)
}

/// Re-match show `id` to `tmdb_id`, refetching every local season.
pub async fn fix_show(conn: &mut Connection, ctx: &Arc<Ctx>, id: i64, tmdb_id: u32) -> Result<i64> {
    let mut job = matching::show_job(conn, id)?.ok_or_else(|| Error::Metadata(format!("no show with id {id}")))?;
    job.tmdb_id = Some(tmdb_id);
    job.imdb_id = None;
    let Done::Show(_, art, result) = show_task(Arc::clone(ctx), job).await else { unreachable!() };
    let r = result.map_err(meta_err)?;
    let details = r.details.ok_or_else(|| Error::Metadata("TMDB returned no show details".into()))?;
    let tx = conn.transaction()?;
    let kept = matching::rematch_show(&tx, id, &details, &art, &r.seasons, &r.fetched)?;
    tx.commit()?;
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::tmdb_ref;

    #[test]
    fn tmdb_refs() {
        assert_eq!(tmdb_ref(" tmdb:603 "), Some(603));
        assert_eq!(tmdb_ref("tmdbid-603"), Some(603));
        assert_eq!(tmdb_ref("https://www.themoviedb.org/movie/603-the-matrix"), Some(603));
        assert_eq!(tmdb_ref("https://www.themoviedb.org/tv/1396-breaking-bad/season/1"), Some(1396));
        assert_eq!(tmdb_ref("The Matrix"), None);
        assert_eq!(tmdb_ref("1917"), None);
    }
}
