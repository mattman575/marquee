//! Everything that touches disk or network, off the UI thread.
//!
//! * reader thread: owns one read connection; answers library/detail queries.
//! * sync thread:   owns its own connection; scan, then TMDB match, and manual
//!   match fixes. WAL lets it run alongside the reader, so browsing never waits.
//! * lookup thread: TMDB searches for the fix-match dialog (no DB).
//! * watcher:       inotify on the library folders; asks the sync thread to run.
//! * player thread: one per mpv session.
//!
//! Both report back over one channel and wake the UI with `request_repaint`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Instant;

use eframe::egui;
use marquee_core::config::{self, Config, LibraryKind, PlayerMode};
use marquee_core::db::watch::{self, WatchTarget};
use marquee_core::db::{self, queries};
use marquee_core::player::{self, PlayRequest, Player, PlayerEvent, format_time};
use marquee_core::model::{MovieDetail, MovieRow, ShowDetail, ShowRow};
use marquee_core::rusqlite::Connection;
use marquee_core::scanner;
use marquee_core::watcher;
use marquee_meta::{Ctx, Event, Hit, Outcome};

#[derive(Debug, Default)]
pub struct Library {
    pub movies: Vec<MovieRow>,
    pub shows: Vec<ShowRow>,
}

pub enum FromBackend {
    /// Config could not be loaded; the UI explains what to do.
    NoConfig { path: PathBuf, message: String },
    Library(Library),
    Movie(Option<Box<MovieDetail>>),
    Show(Option<Box<ShowDetail>>),
    /// Progress line for the status bar.
    Status(String),
    /// Scan finished (library may have new rows) — reload.
    ScanDone,
    /// Sync (scan + match) finished, with a one-line summary.
    SyncDone(String),
    /// How the UI should play things (sent once at startup).
    PlayerSetup(PlayerSetup),
    /// Play this in the embedded player (falls back to `ToReader::PlayExternal`).
    PlayEmbedded(PlayRequest),
    /// Live playback line of the external player ("Playing X — 12:34 / 45:00").
    Playing(String),
    /// mpv exited; watch state was saved. Reload what's on screen.
    PlaybackEnded(String),
    /// A watched flag changed. Reload what's on screen.
    WatchChanged,
    /// Fix-match search results for request `seq`.
    SearchResults { seq: u64, result: Result<Vec<Hit>, String> },
    /// A fix-match finished. `result` is the surviving row id (differs from
    /// `old_id` when merged into an existing entry).
    Fixed { shows: bool, old_id: i64, title: String, result: Result<i64, String> },
    /// The configured library folders (at startup and after every change).
    Libraries(Vec<config::Library>),
    /// Adding/removing a library folder failed.
    FolderError(String),
    /// Folder watcher is running (`dirs` watched).
    Watching { dirs: usize, warnings: Vec<String> },
    Error(String),
}

#[derive(Clone, Debug)]
pub struct PlayerSetup {
    pub mode: PlayerMode,
    pub mpv_args: Vec<String>,
    pub db_path: PathBuf,
}

/// Work for the sync thread.
pub enum SyncJob {
    /// Scan + match (Sync button, startup).
    Sync,
    /// The folder watcher saw `events` relevant changes.
    Changed(usize),
    Fix { shows: bool, id: i64, tmdb_id: u32, title: String },
    /// Library folders changed: use this config from now on, then sync.
    Reconfigure(Box<Config>),
}

pub enum ToReader {
    LoadLibrary,
    Movie(i64),
    Show(i64),
    /// Resolve a file (resume point, title) and play it per the config.
    Play { file_id: i64, from_start: bool },
    /// Spawn external mpv (embedded player unavailable).
    PlayExternal(PlayRequest),
    SetWatched { target: WatchTarget, watched: bool },
    Search { shows: bool, query: String, year: Option<u16>, seq: u64 },
    AddLibrary { path: PathBuf, kind: LibraryKind },
    RemoveLibrary(PathBuf),
}

/// Sender that wakes the UI after every message.
#[derive(Clone)]
struct Notify {
    tx: Sender<FromBackend>,
    ctx: egui::Context,
}

impl Notify {
    fn send(&self, msg: FromBackend) {
        let _ = self.tx.send(msg);
        self.ctx.request_repaint();
    }
}

pub struct Backend {
    pub rx: Receiver<FromBackend>,
    reader: Sender<ToReader>,
    sync: Sender<SyncJob>,
}

/// Command-line overrides (`--config`, `--db`).
#[derive(Clone, Default)]
pub struct Overrides {
    pub config: Option<PathBuf>,
    pub db: Option<PathBuf>,
}

impl Backend {
    pub fn start(ctx: egui::Context, overrides: Overrides) -> Self {
        let (tx, rx) = mpsc::channel();
        let (reader_tx, reader_rx) = mpsc::channel();
        let (sync_tx, sync_rx) = mpsc::channel();
        let notify = Notify { tx, ctx };
        let sync = sync_tx.clone();
        thread::Builder::new()
            .name("marquee-reader".into())
            .spawn(move || reader_main(notify, reader_rx, sync, sync_rx, overrides))
            .expect("spawn reader thread");
        Backend { rx, reader: reader_tx, sync: sync_tx }
    }

    pub fn send(&self, cmd: ToReader) {
        let _ = self.reader.send(cmd);
    }

    /// Ask for a scan + match. Requests made while one runs collapse into one.
    pub fn sync(&self) {
        let _ = self.sync.send(SyncJob::Sync);
    }

    /// Re-match an item to `tmdb_id` (runs on the sync thread; replies `Fixed`).
    pub fn fix(&self, shows: bool, id: i64, tmdb_id: u32, title: String) {
        let _ = self.sync.send(SyncJob::Fix { shows, id, tmdb_id, title });
    }
}

fn load_config(overrides: &Overrides) -> Result<(Config, PathBuf), (PathBuf, String)> {
    let path = match &overrides.config {
        Some(p) => p.clone(),
        None => config::default_config_path().map_err(|e| (PathBuf::new(), e.to_string()))?,
    };
    // First run: start from the documented defaults; folders are added in the app.
    config::ensure_exists(&path).map_err(|e| (path.clone(), format!("could not create the config file: {e}")))?;
    let mut cfg = Config::load(&path).map_err(|e| (path.clone(), e.to_string()))?;
    if let Some(db) = &overrides.db {
        cfg.db_path = Some(db.clone());
    }
    Ok((cfg, path))
}

fn reader_main(
    notify: Notify,
    commands: Receiver<ToReader>,
    sync_tx: Sender<SyncJob>,
    sync_requests: Receiver<SyncJob>,
    overrides: Overrides,
) {
    let (mut cfg, cfg_path) = match load_config(&overrides) {
        Ok(c) => c,
        Err((path, message)) => {
            notify.send(FromBackend::NoConfig { path, message });
            return;
        }
    };
    let db_path = match cfg.db_path() {
        Ok(p) => p,
        Err(e) => return notify.send(FromBackend::Error(e.to_string())),
    };
    let conn = match db::open(&db_path) {
        Ok(c) => c,
        Err(e) => return notify.send(FromBackend::Error(format!("opening {}: {e}", db_path.display()))),
    };

    // Startup: show what the DB has right away, then sync in the background.
    send_library(&notify, &conn);
    notify.send(FromBackend::PlayerSetup(PlayerSetup {
        mode: cfg.player,
        mpv_args: cfg.mpv_args.clone(),
        db_path: db_path.clone(),
    }));
    notify.send(FromBackend::Libraries(cfg.libraries.clone()));
    {
        let (n, c, p) = (notify.clone(), cfg.clone(), db_path.clone());
        thread::Builder::new()
            .name("marquee-sync".into())
            .spawn(move || sync_main(n, c, p, sync_requests))
            .expect("spawn sync thread");
    }
    let mut watcher = if cfg.watch { start_watcher(&notify, &cfg, sync_tx.clone()) } else { None };
    let lookup = (cfg.tmdb_api_key.is_some()).then(|| {
        let (tx, rx) = mpsc::channel();
        let (n, c) = (notify.clone(), cfg.clone());
        thread::Builder::new().name("marquee-lookup".into()).spawn(move || lookup_main(n, c, rx)).expect("spawn lookup thread");
        tx
    });

    let playing = Arc::new(AtomicBool::new(false));
    for cmd in commands {
        match cmd {
            ToReader::Play { file_id, from_start } => match watch::playable(&conn, file_id) {
                Ok(Some(item)) => {
                    let start = if from_start { None } else { item.state.as_ref().and_then(|s| s.resume_point()) };
                    let req = PlayRequest { source: item.path, title: item.title, target: item.target, start };
                    if cfg.player == PlayerMode::External {
                        play_external(&notify, &cfg, &db_path, &playing, req);
                    } else {
                        notify.send(FromBackend::PlayEmbedded(req));
                    }
                }
                Ok(None) => notify.send(FromBackend::Error("that file is no longer in the library".into())),
                Err(e) => notify.send(FromBackend::Error(e.to_string())),
            },
            ToReader::PlayExternal(req) => play_external(&notify, &cfg, &db_path, &playing, req),
            ToReader::SetWatched { target, watched } => match watch::set_watched(&conn, &target, watched) {
                Ok(()) => notify.send(FromBackend::WatchChanged),
                Err(e) => notify.send(FromBackend::Error(e.to_string())),
            },
            ToReader::Search { shows, query, year, seq } => match &lookup {
                Some(tx) => {
                    let _ = tx.send((shows, query, year, seq));
                }
                None => notify.send(FromBackend::SearchResults {
                    seq,
                    result: Err("No TMDB API key: set tmdb_api_key in the config to search TMDB.".into()),
                }),
            },
            ToReader::AddLibrary { path, kind } => {
                match config::add_library(&cfg_path, &path, kind) {
                    Ok(()) => notify.send(FromBackend::Status(format!("Added {} — scanning…", path.display()))),
                    Err(e) => {
                        notify.send(FromBackend::FolderError(e.to_string()));
                        continue;
                    }
                }
                reconfigure(&notify, &cfg_path, &overrides, &mut cfg, &mut watcher, &sync_tx);
            }
            ToReader::RemoveLibrary(path) => {
                match config::remove_library(&cfg_path, &path) {
                    Ok(true) => {
                        if let Some(root) = path.to_str() {
                            let _ = queries::hide_library_root(&conn, root);
                        }
                    }
                    Ok(false) => {}
                    Err(e) => {
                        notify.send(FromBackend::FolderError(e.to_string()));
                        continue;
                    }
                }
                reconfigure(&notify, &cfg_path, &overrides, &mut cfg, &mut watcher, &sync_tx);
                send_library(&notify, &conn);
            }
            ToReader::LoadLibrary => send_library(&notify, &conn),
            ToReader::Movie(id) => match queries::movie_detail(&conn, id) {
                Ok(d) => notify.send(FromBackend::Movie(d.map(Box::new))),
                Err(e) => notify.send(FromBackend::Error(e.to_string())),
            },
            ToReader::Show(id) => match queries::show_detail(&conn, id) {
                Ok(d) => notify.send(FromBackend::Show(d.map(Box::new))),
                Err(e) => notify.send(FromBackend::Error(e.to_string())),
            },
        }
    }
}

/// External mpv on its own thread (one at a time).
fn play_external(notify: &Notify, cfg: &Config, db_path: &std::path::Path, playing: &Arc<AtomicBool>, req: PlayRequest) {
    if playing.swap(true, Ordering::AcqRel) {
        notify.send(FromBackend::Playing("Already playing — close mpv first".into()));
        return;
    }
    let (n, p, db, flag) = (notify.clone(), Player::from_config(cfg), db_path.to_owned(), Arc::clone(playing));
    thread::Builder::new()
        .name("marquee-player".into())
        .spawn(move || {
            let summary = play(&n, &p, &db, &req);
            flag.store(false, Ordering::Release);
            n.send(FromBackend::PlaybackEnded(summary));
        })
        .expect("spawn player thread");
}

/// Runs one mpv session on the player thread (own DB connection for the
/// progress writes). Returns the status-bar summary.
fn play(notify: &Notify, player: &Player, db_path: &std::path::Path, req: &PlayRequest) -> String {
    let conn = match db::open(db_path) {
        Ok(c) => c,
        Err(e) => return format!("Playback failed: {e}"),
    };
    let stop = AtomicBool::new(false); // the user stops by closing mpv
    let mut outcome = String::new();
    let result = player.play(&conn, req, &stop, |e| match e {
        PlayerEvent::Started => notify.send(FromBackend::Playing(format!("Playing {}", req.title))),
        PlayerEvent::Progress { position, duration } => {
            let total = duration.map(|d| format!(" / {}", format_time(d))).unwrap_or_default();
            notify.send(FromBackend::Playing(format!("Playing {} — {}{total}", req.title, format_time(*position))));
        }
        PlayerEvent::Finished { position, watched, .. } => {
            outcome = if *watched {
                format!("Finished {} — marked watched", req.title)
            } else if *position > 0.0 {
                format!("Stopped {} at {}", req.title, player::format_time(*position))
            } else {
                format!("Closed {}", req.title)
            };
        }
    });
    match result {
        Ok(()) => outcome,
        Err(e) => format!("Playback failed: {e}"),
    }
}

fn send_library(notify: &Notify, conn: &Connection) {
    let lib = queries::list_movies(conn).and_then(|movies| Ok(Library { movies, shows: queries::list_shows(conn)? }));
    match lib {
        Ok(lib) => notify.send(FromBackend::Library(lib)),
        Err(e) => notify.send(FromBackend::Error(e.to_string())),
    }
}

/// Library folders changed on disk: reload the config, tell the UI, restart the
/// watcher on the new set of folders and have the sync thread rescan.
fn reconfigure(
    notify: &Notify,
    cfg_path: &std::path::Path,
    overrides: &Overrides,
    cfg: &mut Config,
    watcher: &mut Option<watcher::Stopper>,
    sync: &Sender<SyncJob>,
) {
    let mut fresh = match Config::load(cfg_path) {
        Ok(c) => c,
        Err(e) => return notify.send(FromBackend::FolderError(e.to_string())),
    };
    if let Some(db) = &overrides.db {
        fresh.db_path = Some(db.clone());
    }
    *cfg = fresh;
    notify.send(FromBackend::Libraries(cfg.libraries.clone()));
    if let Some(w) = watcher.take() {
        w.stop();
    }
    if cfg.watch {
        *watcher = start_watcher(notify, cfg, sync.clone());
    }
    let _ = sync.send(SyncJob::Reconfigure(Box::new(cfg.clone())));
}

fn start_watcher(notify: &Notify, cfg: &Config, sync: Sender<SyncJob>) -> Option<watcher::Stopper> {
    if cfg.libraries.is_empty() {
        notify.send(FromBackend::Watching { dirs: 0, warnings: Vec::new() });
        return None;
    }
    let roots = cfg.libraries.iter().map(|l| l.path.clone()).collect();
    let n = notify.clone();
    let result = watcher::spawn(roots, cfg.follow_symlinks, watcher::DEBOUNCE, move |changes| {
        let events = if changes.overflow { usize::MAX } else { changes.events };
        if sync.send(SyncJob::Changed(events)).is_ok() {
            n.ctx.request_repaint();
        }
    });
    match result {
        Ok(w) => {
            notify.send(FromBackend::Watching { dirs: w.dirs, warnings: w.warnings });
            w.stop
        }
        Err(e) => {
            notify.send(FromBackend::Watching { dirs: 0, warnings: vec![format!("folder watcher unavailable: {e}")] });
            None
        }
    }
}

/// Answers fix-match searches; only the newest queued request is run.
fn lookup_main(notify: Notify, cfg: Config, requests: Receiver<(bool, String, Option<u16>, u64)>) {
    let rt = marquee_meta::runtime();
    let ctx = Ctx::from_config(&cfg);
    while let Ok(mut req) = requests.recv() {
        while let Ok(newer) = requests.try_recv() {
            req = newer;
        }
        let (shows, query, year, seq) = req;
        let result = match &ctx {
            Ok(ctx) => rt.block_on(marquee_meta::search(ctx, shows, &query, year)).map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        notify.send(FromBackend::SearchResults { seq, result });
    }
}

fn sync_main(notify: Notify, mut cfg: Config, db_path: PathBuf, requests: Receiver<SyncJob>) {
    let mut conn = match db::open(&db_path) {
        Ok(c) => c,
        Err(e) => return notify.send(FromBackend::Error(e.to_string())),
    };
    let rt = marquee_meta::runtime();
    let ctx = Ctx::from_config(&cfg).ok(); // no key: scan only
    let mut jobs = if cfg.libraries.is_empty() { Vec::new() } else { vec![SyncJob::Sync] };
    loop {
        // Fixes run first (someone is waiting on them); any number of sync
        // requests that queued up collapse into one sync.
        let mut changed = None;
        let mut sync = false;
        for job in jobs.drain(..) {
            match job {
                SyncJob::Sync => sync = true,
                SyncJob::Reconfigure(c) => {
                    cfg = *c;
                    sync = true;
                }
                SyncJob::Changed(n) => changed = Some(changed.unwrap_or(0usize).saturating_add(n)),
                SyncJob::Fix { shows, id, tmdb_id, title } => {
                    let result = match &ctx {
                        Some(ctx) => {
                            let fix = async {
                                if shows {
                                    marquee_meta::fix_show(&mut conn, ctx, id, tmdb_id).await
                                } else {
                                    marquee_meta::fix_movie(&mut conn, ctx, id, tmdb_id).await
                                }
                            };
                            rt.block_on(fix).map_err(|e| e.to_string())
                        }
                        None => Err("no TMDB API key".into()),
                    };
                    notify.send(FromBackend::Fixed { shows, old_id: id, title, result });
                }
            }
        }
        if sync || changed.is_some() {
            if let Some(n) = changed.filter(|_| !sync) {
                let what = if n == usize::MAX { "Library folders changed".into() } else { format!("{n} change(s) in library folders") };
                notify.send(FromBackend::Status(format!("{what} — syncing…")));
            }
            let summary = sync_once(&notify, &cfg, &mut conn, &rt, ctx.as_ref());
            notify.send(FromBackend::SyncDone(summary));
        }
        // Block until the next request, then take everything that queued up.
        match requests.recv() {
            Ok(job) => jobs.push(job),
            Err(_) => return,
        }
        jobs.extend(requests.try_iter());
    }
}

fn sync_once(
    notify: &Notify,
    cfg: &Config,
    conn: &mut Connection,
    rt: &marquee_meta::Runtime,
    ctx: Option<&std::sync::Arc<Ctx>>,
) -> String {
    let t = Instant::now();
    notify.send(FromBackend::Status("Scanning library…".into()));
    let report = match scanner::scan(conn, cfg) {
        Ok(r) => r,
        Err(e) => return format!("Scan failed: {e}"),
    };
    let added: usize = report.libraries.iter().map(|l| l.added + l.updated).sum();
    let missing: usize = report.libraries.iter().map(|l| l.missing).sum();
    if added + missing > 0 {
        notify.send(FromBackend::ScanDone);
    }

    let Some(ctx) = ctx else {
        return format!("Scanned: {added} new/changed, {missing} missing · no TMDB key, metadata skipped");
    };
    let mut done = 0usize;
    let mut total = 0usize;
    let on_event = |e: &Event| match e {
        Event::Planned { movies, shows } => {
            total = movies + shows;
            if total > 0 {
                notify.send(FromBackend::Status(format!("Fetching metadata for {total} item(s)…")));
            }
        }
        Event::Movie { title, outcome, .. } | Event::Show { title, outcome, .. } => {
            done += 1;
            let verb = match outcome {
                Outcome::Matched { .. } | Outcome::Updated { .. } => "matched",
                Outcome::NotFound => "no match for",
                Outcome::Error(_) => "error on",
            };
            notify.send(FromBackend::Status(format!("Metadata {done}/{total}: {verb} {title}")));
        }
    };
    match rt.block_on(marquee_meta::match_pending(conn, ctx, false, on_event)) {
        Ok(s) if s.matched + s.updated + s.not_found + s.errors == 0 && added + missing == 0 => {
            format!("Library up to date ({:.1?})", t.elapsed())
        }
        Ok(s) => format!(
            "Synced: {added} new/changed files, {} matched, {} not found, {} errors",
            s.matched + s.updated,
            s.not_found,
            s.errors
        ),
        Err(e) => format!("Metadata failed: {e}"),
    }
}
