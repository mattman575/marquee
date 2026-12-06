#![warn(missing_docs)]
//! marquee-core: library scanning, filename parsing and the SQLite store.
//!
//! No UI and no async in here; the CLI and (later) the egui front-end share it.

pub mod config;
/// The SQLite store: schema, migrations and all queries.
pub mod db;
/// The crate's error type.
pub mod error;
pub mod hooks;
pub mod images;
pub mod model;
pub mod parse;
pub mod player;
pub mod quality;
pub mod scanner;
pub mod sidecar;
pub mod watcher;

pub use error::{Error, Result};
pub use rusqlite;
