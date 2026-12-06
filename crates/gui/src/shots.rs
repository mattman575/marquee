//! Test/diagnostic mode: `MARQUEE_SCREENSHOTS=<dir> marquee-gui` walks through
//! grid → first movie → shows grid → first show, saving a PNG of the window at
//! each step once its artwork has settled, prints startup time and RSS, then quits.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use eframe::egui;

pub enum Step {
    /// MARQUEE_SCREENSHOTS_SETTINGS=1: open settings at section N,
    Settings(usize),
    /// change a few settings and press Save.
    EditSettings,
    OpenFirstMovie,
    /// Press Play on the open movie (only with MARQUEE_SCREENSHOTS_PLAY=1),
    PlayFirstFile,
    /// then stop it again (Back in the embedded player).
    StopPlayback,
    /// First run (MARQUEE_SCREENSHOTS_FOLDER=<dir>): open the folder browser at <dir>,
    OpenFolders,
    /// add it as a library,
    AddFolder,
    /// close the dialog and show the scanned library.
    CloseFolders,
    /// …or let it play to the end (MARQUEE_SCREENSHOTS_WAIT_END=1).
    WaitEnd,
    ShowsGrid,
    OpenFirstShow,
    /// MARQUEE_SCREENSHOTS_PLAYLISTS=1: the playlists tab, then its first playlist.
    PlaylistsGrid,
    OpenFirstPlaylist,
    /// MARQUEE_SCREENSHOTS_PLUGINS=1: open plugin view N,
    PluginView(usize),
    /// then the movies tab with plugin filter N picked.
    PluginFilter(usize),
    /// Scroll the open page down to this offset (points).
    Scroll(f32),
    /// M5 steps (MARQUEE_SCREENSHOTS_M5=1): type a search on the movies tab,
    Search(&'static str),
    /// open "Fix match" for the first visible movie,
    OpenFix,
    /// re-match it to TMDB id 62 (through the backend, like "Use this"),
    ApplyFix(u32),
    /// clear the search and wait for the folder watcher's sync.
    AfterWatch,
    Quit,
}

pub struct Shots {
    dir: PathBuf,
    step: usize,
    settled_frames: u32,
    in_flight: Option<Arc<AtomicBool>>,
    started: Instant,
    first_library_frame: Option<f64>,
    names: Vec<&'static str>,
    steps: Vec<fn() -> Step>,
    /// Don't screenshot before this (lets the folder watcher fire).
    not_before: Option<Instant>,
    /// The current step is `WaitEnd`.
    pub waiting_for_end: bool,
}

impl Shots {
    pub fn from_env() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("MARQUEE_SCREENSHOTS")?);
        std::fs::create_dir_all(&dir).ok()?;
        let play = std::env::var_os("MARQUEE_SCREENSHOTS_PLAY").is_some();
        if std::env::var_os("MARQUEE_SCREENSHOTS_SETTINGS").is_some() {
            let names = vec![
                "s0-grid",
                "s1-library",
                "s2-metadata",
                "s3-playback",
                "s4-advanced",
                "s5-plugins",
                "s6-about",
                "s7-saved",
            ];
            let steps: Vec<fn() -> Step> = vec![
                || Step::Settings(0),
                || Step::Settings(1),
                || Step::Settings(2),
                || Step::Settings(3),
                || Step::Settings(4),
                || Step::Settings(5),
                || Step::EditSettings,
                || Step::Quit,
            ];
            return Some(Shots {
                dir,
                step: 0,
                settled_frames: 0,
                in_flight: None,
                started: *crate::START.get_or_init(Instant::now),
                first_library_frame: None,
                names,
                steps,
                not_before: None,
                waiting_for_end: false,
            });
        }
        if std::env::var_os("MARQUEE_SCREENSHOTS_PLUGINS").is_some() {
            let names = vec!["x0-movies", "x1-view", "x2-filter"];
            let steps: Vec<fn() -> Step> = vec![|| Step::PluginView(0), || Step::PluginFilter(0), || Step::Quit];
            return Some(Shots {
                dir,
                step: 0,
                settled_frames: 0,
                in_flight: None,
                started: *crate::START.get_or_init(Instant::now),
                first_library_frame: None,
                names,
                steps,
                not_before: None,
                waiting_for_end: false,
            });
        }
        if std::env::var_os("MARQUEE_SCREENSHOTS_FOLDER").is_some() {
            let names = vec!["f0-welcome", "f1-browser", "f2-folders", "f3-library"];
            let steps: Vec<fn() -> Step> =
                vec![|| Step::OpenFolders, || Step::AddFolder, || Step::CloseFolders, || Step::Quit];
            return Some(Shots {
                dir,
                step: 0,
                settled_frames: 0,
                in_flight: None,
                started: *crate::START.get_or_init(Instant::now),
                first_library_frame: None,
                names,
                steps,
                not_before: None,
                waiting_for_end: false,
            });
        }
        if std::env::var_os("MARQUEE_SCREENSHOTS_PLAYLISTS").is_some() {
            let names = vec![
                "1-movies-grid",
                "2-movie-detail",
                "2b-movie-facts",
                "2c-movie-tags",
                "p1-playlists",
                "p2-playlist",
            ];
            let steps: Vec<fn() -> Step> = vec![
                || Step::OpenFirstMovie,
                || Step::Scroll(420.0),
                || Step::Scroll(840.0),
                || Step::PlaylistsGrid,
                || Step::OpenFirstPlaylist,
                || Step::Quit,
            ];
            return Some(Shots {
                dir,
                step: 0,
                settled_frames: 0,
                in_flight: None,
                started: *crate::START.get_or_init(Instant::now),
                first_library_frame: None,
                names,
                steps,
                not_before: None,
                waiting_for_end: false,
            });
        }
        // Screenshot names, and the step to take after each one.
        let mut names = vec!["1-movies-grid", "2-movie-detail"];
        let mut steps: Vec<fn() -> Step> = vec![|| Step::OpenFirstMovie];
        if std::env::var_os("MARQUEE_SCREENSHOTS_WAIT_END").is_some() {
            names.extend(["2b-playing", "2c-finished"]);
            steps.extend([(|| Step::PlayFirstFile) as fn() -> Step, || Step::WaitEnd]);
        } else if std::env::var_os("MARQUEE_SCREENSHOTS_QUIT_PLAYING").is_some() {
            // Close the window mid-playback: progress must still be saved.
            names.push("2b-playing");
            steps.extend([(|| Step::PlayFirstFile) as fn() -> Step, || Step::Quit]);
        } else if play {
            // Embedded player: 2b is mid-playback, 2c after stopping.
            // External mpv: 2b is after it exits, 2c the same page.
            names.extend(["2b-playing", "2c-after-stop"]);
            steps.extend([(|| Step::PlayFirstFile) as fn() -> Step, || Step::StopPlayback]);
        }
        names.extend(["3-shows-grid", "4-show-detail"]);
        steps.extend([(|| Step::ShowsGrid) as fn() -> Step, || Step::OpenFirstShow]);
        if std::env::var_os("MARQUEE_SCREENSHOTS_M5").is_some() {
            names.extend(["5-search", "6-fix-dialog", "7-after-fix", "8-after-watch"]);
            steps.extend([
                (|| Step::Search("dark")) as fn() -> Step,
                || Step::OpenFix,
                || Step::ApplyFix(62),
                || Step::AfterWatch,
            ]);
        }
        steps.push(|| Step::Quit);
        Some(Shots {
            dir,
            step: 0,
            settled_frames: 0,
            in_flight: None,
            started: *crate::START.get_or_init(Instant::now),
            first_library_frame: None,
            names,
            steps,
            not_before: None,
            waiting_for_end: false,
        })
    }

    /// Call at the end of every frame. `ready` = library loaded, current view's data
    /// loaded and no artwork still being requested.
    pub fn frame(&mut self, ctx: &egui::Context, library_loaded: bool, ready: bool) -> Option<Step> {
        ctx.request_repaint();
        if library_loaded && self.first_library_frame.is_none() {
            let ms = self.started.elapsed().as_secs_f64() * 1000.0;
            self.first_library_frame = Some(ms);
            println!("first frame with library: {ms:.0} ms after process start");
        }
        if let Some(done) = &self.in_flight {
            if !done.load(Ordering::Acquire) {
                return None;
            }
            self.in_flight = None;
            self.settled_frames = 0;
            let next = self.steps.get(self.step).map_or(Step::Quit, |f| f());
            self.step += 1;
            if matches!(next, Step::Quit) {
                println!("RSS: {}", rss());
            }
            self.waiting_for_end = matches!(next, Step::WaitEnd);
            if matches!(next, Step::AfterWatch) {
                self.not_before = Some(Instant::now() + std::time::Duration::from_secs(8));
            }
            return Some(next);
        }
        let waited = self.not_before.is_none_or(|t| Instant::now() >= t);
        self.settled_frames = if ready && waited { self.settled_frames + 1 } else { 0 };
        if self.settled_frames >= 15 {
            let path = self.dir.join(format!("{}.png", self.names[self.step.min(self.names.len() - 1)]));
            let done = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&done);
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                let [w, h] = img.resolution();
                let rgba: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, rgba) {
                    let _ = buf.save(&path);
                    println!("saved {}", path.display());
                }
                flag.store(true, Ordering::Release);
            })));
            self.in_flight = Some(done);
        }
        None
    }
}

fn rss() -> String {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:")).map(|l| l[6..].trim().to_owned()))
        .unwrap_or_else(|| "?".into())
}
