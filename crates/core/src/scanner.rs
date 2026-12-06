//! Full scan: walk each library, diff against the DB by (path, size, mtime),
//! parse only new/changed files, write in batched transactions.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use rusqlite::Connection;
use walkdir::WalkDir;

use crate::Result;
use crate::config::{Config, Library, LibraryKind};
use crate::db::plugins;
use crate::db::queries::{self, MovieRecord, ShowRecord};
use crate::hooks::{Event, Hooks, LibrarySummary, NoHooks, ParseOverride};
use crate::parse::{self, EpisodeGuess, MovieGuess, Parsed, clean::normalize, loose_episode_number};
use crate::sidecar::{Art, DirListing};

/// File extensions treated as video.
pub const VIDEO_EXTS: &[&str] = &["mkv", "mp4", "avi", "m4v", "mov", "webm", "ts", "wmv"];
const EXCLUDED_DIRS: &[&str] = &[
    "sample",
    "samples",
    "extras",
    "featurettes",
    "trailers",
    "behind the scenes",
    "deleted scenes",
    "interviews",
    "nc",
    "ncop",
    "nced",
    "creditless",
    "other",
];
const BATCH: usize = 500;

/// What a scan did in one library folder.
#[derive(Debug, Default)]
pub struct LibraryReport {
    /// Library folder.
    pub root: PathBuf,
    /// What the folder holds.
    pub kind: Option<LibraryKind>,
    /// Video files found on disk.
    pub found: usize,
    /// Files skipped because size and mtime were unchanged.
    pub unchanged: usize,
    /// New files.
    pub added: usize,
    /// Changed files re-read.
    pub updated: usize,
    /// Files the parser could not identify.
    pub unknown: usize,
    /// Not seen on disk at the last scan.
    pub missing: usize,
    /// Missing files that came back.
    pub restored: usize,
    /// Set if the library was skipped entirely (root not there).
    pub skipped: Option<String>,
    /// Every file was read again because the parser changed since the last scan.
    pub reparsed: bool,
}

/// What a scan did overall.
#[derive(Debug, Default)]
pub struct ScanReport {
    /// One report per configured library.
    pub libraries: Vec<LibraryReport>,
    /// Problems worth showing (unmounted folders, walk errors).
    pub warnings: Vec<String>,
}

/// Has a video extension.
pub fn is_video(path: &Path) -> bool {
    path.extension().and_then(OsStr::to_str).is_some_and(|e| VIDEO_EXTS.iter().any(|v| v.eq_ignore_ascii_case(e)))
}

/// A sample clip ("-sample" suffix or named "sample").
pub fn is_sample(path: &Path) -> bool {
    path.file_stem().and_then(OsStr::to_str).is_some_and(|s| {
        let s = s.to_ascii_lowercase();
        s == "sample" || [".sample", "-sample", "_sample"].iter().any(|suf| s.ends_with(suf))
    })
}

/// Folders never scanned: extras, samples, creditless openings, hidden folders…
pub fn is_excluded_dir(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else { return false };
    name.starts_with('.') || EXCLUDED_DIRS.iter().any(|d| d.eq_ignore_ascii_case(name))
}

struct Found {
    /// Row id, if the file is already known.
    id: Option<i64>,
    path: PathBuf,
    path_str: String,
    size: i64,
    mtime: i64,
    is_new: bool,
    /// False when the file is only being re-parsed.
    changed: bool,
}

/// Walk every library folder, diff against the DB and ingest new or changed files.
pub fn scan(conn: &mut Connection, cfg: &Config) -> Result<ScanReport> {
    scan_with(conn, cfg, &NoHooks)
}

/// `scan`, asking `hooks` for parser overrides and reporting new items and the
/// finished scan to it.
pub fn scan_with(conn: &mut Connection, cfg: &Config, hooks: &dyn Hooks) -> Result<ScanReport> {
    let started = Instant::now();
    let mut report = ScanReport::default();
    for lib in &cfg.libraries {
        let lr = scan_library(conn, lib, cfg.follow_symlinks, &mut report.warnings, hooks)?;
        report.libraries.push(lr);
    }
    let reparsed = report.libraries.iter().any(|l| l.reparsed);
    if reparsed || report.libraries.iter().any(|l| l.added + l.updated + l.missing > 0) {
        queries::prune_orphans(conn)?;
    }
    if reparsed {
        queries::prune_regrouped(conn)?;
    }
    if hooks.wants_events() {
        let libraries = report
            .libraries
            .iter()
            .map(|l| LibrarySummary {
                root: l.root.to_string_lossy().into_owned(),
                kind: l.kind.unwrap_or(LibraryKind::Mixed),
                added: l.added,
                updated: l.updated,
                missing: l.missing,
                unknown: l.unknown,
                skipped: l.skipped.is_some(),
            })
            .collect();
        hooks.emit(Event::ScanComplete { libraries, duration_ms: started.elapsed().as_millis() as u64 });
    }
    Ok(report)
}

fn plugin_parsers_key(root: &str) -> String {
    format!("parser_plugins:{root}")
}

fn scan_library(
    conn: &mut Connection,
    lib: &Library,
    follow_symlinks: bool,
    warnings: &mut Vec<String>,
    hooks: &dyn Hooks,
) -> Result<LibraryReport> {
    let mut lr = LibraryReport { root: lib.path.clone(), kind: Some(lib.kind), ..Default::default() };
    let root = &lib.path;
    let Some(root_str) = root.to_str().map(str::to_owned) else {
        lr.skipped = Some("library path is not valid UTF-8".into());
        return Ok(lr);
    };
    if !root.is_dir() {
        let msg = format!("{}: not found or not a directory (unmounted?); left untouched", root.display());
        warnings.push(msg.clone());
        lr.skipped = Some(msg);
        return Ok(lr);
    }

    // The parser got smarter (or plugin parsers changed) since these files were
    // read: read them all again, once.
    let fingerprint = hooks.parser_fingerprint();
    let plugin_parsers = plugins::meta_get(conn, &plugin_parsers_key(&root_str))?.unwrap_or_default();
    let reparse = queries::parser_version(conn, &root_str)? != parse::VERSION || plugin_parsers != fingerprint;

    // Everything we know under this root; entries we see get removed, the rest are missing.
    let mut known = queries::known_files(conn, &root_str)?;
    let mut todo: Vec<Found> = Vec::new();
    let mut restored: Vec<i64> = Vec::new();

    let walker = WalkDir::new(root)
        .follow_links(follow_symlinks)
        .into_iter()
        .filter_entry(|e| !(e.depth() > 0 && e.file_type().is_dir() && is_excluded_dir(e.file_name())));
    for entry in walker {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                warnings.push(format!("walk error: {e}"));
                continue;
            }
        };
        // Without follow_links, symlinks report as symlinks (not files) and are skipped.
        if !entry.file_type().is_file() || !is_video(entry.path()) || is_sample(entry.path()) {
            continue;
        }
        let Some(path_str) = entry.path().to_str().map(str::to_owned) else {
            warnings.push(format!("skipping non-UTF-8 path: {}", entry.path().display()));
            continue;
        };
        let md = match entry.metadata() {
            Ok(m) => m,
            Err(e) => {
                warnings.push(format!("{path_str}: {e}"));
                continue;
            }
        };
        let size = md.len() as i64;
        let mtime =
            md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
        lr.found += 1;

        match known.remove(&path_str) {
            Some(k) if k.size == size && k.mtime == mtime && !reparse => {
                lr.unchanged += 1;
                if k.missing {
                    restored.push(k.id);
                }
            }
            prev => todo.push(Found {
                id: prev.as_ref().map(|k| k.id),
                changed: prev.as_ref().is_none_or(|k| k.size != size || k.mtime != mtime),
                path: entry.into_path(),
                path_str,
                size,
                mtime,
                is_new: prev.is_none(),
            }),
        }
    }

    let mut shows = ShowCache::default();
    for chunk in todo.chunks(BATCH) {
        let before = if hooks.wants_events() { Some(plugins::max_ids(conn)?) } else { None };
        let tx = conn.transaction()?;
        for f in chunk {
            let rel = f.path.strip_prefix(root).unwrap_or(&f.path);
            let parsed = match hooks.parse_override(rel, lib.kind) {
                Some(ParseOverride::Parsed(p)) => p,
                Some(ParseOverride::Ignore) => {
                    // A plugin says this isn't library material: forget it if we had it.
                    if let Some(id) = f.id {
                        queries::delete_files(&tx, &[id])?;
                    }
                    continue;
                }
                None => parse::parse(rel, lib.kind),
            };
            if matches!(parsed, Parsed::Unknown) {
                lr.unknown += 1;
            }
            ingest(&tx, root, &root_str, f, parsed, &mut shows)?;
            if f.is_new {
                lr.added += 1;
            } else if !f.changed {
                lr.unchanged += 1;
            } else {
                lr.updated += 1;
            }
        }
        tx.commit()?;
        if let Some(before) = before {
            let items = plugins::items_since(conn, before)?;
            for batch in items.chunks(BATCH) {
                hooks.emit(Event::ItemsAdded { items: batch.to_vec() });
            }
        }
    }

    // Soft-delete what disappeared — unless the walk saw nothing at all, which far
    // more likely means an empty mount point than a deleted library.
    if lr.found == 0 && !known.is_empty() {
        warnings.push(format!(
            "{}: no video files found; not marking {} known files missing",
            root.display(),
            known.len()
        ));
        return Ok(lr);
    }
    // Still on disk but not walked: it's in a folder that's excluded now (Extras, NC).
    // Forget it rather than keeping a "missing" row that holds its episodes in place.
    let (excluded, gone): (Vec<_>, Vec<_>) =
        known.iter().filter(|(_, k)| !k.missing).partition(|(path, _)| Path::new(path.as_str()).is_file());
    let excluded: Vec<i64> = excluded.into_iter().map(|(_, k)| k.id).collect();
    let gone: Vec<i64> = gone.into_iter().map(|(_, k)| k.id).collect();
    let tx = conn.transaction()?;
    queries::set_missing(&tx, &gone, true)?;
    queries::set_missing(&tx, &restored, false)?;
    queries::delete_files(&tx, &excluded)?;
    if reparse {
        queries::set_parser_version(&tx, &root_str, parse::VERSION)?;
        plugins::meta_set(&tx, &plugin_parsers_key(&root_str), &fingerprint)?;
    }
    tx.commit()?;
    lr.missing = gone.len() + excluded.len();
    lr.restored = restored.len();
    lr.reparsed = reparse;
    Ok(lr)
}

/// Shows seen in this scan, so `tvshow.nfo` and artwork are read once per show.
#[derive(Default)]
struct ShowCache {
    ids: HashMap<String, i64>,
    /// Season folder -> how much to subtract from absolute episode numbers in it.
    offsets: HashMap<PathBuf, u32>,
}

/// "Attack on Titan Season 2/[Group] Attack on Titan - 26.mkv" .. "- 37": the files
/// count on from the previous season. If the lowest number in the folder clearly
/// isn't a season start, renumber so it becomes episode 1. A season that's merely
/// missing its first few episodes (3..7 of a 12-episode season) is left alone.
fn absolute_offset(season_dir: &Path) -> u32 {
    let nums: Vec<u32> = WalkDir::new(season_dir)
        .max_depth(2)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !e.file_type().is_dir() || !is_excluded_dir(e.file_name()))
        .filter_map(std::result::Result::ok)
        .filter(|e| e.file_type().is_file() && is_video(e.path()) && !is_sample(e.path()))
        .filter_map(|e| e.path().file_stem().and_then(OsStr::to_str).and_then(loose_episode_number))
        .collect();
    match nums.iter().min() {
        Some(&min) if min > 1 && (min >= 10 || min as usize > nums.len()) => min - 1,
        _ => 0,
    }
}

fn ingest(
    conn: &Connection,
    root: &Path,
    root_str: &str,
    f: &Found,
    parsed: Parsed,
    shows: &mut ShowCache,
) -> Result<()> {
    match parsed {
        Parsed::Movie(guess) => {
            let movie_id = ingest_movie(conn, root, &f.path, guess)?;
            let file_id = queries::upsert_file(conn, &f.path_str, f.size, f.mtime, root_str, Some(movie_id))?;
            queries::set_file_episodes(conn, file_id, &[])?;
        }
        Parsed::Episode(guess) => {
            let episode_ids = ingest_episode(conn, root, &f.path, guess, shows)?;
            let file_id = queries::upsert_file(conn, &f.path_str, f.size, f.mtime, root_str, None)?;
            queries::carry_watch_state(conn, file_id, &episode_ids)?;
            queries::set_file_episodes(conn, file_id, &episode_ids)?;
        }
        Parsed::Unknown => {
            let file_id = queries::upsert_file(conn, &f.path_str, f.size, f.mtime, root_str, None)?;
            queries::set_file_episodes(conn, file_id, &[])?;
        }
    }
    Ok(())
}

fn ingest_movie(conn: &Connection, root: &Path, path: &Path, guess: MovieGuess) -> Result<i64> {
    let dir = path.parent().unwrap_or(root);
    // Folder-wide sidecars (movie.nfo, poster.jpg) only count if the movie has its own folder.
    let own_folder = dir != root;
    let stem = path.file_stem().and_then(OsStr::to_str);
    let listing = DirListing::read(dir);
    let nfo = listing.nfo(stem, own_folder.then_some("movie.nfo")).unwrap_or_default();

    let rec = MovieRecord {
        title: nfo.title.unwrap_or(guess.title),
        year: nfo.year.or(guess.year),
        tmdb_id: nfo.tmdb_id.or(guess.tmdb_id),
        imdb_id: nfo.imdb_id,
        overview: nfo.plot,
        poster_path: listing.art(Art::Poster, stem, own_folder),
        fanart_path: listing.art(Art::Fanart, stem, own_folder),
    };
    queries::find_or_create_movie(conn, &rec)
}

fn ingest_episode(
    conn: &Connection,
    root: &Path,
    path: &Path,
    guess: EpisodeGuess,
    shows: &mut ShowCache,
) -> Result<Vec<i64>> {
    let key = match &guess.show_dir {
        Some(d) => format!("dir:{}", d.display()),
        None => format!("name:{}:{:?}", normalize(&guess.show), guess.show_year),
    };
    let show_id = match shows.ids.get(&key) {
        Some(&id) => id,
        None => {
            let show_dir = guess.show_dir.as_ref().map(|d| root.join(d));
            let (nfo, listing) = match &show_dir {
                Some(d) => {
                    let listing = DirListing::read(d);
                    (listing.nfo(None, Some("tvshow.nfo")).unwrap_or_default(), Some(listing))
                }
                None => (Default::default(), None),
            };
            let rec = ShowRecord {
                title: nfo.title.unwrap_or(guess.show.clone()),
                year: nfo.year.or(guess.show_year),
                folder_path: show_dir.as_deref().and_then(Path::to_str).map(str::to_owned),
                tmdb_id: nfo.tmdb_id.or(guess.show_tmdb_id),
                imdb_id: nfo.imdb_id,
                overview: nfo.plot,
                poster_path: listing.as_ref().and_then(|l| l.art(Art::Poster, None, true)),
                fanart_path: listing.as_ref().and_then(|l| l.art(Art::Fanart, None, true)),
            };
            let id = queries::find_or_create_show(conn, &rec)?;
            shows.ids.insert(key, id);
            id
        }
    };

    let season_id = queries::find_or_create_season(conn, show_id, guess.season)?;

    let offset = match (&guess.season_dir, guess.season) {
        (Some(d), s) if s > 0 => *shows.offsets.entry(d.clone()).or_insert_with(|| absolute_offset(&root.join(d))),
        _ => 0,
    };
    let episodes: Vec<u32> = guess.episodes.iter().map(|&n| if n > offset { n - offset } else { n }).collect();

    // Episode .nfo title beats the filename title (single-episode files only).
    let mut title = guess.title;
    if guess.episodes.len() == 1 {
        let stem = path.file_stem().and_then(OsStr::to_str);
        let nfo_path = stem.and_then(|s| path.parent().map(|p| p.join(format!("{s}.nfo"))));
        if let Some(t) =
            nfo_path.filter(|p| p.is_file()).and_then(|p| crate::sidecar::read_nfo(&p)).and_then(|n| n.title)
        {
            title = Some(t);
        }
    }

    episodes.iter().map(|&n| queries::find_or_create_episode(conn, season_id, n, title.as_deref())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Library;
    use std::fs;

    fn touch(root: &Path, rel: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"x").unwrap();
    }

    fn tempdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("marquee-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn cfg(libs: Vec<(PathBuf, LibraryKind)>) -> Config {
        Config {
            libraries: libs.into_iter().map(|(path, kind)| Library { path, kind }).collect(),
            ..Default::default()
        }
    }

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[derive(Default)]
    struct Recorder {
        events: std::sync::Mutex<Vec<Event>>,
        fingerprint: std::sync::Mutex<String>,
        asked: std::sync::atomic::AtomicUsize,
    }

    impl Hooks for Recorder {
        fn emit(&self, e: Event) {
            self.events.lock().unwrap().push(e);
        }
        fn wants_events(&self) -> bool {
            true
        }
        fn parse_override(&self, rel: &Path, _: LibraryKind) -> Option<ParseOverride> {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let name = rel.file_stem()?.to_str()?;
            if name.contains("junk") {
                return Some(ParseOverride::Ignore);
            }
            // "The Daily Show/2024.01.05.mkv" -> season 2024, episode 105
            let show = rel.parent()?.to_str()?;
            let parts: Vec<u32> = name.split('.').filter_map(|p| p.parse().ok()).collect();
            match parts[..] {
                [y, m, d] => Some(ParseOverride::Parsed(Parsed::Episode(EpisodeGuess {
                    show: show.into(),
                    show_year: None,
                    show_tmdb_id: None,
                    show_dir: Some(PathBuf::from(show)),
                    season: y,
                    episodes: vec![m * 100 + d],
                    title: None,
                    season_dir: None,
                }))),
                _ => None,
            }
        }
        fn parser_fingerprint(&self) -> String {
            self.fingerprint.lock().unwrap().clone()
        }
    }

    #[test]
    fn hooks_override_parsing_and_hear_about_new_items() {
        let root = tempdir("hooks");
        touch(&root, "The Daily Show/2024.01.05.mkv");
        touch(&root, "The Daily Show/2024.01.06.mkv");
        touch(&root, "The Daily Show/junk.mkv");
        touch(&root, "Movies/Heat (1995).mkv");
        let mut conn = crate::db::open_in_memory().unwrap();
        let config = cfg(vec![(root.clone(), LibraryKind::Mixed)]);
        let rec = Recorder::default();
        *rec.fingerprint.lock().unwrap() = "daily@1".into();

        scan_with(&mut conn, &config, &rec).unwrap();
        assert_eq!(
            count(
                &conn,
                "SELECT COUNT(*) FROM episodes e JOIN seasons s ON s.id = e.season_id WHERE s.season_number = 2024"
            ),
            2
        );
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM files"), 3, "junk.mkv is ignored");
        let events = std::mem::take(&mut *rec.events.lock().unwrap());
        let added: Vec<&crate::hooks::ItemInfo> = events
            .iter()
            .filter_map(|e| match e {
                Event::ItemsAdded { items } => Some(items),
                _ => None,
            })
            .flatten()
            .collect();
        let kinds: Vec<&str> = added.iter().map(|i| i.kind.as_str()).collect();
        assert_eq!(kinds, ["movie", "show", "episode", "episode"]);
        assert_eq!(added[2].show.as_deref(), Some("The Daily Show"));
        let mut eps: Vec<_> = added[2..].iter().map(|i| (i.season, i.episode)).collect();
        eps.sort();
        assert_eq!(eps, [(Some(2024), Some(105)), (Some(2024), Some(106))]);
        assert!(matches!(events.last(), Some(Event::ScanComplete { libraries, .. }) if libraries[0].added == 3));

        // Nothing changed: nothing parsed, nothing added.
        let asked = rec.asked.load(std::sync::atomic::Ordering::SeqCst);
        scan_with(&mut conn, &config, &rec).unwrap();
        assert_eq!(
            rec.asked.load(std::sync::atomic::Ordering::SeqCst),
            asked + 1,
            "only the ignored file is asked again"
        );
        assert!(!rec.events.lock().unwrap().iter().any(|e| matches!(e, Event::ItemsAdded { .. })));

        // Plugin parsers changed (or were removed): every file is read again, once.
        *rec.fingerprint.lock().unwrap() = String::new();
        let r = scan(&mut conn, &config).unwrap();
        assert!(r.libraries[0].reparsed);
        let r = scan(&mut conn, &config).unwrap();
        assert!(!r.libraries[0].reparsed);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn filters() {
        assert!(is_video(Path::new("a.MKV")));
        assert!(!is_video(Path::new("a.srt")));
        assert!(!is_video(Path::new("a.iso")));
        assert!(is_sample(Path::new("Movie-sample.mkv")));
        assert!(is_sample(Path::new("sample.mkv")));
        assert!(!is_sample(Path::new("Sampler.mkv")));
        assert!(is_excluded_dir(OsStr::new("Behind The Scenes")));
        assert!(is_excluded_dir(OsStr::new("Featurettes")));
        assert!(is_excluded_dir(OsStr::new(".Trash-1000")));
        assert!(!is_excluded_dir(OsStr::new("Season 1")));
    }

    #[test]
    fn scan_diff_dedupe_and_missing() {
        let movies = tempdir("movies");
        let tv = tempdir("tv");
        touch(&movies, "Inception (2010)/Inception (2010).mkv");
        touch(&movies, "Inception (2010)/Inception (2010) - 4K.mkv"); // same movie, 2 versions
        touch(&movies, "Inception (2010)/Featurettes/Making Of.mkv"); // excluded dir
        touch(&movies, "Inception (2010)/Inception-sample.mkv"); // sample
        touch(&movies, "Inception (2010)/poster.jpg");
        touch(&movies, "Heat.1995.1080p.mkv");
        touch(&movies, "notes.txt");
        fs::write(
            movies.join("Heat.1995.1080p.nfo"),
            "<movie><title>Heat</title><uniqueid type=\"tmdb\">949</uniqueid></movie>",
        )
        .unwrap();
        touch(&tv, "Lost/Season 1/Lost S01E01-E02.mkv");
        touch(&tv, "Lost/Season 1/Lost S01E03.mkv");
        touch(&tv, "Lost/Specials/Lost S00E01.mkv");
        fs::write(tv.join("Lost/tvshow.nfo"), "<tvshow><title>Lost</title><year>2004</year></tvshow>").unwrap();

        let config = cfg(vec![(movies.clone(), LibraryKind::Movies), (tv.clone(), LibraryKind::Tv)]);
        let mut conn = crate::db::open_in_memory().unwrap();

        let r = scan(&mut conn, &config).unwrap();
        assert_eq!(r.libraries[0].found, 3);
        assert_eq!(r.libraries[0].added, 3);
        assert_eq!(r.libraries[1].added, 3);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM movies"), 2);
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM files WHERE movie_id = (SELECT id FROM movies WHERE title='Inception')"),
            2
        );
        assert_eq!(count(&conn, "SELECT tmdb_id FROM movies WHERE title='Heat'"), 949);
        assert_eq!(count(&conn, "SELECT poster_path IS NOT NULL FROM movies WHERE title='Inception'"), 1);
        assert_eq!(count(&conn, "SELECT poster_path IS NULL FROM movies WHERE title='Heat'"), 1);
        assert_eq!(count(&conn, "SELECT year FROM shows"), 2004);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM seasons"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM episodes"), 4);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM file_episodes"), 4);

        // Unchanged rescan does no work.
        let r = scan(&mut conn, &config).unwrap();
        assert_eq!(r.libraries[0].unchanged, 3);
        assert_eq!(r.libraries[0].added + r.libraries[0].updated, 0);

        // A deleted file is soft-deleted; the library listing hides it.
        fs::remove_file(movies.join("Heat.1995.1080p.mkv")).unwrap();
        let r = scan(&mut conn, &config).unwrap();
        assert_eq!(r.libraries[0].missing, 1);
        assert_eq!(queries::list_movies(&conn).unwrap().len(), 1);

        // Unmounted root: skipped with a warning, nothing marked missing.
        fs::remove_dir_all(&tv).unwrap();
        let r = scan(&mut conn, &config).unwrap();
        assert!(r.libraries[1].skipped.is_some());
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM files WHERE missing = 1"), 1);

        // Root exists but is empty: also refuses to mark everything missing.
        fs::create_dir_all(&tv).unwrap();
        let r = scan(&mut conn, &config).unwrap();
        assert!(r.warnings.iter().any(|w| w.contains("not marking")));
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM files WHERE missing = 1"), 1);

        // File comes back: restored.
        touch(&movies, "Heat.1995.1080p.mkv");
        let r = scan(&mut conn, &config).unwrap();
        assert_eq!(r.libraries[0].updated + r.libraries[0].restored, 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM files WHERE missing = 1"), 0);

        fs::remove_dir_all(&movies).unwrap();
        fs::remove_dir_all(&tv).unwrap();
    }

    #[test]
    fn absolute_numbers_and_one_time_regroup() {
        let root = tempdir("regroup");
        for n in 26..=37 {
            touch(&root, &format!("Shows/Attack On Titan/Attack on Titan Season 2/[Group] Attack on Titan - {n}.mkv"));
        }
        for n in 3..=7 {
            touch(&root, &format!("Shows/Partial/Season 1/[Grp] Partial - {n:02}.mkv"));
        }
        let config = cfg(vec![(root.clone(), LibraryKind::Mixed)]);
        let mut conn = crate::db::open_in_memory().unwrap();

        scan(&mut conn, &config).unwrap();
        let aot = "(SELECT id FROM shows WHERE title = 'Attack On Titan')";
        assert_eq!(
            count(
                &conn,
                &format!(
                    "SELECT MIN(episode_number) FROM episodes e JOIN seasons s ON s.id = e.season_id WHERE s.show_id = {aot} AND s.season_number = 2"
                )
            ),
            1
        );
        assert_eq!(
            count(
                &conn,
                &format!(
                    "SELECT MAX(episode_number) FROM episodes e JOIN seasons s ON s.id = e.season_id WHERE s.show_id = {aot}"
                )
            ),
            12
        );
        // Merely missing its first episodes: not renumbered.
        assert_eq!(
            count(
                &conn,
                "SELECT MIN(episode_number) FROM episodes e JOIN seasons s ON s.id = e.season_id JOIN shows sh ON sh.id = s.show_id WHERE sh.title = 'Partial'"
            ),
            3
        );

        // An older parser had split the season into its own show and the user watched
        // an episode there: the next scan regroups it and keeps the progress.
        conn.execute_batch(
            "INSERT INTO shows (title, norm_title, sort_title, match_state, added_at)
                 VALUES ('Attack on Titan Season 2', 'x', 'x', 'failed', 0);
             INSERT INTO seasons (show_id, season_number) VALUES (last_insert_rowid(), 1);
             INSERT INTO episodes (season_id, episode_number) VALUES (last_insert_rowid(), 26);
             UPDATE file_episodes SET episode_id = last_insert_rowid()
                 WHERE file_id = (SELECT id FROM files WHERE path LIKE '%Titan - 26.mkv');
             INSERT INTO watch_state (episode_id, position_s, watched) VALUES (last_insert_rowid(), 0, 1);
             DELETE FROM meta;",
        )
        .unwrap();
        let r = scan(&mut conn, &config).unwrap();
        assert_eq!(r.libraries[0].updated, 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM shows"), 2);
        assert_eq!(
            count(
                &conn,
                &format!(
                    "SELECT e.episode_number FROM watch_state w JOIN episodes e ON e.id = w.episode_id JOIN seasons s ON s.id = e.season_id WHERE s.show_id = {aot}"
                )
            ),
            1
        );
        assert_eq!(queries::parser_version(&conn, root.to_str().unwrap()).unwrap(), parse::VERSION);
        fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_not_followed_by_default() {
        let lib = tempdir("symlinks");
        let outside = tempdir("symlinks-target");
        touch(&outside, "Elsewhere (2000).mkv");
        std::os::unix::fs::symlink(outside.join("Elsewhere (2000).mkv"), lib.join("Elsewhere (2000).mkv")).unwrap();
        touch(&lib, "Here (2001).mkv");

        let mut conn = crate::db::open_in_memory().unwrap();
        let mut config = cfg(vec![(lib.clone(), LibraryKind::Movies)]);
        assert_eq!(scan(&mut conn, &config).unwrap().libraries[0].found, 1);
        config.follow_symlinks = true;
        assert_eq!(scan(&mut conn, &config).unwrap().libraries[0].found, 2);

        fs::remove_dir_all(&lib).unwrap();
        fs::remove_dir_all(&outside).unwrap();
    }
}
