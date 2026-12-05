-- Small key/value store for library-wide state (e.g. which parser version
-- last read the files, so a smarter parser can regroup them once).
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;
