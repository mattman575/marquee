//! Full scan: walk each library, diff against the DB by (path, size, mtime),
//! parse only new/changed files, write in batched transactions.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::Connection;
use walkdir::WalkDir;

use crate::Result;
use crate::config::{Config, Library, LibraryKind};
use crate::db::queries::{self, MovieRecord, ShowRecord};
use crate::parse::{self, EpisodeGuess, MovieGuess, Parsed, clean::normalize};
use crate::sidecar::{Art, DirListing};

pub const VIDEO_EXTS: &[&str] = &["mkv", "mp4", "avi", "m4v", "mov", "webm", "ts", "wmv"];
const EXCLUDED_DIRS: &[&str] =
    &["sample", "samples", "extras", "featurettes", "trailers", "behind the scenes"];
const BATCH: usize = 500;

#[derive(Debug, Default)]
pub struct LibraryReport {
    pub root: PathBuf,
    pub kind: Option<LibraryKind>,
    pub found: usize,
    pub unchanged: usize,
    pub added: usize,
    pub updated: usize,
    pub unknown: usize,
    pub missing: usize,
    pub restored: usize,
    /// Set if the library was skipped entirely (root not there).
    pub skipped: Option<String>,
}

#[derive(Debug, Default)]
pub struct ScanReport {
    pub libraries: Vec<LibraryReport>,
    pub warnings: Vec<String>,
}

pub fn is_video(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|e| VIDEO_EXTS.iter().any(|v| v.eq_ignore_ascii_case(e)))
}

pub fn is_sample(path: &Path) -> bool {
    path.file_stem().and_then(OsStr::to_str).is_some_and(|s| {
        let s = s.to_ascii_lowercase();
        s == "sample" || [".sample", "-sample", "_sample"].iter().any(|suf| s.ends_with(suf))
    })
}

pub fn is_excluded_dir(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else { return false };
    name.starts_with('.') || EXCLUDED_DIRS.iter().any(|d| d.eq_ignore_ascii_case(name))
}

struct Found {
    path: PathBuf,
    path_str: String,
    size: i64,
    mtime: i64,
    is_new: bool,
}

pub fn scan(conn: &mut Connection, cfg: &Config) -> Result<ScanReport> {
    let mut report = ScanReport::default();
    for lib in &cfg.libraries {
        let lr = scan_library(conn, lib, cfg.follow_symlinks, &mut report.warnings)?;
        report.libraries.push(lr);
    }
    if report.libraries.iter().any(|l| l.added + l.updated > 0) {
        queries::prune_orphans(conn)?;
    }
    Ok(report)
}

fn scan_library(
    conn: &mut Connection,
    lib: &Library,
    follow_symlinks: bool,
    warnings: &mut Vec<String>,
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
        let mtime = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs() as i64);
        lr.found += 1;

        match known.remove(&path_str) {
            Some(k) if k.size == size && k.mtime == mtime => {
                lr.unchanged += 1;
                if k.missing {
                    restored.push(k.id);
                }
            }
            prev => todo.push(Found {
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
        let tx = conn.transaction()?;
        for f in chunk {
            let rel = f.path.strip_prefix(root).unwrap_or(&f.path);
            let parsed = parse::parse(rel, lib.kind);
            if matches!(parsed, Parsed::Unknown) {
                lr.unknown += 1;
            }
            ingest(&tx, root, &root_str, f, parsed, &mut shows)?;
            if f.is_new {
                lr.added += 1;
            } else {
                lr.updated += 1;
            }
        }
        tx.commit()?;
    }

    // Soft-delete what disappeared — unless the walk saw nothing at all, which far
    // more likely means an empty mount point than a deleted library.
    let gone: Vec<i64> = known.values().filter(|k| !k.missing).map(|k| k.id).collect();
    if lr.found == 0 && !known.is_empty() {
        warnings.push(format!(
            "{}: no video files found; not marking {} known files missing",
            root.display(),
            known.len()
        ));
    } else if !gone.is_empty() || !restored.is_empty() {
        let tx = conn.transaction()?;
        queries::set_missing(&tx, &gone, true)?;
        queries::set_missing(&tx, &restored, false)?;
        tx.commit()?;
        lr.missing = gone.len();
        lr.restored = restored.len();
    }
    Ok(lr)
}

/// Shows seen in this scan, so `tvshow.nfo` and artwork are read once per show.
#[derive(Default)]
struct ShowCache {
    ids: HashMap<String, i64>,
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

    // Episode .nfo title beats the filename title (single-episode files only).
    let mut title = guess.title;
    if guess.episodes.len() == 1 {
        let stem = path.file_stem().and_then(OsStr::to_str);
        let nfo_path = stem.and_then(|s| path.parent().map(|p| p.join(format!("{s}.nfo"))));
        if let Some(t) = nfo_path.filter(|p| p.is_file()).and_then(|p| crate::sidecar::read_nfo(&p)).and_then(|n| n.title) {
            title = Some(t);
        }
    }

    guess
        .episodes
        .iter()
        .map(|&n| queries::find_or_create_episode(conn, season_id, n, title.as_deref()))
        .collect()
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
        fs::write(movies.join("Heat.1995.1080p.nfo"), "<movie><title>Heat</title><uniqueid type=\"tmdb\">949</uniqueid></movie>").unwrap();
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
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM files WHERE movie_id = (SELECT id FROM movies WHERE title='Inception')"), 2);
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
