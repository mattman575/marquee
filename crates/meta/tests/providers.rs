//! Plugin metadata providers, end to end against an in-memory library (no network:
//! the fake provider never hands out a TMDB id, so TMDB is never asked).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use marquee_core::config::Config;
use marquee_core::db::{self, matching, queries};
use marquee_core::rusqlite::Connection;
use marquee_meta::provider::{
    Candidate, Details, EpisodeDetails, ItemKind, MetadataProvider, ProviderError, Query, SeasonDetails,
};
use marquee_meta::tmdb::Tmdb;
use marquee_meta::{Ctx, block_on, match_pending};

/// A TMDB that knows nothing: every search is empty (so TMDB says "not found").
fn mock_tmdb() -> &'static str {
    static URL: OnceLock<String> = OnceLock::new();
    URL.get_or_init(|| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let mut req = Vec::new();
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                let body = r#"{"page":1,"results":[],"total_results":0,"movie_results":[],"tv_results":[]}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url
    })
}

#[derive(Default)]
struct Fake {
    priority: i32,
    searches: AtomicUsize,
    details: AtomicUsize,
    queries: Mutex<Vec<Query>>,
}

impl MetadataProvider for Fake {
    fn name(&self) -> &str {
        "fake"
    }
    fn priority(&self) -> i32 {
        self.priority
    }
    fn handles(&self, _: ItemKind) -> bool {
        true
    }
    fn search(&self, q: &Query) -> Result<Vec<Candidate>, ProviderError> {
        self.searches.fetch_add(1, Ordering::SeqCst);
        self.queries.lock().unwrap().push(q.clone());
        Ok(match q.title.as_str() {
            "Unsure Movie" => vec![Candidate { id: "9".into(), title: "x".into(), year: None, score: 0.3 }],
            "Broken" => return Err(ProviderError::Failed("boom".into())),
            t => vec![Candidate {
                id: format!("id-{}", t.len()),
                title: t.to_uppercase(),
                year: Some(2013),
                score: 0.95,
            }],
        })
    }
    fn details(&self, kind: ItemKind, id: &str) -> Result<Details, ProviderError> {
        self.details.fetch_add(1, Ordering::SeqCst);
        let mut d = Details {
            title: Some(format!("Fake {id}")),
            overview: Some("From the fake provider".into()),
            genres: vec!["Animation".into(), "Action".into()],
            tags: vec!["mecha".into()],
            rating: Some(8.5),
            ..Default::default()
        };
        if kind == ItemKind::Show {
            d.status = Some("Returning Series".into());
            d.seasons = vec![SeasonDetails {
                number: 1,
                title: Some("Season One".into()),
                episodes: (1..=3)
                    .map(|n| EpisodeDetails { number: n, title: Some(format!("Ep {n}")), ..Default::default() })
                    .collect(),
                ..Default::default()
            }];
        }
        Ok(d)
    }
    fn image(&self, _: &str) -> Result<Vec<u8>, ProviderError> {
        Err(ProviderError::Failed("no images in tests".into()))
    }
}

fn fake(priority: i32) -> Arc<Fake> {
    Arc::new(Fake { priority, ..Default::default() })
}

fn ctx(fake: Arc<Fake>) -> Arc<Ctx> {
    // SAFETY: every test sets the same value before any client reads it.
    unsafe { std::env::set_var("MARQUEE_TMDB_API", mock_tmdb()) };
    let dir = std::env::temp_dir().join(format!("marquee-provider-test-{}", std::process::id()));
    let mut c = Arc::try_unwrap(Ctx::with_providers(&cfg(), vec![fake]).unwrap()).ok().unwrap();
    c.images_dir = dir;
    c.download_stills = false;
    c.tmdb = Tmdb::new("unused", "en-US", 1).unwrap();
    Arc::new(c)
}

fn cfg() -> Config {
    Config { tmdb_api_key: Some("unused".into()), ..Default::default() }
}

fn movie(conn: &Connection, title: &str, path: &str) -> i64 {
    let id = queries::find_or_create_movie(
        conn,
        &queries::MovieRecord { title: title.into(), year: Some(2013), ..Default::default() },
    )
    .unwrap();
    queries::upsert_file(conn, path, 1, 1, "/lib", Some(id)).unwrap();
    id
}

fn one<T: marquee_core::rusqlite::types::FromSql>(conn: &Connection, sql: &str) -> T {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn provider_matches_movies_before_tmdb() {
    let mut conn = db::open_in_memory().unwrap();
    let id = movie(&conn, "Some Anime Film", "/lib/Anime/Some Anime Film (2013).mkv");
    let unsure = movie(&conn, "Unsure Movie", "/lib/Unsure Movie.mkv");
    let fake = fake(50);
    let ctx = ctx(Arc::clone(&fake));

    // "Unsure Movie" falls through to TMDB, which finds nothing.
    let s = block_on(match_pending(&mut conn, &ctx, false, |_| {})).unwrap();
    assert_eq!(s.matched, 1);

    let q = fake.queries.lock().unwrap()[0].clone();
    assert_eq!(q.path.as_deref(), Some("/lib/Anime/Some Anime Film (2013).mkv"));

    let (title, source, genres, keywords, state): (String, String, String, String, String) = conn
        .query_row("SELECT title, source, genres, keywords, match_state FROM movies WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap();
    assert_eq!((title.as_str(), source.as_str(), state.as_str()), ("Fake id-15", "fake", "matched"));
    assert_eq!((genres.as_str(), keywords.as_str()), ("Animation, Action", "mecha"));
    assert_eq!(matching::external_ids(&conn, "movie", id).unwrap(), vec![("fake".into(), "id-15".into())]);
    let unsure_source: String = one(&conn, &format!("SELECT source FROM movies WHERE id = {unsure}"));
    assert_eq!(unsure_source, "tmdb");

    // Matched once: never asked again (and the unsure one is 'failed' after TMDB found nothing).
    assert_eq!(one::<String>(&conn, &format!("SELECT match_state FROM movies WHERE id = {unsure}")), "failed");
    let searches = fake.searches.load(Ordering::SeqCst);
    block_on(match_pending(&mut conn, &ctx, false, |_| {})).unwrap();
    assert_eq!(fake.searches.load(Ordering::SeqCst), searches);
}

#[test]
fn rows_with_the_same_provider_id_merge() {
    let mut conn = db::open_in_memory().unwrap();
    // Same length title -> same fake id ("id-15").
    let a = movie(&conn, "Some Anime Film", "/lib/a.mkv");
    let b = movie(&conn, "Other Anime Flm", "/lib/b.mkv");
    assert_ne!(a, b);
    let ctx = ctx(fake(50));
    block_on(match_pending(&mut conn, &ctx, false, |_| {})).unwrap();
    assert_eq!(one::<i64>(&conn, "SELECT COUNT(*) FROM movies"), 1);
    assert_eq!(one::<i64>(&conn, "SELECT COUNT(DISTINCT movie_id) FROM files"), 1);
    assert_eq!(one::<i64>(&conn, "SELECT COUNT(*) FROM external_ids"), 1);
}

#[test]
fn provider_supplies_show_seasons_and_later_episodes() {
    let mut conn = db::open_in_memory().unwrap();
    let show = queries::find_or_create_show(
        &conn,
        &queries::ShowRecord {
            title: "Some Show".into(),
            folder_path: Some("/lib/Some Show".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let season = queries::find_or_create_season(&conn, show, 1).unwrap();
    let add_ep = |conn: &Connection, n: u32| {
        let ep = queries::find_or_create_episode(conn, season, n, None).unwrap();
        let f = queries::upsert_file(conn, &format!("/lib/Some Show/{n}.mkv"), 1, 1, "/lib", None).unwrap();
        queries::set_file_episodes(conn, f, &[ep]).unwrap();
    };
    add_ep(&conn, 1);
    let fake = fake(50);
    let ctx = ctx(Arc::clone(&fake));

    block_on(match_pending(&mut conn, &ctx, false, |_| {})).unwrap();
    let (title, source, status): (String, String, String) = conn
        .query_row("SELECT title, source, status FROM shows WHERE id = ?1", [show], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap();
    assert_eq!((title.as_str(), source.as_str(), status.as_str()), ("Fake id-9", "fake", "Returning Series"));
    assert_eq!(one::<String>(&conn, "SELECT title FROM seasons WHERE season_number = 1"), "Season One");
    assert_eq!(one::<String>(&conn, "SELECT title FROM episodes WHERE episode_number = 1"), "Ep 1");

    // A new episode later: the same provider fills it in, without searching again.
    add_ep(&conn, 2);
    let searches = fake.searches.load(Ordering::SeqCst);
    block_on(match_pending(&mut conn, &ctx, false, |_| {})).unwrap();
    assert_eq!(fake.searches.load(Ordering::SeqCst), searches);
    assert_eq!(one::<String>(&conn, "SELECT title FROM episodes WHERE episode_number = 2"), "Ep 2");
    assert_eq!(one::<String>(&conn, "SELECT title FROM shows"), "Fake id-9", "details stay the provider's");
}

#[test]
fn missing_provider_leaves_matched_show_alone() {
    let mut conn = db::open_in_memory().unwrap();
    let show = queries::find_or_create_show(
        &conn,
        &queries::ShowRecord { title: "Some Show".into(), folder_path: Some("/lib/S".into()), ..Default::default() },
    )
    .unwrap();
    let season = queries::find_or_create_season(&conn, show, 1).unwrap();
    let ep = queries::find_or_create_episode(&conn, season, 1, None).unwrap();
    let f = queries::upsert_file(&conn, "/lib/S/1.mkv", 1, 1, "/lib", None).unwrap();
    queries::set_file_episodes(&conn, f, &[ep]).unwrap();
    block_on(match_pending(&mut conn, &ctx(fake(50)), false, |_| {})).unwrap();

    // New episode, plugin gone: an error for this run, nothing un-matched.
    let ep2 = queries::find_or_create_episode(&conn, season, 2, None).unwrap();
    let f2 = queries::upsert_file(&conn, "/lib/S/2.mkv", 1, 1, "/lib", None).unwrap();
    queries::set_file_episodes(&conn, f2, &[ep2]).unwrap();
    let no_plugins = {
        let mut c = Arc::try_unwrap(ctx(fake(50))).ok().unwrap();
        c.providers.clear();
        Arc::new(c)
    };
    let s = block_on(match_pending(&mut conn, &no_plugins, false, |_| {})).unwrap();
    assert_eq!(s.errors, 1);
    assert_eq!(one::<String>(&conn, "SELECT match_state FROM shows"), "matched");
    assert_eq!(one::<String>(&conn, "SELECT source FROM shows"), "fake");
}

#[test]
fn low_priority_providers_only_run_when_tmdb_finds_nothing() {
    let mut conn = db::open_in_memory().unwrap();
    let id = movie(&conn, "Obscure Film", "/lib/Obscure Film.mkv");
    let fake = fake(-10);
    let s = block_on(match_pending(&mut conn, &ctx(Arc::clone(&fake)), false, |_| {})).unwrap();
    assert_eq!(s.matched, 1);
    assert_eq!(fake.searches.load(Ordering::SeqCst), 1);
    assert_eq!(one::<String>(&conn, &format!("SELECT source FROM movies WHERE id = {id}")), "fake");
}

#[test]
fn provider_errors_fall_back_to_tmdb() {
    let mut conn = db::open_in_memory().unwrap();
    movie(&conn, "Broken", "/lib/Broken.mkv");
    let s = block_on(match_pending(&mut conn, &ctx(fake(50)), false, |_| {})).unwrap();
    assert_eq!((s.matched, s.not_found), (0, 1));
    assert_eq!(one::<String>(&conn, "SELECT match_state FROM movies"), "failed");
}
