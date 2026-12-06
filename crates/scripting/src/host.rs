//! The plugin host: one thread runs every plugin's Lua state. The rest of marquee
//! talks to it through a queue: requests (parser and provider calls, commands)
//! are answered before events, and events never block whoever emitted them.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use marquee_core::config::{Config, LibraryKind};
use marquee_core::db;
use marquee_core::hooks::{Event, Hooks, ParseOverride, SharedHooks};
use marquee_core::rusqlite::Connection;
use marquee_meta::provider::{Candidate, Details, ItemKind, MetadataProvider, ProviderError, Query};
use mlua::{Function, Lua, Value};
use regex_lite::Regex;

use crate::api::{self, CommandDef, ParserDef, PluginCtx, ProviderDef, Registry};
use crate::convert;
use crate::manifest::{self, Found, Manifest, Status};
use crate::net::NetPolicy;
use crate::sandbox::{self, Budget, Limits};
use crate::ui::{self, FilterDef, ItemRef, Theme, UiKind, ViewDef};

/// Events waiting for plugins; past this, the oldest progress events are dropped.
const QUEUE_MAX: usize = 10_000;
/// Runtime errors before a plugin is turned off (one time-out is enough).
const MAX_ERRORS: u32 = 3;

/// Log severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Chatter.
    Debug,
    /// Normal.
    Info,
    /// Something's off.
    Warn,
    /// A plugin failed.
    Error,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// One log line from (or about) a plugin.
#[derive(Debug, Clone)]
pub struct LogLine {
    /// Plugin name.
    pub plugin: String,
    /// Severity.
    pub level: Level,
    /// The message.
    pub message: String,
}

impl std::fmt::Display for LogLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[plugin {}] {}", self.plugin, self.message)
    }
}

/// Receives every log line.
pub type LogFn = Arc<dyn Fn(&LogLine) + Send + Sync>;
/// Receives `marquee.print` output.
pub type PrintFn = Arc<dyn Fn(&str) + Send + Sync>;

/// How the front-end wants the host to behave.
pub struct HostOptions {
    /// Which plugins, where, with what permissions.
    pub config: Config,
    /// The library database (plugins get their own connection).
    pub db_path: PathBuf,
    /// Every log line (also appended to `~/.local/state/marquee/plugins.log`).
    pub log: LogFn,
    /// `marquee.print` (the CLI prints it; the GUI logs it).
    pub print: PrintFn,
    /// A plugin changed the library (watched flags, tags): reload what's shown.
    pub library_changed: Arc<dyn Fn() + Send + Sync>,
    /// Command names plugins may not use (the CLI's own).
    pub reserved_commands: Vec<String>,
    /// Write `plugins.log` (off in tests).
    pub log_file: bool,
    /// Tests only: let plugins use plain `http://127.0.0.1`.
    #[doc(hidden)]
    pub allow_local_http: bool,
}

impl HostOptions {
    /// Defaults: log warnings and errors to stderr, print to stdout.
    pub fn new(config: Config, db_path: PathBuf) -> Self {
        HostOptions {
            config,
            db_path,
            log: Arc::new(|l: &LogLine| {
                if l.level >= Level::Warn {
                    eprintln!("{l}");
                }
            }),
            print: Arc::new(|s: &str| println!("{s}")),
            library_changed: Arc::new(|| {}),
            reserved_commands: Vec::new(),
            log_file: true,
            allow_local_http: false,
        }
    }
}

/// A plugin as the front-end lists it.
#[derive(Debug, Clone)]
pub struct PluginReport {
    /// Plugin name.
    pub name: String,
    /// Its folder.
    pub dir: PathBuf,
    /// The manifest, if it parsed.
    pub manifest: Option<Manifest>,
    /// Running, or why not.
    pub status: Status,
    /// Registered provider names.
    pub providers: Vec<String>,
    /// Registered parser names.
    pub parsers: Vec<String>,
    /// Registered command names.
    pub commands: Vec<String>,
    /// Events it listens to.
    pub events: Vec<String>,
    /// Registered view names.
    pub views: Vec<String>,
    /// Registered filter names.
    pub filters: Vec<String>,
    /// Registered theme names.
    pub themes: Vec<String>,
}

/// A plugin view (an extra grid tab in the app).
#[derive(Debug, Clone, PartialEq)]
pub struct ViewInfo {
    /// Unique id: "plugin/name".
    pub id: String,
    /// Tab label.
    pub name: String,
    /// Optional emoji or symbol before the name.
    pub icon: Option<String>,
    /// The plugin it belongs to.
    pub plugin: String,
    at: (usize, usize),
}

/// A plugin filter (an extra choice in the grid's filter bar).
#[derive(Debug, Clone, PartialEq)]
pub struct FilterInfo {
    /// Unique id: "plugin/kind/name".
    pub id: String,
    /// Label.
    pub name: String,
    /// Which tab it filters.
    pub kind: UiKind,
    /// The plugin it belongs to.
    pub plugin: String,
    at: (usize, usize),
}

/// A plugin CLI command.
#[derive(Debug, Clone)]
pub struct CommandInfo {
    /// Command name (`marquee <name>`).
    pub name: String,
    /// One-line help.
    pub help: String,
    /// The plugin it belongs to.
    pub plugin: String,
    at: (usize, usize),
}

// ---------------------------------------------------------------- shared state

enum Request {
    Parse { parsers: Vec<(usize, usize)>, rel: PathBuf, kind: LibraryKind, reply: Sender<Option<ParseOverride>> },
    Search { at: (usize, usize), query: Query, reply: Sender<Result<Vec<Candidate>, ProviderError>> },
    Details { at: (usize, usize), kind: ItemKind, id: String, reply: Sender<Result<Details, ProviderError>> },
    Command { at: (usize, usize), args: Vec<String>, reply: Sender<Result<i32, String>> },
    View { at: (usize, usize), reply: Sender<Result<Vec<ItemRef>, String>> },
    Filter { at: (usize, usize), reply: Sender<Result<Vec<i64>, String>> },
}

#[derive(Default)]
struct Queue {
    requests: VecDeque<Request>,
    events: VecDeque<Event>,
    dropped: usize,
    stop: bool,
}

struct ParserEntry {
    at: (usize, usize),
    pattern: Regex,
}

#[derive(Clone)]
struct ProviderEntry {
    at: (usize, usize),
    name: String,
    priority: i32,
    kinds: Vec<ItemKind>,
    net: NetPolicy,
}

#[derive(Default)]
struct Snapshot {
    loaded: bool,
    reports: Vec<PluginReport>,
    parsers: Vec<ParserEntry>,
    providers: Vec<ProviderEntry>,
    commands: Vec<CommandInfo>,
    events: HashSet<String>,
    fingerprint: String,
    views: Vec<ViewInfo>,
    filters: Vec<FilterInfo>,
    themes: Vec<Theme>,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    snap: RwLock<Snapshot>,
    loaded: Mutex<bool>,
    loaded_cv: Condvar,
    finished: Mutex<bool>,
    finished_cv: Condvar,
}

impl Shared {
    fn push_request(&self, r: Request) -> bool {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.stop {
            return false;
        }
        q.requests.push_back(r);
        self.wake.notify_one();
        true
    }

    fn push_event(&self, e: Event) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.stop {
            return;
        }
        if q.events.len() >= QUEUE_MAX {
            // Progress is the least valuable (another one comes in 10 s).
            match q.events.iter().position(|e| matches!(e, Event::PlaybackProgress { .. })) {
                Some(i) => {
                    q.events.remove(i);
                }
                None => {
                    q.events.pop_front();
                }
            }
            q.dropped += 1;
        }
        q.events.push_back(e);
        self.wake.notify_one();
    }

    fn snap(&self) -> std::sync::RwLockReadGuard<'_, Snapshot> {
        self.snap.read().unwrap_or_else(|e| e.into_inner())
    }

    fn wait_loaded(&self, timeout: Duration) -> bool {
        let g = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
        let (g, _) = self.loaded_cv.wait_timeout_while(g, timeout, |l| !*l).unwrap_or_else(|e| e.into_inner());
        *g
    }
}

// ---------------------------------------------------------------- public handle

/// The running plugin host. Cheap to clone; every clone talks to the same thread.
#[derive(Clone)]
pub struct PluginHost {
    shared: Arc<Shared>,
}

impl PluginHost {
    /// Start the host thread and load plugins on it in the background.
    pub fn start(opts: HostOptions) -> PluginHost {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::default()),
            wake: Condvar::new(),
            snap: RwLock::new(Snapshot::default()),
            loaded: Mutex::new(false),
            loaded_cv: Condvar::new(),
            finished: Mutex::new(false),
            finished_cv: Condvar::new(),
        });
        let s = Arc::clone(&shared);
        let spawned = std::thread::Builder::new().name("marquee-plugins".into()).spawn(move || {
            run(&s, opts);
            *s.finished.lock().unwrap_or_else(|e| e.into_inner()) = true;
            s.finished_cv.notify_all();
            // If loading panicked, nobody must wait forever.
            *s.loaded.lock().unwrap_or_else(|e| e.into_inner()) = true;
            s.loaded_cv.notify_all();
        });
        if spawned.is_err() {
            *shared.loaded.lock().unwrap_or_else(|e| e.into_inner()) = true;
        }
        PluginHost { shared }
    }

    /// Wait until plugins are loaded (or failed to). False on time-out.
    pub fn wait_loaded(&self, timeout: Duration) -> bool {
        self.shared.wait_loaded(timeout)
    }

    /// Every plugin found, and its state.
    pub fn reports(&self) -> Vec<PluginReport> {
        self.shared.snap().reports.clone()
    }

    /// The hooks to give the scanner and players.
    pub fn hooks(&self) -> SharedHooks {
        SharedHooks::new(Arc::new(HostHooks { shared: Arc::clone(&self.shared) }))
    }

    /// Metadata providers registered by plugins (for `marquee_meta::Ctx`).
    pub fn providers(&self) -> Vec<Arc<dyn MetadataProvider>> {
        self.shared
            .snap()
            .providers
            .iter()
            .map(|p| {
                Arc::new(LuaProvider { shared: Arc::clone(&self.shared), entry: p.clone() })
                    as Arc<dyn MetadataProvider>
            })
            .collect()
    }

    /// Plugin CLI commands.
    pub fn commands(&self) -> Vec<CommandInfo> {
        self.shared.snap().commands.clone()
    }

    /// Run plugin command `name`. None if there is no such command.
    pub fn run_command(&self, name: &str, args: Vec<String>) -> Option<Result<i32, String>> {
        let at = self.shared.snap().commands.iter().find(|c| c.name == name)?.at;
        let (tx, rx) = mpsc::channel();
        if !self.shared.push_request(Request::Command { at, args, reply: tx }) {
            return Some(Err("plugins are shutting down".into()));
        }
        Some(rx.recv().unwrap_or_else(|_| Err("the plugin host stopped".into())))
    }

    /// Plugin views, in plugin order.
    pub fn views(&self) -> Vec<ViewInfo> {
        self.shared.snap().views.clone()
    }

    /// Plugin filters, in plugin order.
    pub fn filters(&self) -> Vec<FilterInfo> {
        self.shared.snap().filters.clone()
    }

    /// Plugin themes (names are unique; the first plugin to use a name keeps it).
    pub fn themes(&self) -> Vec<Theme> {
        self.shared.snap().themes.clone()
    }

    /// Run view `id`'s `items` function.
    pub fn view_items(&self, id: &str) -> Result<Vec<ItemRef>, String> {
        let at = self.shared.snap().views.iter().find(|v| v.id == id).map(|v| v.at).ok_or("no such view")?;
        let (tx, rx) = mpsc::channel();
        if !self.shared.push_request(Request::View { at, reply: tx }) {
            return Err("plugins are shutting down".into());
        }
        rx.recv().unwrap_or_else(|_| Err("the plugin host stopped".into()))
    }

    /// Ids of the movies (or shows) that pass filter `id`.
    pub fn filter_matches(&self, id: &str) -> Result<Vec<i64>, String> {
        let at = self.shared.snap().filters.iter().find(|f| f.id == id).map(|f| f.at).ok_or("no such filter")?;
        let (tx, rx) = mpsc::channel();
        if !self.shared.push_request(Request::Filter { at, reply: tx }) {
            return Err("plugins are shutting down".into());
        }
        rx.recv().unwrap_or_else(|_| Err("the plugin host stopped".into()))
    }

    /// Deliver what's still queued, then stop (waits at most `timeout`).
    pub fn shutdown(&self, timeout: Duration) {
        {
            let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.stop = true;
            self.shared.wake.notify_all();
        }
        let g = self.shared.finished.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.shared.finished_cv.wait_timeout_while(g, timeout, |f| !*f);
    }
}

struct HostHooks {
    shared: Arc<Shared>,
}

impl Hooks for HostHooks {
    fn emit(&self, event: Event) {
        let s = self.shared.snap();
        let wanted = !s.loaded || s.events.contains(convert::event(&event).0);
        drop(s);
        if wanted {
            self.shared.push_event(event);
        }
    }

    fn wants_events(&self) -> bool {
        let s = self.shared.snap();
        !s.loaded || !s.events.is_empty()
    }

    fn parse_override(&self, rel: &Path, kind: LibraryKind) -> Option<ParseOverride> {
        self.shared.wait_loaded(Duration::from_secs(30));
        let rel_str = rel.to_str()?;
        let parsers: Vec<(usize, usize)> =
            self.shared.snap().parsers.iter().filter(|p| p.pattern.is_match(rel_str)).map(|p| p.at).collect();
        if parsers.is_empty() {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        if !self.shared.push_request(Request::Parse { parsers, rel: rel.to_owned(), kind, reply: tx }) {
            return None;
        }
        rx.recv().ok().flatten()
    }

    fn parser_fingerprint(&self) -> String {
        self.shared.wait_loaded(Duration::from_secs(30));
        self.shared.snap().fingerprint.clone()
    }
}

struct LuaProvider {
    shared: Arc<Shared>,
    entry: ProviderEntry,
}

impl MetadataProvider for LuaProvider {
    fn name(&self) -> &str {
        &self.entry.name
    }
    fn priority(&self) -> i32 {
        self.entry.priority
    }
    fn handles(&self, kind: ItemKind) -> bool {
        self.entry.kinds.contains(&kind)
    }
    fn search(&self, q: &Query) -> Result<Vec<Candidate>, ProviderError> {
        let (tx, rx) = mpsc::channel();
        if !self.shared.push_request(Request::Search { at: self.entry.at, query: q.clone(), reply: tx }) {
            return Err(ProviderError::Unavailable);
        }
        rx.recv().unwrap_or(Err(ProviderError::Unavailable))
    }
    fn details(&self, kind: ItemKind, id: &str) -> Result<Details, ProviderError> {
        let (tx, rx) = mpsc::channel();
        if !self.shared.push_request(Request::Details { at: self.entry.at, kind, id: id.to_owned(), reply: tx }) {
            return Err(ProviderError::Unavailable);
        }
        rx.recv().unwrap_or(Err(ProviderError::Unavailable))
    }
    fn image(&self, url: &str) -> Result<Vec<u8>, ProviderError> {
        let r = self
            .entry
            .net
            .request("GET", url, &[], None, Some(Duration::from_secs(30)))
            .map_err(ProviderError::Failed)?;
        if r.status != 200 {
            return Err(ProviderError::Failed(format!("image {url}: HTTP {}", r.status)));
        }
        Ok(r.body)
    }
}

// ---------------------------------------------------------------- host thread

/// What every plugin shares on the host thread.
pub struct Services {
    db_path: PathBuf,
    db: RefCell<Option<Connection>>,
    log: LogFn,
    pub(crate) print: PrintFn,
    library_changed: Arc<dyn Fn() + Send + Sync>,
    log_file: Option<PathBuf>,
    shared: Arc<Shared>,
}

impl Services {
    /// Log a line for `plugin`.
    pub fn log(&self, plugin: &str, level: Level, message: &str) {
        let line = LogLine { plugin: plugin.to_owned(), level, message: message.to_owned() };
        (self.log)(&line);
        if let Some(path) = &self.log_file
            && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path)
        {
            let _ = writeln!(f, "{} {:5} [{}] {}", timestamp(), level.as_str(), plugin, message);
        }
    }

    /// Run `f` with the plugins' own database connection.
    pub fn with_db<T>(&self, f: impl FnOnce(&Connection) -> marquee_core::Result<T>) -> mlua::Result<T> {
        let mut slot = self.db.borrow_mut();
        if slot.is_none() {
            *slot = Some(db::open(&self.db_path).map_err(|e| mlua::Error::runtime(format!("library database: {e}")))?);
        }
        f(slot.as_ref().expect("opened above")).map_err(|e| mlua::Error::runtime(e.to_string()))
    }

    /// Queue an event for every plugin (a plugin's own library write).
    pub fn emit(&self, e: Event) {
        self.shared.push_event(e);
    }

    /// Tell the front-end the library changed.
    pub fn library_changed(&self) {
        (self.library_changed)();
    }
}

/// "2026-12-05 21:04:05" (UTC).
fn timestamp() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", rem / 3600, rem / 60 % 60, rem % 60)
}

struct Plugin {
    name: String,
    version: String,
    lua: Lua,
    ctx: Rc<PluginCtx>,
    handlers: Vec<(String, Function)>,
    providers: Vec<ProviderDef>,
    parsers: Vec<ParserDef>,
    commands: Vec<CommandDef>,
    views: Vec<ViewDef>,
    filters: Vec<FilterDef>,
    themes: Vec<Theme>,
    errors: u32,
    off: bool,
    report: usize,
}

impl Plugin {
    /// Run `f` under `limits`; errors and time-outs are logged and counted.
    fn call<R>(
        &mut self,
        services: &Services,
        limits: Limits,
        what: &str,
        f: impl FnOnce(&Lua) -> mlua::Result<R>,
    ) -> Result<R, String> {
        self.ctx.budget.begin(limits);
        let result = f(&self.lua);
        let timed_out = self.ctx.budget.end();
        let msg = match (result, timed_out) {
            (Ok(v), false) => return Ok(v),
            (_, true) => format!("{what}: time limit exceeded ({:?} of Lua time)", limits.cpu),
            (Err(e), false) => format!("{what}: {}", short_error(&e)),
        };
        self.errors += 1;
        services.log(&self.name, Level::Error, &msg);
        if timed_out || self.errors >= MAX_ERRORS {
            self.off = true;
            services.log(
                &self.name,
                Level::Error,
                "turned off until marquee restarts (too many errors, or a time-out)",
            );
        }
        Err(msg)
    }
}

/// The first line of a Lua error (without mlua's stack traceback).
fn short_error(e: &mlua::Error) -> String {
    let s = match e {
        mlua::Error::CallbackError { cause, .. } => return short_error(cause),
        mlua::Error::MemoryError(_) => "out of memory (64 MiB per plugin)".into(),
        other => other.to_string(),
    };
    s.lines().next().unwrap_or("").trim().to_owned()
}

fn log_dir() -> Option<PathBuf> {
    marquee_core::config::project_dirs().ok()?.state_dir().map(Path::to_path_buf)
}

fn run(shared: &Arc<Shared>, opts: HostOptions) {
    let log_file = if opts.log_file {
        log_dir().and_then(|d| std::fs::create_dir_all(&d).ok().map(|()| d.join("plugins.log")))
    } else {
        None
    };
    let services = Rc::new(Services {
        db_path: opts.db_path.clone(),
        db: RefCell::new(None),
        log: Arc::clone(&opts.log),
        print: Arc::clone(&opts.print),
        library_changed: Arc::clone(&opts.library_changed),
        log_file,
        shared: Arc::clone(shared),
    });

    let mut reports = Vec::new();
    let mut plugins: Vec<Plugin> = Vec::new();
    for found in manifest::discover(&opts.config) {
        let mut report = PluginReport {
            name: found.name.clone(),
            dir: found.dir.clone(),
            manifest: found.manifest.clone(),
            status: found.status.clone(),
            providers: Vec::new(),
            parsers: Vec::new(),
            commands: Vec::new(),
            events: Vec::new(),
            views: Vec::new(),
            filters: Vec::new(),
            themes: Vec::new(),
        };
        if found.status == Status::Ready {
            match load(&found, &opts, &services, reports.len()) {
                Ok(p) => plugins.push(p),
                Err(e) => {
                    services.log(&found.name, Level::Error, &format!("could not load: {e}"));
                    report.status = Status::Failed(e);
                }
            }
        } else if matches!(found.status, Status::Broken(_) | Status::NeedsApproval(_) | Status::Incompatible(_)) {
            services.log(&found.name, Level::Warn, &format!("not loaded: {}", found.status.describe()));
        }
        reports.push(report);
    }

    // Names must be unique across plugins (and commands mustn't shadow marquee's own).
    let mut providers_seen: HashSet<String> = HashSet::new();
    let mut commands_seen: HashSet<String> = opts.reserved_commands.iter().cloned().collect();
    for p in &mut plugins {
        let name = p.name.clone();
        p.providers.retain(|d| {
            let fresh = providers_seen.insert(d.name.clone());
            if !fresh {
                services.log(
                    &name,
                    Level::Error,
                    &format!("provider '{}' is already registered by another plugin", d.name),
                );
            }
            fresh
        });
        p.commands.retain(|c| {
            let fresh = commands_seen.insert(c.name.clone());
            if !fresh {
                services.log(&name, Level::Error, &format!("command '{}' already exists; not added", c.name));
            }
            fresh
        });
    }

    publish(shared, &plugins, &mut reports, true);
    *shared.loaded.lock().unwrap_or_else(|e| e.into_inner()) = true;
    shared.loaded_cv.notify_all();

    let mut dropped_reported = 0;
    loop {
        let item = {
            let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(r) = q.requests.pop_front() {
                    break Some(Ok(r));
                }
                if let Some(e) = q.events.pop_front() {
                    break Some(Err(e));
                }
                if q.stop {
                    break None;
                }
                q = shared.wake.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let was_on: Vec<bool> = plugins.iter().map(|p| !p.off).collect();
        match item {
            None => break,
            Some(Ok(req)) => handle_request(&mut plugins, &services, req),
            Some(Err(event)) => dispatch(&mut plugins, &services, &event),
        }
        if plugins.iter().zip(&was_on).any(|(p, on)| p.off && *on) {
            publish(shared, &plugins, &mut reports, false);
        }
        let dropped = shared.queue.lock().map(|q| q.dropped).unwrap_or(0);
        if dropped > dropped_reported {
            services.log(
                "host",
                Level::Warn,
                &format!("{} event(s) dropped: plugins are too slow", dropped - dropped_reported),
            );
            dropped_reported = dropped;
        }
    }
}

/// Make the plugins' registrations visible to other threads.
fn publish(shared: &Shared, plugins: &[Plugin], reports: &mut [PluginReport], first: bool) {
    for p in plugins {
        let r = &mut reports[p.report];
        if p.off {
            r.status = Status::Failed("too many errors, or a time-out".into());
        }
        if first {
            r.providers = p.providers.iter().map(|d| d.name.clone()).collect();
            r.parsers = p.parsers.iter().map(|d| d.name.clone()).collect();
            r.commands = p.commands.iter().map(|d| d.name.clone()).collect();
            let mut ev: Vec<String> = p.handlers.iter().map(|(e, _)| e.clone()).collect();
            ev.dedup();
            r.events = ev;
            r.views = p.views.iter().map(|d| d.name.clone()).collect();
            r.filters = p.filters.iter().map(|d| d.name.clone()).collect();
            r.themes = p.themes.iter().map(|d| d.name.clone()).collect();
        }
    }
    let on = || plugins.iter().enumerate().filter(|(_, p)| !p.off);
    let mut snap = shared.snap.write().unwrap_or_else(|e| e.into_inner());
    snap.loaded = true;
    snap.reports = reports.to_vec();
    snap.parsers = on()
        .flat_map(|(i, p)| {
            p.parsers.iter().enumerate().map(move |(j, d)| ParserEntry { at: (i, j), pattern: d.pattern.clone() })
        })
        .collect();
    snap.providers = on()
        .flat_map(|(i, p)| {
            p.providers.iter().enumerate().map(move |(j, d)| ProviderEntry {
                at: (i, j),
                name: d.name.clone(),
                priority: d.priority,
                kinds: d.kinds.clone(),
                net: p.ctx.net.clone(),
            })
        })
        .collect();
    snap.commands = on()
        .flat_map(|(i, p)| {
            p.commands.iter().enumerate().map(move |(j, c)| CommandInfo {
                name: c.name.clone(),
                help: c.help.clone(),
                plugin: p.name.clone(),
                at: (i, j),
            })
        })
        .collect();
    snap.events = on().flat_map(|(_, p)| p.handlers.iter().map(|(e, _)| e.clone())).collect();
    snap.views = on()
        .flat_map(|(i, p)| {
            p.views.iter().enumerate().map(move |(j, v)| ViewInfo {
                id: format!("{}/{}", p.name, v.name),
                name: v.name.clone(),
                icon: v.icon.clone(),
                plugin: p.name.clone(),
                at: (i, j),
            })
        })
        .collect();
    snap.filters = on()
        .flat_map(|(i, p)| {
            p.filters.iter().enumerate().map(move |(j, f)| FilterInfo {
                id: format!("{}/{}/{}", p.name, f.kind.as_str(), f.name),
                name: f.name.clone(),
                kind: f.kind,
                plugin: p.name.clone(),
                at: (i, j),
            })
        })
        .collect();
    if first {
        // Themes are plain data: they stay usable even if their plugin is turned off.
        let mut themes: Vec<Theme> = Vec::new();
        for t in on().flat_map(|(_, p)| p.themes.iter()) {
            if !themes.iter().any(|x| x.name == t.name) {
                themes.push(t.clone());
            }
        }
        snap.themes = themes;
    }
    if first {
        // Which plugin parsers read the files: changing it re-parses libraries once.
        // (Fixed at load: a parser turned off later doesn't trigger a re-parse.)
        let mut fp: Vec<String> = on()
            .filter(|(_, p)| !p.parsers.is_empty())
            .map(|(_, p)| {
                let names: Vec<&str> = p.parsers.iter().map(|d| d.name.as_str()).collect();
                format!("{}@{}:{}", p.name, p.version, names.join(","))
            })
            .collect();
        fp.sort();
        snap.fingerprint = fp.join(";");
    }
}

fn load(found: &Found, opts: &HostOptions, services: &Rc<Services>, report: usize) -> Result<Plugin, String> {
    let m = found.manifest.as_ref().ok_or("no manifest")?;
    let entry = opts.config.plugins.entries.get(&m.name).cloned().unwrap_or_default();
    let mut net = NetPolicy::new(&m.permissions.network);
    if opts.allow_local_http {
        net = net.allowing_local_http();
    }
    let dir = found.dir.canonicalize().map_err(|e| format!("{}: {e}", found.dir.display()))?;
    let mut read_roots = vec![dir.clone()];
    for r in &m.permissions.read {
        if let Ok(p) = Path::new(&manifest::expand(r)).canonicalize() {
            read_roots.push(p);
        }
    }
    let budget = Rc::new(Budget::default());
    let lua = sandbox::new_state(&dir, Rc::clone(&budget)).map_err(|e| short_error(&e))?;
    let ctx = Rc::new(PluginCtx {
        name: m.name.clone(),
        version: m.version.clone(),
        dir: dir.clone(),
        perms: m.permissions.clone(),
        read_roots,
        net,
        settings: serde_json::to_value(&entry.settings).unwrap_or(serde_json::Value::Null),
        services: Rc::clone(services),
        loading: std::cell::Cell::new(true),
        registry: RefCell::new(Registry::default()),
        budget,
    });
    api::install(&lua, Rc::clone(&ctx)).map_err(|e| short_error(&e))?;
    let code = std::fs::read(dir.join("init.lua")).map_err(|e| format!("init.lua: {e}"))?;
    let mut plugin = Plugin {
        name: m.name.clone(),
        version: m.version.clone(),
        lua,
        ctx: Rc::clone(&ctx),
        handlers: Vec::new(),
        providers: Vec::new(),
        parsers: Vec::new(),
        commands: Vec::new(),
        views: Vec::new(),
        filters: Vec::new(),
        themes: Vec::new(),
        errors: 0,
        off: false,
        report,
    };
    plugin.call(services, sandbox::LOAD, "init.lua", |lua| {
        lua.load(code).set_name("@init.lua").set_mode(mlua::chunk::ChunkMode::Text).exec()
    })?;
    ctx.loading.set(false);
    let reg = std::mem::take(&mut *ctx.registry.borrow_mut());
    plugin.handlers = reg.handlers;
    plugin.providers = reg.providers;
    plugin.parsers = reg.parsers;
    plugin.commands = reg.commands;
    plugin.views = reg.views;
    plugin.filters = reg.filters;
    plugin.themes = reg.themes;
    plugin.errors = 0;
    services.log(&m.name, Level::Debug, &format!("loaded {} {}", m.name, m.version));
    Ok(plugin)
}

fn dispatch(plugins: &mut [Plugin], services: &Services, event: &Event) {
    let (name, json) = convert::event(event);
    for p in plugins.iter_mut().filter(|p| !p.off) {
        let handlers: Vec<Function> = p.handlers.iter().filter(|(e, _)| e == name).map(|(_, f)| f.clone()).collect();
        for f in handlers {
            if p.off {
                break;
            }
            let _ = p.call(services, sandbox::EVENT, &format!("on {name}"), |lua| {
                let arg = convert::to_lua(lua, &json)?;
                f.call::<()>(arg)
            });
        }
    }
}

fn plugin_at(plugins: &mut [Plugin], at: (usize, usize)) -> Option<&mut Plugin> {
    plugins.get_mut(at.0).filter(|p| !p.off)
}

fn handle_request(plugins: &mut [Plugin], services: &Services, req: Request) {
    match req {
        Request::Parse { parsers, rel, kind, reply } => {
            let mut answer = None;
            for at in parsers {
                let Some(p) = plugin_at(plugins, at) else { continue };
                let Some(def) = p.parsers.get(at.1) else { continue };
                let (f, what) = (def.parse.clone(), format!("parser {}", def.name));
                let rel_s = rel.to_string_lossy().into_owned();
                let r = p.call(services, sandbox::PARSER, &what, |_| {
                    let v: Value = f.call((rel_s.as_str(), convert::library_kind(kind)))?;
                    convert::parse_result(v, &rel).map_err(mlua::Error::runtime)
                });
                if let Ok(Some(o)) = r {
                    answer = Some(o);
                    break;
                }
            }
            let _ = reply.send(answer);
        }
        Request::Search { at, query, reply } => {
            let r = match plugin_at(plugins, at) {
                None => Err(ProviderError::Unavailable),
                Some(p) => match p.providers.get(at.1) {
                    None => Err(ProviderError::Unavailable),
                    Some(def) => {
                        let (applies, search) = (def.applies.clone(), def.search.clone());
                        let what = format!("provider {} search", def.name);
                        p.call(services, sandbox::PROVIDER, &what, |lua| {
                            let q = convert::query(lua, &query)?;
                            if let Some(a) = applies
                                && !a.call::<bool>(q.clone())?
                            {
                                return Ok(Vec::new());
                            }
                            let v: Value = search.call(q)?;
                            convert::candidates(v).map_err(mlua::Error::runtime)
                        })
                        .map_err(ProviderError::Failed)
                    }
                },
            };
            let _ = reply.send(r);
        }
        Request::Details { at, kind, id, reply } => {
            let r = match plugin_at(plugins, at) {
                None => Err(ProviderError::Unavailable),
                Some(p) => match p.providers.get(at.1) {
                    None => Err(ProviderError::Unavailable),
                    Some(def) => {
                        let (details, what) = (def.details.clone(), format!("provider {} details", def.name));
                        p.call(services, sandbox::PROVIDER, &what, |lua| {
                            let v: Value = details.call((id.as_str(), kind.as_str()))?;
                            convert::details(lua, v).map_err(mlua::Error::runtime)
                        })
                        .map_err(ProviderError::Failed)
                    }
                },
            };
            let _ = reply.send(r);
        }
        Request::View { at, reply } => {
            let r = match plugin_at(plugins, at) {
                None => Err("the plugin was turned off after errors".into()),
                Some(p) => match p.views.get(at.1) {
                    None => Err("no such view".into()),
                    Some(def) => {
                        let (items, kind, what) = (def.items.clone(), def.kind, format!("view {}", def.name));
                        p.call(services, sandbox::VIEW, &what, |_| {
                            let v: Value = items.call(())?;
                            ui::view_items(v, kind).map_err(mlua::Error::runtime)
                        })
                    }
                },
            };
            let _ = reply.send(r);
        }
        Request::Filter { at, reply } => {
            let r = match plugin_at(plugins, at) {
                None => Err("the plugin was turned off after errors".into()),
                Some(p) => match p.filters.get(at.1) {
                    None => Err("no such filter".into()),
                    Some(def) => {
                        let (test, kind, what) = (def.test.clone(), def.kind, format!("filter {}", def.name));
                        let rows = services.with_db(|c| match kind {
                            UiKind::Movie => marquee_core::db::plugins::all_movies(c),
                            UiKind::Show => marquee_core::db::plugins::all_shows(c),
                        });
                        match rows {
                            Err(e) => Err(e.to_string()),
                            Ok(rows) => p.call(services, sandbox::FILTER, &what, |lua| {
                                let mut out = Vec::new();
                                for row in rows.as_array().map_or(&[][..], Vec::as_slice) {
                                    let id = row["id"].as_i64().unwrap_or_default();
                                    let v: Value = test.call(convert::to_lua(lua, row)?)?;
                                    if ui::truthy(&v) {
                                        out.push(id);
                                    }
                                }
                                Ok(out)
                            }),
                        }
                    }
                },
            };
            let _ = reply.send(r);
        }
        Request::Command { at, args, reply } => {
            let r = match plugin_at(plugins, at) {
                None => Err("the plugin was turned off after errors".into()),
                Some(p) => match p.commands.get(at.1) {
                    None => Err("no such command".into()),
                    Some(def) => {
                        let (run, what) = (def.run.clone(), format!("command {}", def.name));
                        p.call(services, sandbox::COMMAND, &what, |lua| {
                            let t = lua.create_sequence_from(args)?;
                            let v: Value = run.call(t)?;
                            Ok(match v {
                                Value::Integer(i) => i32::try_from(i).unwrap_or(1),
                                Value::Number(n) => n as i32,
                                Value::Boolean(false) => 1,
                                _ => 0,
                            })
                        })
                    }
                },
            };
            let _ = reply.send(r);
        }
    }
}
