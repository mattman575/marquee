//! Embedded playback with libmpv's OpenGL render API.
//!
//! * One mpv core for the app's lifetime, created on the first Play (so libmpv
//!   isn't even loaded until then); later plays are just `loadfile`.
//! * Event thread: blocks on `mpv_wait_event`, mirrors playback state into
//!   `PlayState` for the UI, and runs the same `Tracker` as the external
//!   player (own DB connection; saves every 10 s and when a file ends).
//! * Video: in an egui paint callback (main thread, GL context current) mpv
//!   renders into our own framebuffer when it has a new frame, and that
//!   framebuffer is blitted into the window — egui's controls draw on top.
//!   mpv's update callback requests a repaint, so egui redraws at the video's
//!   frame rate while playing and stays idle while paused.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::ManuallyDrop;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui_glow;
use eframe::glow::{self, HasContext};
use marquee_core::db;
use marquee_core::hooks::SharedHooks;
use marquee_core::player::{PlayRequest, Tracker, format_time};
use marquee_core::rusqlite::Connection;

use crate::mpv::{self, Event, Mpv, Value};

pub type GetProcFn = dyn Fn(&CStr) -> *const c_void + Send + Sync;

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub id: String,
    pub label: String,
}

/// What the UI shows; written by the event thread.
#[derive(Clone, Default)]
pub struct PlayState {
    /// A file is open (from Play until it ends).
    pub active: bool,
    /// Its first frame/audio is ready.
    pub loaded: bool,
    pub title: String,
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub paused: bool,
    pub buffering: bool,
    pub volume: f64,
    pub muted: bool,
    pub audio: Vec<Track>,
    pub subs: Vec<Track>,
    /// Selected track ids ("no" = off).
    pub aid: String,
    pub sid: String,
    /// Set when a file ends; taken (once) by the UI.
    pub ended: Option<String>,
}

enum Cmd {
    Load(PlayRequest),
    Stop,
    Shutdown,
}

const OBS_TIME_POS: u64 = 1;
const OBS_DURATION: u64 = 2;
const OBS_PAUSE: u64 = 3;
const OBS_VOLUME: u64 = 4;
const OBS_MUTE: u64 = 5;
const OBS_BUFFERING: u64 = 6;
const OBS_AID: u64 = 7;
const OBS_SID: u64 = 8;
const OBS_TRACKS: u64 = 9;

/// Options marquee depends on. Set before init and again after it, because the
/// user's mpv.conf (loaded during init) could override them.
const REQUIRED: &[(&str, &str)] = &[
    ("vo", "libmpv"),
    ("idle", "yes"),
    ("keep-open", "no"),
    ("osc", "no"),
    ("input-default-bindings", "no"),
    ("input-vo-keyboard", "no"),
    ("resume-playback", "no"), // marquee's DB decides where playback starts
];

pub struct Embedded {
    mpv: Arc<Mpv>,
    state: Arc<Mutex<PlayState>>,
    cmds: Sender<Cmd>,
    thread: Option<JoinHandle<()>>,
    video: Arc<Mutex<Video>>,
    pub warnings: Vec<String>,
}

impl Embedded {
    pub fn new(
        ctx: &egui::Context,
        gpa: Arc<GetProcFn>,
        db_path: PathBuf,
        mpv_args: &[String],
        hooks: SharedHooks,
    ) -> Result<Self, String> {
        let mut opts: Vec<(String, String)> = vec![
            // The user's mpv.conf (subtitle/audio language, hwdec, profiles…)
            // applies; their scripts don't (they'd draw their own OSC).
            ("config".into(), "yes".into()),
            ("load-scripts".into(), "no".into()),
            ("terminal".into(), "no".into()),
            ("hwdec".into(), "auto-safe".into()),
            ("audio-client-name".into(), "marquee".into()),
            ("ytdl".into(), "no".into()),
        ];
        opts.extend(REQUIRED.iter().map(|(k, v)| ((*k).into(), (*v).into())));
        // mpv_args from the config, as "--name=value" / "--flag".
        for arg in mpv_args {
            let Some(rest) = arg.strip_prefix("--") else { continue };
            let (k, v) = rest.split_once('=').unwrap_or((rest, "yes"));
            if !REQUIRED.iter().any(|(r, _)| *r == k) && !matches!(k, "wid" | "input-ipc-server") {
                opts.push((k.into(), v.into()));
            }
        }
        let (mpv, mut warnings) = Mpv::new(&opts)?;
        for (k, v) in REQUIRED {
            if let Err(e) = mpv.set(k, v) {
                warnings.push(format!("mpv {k}={v}: {e}"));
            }
        }
        for (id, name, format) in [
            (OBS_TIME_POS, "time-pos", mpv::FORMAT_DOUBLE),
            (OBS_DURATION, "duration", mpv::FORMAT_DOUBLE),
            (OBS_PAUSE, "pause", mpv::FORMAT_FLAG),
            (OBS_VOLUME, "volume", mpv::FORMAT_DOUBLE),
            (OBS_MUTE, "mute", mpv::FORMAT_FLAG),
            (OBS_BUFFERING, "paused-for-cache", mpv::FORMAT_FLAG),
            (OBS_AID, "aid", mpv::FORMAT_STRING),
            (OBS_SID, "sid", mpv::FORMAT_STRING),
            (OBS_TRACKS, "track-list", mpv::FORMAT_NONE),
        ] {
            mpv.observe(id, name, format)?;
        }

        let mpv = Arc::new(mpv);
        let state = Arc::new(Mutex::new(PlayState { volume: 100.0, ..Default::default() }));
        let (tx, rx) = mpsc::channel();
        let thread = {
            let (m, s, c) = (Arc::clone(&mpv), Arc::clone(&state), ctx.clone());
            std::thread::Builder::new()
                .name("marquee-mpv-events".into())
                .spawn(move || {
                    EventLoop { mpv: m, state: s, ctx: c, db_path, hooks, conn: None, session: None }.run(rx)
                })
                .map_err(|e| e.to_string())?
        };
        let video = Video {
            mpv: ManuallyDrop::new(Arc::clone(&mpv)),
            cmds: tx.clone(),
            state: Arc::clone(&state),
            pending: None,
            gpa: Box::new(gpa),
            repaint: Box::new(ctx.clone()),
            render: std::ptr::null_mut(),
            target: None,
            error: None,
        };
        Ok(Embedded { mpv, state, cmds: tx, thread: Some(thread), video: Arc::new(Mutex::new(video)), warnings })
    }

    fn send(&self, cmd: Cmd) {
        let _ = self.cmds.send(cmd);
        self.mpv.wakeup();
    }

    pub fn load(&self, req: PlayRequest) {
        {
            let mut st = self.state();
            st.active = true;
            st.loaded = false;
            st.title = req.title.clone();
            st.position = req.start;
            st.ended = None;
        }
        // libmpv's video output only works if the render context exists when a
        // file starts; it's created in the first paint, so the very first load
        // waits for that.
        if let Ok(mut v) = self.video.lock()
            && v.render.is_null()
        {
            v.pending = Some(req);
            return;
        }
        self.send(Cmd::Load(req));
    }

    pub fn stop(&self) {
        self.send(Cmd::Stop);
    }

    pub fn state(&self) -> MutexGuard<'_, PlayState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn take_ended(&self) -> Option<String> {
        self.state().ended.take()
    }

    pub fn command(&self, args: &[&str]) {
        let _ = self.mpv.command(args);
    }

    pub fn set(&self, name: &str, value: &str) {
        let _ = self.mpv.set(name, value);
    }

    pub fn video_error(&self) -> Option<String> {
        self.video.lock().ok().and_then(|v| v.error.clone())
    }

    /// Queue the video for `rect` (drawn when egui paints this frame).
    pub fn paint(&self, ui: &egui::Ui, rect: egui::Rect) {
        let video = Arc::clone(&self.video);
        let cb = egui_glow::CallbackFn::new(move |info, painter| {
            if let Ok(mut v) = video.lock() {
                v.paint(&info, painter.gl());
            }
        });
        ui.painter().add(egui::PaintCallback { rect, callback: Arc::new(cb) });
    }

    /// Stop playback (saving progress), then free the GL side. Call with the
    /// GL context current (eframe's `on_exit`).
    pub fn shutdown(&mut self, gl: Option<&glow::Context>) {
        self.send(Cmd::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Ok(mut v) = self.video.lock() {
            v.free(gl);
        }
    }
}

// ---------------------------------------------------------------- events

struct Session {
    tracker: Tracker,
    title: String,
    /// mpv's playlist entry, known once START_FILE arrives. Events for other
    /// entries (the file this one replaced) are ignored.
    entry: Option<i64>,
}

struct EventLoop {
    mpv: Arc<Mpv>,
    state: Arc<Mutex<PlayState>>,
    ctx: egui::Context,
    db_path: PathBuf,
    hooks: SharedHooks,
    conn: Option<Connection>,
    session: Option<Session>,
}

impl EventLoop {
    fn state(&self) -> MutexGuard<'_, PlayState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn conn(&mut self) -> Option<&Connection> {
        if self.conn.is_none() {
            self.conn = db::open(&self.db_path).ok();
        }
        self.conn.as_ref()
    }

    fn run(mut self, cmds: Receiver<Cmd>) {
        let mut shutdown: Option<Instant> = None;
        loop {
            for cmd in cmds.try_iter() {
                match cmd {
                    Cmd::Load(req) => self.load(req),
                    Cmd::Stop => {
                        let _ = self.mpv.command(&["stop"]);
                    }
                    Cmd::Shutdown => {
                        if self.session.is_none() {
                            return;
                        }
                        let _ = self.mpv.command(&["stop"]);
                        shutdown = Some(Instant::now());
                    }
                }
            }
            if let Some(t) = shutdown
                && (self.session.is_none() || t.elapsed() > Duration::from_secs(3))
            {
                if let Some(s) = self.session.take() {
                    self.end(s, None);
                }
                return;
            }

            let ev = self.mpv.wait_event(0.5);
            let changed = ev != Event::None;
            match ev {
                Event::Shutdown => return,
                Event::StartFile { entry } => {
                    if let Some(s) = &mut self.session
                        && s.entry.is_none()
                    {
                        s.entry = Some(entry);
                    }
                }
                Event::FileLoaded => {
                    let (audio, subs) = read_tracks(&self.mpv);
                    let mut st = self.state();
                    st.loaded = true;
                    (st.audio, st.subs) = (audio, subs);
                }
                Event::Property { id, value } => self.property(id, value),
                Event::Seek => {
                    if let Some(s) = self.session.as_mut().filter(|s| s.entry.is_some()) {
                        s.tracker.seeked();
                    }
                }
                Event::EndFile { entry, reason, error } => {
                    let ours = self.session.as_ref().is_some_and(|s| s.entry == Some(entry));
                    if ours && reason != mpv::END_FILE_REDIRECT {
                        let mut s = self.session.take().expect("checked above");
                        if reason == mpv::END_FILE_EOF {
                            s.tracker.eof();
                        }
                        let err = (reason == mpv::END_FILE_ERROR).then(|| self.mpv.error(error));
                        self.end(s, err);
                    }
                }
                Event::None | Event::Other => {}
            }
            if let Some(mut s) = self.session.take() {
                if let Some(conn) = self.conn() {
                    let _ = s.tracker.tick(conn);
                }
                self.session = Some(s);
            }
            if changed {
                self.ctx.request_repaint();
            }
        }
    }

    fn load(&mut self, req: PlayRequest) {
        if let Some(prev) = self.session.take() {
            self.end(prev, None);
            self.state().active = true; // `end` cleared it; the new file is starting
        }
        let start = req.start.map_or_else(|| "none".to_owned(), |s| format!("{s:.1}"));
        let _ = self.mpv.set("start", &start);
        let _ = self.mpv.set("force-media-title", &req.title);
        match self.mpv.command(&["loadfile", &req.source, "replace"]) {
            Ok(()) => {
                let tracker = Tracker::new(req.target).with_hooks(self.hooks.clone(), &req.title, &req.source);
                self.session = Some(Session { tracker, title: req.title, entry: None });
            }
            Err(e) => {
                let mut st = self.state();
                st.active = false;
                st.ended = Some(format!("Could not play {}: {e}", req.title));
            }
        }
    }

    fn property(&mut self, id: u64, value: Value) {
        let session = self.session.as_mut().filter(|s| s.entry.is_some());
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match (id, value) {
            (OBS_TIME_POS, Value::Double(p)) => {
                if let Some(s) = session {
                    s.tracker.position(p);
                    st.position = Some(p);
                }
            }
            (OBS_DURATION, Value::Double(d)) => {
                if let Some(s) = session {
                    s.tracker.duration(d);
                }
                st.duration = Some(d);
            }
            (OBS_DURATION, Value::None) => st.duration = None,
            (OBS_PAUSE, Value::Flag(b)) => {
                if let Some(s) = session {
                    s.tracker.paused(b);
                }
                st.paused = b;
            }
            (OBS_VOLUME, Value::Double(v)) => st.volume = v,
            (OBS_MUTE, Value::Flag(b)) => st.muted = b,
            (OBS_BUFFERING, Value::Flag(b)) => st.buffering = b,
            (OBS_AID, Value::Str(s)) => st.aid = s,
            (OBS_SID, Value::Str(s)) => st.sid = s,
            (OBS_TRACKS, _) => {
                drop(st);
                let (audio, subs) = read_tracks(&self.mpv);
                let mut st = self.state();
                (st.audio, st.subs) = (audio, subs);
            }
            _ => {}
        }
    }

    /// Final save + the summary the UI shows.
    fn end(&mut self, s: Session, error: Option<String>) {
        let finished = match self.conn() {
            Some(conn) => s.tracker.finish(conn).map_err(|e| e.to_string()),
            None => Err("could not open the library database".into()),
        };
        let summary = match (error, finished) {
            (Some(e), _) => format!("Could not play {}: {e}", s.title),
            (None, Err(e)) => format!("Progress not saved for {}: {e}", s.title),
            (None, Ok(f)) if f.watched => format!("Finished {} — marked watched", s.title),
            (None, Ok(f)) if f.played => format!("Stopped {} at {}", s.title, format_time(f.position)),
            (None, Ok(_)) => format!("Closed {}", s.title),
        };
        let mut st = self.state();
        st.active = false;
        st.loaded = false;
        st.buffering = false;
        st.ended = Some(summary);
        drop(st);
        self.ctx.request_repaint();
    }
}

/// Audio and subtitle tracks of the current file.
fn read_tracks(mpv: &Mpv) -> (Vec<Track>, Vec<Track>) {
    let (mut audio, mut subs) = (Vec::new(), Vec::new());
    let n: usize = mpv.get("track-list/count").and_then(|n| n.parse().ok()).unwrap_or(0);
    for i in 0..n {
        let get = |k: &str| mpv.get(&format!("track-list/{i}/{k}")).filter(|v| !v.is_empty());
        let (Some(kind), Some(id)) = (get("type"), get("id")) else { continue };
        let mut parts: Vec<String> = Vec::new();
        if let Some(l) = get("lang") {
            parts.push(l);
        }
        if let Some(t) = get("title") {
            parts.push(t);
        }
        if let Some(c) = get("codec") {
            parts.push(c);
        }
        if get("external").as_deref() == Some("yes") {
            parts.push("external".into());
        }
        let label = if parts.is_empty() { format!("Track {id}") } else { format!("{id}: {}", parts.join(" · ")) };
        match kind.as_str() {
            "audio" => audio.push(Track { id, label }),
            "sub" => subs.push(Track { id, label }),
            _ => {}
        }
    }
    (audio, subs)
}

// ---------------------------------------------------------------- video (GL)

struct Target {
    fbo: glow::Framebuffer,
    tex: glow::Texture,
    w: i32,
    h: i32,
}

struct Video {
    /// Dropped only after the render context is freed (mpv requires that order).
    mpv: ManuallyDrop<Arc<Mpv>>,
    cmds: Sender<Cmd>,
    state: Arc<Mutex<PlayState>>,
    /// First request, held until the render context exists.
    pending: Option<PlayRequest>,
    /// Boxed so their addresses stay fixed: mpv holds raw pointers to them.
    gpa: Box<Arc<GetProcFn>>,
    repaint: Box<egui::Context>,
    render: *mut mpv::RenderContext,
    target: Option<Target>,
    error: Option<String>,
}

// The raw render-context pointer is only used on the GL (main) thread.
unsafe impl Send for Video {}

unsafe extern "C" fn get_proc_address(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    let f = unsafe { &*(ctx as *const Arc<GetProcFn>) };
    f(unsafe { CStr::from_ptr(name) }).cast_mut()
}

unsafe extern "C" fn on_update(ctx: *mut c_void) {
    unsafe { &*(ctx as *const egui::Context) }.request_repaint();
}

impl Video {
    fn create(&mut self) -> Result<(), String> {
        let api = self.mpv.api();
        let mut init = mpv::OpenGlInitParams {
            get_proc_address,
            get_proc_address_ctx: std::ptr::from_ref::<Arc<GetProcFn>>(&self.gpa).cast_mut().cast(),
        };
        let mut params = [
            mpv::RenderParam {
                kind: mpv::RENDER_PARAM_API_TYPE,
                data: mpv::RENDER_API_TYPE_OPENGL.as_ptr().cast_mut().cast(),
            },
            mpv::RenderParam { kind: mpv::RENDER_PARAM_OPENGL_INIT_PARAMS, data: (&raw mut init).cast() },
            mpv::RenderParam { kind: mpv::RENDER_PARAM_INVALID, data: std::ptr::null_mut() },
        ];
        let mut render = std::ptr::null_mut();
        let rc = unsafe { (api.mpv_render_context_create)(&mut render, self.mpv.raw(), params.as_mut_ptr()) };
        if rc < 0 {
            return Err(format!("mpv video output: {}", self.mpv.error(rc)));
        }
        self.render = render;
        let data = std::ptr::from_ref::<egui::Context>(&self.repaint).cast_mut().cast();
        unsafe { (api.mpv_render_context_set_update_callback)(render, Some(on_update), data) };
        Ok(())
    }

    unsafe fn resize(&mut self, gl: &glow::Context, w: i32, h: i32) {
        unsafe {
            if let Some(t) = self.target.take() {
                gl.delete_framebuffer(t.fbo);
                gl.delete_texture(t.tex);
            }
            let Ok(tex) = gl.create_texture() else { return };
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                w,
                h,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.bind_texture(glow::TEXTURE_2D, None);
            let Ok(fbo) = gl.create_framebuffer() else {
                gl.delete_texture(tex);
                return;
            };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            self.target = Some(Target { fbo, tex, w, h });
        }
    }

    fn paint(&mut self, info: &egui::PaintCallbackInfo, gl: &glow::Context) {
        if self.error.is_some() {
            return;
        }
        if self.render.is_null() {
            let created = self.create();
            if let Err(e) = &created {
                self.error = Some(e.clone());
            }
            if let Some(req) = self.pending.take() {
                match created {
                    Ok(()) => {
                        let _ = self.cmds.send(Cmd::Load(req));
                        self.mpv.wakeup();
                    }
                    Err(e) => {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.active = false;
                        st.ended = Some(format!("Could not play {}: {e}", req.title));
                    }
                }
            }
            if self.render.is_null() {
                return;
            }
        }
        let vp = info.viewport_in_pixels();
        let (w, h) = (vp.width_px.max(1), vp.height_px.max(1));
        let api = self.mpv.api();
        unsafe {
            // egui renders into whatever framebuffer is bound (the window's, or
            // an offscreen one for screenshots); put it back afterwards.
            let prev = NonZeroU32::new(gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING) as u32)
                .map(glow::NativeFramebuffer);
            let resized = self.target.as_ref().is_none_or(|t| (t.w, t.h) != (w, h));
            if resized {
                self.resize(gl, w, h);
            }
            let Some(t) = &self.target else { return };
            gl.disable(glow::SCISSOR_TEST);
            let flags = (api.mpv_render_context_update)(self.render);
            if flags & mpv::RENDER_UPDATE_FRAME != 0 || resized {
                let mut fbo = mpv::OpenGlFbo { fbo: t.fbo.0.get() as c_int, w, h, internal_format: 0 };
                let mut flip: c_int = 1;
                let mut block: c_int = 0; // never stall the UI thread waiting for a frame's display time
                let mut params = [
                    mpv::RenderParam { kind: mpv::RENDER_PARAM_OPENGL_FBO, data: (&raw mut fbo).cast() },
                    mpv::RenderParam { kind: mpv::RENDER_PARAM_FLIP_Y, data: (&raw mut flip).cast() },
                    mpv::RenderParam { kind: mpv::RENDER_PARAM_BLOCK_FOR_TARGET_TIME, data: (&raw mut block).cast() },
                    mpv::RenderParam { kind: mpv::RENDER_PARAM_INVALID, data: std::ptr::null_mut() },
                ];
                (api.mpv_render_context_render)(self.render, params.as_mut_ptr());
            }
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(t.fbo));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, prev);
            gl.blit_framebuffer(
                0,
                0,
                w,
                h,
                vp.left_px,
                vp.from_bottom_px,
                vp.left_px + w,
                vp.from_bottom_px + h,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, prev);
            // State mpv may leave behind that egui doesn't reset itself.
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }

    /// Free the render context (GL must be current) and our framebuffer.
    fn free(&mut self, gl: Option<&glow::Context>) {
        if !self.render.is_null() && gl.is_some() {
            let api = self.mpv.api();
            unsafe {
                (api.mpv_render_context_set_update_callback)(self.render, None, std::ptr::null_mut());
                (api.mpv_render_context_free)(self.render);
            }
            self.render = std::ptr::null_mut();
        }
        if let (Some(gl), Some(t)) = (gl, self.target.take()) {
            unsafe {
                gl.delete_framebuffer(t.fbo);
                gl.delete_texture(t.tex);
            }
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        if self.render.is_null() {
            unsafe { ManuallyDrop::drop(&mut self.mpv) };
        }
        // Otherwise the render context couldn't be freed (no GL context), and
        // destroying the core first is undefined behaviour: leak it instead.
    }
}
