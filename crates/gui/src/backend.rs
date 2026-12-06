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
use marquee_core::hooks::SharedHooks;
use marquee_core::model::{MovieDetail, MovieRow, PlaylistDetail, PlaylistRow, ShowDetail, ShowRow};
use marquee_core::player::{self, PlayRequest, Player, PlayerEvent, format_time};
use marquee_core::rusqlite::Connection;
use marquee_core::scanner;
use marquee_core::watcher;
use marquee_meta::{Ctx, Event, Hit, Outcome};

use crate::plugins::{PluginRow, PluginUi, Plugins, ViewItem};

#[derive(Debug, Default)]
pub struct Library {
    pub movies: Vec<MovieRow>,
    pub shows: Vec<ShowRow>,
}

pub enum FromBackend {
    /// Config could not be loaded; the UI explains what to do.
    NoConfig {
        path: PathBuf,
        message: String,
    },
    Library(Library),
    Movie(Option<Box<MovieDetail>>),
    Show(Option<Box<ShowDetail>>),
    Playlists(Vec<PlaylistRow>),
    Playlist(Option<Box<PlaylistDetail>>),
    /// A playlist was created (e.g. from "Add to playlist > New…").
    PlaylistCreated(i64),
    /// "Play all": the last item wasn't finished, so the rest isn't played.
    QueueStopped,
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
    SearchResults {
        seq: u64,
        result: Result<Vec<Hit>, String>,
    },
    /// A fix-match finished. `result` is the surviving row id (differs from
    /// `old_id` when merged into an existing entry).
    Fixed {
        shows: bool,
        old_id: i64,
        title: String,
        result: Result<i64, String>,
    },
    /// The configured library folders (at startup and after every change).
    Libraries(Vec<config::Library>),
    /// Adding/removing a library folder failed.
    FolderError(String),
    /// Folder watcher is running (`dirs` watched).
    Watching {
        dirs: usize,
        warnings: Vec<String>,
    },
    /// The config file's own settings (sent at startup and after every save).
    Settings(Box<SettingsInfo>),
    /// Saving settings finished.
    SettingsSaved(Result<(), String>),
    /// "Test key" result: Ok(message) or Err(reason).
    KeyTest(Result<String, String>),
    /// Installed plugins (once they've loaded).
    Plugins(Vec<PluginRow>),
    /// A plugin warning or error, for the status line.
    PluginMessage(String),
    /// Plugin views, filters and themes (once plugins have loaded).
    PluginUi(PluginUi),
    /// The items of a plugin view, for library generation `generation`.
    ViewItems {
        id: String,
        generation: u64,
        result: Result<Vec<ViewItem>, String>,
    },
    /// The ids passing a plugin filter, for library generation `generation`.
    FilterMatches {
        id: String,
        generation: u64,
        result: Result<std::collections::HashSet<i64>, String>,
    },
    Error(String),
}

/// What the settings screen shows and edits.
#[derive(Clone, Debug)]
pub struct SettingsInfo {
    /// Values from the file (no environment overrides).
    pub file: Config,
    pub config_path: PathBuf,
    /// The database in use (a changed `db_path` applies after restart).
    pub db_path: PathBuf,
    pub images_dir: Option<PathBuf>,
    /// `TMDB_API_KEY` is set in the environment (and overrides the file).
    pub env_key: bool,
    /// `--db` given on the command line (overrides `db_path`).
    pub db_override: bool,
}

#[derive(Clone, Debug)]
pub struct PlayerSetup {
    pub mode: PlayerMode,
    pub mpv_args: Vec<String>,
    pub db_path: PathBuf,
    /// Where playback events go (plugins).
    pub hooks: SharedHooks,
}

/// Work for the sync thread.
pub enum SyncJob {
    /// Scan + match (Sync button, startup).
    Sync,
    /// The folder watcher saw `events` relevant changes.
    Changed(usize),
    Fix {
        shows: bool,
        id: i64,
        tmdb_id: u32,
        title: String,
    },
    /// Library folders changed: use this config from now on, then sync.
    Reconfigure(Box<Config>),
    /// Try again on items TMDB couldn't match before.
    RetryFailed,
    /// Re-fetch metadata for all matched shows (new seasons/episodes).
    RefreshShows,
}

enum Lookup {
    Search { shows: bool, query: String, year: Option<u16>, seq: u64 },
    TestKey(Box<Config>),
    Config(Box<Config>),
}

pub enum ToReader {
    LoadLibrary,
    Movie(i64),
    Show(i64),
    /// Resolve a file (resume point, title) and play it per the config.
    Play {
        file_id: i64,
        from_start: bool,
    },
    /// Spawn external mpv (embedded player unavailable).
    PlayExternal(PlayRequest),
    SetWatched {
        target: WatchTarget,
        watched: bool,
    },
    SetFavorite {
        show: bool,
        id: i64,
        favorite: bool,
    },
    LoadPlaylists,
    Playlist(i64),
    /// New playlist, optionally starting with a movie.
    CreatePlaylist {
        name: String,
        movie: Option<i64>,
    },
    RenamePlaylist {
        id: i64,
        name: String,
    },
    DeletePlaylist(i64),
    AddToPlaylist {
        playlist: i64,
        movie: i64,
    },
    RemoveFromPlaylist {
        playlist: i64,
        movie: i64,
    },
    MoveInPlaylist {
        playlist: i64,
        movie: i64,
        to: usize,
    },
    /// "Play all": play `next` if `after` (just played) was watched to the end.
    ContinueQueue {
        after: i64,
        next: i64,
    },
    Search {
        shows: bool,
        query: String,
        year: Option<u16>,
        seq: u64,
    },
    AddLibrary {
        path: PathBuf,
        kind: LibraryKind,
    },
    RemoveLibrary(PathBuf),
    SaveSettings(Box<Config>),
    TestKey(String),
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
    plugin_jobs: Sender<PluginJob>,
}

/// Work for the plugin UI thread (answers arrive as `ViewItems` / `FilterMatches`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginJob {
    View { id: String, generation: u64 },
    Filter { id: String, generation: u64 },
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
        let (plugin_tx, plugin_rx) = mpsc::channel();
        let notify = Notify { tx, ctx };
        let sync = sync_tx.clone();
        thread::Builder::new()
            .name("marquee-reader".into())
            .spawn(move || reader_main(notify, reader_rx, sync, sync_rx, plugin_rx, overrides))
            .expect("spawn reader thread");
        Backend { rx, reader: reader_tx, sync: sync_tx, plugin_jobs: plugin_tx }
    }

    /// Ask plugins for a view's items or a filter's matches.
    pub fn plugin_job(&self, job: PluginJob) {
        let _ = self.plugin_jobs.send(job);
    }

    pub fn send(&self, cmd: ToReader) {
        let _ = self.reader.send(cmd);
    }

    /// Ask for a scan + match. Requests made while one runs collapse into one.
    pub fn sync(&self) {
        let _ = self.sync.send(SyncJob::Sync);
    }

    pub fn job(&self, job: SyncJob) {
        let _ = self.sync.send(job);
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
    plugin_jobs: Receiver<PluginJob>,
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
    send_playlists(&notify, &conn);
    let plugins = {
        let (n1, n2) = (notify.clone(), notify.clone());
        Plugins::start(
            &cfg,
            &db_path,
            move |msg| n1.send(FromBackend::PluginMessage(msg)),
            move || n2.send(FromBackend::WatchChanged),
        )
    };
    let hooks = plugins.hooks();
    notify.send(FromBackend::PlayerSetup(PlayerSetup {
        mode: cfg.player,
        mpv_args: cfg.mpv_args.clone(),
        db_path: db_path.clone(),
        hooks: hooks.clone(),
    }));
    {
        let (n, p, c) = (notify.clone(), plugins.clone(), cfg.clone());
        thread::Builder::new()
            .name("marquee-plugin-ui".into())
            .spawn(move || plugin_ui_main(n, p, c, plugin_jobs))
            .expect("spawn thread");
    }
    notify.send(FromBackend::Libraries(cfg.libraries.clone()));
    send_settings(&notify, &cfg_path, &db_path, &overrides);
    {
        let (n, c, p, pl) = (notify.clone(), cfg.clone(), db_path.clone(), plugins.clone());
        thread::Builder::new()
            .name("marquee-sync".into())
            .spawn(move || sync_main(n, c, p, pl, sync_requests))
            .expect("spawn sync thread");
    }
    let mut watcher = if cfg.watch { start_watcher(&notify, &cfg, sync_tx.clone()) } else { None };
    let lookup = {
        let (tx, rx) = mpsc::channel();
        let (n, c) = (notify.clone(), cfg.clone());
        thread::Builder::new()
            .name("marquee-lookup".into())
            .spawn(move || lookup_main(n, c, rx))
            .expect("spawn lookup thread");
        tx
    };

    let playback = Playback { playing: Arc::new(AtomicBool::new(false)), hooks: hooks.clone() };
    for cmd in commands {
        match cmd {
            ToReader::Play { file_id, from_start } => {
                play_file(&notify, &conn, &cfg, &db_path, &playback, file_id, from_start)
            }
            ToReader::PlayExternal(req) => play_external(&notify, &cfg, &db_path, &playback, req),
            ToReader::SetWatched { target, watched } => match watch::set_watched(&conn, &target, watched) {
                Ok(()) => {
                    player::emit_watched(&hooks, &target, watched);
                    notify.send(FromBackend::WatchChanged)
                }
                Err(e) => notify.send(FromBackend::Error(e.to_string())),
            },
            ToReader::Search { shows, query, year, seq } => {
                let _ = lookup.send(Lookup::Search { shows, query, year, seq });
            }
            ToReader::TestKey(key) => {
                let mut c = cfg.clone();
                c.tmdb_api_key = Some(key.trim().to_owned()).filter(|k| !k.is_empty());
                let _ = lookup.send(Lookup::TestKey(Box::new(c)));
            }
            ToReader::SaveSettings(new) => match config::save_settings(&cfg_path, &new) {
                Ok(()) => {
                    reconfigure(&notify, &cfg_path, &overrides, &mut cfg, &mut watcher, &sync_tx);
                    let _ = lookup.send(Lookup::Config(Box::new(cfg.clone())));
                    notify.send(FromBackend::PlayerSetup(PlayerSetup {
                        mode: cfg.player,
                        mpv_args: cfg.mpv_args.clone(),
                        db_path: db_path.clone(),
                        hooks: hooks.clone(),
                    }));
                    send_settings(&notify, &cfg_path, &db_path, &overrides);
                    notify.send(FromBackend::SettingsSaved(Ok(())));
                }
                Err(e) => notify.send(FromBackend::SettingsSaved(Err(e.to_string()))),
            },
            ToReader::AddLibrary { path, kind } => {
                match config::add_library(&cfg_path, &path, kind) {
                    Ok(_) => notify.send(FromBackend::Status(format!("Added {} — scanning…", path.display()))),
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
            ToReader::Movie(id) => {
                match queries::movie_detail(&conn, id) {
                    Ok(d) => notify.send(FromBackend::Movie(d.map(Box::new))),
                    Err(e) => notify.send(FromBackend::Error(e.to_string())),
                }
                // Read the files' real quality once, then show the page again with it.
                if probe_files(&conn, id)
                    && let Ok(d) = queries::movie_detail(&conn, id)
                {
                    notify.send(FromBackend::Movie(d.map(Box::new)));
                }
            }
            ToReader::SetFavorite { show, id, favorite } => match queries::set_favorite(&conn, show, id, favorite) {
                Ok(()) => notify.send(FromBackend::WatchChanged),
                Err(e) => notify.send(FromBackend::Error(e.to_string())),
            },
            ToReader::LoadPlaylists => send_playlists(&notify, &conn),
            ToReader::Playlist(id) => match queries::playlist_detail(&conn, id) {
                Ok(d) => notify.send(FromBackend::Playlist(d.map(Box::new))),
                Err(e) => notify.send(FromBackend::Error(e.to_string())),
            },
            ToReader::CreatePlaylist { name, movie } => {
                let made = queries::create_playlist(&conn, &name)
                    .and_then(|id| movie.map_or(Ok(()), |m| queries::add_to_playlist(&conn, id, m)).map(|()| id));
                match made {
                    Ok(id) => {
                        notify.send(FromBackend::PlaylistCreated(id));
                        playlists_changed(&notify, &conn);
                    }
                    Err(e) => notify.send(FromBackend::Error(e.to_string())),
                }
            }
            ToReader::RenamePlaylist { id, name } => edit(&notify, &conn, queries::rename_playlist(&conn, id, &name)),
            ToReader::DeletePlaylist(id) => edit(&notify, &conn, queries::delete_playlist(&conn, id)),
            ToReader::AddToPlaylist { playlist, movie } => {
                edit(&notify, &conn, queries::add_to_playlist(&conn, playlist, movie));
            }
            ToReader::RemoveFromPlaylist { playlist, movie } => {
                edit(&notify, &conn, queries::remove_from_playlist(&conn, playlist, movie));
            }
            ToReader::MoveInPlaylist { playlist, movie, to } => {
                edit(&notify, &conn, queries::move_in_playlist(&conn, playlist, movie, to));
            }
            ToReader::ContinueQueue { after, next } => {
                let finished =
                    watch::playable(&conn, after).ok().flatten().and_then(|p| p.state).is_some_and(|s| s.watched);
                if finished {
                    play_file(&notify, &conn, &cfg, &db_path, &playback, next, false);
                } else {
                    notify.send(FromBackend::QueueStopped);
                }
            }
            ToReader::Show(id) => match queries::show_detail(&conn, id) {
                Ok(d) => notify.send(FromBackend::Show(d.map(Box::new))),
                Err(e) => notify.send(FromBackend::Error(e.to_string())),
            },
        }
    }
}

fn play_file(
    notify: &Notify,
    conn: &Connection,
    cfg: &Config,
    db_path: &std::path::Path,
    playback: &Playback,
    file_id: i64,
    from_start: bool,
) {
    match watch::playable(conn, file_id) {
        Ok(Some(item)) => {
            let start = if from_start { None } else { item.state.as_ref().and_then(|s| s.resume_point()) };
            let req = PlayRequest { source: item.path, title: item.title, target: item.target, start };
            if cfg.player == PlayerMode::External {
                play_external(notify, cfg, db_path, playback, req);
            } else {
                notify.send(FromBackend::PlayEmbedded(req));
            }
        }
        Ok(None) => notify.send(FromBackend::Error("that file is no longer in the library".into())),
        Err(e) => notify.send(FromBackend::Error(e.to_string())),
    }
}

/// ffprobe the movie's files that haven't been read yet. True if anything new was stored.
fn probe_files(conn: &Connection, movie_id: i64) -> bool {
    let Ok(files) = queries::unprobed_files(conn, movie_id) else { return false };
    let mut stored = false;
    for (id, path) in files {
        // None: ffprobe isn't installed. Leave the files unprobed for when it is.
        let Some(info) = marquee_core::quality::probe(std::path::Path::new(&path)) else { return stored };
        stored |= queries::store_media(conn, id, &info).is_ok();
    }
    stored
}

fn send_playlists(notify: &Notify, conn: &Connection) {
    match queries::list_playlists(conn) {
        Ok(p) => notify.send(FromBackend::Playlists(p)),
        Err(e) => notify.send(FromBackend::Error(e.to_string())),
    }
}

/// Playlists changed: the list, and whatever page shows them, need reloading.
fn playlists_changed(notify: &Notify, conn: &Connection) {
    send_playlists(notify, conn);
    notify.send(FromBackend::WatchChanged);
}

fn edit(notify: &Notify, conn: &Connection, result: marquee_core::Result<()>) {
    match result {
        Ok(()) => playlists_changed(notify, conn),
        Err(e) => notify.send(FromBackend::Error(e.to_string())),
    }
}

/// Lists plugins, then runs view/filter requests (newest first wins for repeats),
/// so the reader thread never waits on Lua.
fn plugin_ui_main(notify: Notify, plugins: Plugins, cfg: Config, jobs: Receiver<PluginJob>) {
    notify.send(FromBackend::Plugins(plugins.rows(&cfg)));
    notify.send(FromBackend::PluginUi(plugins.ui()));
    while let Ok(first) = jobs.recv() {
        let mut queue: Vec<PluginJob> = Vec::new();
        for job in std::iter::once(first).chain(jobs.try_iter()) {
            // A newer request for the same view/filter replaces the older one.
            let same = |a: &PluginJob, b: &PluginJob| match (a, b) {
                (PluginJob::View { id: x, .. }, PluginJob::View { id: y, .. })
                | (PluginJob::Filter { id: x, .. }, PluginJob::Filter { id: y, .. }) => x == y,
                _ => false,
            };
            queue.retain(|q| !same(q, &job));
            queue.push(job);
        }
        for job in queue {
            match job {
                PluginJob::View { id, generation } => {
                    let result = plugins.view_items(&id);
                    notify.send(FromBackend::ViewItems { id, generation, result });
                }
                PluginJob::Filter { id, generation } => {
                    let result = plugins.filter_matches(&id).map(|ids| ids.into_iter().collect());
                    notify.send(FromBackend::FilterMatches { id, generation, result });
                }
            }
        }
    }
}

/// What starting playback needs besides the request.
struct Playback {
    /// An external mpv is running.
    playing: Arc<AtomicBool>,
    /// Plugin hooks for playback events.
    hooks: SharedHooks,
}

/// External mpv on its own thread (one at a time).
fn play_external(notify: &Notify, cfg: &Config, db_path: &std::path::Path, playback: &Playback, req: PlayRequest) {
    if playback.playing.swap(true, Ordering::AcqRel) {
        notify.send(FromBackend::Playing("Already playing — close mpv first".into()));
        return;
    }
    let mut p = Player::from_config(cfg);
    p.hooks = playback.hooks.clone();
    let (n, db, flag) = (notify.clone(), db_path.to_owned(), Arc::clone(&playback.playing));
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

fn send_settings(notify: &Notify, cfg_path: &std::path::Path, db_path: &std::path::Path, overrides: &Overrides) {
    match Config::load_file(cfg_path) {
        Ok(file) => notify.send(FromBackend::Settings(Box::new(SettingsInfo {
            file,
            config_path: cfg_path.to_owned(),
            db_path: db_path.to_owned(),
            images_dir: marquee_core::images::images_dir().ok(),
            env_key: std::env::var("TMDB_API_KEY").is_ok_and(|k| !k.trim().is_empty()),
            db_override: overrides.db.is_some(),
        }))),
        Err(e) => notify.send(FromBackend::Error(format!("reading settings: {e}"))),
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
fn lookup_main(notify: Notify, cfg: Config, requests: Receiver<Lookup>) {
    let rt = marquee_meta::runtime();
    let no_key = || "No TMDB API key: add one in Settings > Metadata to search TMDB.".to_owned();
    let mut ctx = Ctx::from_config(&cfg).ok();
    while let Ok(first) = requests.recv() {
        // Of the searches that queued up, only the newest is run.
        let mut search = None;
        for req in std::iter::once(first).chain(requests.try_iter()) {
            match req {
                Lookup::Search { shows, query, year, seq } => search = Some((shows, query, year, seq)),
                Lookup::Config(c) => ctx = Ctx::from_config(&c).ok(),
                Lookup::TestKey(c) => {
                    let result = match Ctx::from_config(&c) {
                        Ok(test) => match rt.block_on(marquee_meta::search(&test, false, "Inception", Some(2010))) {
                            Ok(hits) if !hits.is_empty() => Ok("The key works.".to_owned()),
                            Ok(_) => Ok("The key works (but the test search found nothing).".to_owned()),
                            Err(e) => Err(e.to_string()),
                        },
                        Err(_) => Err("Enter a key first.".to_owned()),
                    };
                    notify.send(FromBackend::KeyTest(result));
                }
            }
        }
        if let Some((shows, query, year, seq)) = search {
            let result = match &ctx {
                Some(ctx) => rt.block_on(marquee_meta::search(ctx, shows, &query, year)).map_err(|e| e.to_string()),
                None => Err(no_key()),
            };
            notify.send(FromBackend::SearchResults { seq, result });
        }
    }
}

fn sync_main(notify: Notify, mut cfg: Config, db_path: PathBuf, plugins: Plugins, requests: Receiver<SyncJob>) {
    let mut conn = match db::open(&db_path) {
        Ok(c) => c,
        Err(e) => return notify.send(FromBackend::Error(e.to_string())),
    };
    let rt = marquee_meta::runtime();
    // Plugin providers are known once plugins load; plugin parsers apply to the scan.
    let providers = plugins.providers();
    let hooks = plugins.hooks();
    let mut ctx = Ctx::with_providers(&cfg, providers.clone()).ok(); // no key: scan only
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
                    ctx = Ctx::with_providers(&cfg, providers.clone()).ok();
                    sync = true;
                }
                SyncJob::RetryFailed | SyncJob::RefreshShows => {
                    let retry = matches!(job, SyncJob::RetryFailed);
                    let summary = match &ctx {
                        None => "No TMDB API key: add one in Settings > Metadata.".to_owned(),
                        Some(ctx) => {
                            let what = if retry { "Retrying failed matches…" } else { "Refreshing show info…" };
                            notify.send(FromBackend::Status(what.into()));
                            let mut done = 0usize;
                            let on_event = |e: &Event| {
                                if let Event::Movie { title, .. } | Event::Show { title, .. } = e {
                                    done += 1;
                                    notify.send(FromBackend::Status(format!("{what} {done}: {title}")));
                                }
                            };
                            let run = async {
                                if retry {
                                    marquee_meta::match_pending(&mut conn, ctx, true, on_event).await
                                } else {
                                    marquee_meta::refresh_shows(&mut conn, ctx, None, true, on_event).await
                                }
                            };
                            match rt.block_on(run) {
                                Ok(s) => format!(
                                    "{}: {} updated, {} not found, {} errors",
                                    if retry { "Retry" } else { "Refresh" },
                                    s.matched + s.updated,
                                    s.not_found,
                                    s.errors
                                ),
                                Err(e) => format!("Metadata failed: {e}"),
                            }
                        }
                    };
                    notify.send(FromBackend::ScanDone);
                    notify.send(FromBackend::SyncDone(summary));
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
                let what = if n == usize::MAX {
                    "Library folders changed".into()
                } else {
                    format!("{n} change(s) in library folders")
                };
                notify.send(FromBackend::Status(format!("{what} — syncing…")));
            }
            let summary = sync_once(&notify, &cfg, &mut conn, &rt, ctx.as_ref(), &hooks);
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
    hooks: &SharedHooks,
) -> String {
    let t = Instant::now();
    notify.send(FromBackend::Status("Scanning library…".into()));
    let report = match scanner::scan_with(conn, cfg, &**hooks) {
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
