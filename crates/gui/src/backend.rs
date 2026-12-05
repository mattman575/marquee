//! Everything that touches disk or network, off the UI thread.
//!
//! * reader thread: owns one read connection; answers library/detail queries.
//! * sync thread:   owns its own connection; scan, then TMDB match. WAL lets the
//!   two run concurrently, so browsing never waits for a sync.
//!
//! Both report back over one channel and wake the UI with `request_repaint`.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Instant;

use eframe::egui;
use marquee_core::config::{self, Config};
use marquee_core::db::{self, queries};
use marquee_core::model::{MovieDetail, MovieRow, ShowDetail, ShowRow};
use marquee_core::rusqlite::Connection;
use marquee_core::scanner;
use marquee_meta::{Ctx, Event, Outcome};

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
    Error(String),
}

pub enum ToReader {
    LoadLibrary,
    Movie(i64),
    Show(i64),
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
    sync: Sender<()>,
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
        thread::Builder::new()
            .name("marquee-reader".into())
            .spawn(move || reader_main(notify, reader_rx, sync_rx, overrides))
            .expect("spawn reader thread");
        Backend { rx, reader: reader_tx, sync: sync_tx }
    }

    pub fn send(&self, cmd: ToReader) {
        let _ = self.reader.send(cmd);
    }

    /// Ask for a scan + match. Ignored while one is already running.
    pub fn sync(&self) {
        let _ = self.sync.send(());
    }
}

fn load_config(overrides: &Overrides) -> Result<(Config, PathBuf), (PathBuf, String)> {
    let path = match &overrides.config {
        Some(p) => p.clone(),
        None => config::default_config_path().map_err(|e| (PathBuf::new(), e.to_string()))?,
    };
    if !path.exists() {
        return Err((path, "No config file yet. Run `marquee scan` once to create one, then add your library folders.".into()));
    }
    let mut cfg = Config::load(&path).map_err(|e| (path.clone(), e.to_string()))?;
    if let Some(db) = &overrides.db {
        cfg.db_path = Some(db.clone());
    }
    Ok((cfg, path))
}

fn reader_main(notify: Notify, commands: Receiver<ToReader>, sync_requests: Receiver<()>, overrides: Overrides) {
    let (cfg, _path) = match load_config(&overrides) {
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
    if !cfg.libraries.is_empty() {
        let (n, c, p) = (notify.clone(), cfg.clone(), db_path.clone());
        thread::Builder::new()
            .name("marquee-sync".into())
            .spawn(move || sync_main(n, c, p, sync_requests))
            .expect("spawn sync thread");
    }

    for cmd in commands {
        match cmd {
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

fn send_library(notify: &Notify, conn: &Connection) {
    let lib = queries::list_movies(conn).and_then(|movies| Ok(Library { movies, shows: queries::list_shows(conn)? }));
    match lib {
        Ok(lib) => notify.send(FromBackend::Library(lib)),
        Err(e) => notify.send(FromBackend::Error(e.to_string())),
    }
}

fn sync_main(notify: Notify, cfg: Config, db_path: PathBuf, requests: Receiver<()>) {
    let mut conn = match db::open(&db_path) {
        Ok(c) => c,
        Err(e) => return notify.send(FromBackend::Error(e.to_string())),
    };
    let ctx = Ctx::from_config(&cfg).ok(); // no key: scan only
    loop {
        let summary = sync_once(&notify, &cfg, &mut conn, ctx.as_ref());
        notify.send(FromBackend::SyncDone(summary));
        // Block until the next request; collapse any that queued up meanwhile.
        if requests.recv().is_err() {
            return;
        }
        while requests.try_recv().is_ok() {}
    }
}

fn sync_once(notify: &Notify, cfg: &Config, conn: &mut Connection, ctx: Option<&std::sync::Arc<Ctx>>) -> String {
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
    match marquee_meta::block_on(marquee_meta::match_pending(conn, ctx, false, on_event)) {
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
