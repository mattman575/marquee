//! Extension points for plugins (see `docs/scripting.md`). The scanner and the
//! playback tracker report events here and ask for parser overrides; with no
//! plugins (`NoHooks`) every call is a no-op.
//!
//! Implementations must never block for long: events are fire-and-forget (queue
//! them), and `parse_override` should answer quickly or give up (`None`).

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use crate::config::LibraryKind;
use crate::db::watch::WatchTarget;
use crate::parse::Parsed;

/// What kind of library item an event is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    /// A movie.
    Movie,
    /// A TV show.
    Show,
    /// A TV episode.
    Episode,
}

impl ItemKind {
    /// "movie" / "show" / "episode".
    pub fn as_str(self) -> &'static str {
        match self {
            ItemKind::Movie => "movie",
            ItemKind::Show => "show",
            ItemKind::Episode => "episode",
        }
    }

    /// The kind and (first) row id of a playback target.
    pub fn of_target(t: &WatchTarget) -> (ItemKind, i64) {
        match t {
            WatchTarget::Movie(id) => (ItemKind::Movie, *id),
            WatchTarget::Episodes(ids) => (ItemKind::Episode, ids.first().copied().unwrap_or(0)),
        }
    }
}

/// A library item in an `ItemsAdded` event.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemInfo {
    /// Movie, show or episode.
    pub kind: ItemKind,
    /// Row id.
    pub id: i64,
    /// Movie/show title; for episodes, the episode title if known.
    pub title: Option<String>,
    /// Year (movies and shows).
    pub year: Option<u16>,
    /// A file (movies, episodes) or the show's folder.
    pub path: Option<String>,
    /// Episodes: the show's row id.
    pub show_id: Option<i64>,
    /// Episodes: the show's title.
    pub show: Option<String>,
    /// Episodes: season number.
    pub season: Option<u32>,
    /// Episodes: episode number.
    pub episode: Option<u32>,
}

/// One library folder in a `ScanComplete` event.
#[derive(Debug, Clone, PartialEq)]
pub struct LibrarySummary {
    /// Library folder.
    pub root: String,
    /// movies / tv / mixed.
    pub kind: LibraryKind,
    /// New files.
    pub added: usize,
    /// Changed files.
    pub updated: usize,
    /// Files gone (or now excluded).
    pub missing: usize,
    /// Files the parser couldn't place.
    pub unknown: usize,
    /// Skipped (folder not there).
    pub skipped: bool,
}

/// Why a `PlaybackProgress` event was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressReason {
    /// The regular save, about every 10 s.
    Tick,
    /// Paused.
    Pause,
    /// Resumed.
    Resume,
    /// After a seek.
    Seek,
}

impl ProgressReason {
    /// "tick" / "pause" / "resume" / "seek".
    pub fn as_str(self) -> &'static str {
        match self {
            ProgressReason::Tick => "tick",
            ProgressReason::Pause => "pause",
            ProgressReason::Resume => "resume",
            ProgressReason::Seek => "seek",
        }
    }
}

/// Something plugins can react to.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A scan finished.
    ScanComplete {
        /// One entry per configured library folder.
        libraries: Vec<LibrarySummary>,
        /// How long the scan took.
        duration_ms: u64,
    },
    /// New movies / shows / episodes were created by a scan (≤ 500 per event).
    ItemsAdded {
        /// The new items.
        items: Vec<ItemInfo>,
    },
    /// Playback began.
    PlaybackStart {
        /// Movie or episode.
        kind: ItemKind,
        /// Row id (the first episode of a multi-episode file).
        id: i64,
        /// Every episode the file holds (empty for movies).
        episode_ids: Vec<i64>,
        /// What the player shows as the title.
        title: String,
        /// The file.
        path: String,
        /// Start position in seconds.
        position: f64,
    },
    /// Playback position, throttled (about every 10 s, plus pause/resume/seek).
    PlaybackProgress {
        /// Movie or episode.
        kind: ItemKind,
        /// Row id.
        id: i64,
        /// Seconds.
        position: f64,
        /// Seconds, once known.
        duration: Option<f64>,
        /// Paused right now.
        paused: bool,
        /// Why this event was sent.
        reason: ProgressReason,
    },
    /// Playback ended; progress is already saved.
    PlaybackStop {
        /// Movie or episode.
        kind: ItemKind,
        /// Row id.
        id: i64,
        /// Seconds.
        position: f64,
        /// Seconds, once known.
        duration: Option<f64>,
        /// Played to the end (or far enough to count as watched).
        finished: bool,
    },
    /// An item became watched or unwatched (playback, or by hand).
    Watched {
        /// Movie or episode.
        kind: ItemKind,
        /// Row id.
        id: i64,
        /// New state.
        watched: bool,
    },
}

/// A plugin parser's answer for one file.
#[derive(Debug, Clone, PartialEq)]
pub enum ParseOverride {
    /// Use this instead of the built-in parser.
    Parsed(Parsed),
    /// Leave the file out of the library.
    Ignore,
}

/// The hooks the scanner and players call. Every method has a no-op default.
pub trait Hooks: Send + Sync {
    /// Deliver an event (must not block: queue it).
    fn emit(&self, _event: Event) {}

    /// False = nobody listens; callers can skip building events (`ItemsAdded`
    /// needs extra queries).
    fn wants_events(&self) -> bool {
        false
    }

    /// A plugin's reading of `rel` (relative to its library folder), or None for
    /// the built-in parser.
    fn parse_override(&self, _rel: &Path, _kind: LibraryKind) -> Option<ParseOverride> {
        None
    }

    /// Identifies the active plugin parsers ("" = none). When it changes, every
    /// library is re-parsed once, like after a built-in parser update.
    fn parser_fingerprint(&self) -> String {
        String::new()
    }
}

/// No plugins.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHooks;

impl Hooks for NoHooks {}

/// A shareable handle to the active hooks (`NoHooks` by default).
#[derive(Clone)]
pub struct SharedHooks(pub Arc<dyn Hooks>);

impl SharedHooks {
    /// Wrap hooks for sharing between threads.
    pub fn new(hooks: Arc<dyn Hooks>) -> Self {
        SharedHooks(hooks)
    }
}

impl Default for SharedHooks {
    fn default() -> Self {
        SharedHooks(Arc::new(NoHooks))
    }
}

impl fmt::Debug for SharedHooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SharedHooks")
    }
}

impl std::ops::Deref for SharedHooks {
    type Target = dyn Hooks;
    fn deref(&self) -> &Self::Target {
        &*self.0
    }
}
