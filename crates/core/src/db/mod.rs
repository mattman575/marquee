pub mod matching;
pub mod migrations;
pub mod plugins;
pub mod queries;
pub mod watch;

use std::path::Path;

use rusqlite::Connection;

use crate::Result;

/// Open (creating if needed) the library DB in WAL mode and bring the schema up to date.
pub fn open(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut conn = Connection::open(path)?;
    let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    configure(&mut conn)?;
    Ok(conn)
}

/// In-memory DB with the full schema, for tests.
pub fn open_in_memory() -> Result<Connection> {
    let mut conn = Connection::open_in_memory()?;
    configure(&mut conn)?;
    Ok(conn)
}

fn configure(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA temp_store = MEMORY;",
    )?;
    migrations::run(conn)
}

#[cfg(test)]
mod tests {
    #[test]
    fn migrates_and_is_idempotent() {
        let mut conn = super::open_in_memory().unwrap();
        super::migrations::run(&mut conn).unwrap();
        let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, super::migrations::latest_version());
    }
}
