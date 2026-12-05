//! marquee-meta: TMDB matching (plus plugin metadata providers) and the local image cache.
//!
//! Network is only used for rows the DB marks as needing it (unmatched movies/shows,
//! episodes without metadata) or on an explicit show refresh.

pub mod art;
pub mod fix;
pub mod omdb;
pub mod provider;
pub mod score;
pub mod sync;
pub mod tmdb;

pub use fix::{Hit, fix_movie, fix_show, search, tmdb_ref};
pub use sync::{Ctx, Event, Outcome, Summary, block_on, match_pending, refresh_shows, runtime};
pub use tokio::runtime::Runtime;
