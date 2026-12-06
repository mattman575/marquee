//! Forward-only migrations tracked with `PRAGMA user_version`.
//! Append new SQL files to `MIGRATIONS`; never edit one that has shipped.

use rusqlite::Connection;

use crate::Result;

const MIGRATIONS: &[&str] = &[
    include_str!("001_init.sql"),
    include_str!("002_metadata.sql"),
    include_str!("003_meta.sql"),
    include_str!("004_movie_info.sql"),
    include_str!("005_external_ids.sql"),
    include_str!("006_plugins.sql"),
];

/// Apply every migration newer than the DB's `user_version`.
pub fn run(conn: &mut Connection) -> Result<()> {
    let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current.max(0) as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

/// Schema version after all migrations.
pub fn latest_version() -> i64 {
    MIGRATIONS.len() as i64
}
