//! marquee-core: library scanning, filename parsing and the SQLite store.
//!
//! No UI and no async in here; the CLI and (later) the egui front-end share it.

pub mod config;
pub mod db;
pub mod error;
pub mod images;
pub mod model;
pub mod parse;
pub mod player;
pub mod quality;
pub mod watcher;
pub mod scanner;
pub mod sidecar;

pub use error::{Error, Result};
pub use rusqlite;
