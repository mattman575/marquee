//! Orchestration: read jobs from the DB, run network/image work concurrently,
//! write results back. Only this (driving) task touches the `Connection`;
//! spawned tasks never see it, so nothing here needs a DB pool or locks.

use std::path::PathBuf;
use std::sync::Arc;

use marquee_core::config::Config;
use marquee_core::db::matching::{
    self, ArtCache, EpisodeMeta, MovieJob, MovieMeta, MovieRatings, SeasonMeta, ShowJob, ShowMeta,
};
use marquee_core::images::{
    FANART_WIDTHS, POSTER_WIDTHS, SEASON_POSTER_WIDTHS, STILL_WIDTHS, local_stem, movie_stem, season_stem, show_stem,
    still_stem,
};
use marquee_core::rusqlite::Connection;
use marquee_core::{Error, Result};
use tokio::task::JoinSet;

use crate::art;
use crate::omdb::Omdb;
use crate::score::{Candidate, pick};
use crate::tmdb::{MovieDetails, SeasonDetails, Tmdb, TmdbError, TvDetails, non_empty, year_of};
use marquee_core::model::CastMember;

/// Write results in batches of up to this many items per transaction.
const BATCH: usize = 50;

pub struct Ctx {
    pub tmdb: Tmdb,
    pub images_dir: PathBuf,
    pub download_stills: bool,
    /// Rotten Tomatoes / IMDb / Metacritic scores, if an OMDb key is set.
    pub omdb: Option<Omdb>,
    /// Country for age ratings ("US" from "en-US").
    pub region: String,
}

impl Ctx {
    pub fn from_config(cfg: &Config) -> Result<Arc<Self>> {
        let key = cfg
            .tmdb_api_key
            .as_deref()
            .ok_or_else(|| Error::Config("no TMDB API key: set tmdb_api_key in the config or TMDB_API_KEY".into()))?;
        let tmdb = Tmdb::new(key, &cfg.language, cfg.tmdb_concurrency).map_err(|e| Error::Config(e.to_string()))?;
        let omdb = match cfg.omdb_api_key.as_deref() {
            Some(k) => Some(Omdb::new(k).map_err(|e| Error::Config(e.to_string()))?),
            None => None,
        };
        Ok(Arc::new(Ctx {
            tmdb,
            images_dir: marquee_core::images::images_dir()?,
            download_stills: cfg.download_stills,
            omdb,
            region: region_of(&cfg.language),
        }))
    }
}

#[derive(Debug, Clone)]
pub enum Outcome {
    Matched {
        tmdb_id: u32,
        title: String,
        year: Option<u16>,
    },
    /// Season/episode refresh of an already-matched show.
    Updated {
        episodes: usize,
    },
    NotFound,
    Error(String),
}

#[derive(Debug, Clone)]
pub enum Event {
    Planned { movies: usize, shows: usize },
    Movie { title: String, year: Option<u16>, outcome: Outcome },
    Show { title: String, year: Option<u16>, outcome: Outcome },
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Summary {
    pub matched: usize,
    pub updated: usize,
    pub not_found: usize,
    pub errors: usize,
}

/// Match every unmatched movie/show and fetch metadata for new episodes of
/// matched shows. Matched movies are never touched again.
pub async fn match_pending(
    conn: &mut Connection,
    ctx: &Arc<Ctx>,
    retry_failed: bool,
    on_event: impl FnMut(&Event),
) -> Result<Summary> {
    let movies = matching::pending_movies(conn, retry_failed, ctx.omdb.is_some())?;
    let shows = matching::pending_shows(conn, retry_failed)?;
    run(conn, ctx, movies, shows, on_event).await
}

/// Manual refresh of matched shows: ongoing ones by default, or `all`, or those
/// whose title contains `filter`.
pub async fn refresh_shows(
    conn: &mut Connection,
    ctx: &Arc<Ctx>,
    filter: Option<&str>,
    all: bool,
    on_event: impl FnMut(&Event),
) -> Result<Summary> {
    let shows = matching::refreshable_shows(conn, filter, all)?;
    run(conn, ctx, Vec::new(), shows, on_event).await
}

/// Run a future to completion on a private current-thread runtime
/// (for one-shot callers like the CLI).
pub fn block_on<F: std::future::Future>(f: F) -> F::Output {
    runtime().block_on(f)
}

/// A current-thread runtime for a long-lived worker thread. Keep it for the
/// thread's lifetime and use it for every call: the HTTP client's pooled
/// connections belong to the runtime they were opened on.
pub fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime")
}

// ---------------------------------------------------------------- driver

pub(crate) enum Done {
    Movie(MovieJob, ArtCache, std::result::Result<MovieMeta, TmdbError>),
    /// Scores only, for a movie that has everything else.
    Ratings(MovieJob, std::result::Result<MovieRatings, String>),
    /// Nothing done (OMDb refused the key earlier in this run; reported once).
    Skipped,
    Show(ShowJob, ArtCache, std::result::Result<ShowResult, TmdbError>),
}

pub(crate) struct ShowResult {
    pub(crate) details: Option<ShowMeta>,
    pub(crate) seasons: Vec<SeasonMeta>,
    pub(crate) fetched: Vec<u32>,
}

async fn run(
    conn: &mut Connection,
    ctx: &Arc<Ctx>,
    movies: Vec<MovieJob>,
    shows: Vec<ShowJob>,
    mut on_event: impl FnMut(&Event),
) -> Result<Summary> {
    on_event(&Event::Planned { movies: movies.len(), shows: shows.len() });
    let mut set = JoinSet::new();
    for job in movies {
        let ctx = Arc::clone(ctx);
        set.spawn(async move { movie_task(ctx, job).await });
    }
    for job in shows {
        let ctx = Arc::clone(ctx);
        set.spawn(async move { show_task(ctx, job).await });
    }

    let mut summary = Summary::default();
    let mut buf: Vec<Done> = Vec::new();
    loop {
        // Drain whatever is ready, then flush before waiting: batches form
        // naturally without holding finished results back.
        let next = match set.try_join_next() {
            Some(r) => Some(r),
            None => {
                flush(conn, &mut buf, &mut summary, &mut on_event)?;
                set.join_next().await
            }
        };
        let Some(joined) = next else { break };
        let done = joined.map_err(|e| Error::Config(format!("metadata task panicked: {e}")))?;
        if is_unauthorized(&done) {
            set.abort_all();
            flush(conn, &mut buf, &mut summary, &mut on_event)?;
            return Err(Error::Config(TmdbError::Unauthorized.to_string()));
        }
        buf.push(done);
        if buf.len() >= BATCH {
            flush(conn, &mut buf, &mut summary, &mut on_event)?;
        }
    }
    flush(conn, &mut buf, &mut summary, &mut on_event)?;
    Ok(summary)
}

fn is_unauthorized(d: &Done) -> bool {
    matches!(d, Done::Movie(_, _, Err(TmdbError::Unauthorized)) | Done::Show(_, _, Err(TmdbError::Unauthorized)))
}

/// NotFound is a definitive "no match" (don't retry automatically); anything else
/// is transient and the row stays 'unmatched' for the next run.
fn failure_state(e: &TmdbError) -> &'static str {
    if matches!(e, TmdbError::NotFound) { "failed" } else { "unmatched" }
}

fn flush(
    conn: &mut Connection,
    buf: &mut Vec<Done>,
    summary: &mut Summary,
    on_event: &mut impl FnMut(&Event),
) -> Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    for done in buf.drain(..) {
        match done {
            Done::Movie(job, art, Ok(meta)) => {
                matching::apply_movie_match(&tx, job.id, &meta, &art)?;
                let outcome = if job.matched {
                    summary.updated += 1;
                    Outcome::Updated { episodes: 0 }
                } else {
                    summary.matched += 1;
                    Outcome::Matched { tmdb_id: meta.tmdb_id, title: meta.title, year: meta.year }
                };
                on_event(&Event::Movie { title: job.title, year: job.year, outcome });
            }
            Done::Movie(job, art, Err(e)) => {
                // A failed details refresh must not un-match an already matched movie.
                if !job.matched {
                    matching::record_movie_failure(&tx, job.id, failure_state(&e), &e.to_string(), &art)?;
                }
                let outcome = count_failure(summary, e);
                on_event(&Event::Movie { title: job.title, year: job.year, outcome });
            }
            Done::Ratings(job, Ok(r)) => {
                matching::apply_movie_ratings(&tx, job.id, &r)?;
                summary.updated += 1;
                on_event(&Event::Movie { title: job.title, year: job.year, outcome: Outcome::Updated { episodes: 0 } });
            }
            Done::Skipped => {}
            Done::Ratings(job, Err(e)) => {
                summary.errors += 1;
                on_event(&Event::Movie { title: job.title, year: job.year, outcome: Outcome::Error(e) });
            }
            Done::Show(job, art, Ok(r)) => {
                matching::apply_show_match(&tx, job.id, r.details.as_ref(), &art, &r.seasons, &r.fetched)?;
                let outcome = match r.details {
                    Some(d) => {
                        summary.matched += 1;
                        Outcome::Matched { tmdb_id: d.tmdb_id, title: d.title, year: d.year }
                    }
                    None => {
                        summary.updated += 1;
                        Outcome::Updated { episodes: r.seasons.iter().map(|s| s.episodes.len()).sum() }
                    }
                };
                on_event(&Event::Show { title: job.title, year: job.year, outcome });
            }
            Done::Show(job, art, Err(e)) => {
                // A failed season refresh must not un-match an already matched show.
                if job.fetch_details && job.tmdb_id.is_none() {
                    matching::record_show_failure(&tx, job.id, failure_state(&e), &e.to_string(), &art)?;
                }
                let outcome = count_failure(summary, e);
                on_event(&Event::Show { title: job.title, year: job.year, outcome });
            }
        }
    }
    tx.commit()?;
    Ok(())
}

fn count_failure(summary: &mut Summary, e: TmdbError) -> Outcome {
    if matches!(e, TmdbError::NotFound) {
        summary.not_found += 1;
        Outcome::NotFound
    } else {
        summary.errors += 1;
        Outcome::Error(e.to_string())
    }
}

// ---------------------------------------------------------------- images

async fn cache_remote(ctx: &Ctx, size: &str, remote: &str, stem: String, widths: &'static [u32]) -> Option<String> {
    if art::all_cached(&ctx.images_dir, &stem, widths) {
        return Some(stem);
    }
    let bytes = ctx.tmdb.image(size, remote).await.ok()?;
    let dir = ctx.images_dir.clone();
    let s = stem.clone();
    let ok = tokio::task::spawn_blocking(move || art::write_variants(&bytes, &dir, &s, widths)).await;
    matches!(ok, Ok(Ok(()))).then_some(stem)
}

async fn cache_local(ctx: &Ctx, path: &str, stem: String, widths: &'static [u32]) -> Option<String> {
    if art::all_cached(&ctx.images_dir, &stem, widths) {
        return Some(stem);
    }
    let dir = ctx.images_dir.clone();
    let (s, p) = (stem.clone(), path.to_owned());
    let ok = tokio::task::spawn_blocking(move || {
        let bytes = std::fs::read(&p)?;
        art::write_variants(&bytes, &dir, &s, widths)
    })
    .await;
    matches!(ok, Ok(Ok(()))).then_some(stem)
}

/// Local sidecar art wins; TMDB art fills the gaps.
async fn item_art(
    ctx: &Ctx,
    kind: &str,
    row_id: i64,
    local: (Option<&str>, Option<&str>),
    remote: Option<(String, String)>, // (poster stem, fanart stem) for TMDB art
    remote_paths: (Option<&str>, Option<&str>),
) -> ArtCache {
    let mut art = ArtCache::default();
    if let Some(p) = local.0 {
        art.poster = cache_local(ctx, p, local_stem(kind, row_id, "poster"), POSTER_WIDTHS).await;
    }
    if let Some(p) = local.1 {
        art.fanart = cache_local(ctx, p, local_stem(kind, row_id, "fanart"), FANART_WIDTHS).await;
    }
    if let Some((poster_stem, fanart_stem)) = remote {
        if art.poster.is_none()
            && let Some(p) = remote_paths.0
        {
            art.poster = cache_remote(ctx, "w780", p, poster_stem, POSTER_WIDTHS).await;
        }
        if art.fanart.is_none()
            && let Some(p) = remote_paths.1
        {
            art.fanart = cache_remote(ctx, "w1280", p, fanart_stem, FANART_WIDTHS).await;
        }
    }
    art
}

// ---------------------------------------------------------------- movies

fn movie_candidates(hits: Vec<crate::tmdb::MovieHit>) -> Vec<Candidate> {
    hits.into_iter()
        .map(|h| Candidate {
            id: h.id,
            year: year_of(h.release_date.as_deref()),
            title: h.title,
            original_title: h.original_title,
        })
        .collect()
}

async fn resolve_movie(tmdb: &Tmdb, job: &MovieJob) -> std::result::Result<u32, TmdbError> {
    if let Some(id) = job.tmdb_id {
        return Ok(id);
    }
    if let Some(imdb) = &job.imdb_id
        && let (Some(id), _) = tmdb.find_imdb(imdb).await?
    {
        return Ok(id);
    }
    let hits = movie_candidates(tmdb.search_movie(&job.title, job.year).await?);
    if let Some(id) = pick(&job.title, job.year, &hits) {
        return Ok(id);
    }
    // The year filter is strict on TMDB's side; retry without it (pick still scores the year).
    if job.year.is_some() {
        let hits = movie_candidates(tmdb.search_movie(&job.title, None).await?);
        if let Some(id) = pick(&job.title, job.year, &hits) {
            return Ok(id);
        }
    }
    Err(TmdbError::NotFound)
}

/// "en-US" -> "US"; just a language ("de") -> its usual country; else "US".
fn region_of(language: &str) -> String {
    match language.split_once('-') {
        Some((_, r)) if r.len() == 2 => r.to_uppercase(),
        _ => match language {
            "en" => "US",
            "de" => "DE",
            "fr" => "FR",
            "es" => "ES",
            "it" => "IT",
            "ja" => "JP",
            "ko" => "KR",
            "pt" => "BR",
            "nl" => "NL",
            "sv" => "SE",
            _ => "US",
        }
        .to_owned(),
    }
}

/// Age rating for `region` (falling back to the US): the theatrical release's if
/// it has one, else any release's.
fn certification(d: &MovieDetails, region: &str) -> Option<String> {
    let results = &d.release_dates.as_ref()?.results;
    let for_country = |c: &str| {
        let rel = &results.iter().find(|r| r.iso_3166_1 == c)?.release_dates;
        let rated = |r: &&crate::tmdb::Release| !r.certification.trim().is_empty();
        rel.iter()
            .filter(rated)
            .find(|r| r.kind == 3)
            .or_else(|| rel.iter().find(rated))
            .map(|r| r.certification.trim().to_owned())
    };
    for_country(region).or_else(|| for_country("US"))
}

/// Up to `max` distinct names, ", "-joined.
fn names<'a>(it: impl Iterator<Item = &'a str>, max: usize) -> Option<String> {
    let mut out: Vec<&str> = Vec::new();
    for n in it {
        if !out.contains(&n) && out.len() < max {
            out.push(n);
        }
    }
    (!out.is_empty()).then(|| out.join(", "))
}

pub(crate) fn movie_meta(d: MovieDetails, region: &str) -> MovieMeta {
    let genres = d.genres.iter().map(|g| g.name.as_str()).collect::<Vec<_>>().join(", ");
    let credits = d.credits.clone().unwrap_or_default();
    let crew = |pred: &dyn Fn(&crate::tmdb::CrewCredit) -> bool, max| {
        names(credits.crew.iter().filter(|c| pred(c)).map(|c| c.name.as_str()), max)
    };
    let mut cast = credits.cast.clone();
    cast.sort_by_key(|c| c.order);
    let language = d.original_language.as_deref().map(|code| {
        d.spoken_languages
            .iter()
            .find(|l| l.iso_639_1 == code)
            .and_then(|l| l.english_name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| code.to_uppercase())
    });
    MovieMeta {
        certification: certification(&d, region),
        directors: crew(&|c| c.job == "Director", 4),
        writers: crew(
            &|c| {
                c.department == "Writing"
                    && matches!(c.job.as_str(), "Screenplay" | "Writer" | "Story" | "Novel" | "Author" | "Book")
            },
            6,
        ),
        studios: names(d.production_companies.iter().map(|c| c.name.as_str()), 4),
        cast: cast
            .into_iter()
            .take(20)
            .map(|c| CastMember { name: c.name, character: non_empty(c.character) })
            .collect(),
        language,
        keywords: d.keywords.as_ref().and_then(|k| names(k.keywords.iter().map(|k| k.name.as_str()), 30)),
        ratings: None,
        tmdb_id: d.id,
        year: year_of(d.release_date.as_deref()),
        original_title: non_empty(d.original_title).filter(|o| *o != d.title),
        title: d.title,
        overview: non_empty(d.overview),
        tagline: non_empty(d.tagline),
        runtime_min: d.runtime.filter(|&r| r > 0),
        genres: Some(genres).filter(|g| !g.is_empty()),
        rating: d.vote_average.filter(|&r| r > 0.0),
        release_date: non_empty(d.release_date),
        imdb_id: non_empty(d.imdb_id),
        tmdb_poster: non_empty(d.poster_path),
        tmdb_fanart: non_empty(d.backdrop_path),
    }
}

pub(crate) async fn movie_task(ctx: Arc<Ctx>, job: MovieJob) -> Done {
    if job.matched && !job.needs_details {
        if ctx.omdb.as_ref().is_some_and(Omdb::stopped) {
            return Done::Skipped;
        }
        let result = match (&ctx.omdb, job.imdb_id.as_deref()) {
            (Some(omdb), Some(imdb)) => omdb.ratings(imdb).await.map_err(|e| e.to_string()),
            _ => Err("no OMDb key or IMDb id".into()),
        };
        return Done::Ratings(job, result);
    }
    let result = async {
        let id = resolve_movie(&ctx.tmdb, &job).await?;
        let mut meta = movie_meta(ctx.tmdb.movie(id).await?, &ctx.region);
        if let (Some(omdb), Some(imdb)) = (&ctx.omdb, meta.imdb_id.as_deref().or(job.imdb_id.as_deref())) {
            // A refused key or a network error just leaves the scores for next time.
            meta.ratings = omdb.ratings(imdb).await.ok();
        }
        Ok(meta)
    }
    .await;
    let (remote, paths) = match &result {
        Ok(m) => (
            Some((movie_stem(m.tmdb_id, "poster"), movie_stem(m.tmdb_id, "fanart"))),
            (m.tmdb_poster.as_deref(), m.tmdb_fanart.as_deref()),
        ),
        Err(_) => (None, (None, None)),
    };
    let art =
        item_art(&ctx, "movie", job.id, (job.local_poster.as_deref(), job.local_fanart.as_deref()), remote, paths)
            .await;
    Done::Movie(job, art, result)
}

// ---------------------------------------------------------------- shows

async fn resolve_show(tmdb: &Tmdb, job: &ShowJob) -> std::result::Result<u32, TmdbError> {
    if let Some(id) = job.tmdb_id {
        return Ok(id);
    }
    if let Some(imdb) = &job.imdb_id
        && let (_, Some(id)) = tmdb.find_imdb(imdb).await?
    {
        return Ok(id);
    }
    let to_cands = |hits: Vec<crate::tmdb::TvHit>| -> Vec<Candidate> {
        hits.into_iter()
            .map(|h| Candidate {
                id: h.id,
                year: year_of(h.first_air_date.as_deref()),
                title: h.name,
                original_title: h.original_name,
            })
            .collect()
    };
    let hits = to_cands(tmdb.search_tv(&job.title, job.year).await?);
    if let Some(id) = pick(&job.title, job.year, &hits) {
        return Ok(id);
    }
    if job.year.is_some() {
        let hits = to_cands(tmdb.search_tv(&job.title, None).await?);
        if let Some(id) = pick(&job.title, job.year, &hits) {
            return Ok(id);
        }
    }
    Err(TmdbError::NotFound)
}

pub(crate) fn show_meta(d: TvDetails) -> ShowMeta {
    let genres = d.genres.iter().map(|g| g.name.as_str()).collect::<Vec<_>>().join(", ");
    ShowMeta {
        tmdb_id: d.id,
        year: year_of(d.first_air_date.as_deref()),
        original_title: non_empty(d.original_name).filter(|o| *o != d.name),
        title: d.name,
        overview: non_empty(d.overview),
        status: non_empty(d.status),
        genres: Some(genres).filter(|g| !g.is_empty()),
        rating: d.vote_average.filter(|&r| r > 0.0),
        first_air_date: non_empty(d.first_air_date),
        imdb_id: d.external_ids.and_then(|e| non_empty(e.imdb_id)),
        tmdb_poster: non_empty(d.poster_path),
        tmdb_fanart: non_empty(d.backdrop_path),
    }
}

fn season_meta(d: SeasonDetails, owned: &[u32]) -> SeasonMeta {
    SeasonMeta {
        number: d.season_number,
        title: non_empty(d.name),
        overview: non_empty(d.overview),
        air_date: non_empty(d.air_date),
        tmdb_poster: non_empty(d.poster_path),
        poster_cache: None,
        episodes: d
            .episodes
            .into_iter()
            .filter(|e| owned.contains(&e.episode_number))
            .map(|e| EpisodeMeta {
                number: e.episode_number,
                title: non_empty(e.name),
                overview: non_empty(e.overview),
                air_date: non_empty(e.air_date),
                runtime_min: e.runtime.filter(|&r| r > 0),
                tmdb_still: non_empty(e.still_path),
                still_cache: None,
            })
            .collect(),
    }
}

pub(crate) async fn show_task(ctx: Arc<Ctx>, job: ShowJob) -> Done {
    let mut art = ArtCache::default();
    let result = async {
        let tmdb_id = resolve_show(&ctx.tmdb, &job).await?;
        let details = match job.fetch_details {
            true => Some(show_meta(ctx.tmdb.tv(tmdb_id).await?)),
            false => None,
        };
        if job.fetch_details {
            let paths = details.as_ref().map_or((None, None), |d| (d.tmdb_poster.as_deref(), d.tmdb_fanart.as_deref()));
            art = item_art(
                &ctx,
                "show",
                job.id,
                (job.local_poster.as_deref(), job.local_fanart.as_deref()),
                Some((show_stem(tmdb_id, "poster"), show_stem(tmdb_id, "fanart"))),
                paths,
            )
            .await;
        }

        let mut seasons = Vec::new();
        let mut fetched = Vec::new();
        for (n, owned) in &job.seasons {
            match ctx.tmdb.season(tmdb_id, *n).await {
                Ok(d) => {
                    let mut s = season_meta(d, owned);
                    if let Some(p) = s.tmdb_poster.as_deref() {
                        s.poster_cache =
                            cache_remote(&ctx, "w500", p, season_stem(tmdb_id, *n), SEASON_POSTER_WIDTHS).await;
                    }
                    seasons.push(s);
                }
                Err(TmdbError::NotFound) => {} // season TMDB doesn't have; still mark fetched
                Err(e) => return Err(e),
            }
            fetched.push(*n);
        }

        if ctx.download_stills {
            let mut stills = JoinSet::new();
            for (si, s) in seasons.iter().enumerate() {
                for (ei, e) in s.episodes.iter().enumerate() {
                    if let Some(p) = e.tmdb_still.clone() {
                        let ctx = Arc::clone(&ctx);
                        let stem = still_stem(tmdb_id, s.number, e.number);
                        stills.spawn(async move { (si, ei, cache_remote(&ctx, "w300", &p, stem, STILL_WIDTHS).await) });
                    }
                }
            }
            while let Some(Ok((si, ei, cache))) = stills.join_next().await {
                seasons[si].episodes[ei].still_cache = cache;
            }
        }
        Ok(ShowResult { details, seasons, fetched })
    }
    .await;
    Done::Show(job, art, result)
}
