//! External playback: spawn `mpv` with a JSON IPC socket and track the position.
//! (The GUI embeds libmpv instead when it can; both share `Tracker`.)
//!
//! Polls `time-pos` once a second, observes `duration`, saves progress every
//! 10 s and when mpv exits. Reaching `WATCHED_AT` of the runtime, or the end of
//! the file, marks the item watched. Blocking — run it on its own thread.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde_json::Value;

use crate::config::Config;
use crate::db::watch::{self, WatchTarget};
use crate::hooks::{Event, ItemKind, ProgressReason, SharedHooks};
use crate::{Error, Result};

const POLL: Duration = Duration::from_secs(1);
const SAVE_EVERY: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_millis(200);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TIME_POS_REQUEST: i64 = 1;

/// Something to play, and where to start.
#[derive(Debug, Clone)]
pub struct PlayRequest {
    /// File path (or any URL mpv understands).
    pub source: String,
    /// Shown in mpv's window title.
    pub title: String,
    /// What progress is saved to.
    pub target: WatchTarget,
    /// Resume position in seconds.
    pub start: Option<f64>,
}

/// Watch-state bookkeeping for one playback session, shared by every player:
/// feed it positions/duration/EOF as they arrive, call `tick` regularly (saves
/// every 10 s) and `finish` once at the end.
#[derive(Debug)]
pub struct Tracker {
    target: WatchTarget,
    position: Option<f64>,
    duration: Option<f64>,
    eof: bool,
    last_save: Instant,
    events: Option<Events>,
}

/// Where a tracker reports playback events (only when someone listens).
#[derive(Debug)]
struct Events {
    hooks: SharedHooks,
    title: String,
    path: String,
    paused: bool,
    seek_pending: bool,
}

/// How a session ended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Finished {
    /// Playback position in seconds.
    pub position: f64,
    /// Length in seconds, once known.
    pub duration: Option<f64>,
    /// Watched to the end (or marked watched).
    pub watched: bool,
    /// False if playback never started (bad file, instant quit): nothing was saved.
    pub played: bool,
}

impl Tracker {
    /// A tracker for `target`, nothing played yet.
    pub fn new(target: WatchTarget) -> Self {
        Tracker { target, position: None, duration: None, eof: false, last_save: Instant::now(), events: None }
    }

    /// Report playback start / progress / stop / watched to `hooks` (for plugins).
    pub fn with_hooks(mut self, hooks: SharedHooks, title: &str, path: &str) -> Self {
        if hooks.wants_events() {
            self.events = Some(Events {
                hooks,
                title: title.to_owned(),
                path: path.to_owned(),
                paused: false,
                seek_pending: false,
            });
        }
        self
    }

    fn emit_progress(&self, reason: ProgressReason) {
        if let (Some(ev), Some(position)) = (&self.events, self.position) {
            let (kind, id) = ItemKind::of_target(&self.target);
            ev.hooks.emit(Event::PlaybackProgress {
                kind,
                id,
                position,
                duration: self.duration,
                paused: ev.paused,
                reason,
            });
        }
    }

    /// Returns true for the first position (playback has started).
    pub fn position(&mut self, pos: f64) -> bool {
        let first = self.position.is_none();
        self.position = Some(pos);
        if let Some(ev) = &mut self.events {
            if first {
                let (kind, id) = ItemKind::of_target(&self.target);
                let episode_ids = match &self.target {
                    WatchTarget::Episodes(ids) => ids.clone(),
                    WatchTarget::Movie(_) => Vec::new(),
                };
                ev.hooks.emit(Event::PlaybackStart {
                    kind,
                    id,
                    episode_ids,
                    title: ev.title.clone(),
                    path: ev.path.clone(),
                    position: pos,
                });
            } else if std::mem::take(&mut ev.seek_pending) {
                self.emit_progress(ProgressReason::Seek);
            }
        }
        first
    }

    /// Playback was paused or resumed.
    pub fn paused(&mut self, paused: bool) {
        let Some(ev) = &mut self.events else { return };
        if ev.paused != paused {
            ev.paused = paused;
            self.emit_progress(if paused { ProgressReason::Pause } else { ProgressReason::Resume });
        }
    }

    /// The user seeked; reported with the next position.
    pub fn seeked(&mut self) {
        if let Some(ev) = &mut self.events {
            ev.seek_pending = true;
        }
    }

    /// Record the file's length.
    pub fn duration(&mut self, d: f64) {
        if d > 0.0 {
            self.duration = Some(d);
        }
    }

    /// The length, once known.
    pub fn duration_value(&self) -> Option<f64> {
        self.duration
    }

    /// The file played to the end.
    pub fn eof(&mut self) {
        self.eof = true;
    }

    /// Save progress if `SAVE_EVERY` has passed since the last save.
    pub fn tick(&mut self, conn: &Connection) -> Result<()> {
        if let Some(pos) = self.position
            && self.last_save.elapsed() >= SAVE_EVERY
        {
            watch::record_progress(conn, &self.target, pos, self.duration, false)?;
            self.last_save = Instant::now();
            self.emit_progress(ProgressReason::Tick);
        }
        Ok(())
    }

    /// Final save. Nothing is written if playback never started.
    pub fn finish(self, conn: &Connection) -> Result<Finished> {
        if self.position.is_none() && !self.eof {
            return Ok(Finished { position: 0.0, duration: self.duration, watched: false, played: false });
        }
        let position = self.position.unwrap_or(0.0);
        let was_watched = match &self.events {
            Some(_) => watch::watch_state(conn, &self.target)?.is_some_and(|s| s.watched),
            None => false,
        };
        let watched = watch::record_progress(conn, &self.target, position, self.duration, self.eof)?;
        if let Some(ev) = &self.events {
            let (kind, id) = ItemKind::of_target(&self.target);
            ev.hooks.emit(Event::PlaybackStop { kind, id, position, duration: self.duration, finished: watched });
            if watched && !was_watched {
                emit_watched(&ev.hooks, &self.target, true);
            }
        }
        Ok(Finished { position, duration: self.duration, watched, played: true })
    }
}

/// Report a watched-state change of every item in `target` (one event per episode).
pub fn emit_watched(hooks: &SharedHooks, target: &WatchTarget, watched: bool) {
    if !hooks.wants_events() {
        return;
    }
    match target {
        WatchTarget::Movie(id) => hooks.emit(Event::Watched { kind: ItemKind::Movie, id: *id, watched }),
        WatchTarget::Episodes(ids) => {
            for id in ids {
                hooks.emit(Event::Watched { kind: ItemKind::Episode, id: *id, watched });
            }
        }
    }
}

/// Progress reports from a playback session.
#[derive(Debug, Clone)]
pub enum PlayerEvent {
    /// First position report: playback is running. (mpv's own `file-loaded`
    /// can fire before our IPC connection exists, so it isn't used.)
    Started,
    /// Periodic position update.
    Progress {
        /// Playback position in seconds.
        position: f64,
        /// Length in seconds, once known.
        duration: Option<f64>,
    },
    /// Playback ended; progress has been saved.
    Finished {
        /// Playback position in seconds.
        position: f64,
        /// Length in seconds, once known.
        duration: Option<f64>,
        /// Watched to the end (or marked watched).
        watched: bool,
    },
}

/// Launches external mpv.
#[derive(Debug, Clone)]
pub struct Player {
    /// mpv program.
    pub mpv: String,
    /// Extra mpv arguments.
    pub args: Vec<String>,
    /// Where playback events go (plugins).
    pub hooks: SharedHooks,
}

impl Player {
    /// mpv program and arguments from the config.
    pub fn from_config(cfg: &Config) -> Self {
        Player { mpv: cfg.mpv_path.clone(), args: cfg.mpv_args.clone(), hooks: SharedHooks::default() }
    }

    /// Play to completion (until mpv exits or `stop` is set). Progress is written
    /// to `conn` as it goes; the final state is reported as `PlayerEvent::Finished`.
    pub fn play(
        &self,
        conn: &Connection,
        req: &PlayRequest,
        stop: &AtomicBool,
        mut on_event: impl FnMut(&PlayerEvent),
    ) -> Result<()> {
        let socket = socket_path();
        let _ = std::fs::remove_file(&socket);
        let mut cmd = Command::new(&self.mpv);
        cmd.args(&self.args)
            .arg(format!("--input-ipc-server={}", socket.display()))
            // Our DB is the resume authority, not mpv's watch_later files.
            .arg("--resume-playback=no")
            .arg(format!("--force-media-title={}", req.title));
        if let Some(s) = req.start {
            cmd.arg(format!("--start={s:.1}"));
        }
        cmd.arg("--").arg(&req.source).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| {
            Error::Player(if e.kind() == ErrorKind::NotFound {
                format!("`{}` not found — install mpv or set mpv_path in the config", self.mpv)
            } else {
                format!("could not start mpv: {e}")
            })
        })?;

        let result = track(conn, req, stop, &mut child, &socket, &self.hooks, &mut on_event);
        if result.is_err() {
            let _ = child.kill();
        }
        let _ = child.wait();
        let _ = std::fs::remove_file(&socket);
        result
    }
}

fn socket_path() -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join(format!("marquee-mpv-{}-{}.sock", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}

fn connect(socket: &std::path::Path, child: &mut Child) -> Result<UnixStream> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        if let Ok(s) = UnixStream::connect(socket) {
            return Ok(s);
        }
        if let Some(status) = child.try_wait()? {
            return Err(Error::Player(format!("mpv exited before playback started ({status})")));
        }
        if Instant::now() > deadline {
            return Err(Error::Player("timed out waiting for mpv's IPC socket".into()));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn track(
    conn: &Connection,
    req: &PlayRequest,
    stop: &AtomicBool,
    child: &mut Child,
    socket: &std::path::Path,
    hooks: &SharedHooks,
    on_event: &mut impl FnMut(&PlayerEvent),
) -> Result<()> {
    let stream = connect(socket, child)?;
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    writer.write_all(b"{\"command\":[\"observe_property\",1,\"duration\"]}\n")?;
    writer.write_all(b"{\"command\":[\"observe_property\",2,\"pause\"]}\n")?;

    let mut t = Tracker::new(req.target.clone()).with_hooks(hooks.clone(), &req.title, &req.source);
    let mut last_poll = Instant::now() - POLL;
    let mut quit_sent = false;
    let mut line = String::new();
    loop {
        if stop.load(Ordering::Relaxed) && !quit_sent {
            let _ = writer.write_all(b"{\"command\":[\"quit\"]}\n");
            quit_sent = true;
        }
        if last_poll.elapsed() >= POLL {
            // A failed write means mpv is gone; the read below sees EOF.
            let _ = writer.write_all(b"{\"command\":[\"get_property\",\"time-pos\"],\"request_id\":1}\n");
            last_poll = Instant::now();
        }
        match reader.read_line(&mut line) {
            Ok(0) => break, // mpv closed the socket: it quit
            Ok(_) if line.ends_with('\n') => {
                handle(&line, &mut t, on_event);
                line.clear();
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
        t.tick(conn)?;
    }

    let f = t.finish(conn)?;
    on_event(&PlayerEvent::Finished { position: f.position, duration: f.duration, watched: f.watched });
    Ok(())
}

fn handle(line: &str, t: &mut Tracker, on_event: &mut impl FnMut(&PlayerEvent)) {
    let Ok(v) = serde_json::from_str::<Value>(line) else { return };
    if v["request_id"].as_i64() == Some(TIME_POS_REQUEST) {
        if let Some(pos) = v["data"].as_f64() {
            if t.position(pos) {
                on_event(&PlayerEvent::Started);
            }
            on_event(&PlayerEvent::Progress { position: pos, duration: t.duration_value() });
        }
        return;
    }
    match v["event"].as_str() {
        Some("property-change") if v["name"] == "duration" => {
            if let Some(d) = v["data"].as_f64() {
                t.duration(d);
            }
        }
        Some("property-change") if v["name"] == "pause" => {
            if let Some(p) = v["data"].as_bool() {
                t.paused(p);
            }
        }
        Some("seek") => t.seeked(),
        Some("end-file") if v["reason"] == "eof" => t.eof(),
        _ => {}
    }
}

/// "1:02:03" / "4:05".
pub fn format_time(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::queries::{self, MovieRecord};
    use crate::db::watch::watch_state;

    #[derive(Default)]
    struct Recorder(std::sync::Mutex<Vec<Event>>);

    impl crate::hooks::Hooks for Recorder {
        fn emit(&self, e: Event) {
            self.0.lock().unwrap().push(e);
        }
        fn wants_events(&self) -> bool {
            true
        }
    }

    #[test]
    fn tracker_reports_playback_to_hooks() {
        let conn = crate::db::open_in_memory().unwrap();
        let id =
            queries::find_or_create_movie(&conn, &MovieRecord { title: "Heat".into(), ..Default::default() }).unwrap();
        let rec = std::sync::Arc::new(Recorder::default());
        let hooks = SharedHooks::new(rec.clone());
        let mut t = Tracker::new(WatchTarget::Movie(id)).with_hooks(hooks.clone(), "Heat", "/m/Heat.mkv");
        t.duration(100.0);
        assert!(t.position(5.0));
        t.paused(true);
        t.paused(true); // no change, no event
        t.paused(false);
        t.seeked();
        t.position(95.0);
        t.finish(&conn).unwrap();

        let ev = rec.0.lock().unwrap().clone();
        let reasons: Vec<&str> = ev
            .iter()
            .filter_map(|e| match e {
                Event::PlaybackProgress { reason, .. } => Some(reason.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(reasons, ["pause", "resume", "seek"]);
        assert!(
            matches!(&ev[0], Event::PlaybackStart { path, position, .. } if path == "/m/Heat.mkv" && *position == 5.0)
        );
        assert!(matches!(ev[ev.len() - 2], Event::PlaybackStop { finished: true, .. }));
        assert_eq!(ev[ev.len() - 1], Event::Watched { kind: crate::hooks::ItemKind::Movie, id, watched: true });

        // Watching it again doesn't report "watched" a second time.
        let mut t = Tracker::new(WatchTarget::Movie(id)).with_hooks(hooks, "Heat", "/m/Heat.mkv");
        t.duration(100.0);
        t.position(99.0);
        t.eof();
        let n = rec.0.lock().unwrap().len();
        t.finish(&conn).unwrap();
        let ev = rec.0.lock().unwrap();
        assert!(!ev[n..].iter().any(|e| matches!(e, Event::Watched { .. })));
    }

    #[test]
    fn time_format() {
        assert_eq!(format_time(65.4), "1:05");
        assert_eq!(format_time(3723.0), "1:02:03");
        assert_eq!(format_time(-3.0), "0:00");
    }

    #[test]
    fn ipc_lines() {
        let mut t = Tracker::new(WatchTarget::Movie(1));
        let mut events = Vec::new();
        let mut cb = |e: &PlayerEvent| events.push(format!("{e:?}"));
        handle(r#"{"event":"property-change","id":1,"name":"duration","data":120.5}"#, &mut t, &mut cb);
        handle(r#"{"data":42.25,"request_id":1,"error":"success"}"#, &mut t, &mut cb);
        handle(r#"{"error":"property unavailable","request_id":1}"#, &mut t, &mut cb);
        handle(r#"{"event":"end-file","reason":"eof","playlist_entry_id":1}"#, &mut t, &mut cb);
        handle("not json", &mut t, &mut cb);
        assert_eq!((t.position, t.duration, t.eof), (Some(42.25), Some(120.5), true));
        assert_eq!(events.len(), 2); // Started + Progress
    }

    #[test]
    fn tracker_saves_only_what_played() {
        use crate::db::queries::{self, MovieRecord};
        let conn = crate::db::open_in_memory().unwrap();
        let id =
            queries::find_or_create_movie(&conn, &MovieRecord { title: "M".into(), ..Default::default() }).unwrap();
        let target = WatchTarget::Movie(id);

        let f = Tracker::new(target.clone()).finish(&conn).unwrap();
        assert!(!f.played);
        assert!(watch::watch_state(&conn, &target).unwrap().is_none(), "nothing played, nothing saved");

        let mut t = Tracker::new(target.clone());
        t.duration(600.0);
        assert!(t.position(120.0));
        assert!(!t.position(125.0));
        let f = t.finish(&conn).unwrap();
        assert!(f.played && !f.watched);
        assert_eq!(watch::watch_state(&conn, &target).unwrap().unwrap().position, 125.0);

        let mut t = Tracker::new(target.clone());
        t.position(130.0);
        t.eof();
        assert!(t.finish(&conn).unwrap().watched, "EOF marks watched (stored duration is used)");
    }

    #[test]
    fn missing_mpv_is_a_clear_error() {
        let conn = crate::db::open_in_memory().unwrap();
        let player = Player { mpv: "/nonexistent/mpv".into(), args: vec![], hooks: Default::default() };
        let req = PlayRequest { source: "x.mkv".into(), title: "x".into(), target: WatchTarget::Movie(1), start: None };
        let err = player.play(&conn, &req, &AtomicBool::new(false), |_| {}).unwrap_err();
        assert!(err.to_string().contains("not found"), "{err}");
    }

    /// Drives the real mpv headlessly on a 60 s clip that mpv itself encodes
    /// from a test pattern (a raw lavfi source reports no fixed duration).
    /// Run with `cargo test -p marquee-core -- --ignored`.
    #[test]
    #[ignore = "needs mpv"]
    fn real_mpv_resume_and_watched() {
        let conn = crate::db::open_in_memory().unwrap();
        let m =
            queries::find_or_create_movie(&conn, &MovieRecord { title: "Test".into(), ..Default::default() }).unwrap();
        let target = WatchTarget::Movie(m);
        let headless = vec!["--vo=null".into(), "--ao=null".into(), "--really-quiet".into()];
        let clip = std::env::temp_dir().join(format!("marquee-test-{}.mkv", std::process::id()));
        let status = Command::new("mpv")
            .args(["--really-quiet", "--ovc=mpeg4", "--oac=", "--no-audio"])
            .arg(format!("--o={}", clip.display()))
            .arg("av://lavfi:testsrc=duration=60:size=160x120:rate=5")
            .status()
            .unwrap();
        assert!(status.success() && clip.is_file(), "mpv could not encode the test clip");

        // 1) Quit after ~3 s of a 60 s clip: position saved, not watched.
        let player = Player { mpv: "mpv".into(), args: headless.clone(), hooks: Default::default() };
        let req = PlayRequest {
            source: clip.display().to_string(),
            title: "Test".into(),
            target: target.clone(),
            start: None,
        };
        let stop = AtomicBool::new(false);
        let started = Instant::now();
        let mut saw_start = false;
        player
            .play(&conn, &req, &stop, |e| {
                if matches!(e, PlayerEvent::Started) {
                    saw_start = true;
                }
                if started.elapsed() > Duration::from_secs(3) {
                    stop.store(true, Ordering::Relaxed);
                }
            })
            .unwrap();
        assert!(saw_start);
        let s = watch_state(&conn, &target).unwrap().unwrap();
        assert!(!s.watched);
        assert!((1.5..10.0).contains(&s.position), "position {}", s.position);
        assert_eq!(s.duration.map(|d| d.round()), Some(60.0));

        // 2) Resume from 50 s at 4x speed: runs to EOF, becomes watched, resume cleared.
        let player = Player {
            mpv: "mpv".into(),
            args: [headless, vec!["--speed=4".into()]].concat(),
            hooks: Default::default(),
        };
        let req = PlayRequest { start: Some(50.0), ..req };
        let mut first_pos = None;
        player
            .play(&conn, &req, &AtomicBool::new(false), |e| {
                if let PlayerEvent::Progress { position, .. } = e {
                    first_pos.get_or_insert(*position);
                }
            })
            .unwrap();
        assert!(first_pos.unwrap() >= 49.0, "did not resume: {first_pos:?}");
        let s = watch_state(&conn, &target).unwrap().unwrap();
        assert!(s.watched);
        assert_eq!(s.resume_point(), None);
        let _ = std::fs::remove_file(&clip);
    }
}
