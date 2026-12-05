-- Milestone 1 schema.
-- match_state: 'unmatched' = no TMDB metadata fetched yet (tmdb_id may already be
-- known from an .nfo / [tmdbid-N] tag, in which case M2 skips the search step).

CREATE TABLE movies (
    id           INTEGER PRIMARY KEY,
    title        TEXT NOT NULL,
    norm_title   TEXT NOT NULL,          -- dedupe key for unmatched rows (with year)
    sort_title   TEXT NOT NULL,
    year         INTEGER,
    tmdb_id      INTEGER UNIQUE,
    imdb_id      TEXT,
    overview     TEXT,
    runtime_min  INTEGER,
    poster_path  TEXT,                   -- local paths only, never blobs
    fanart_path  TEXT,
    match_state  TEXT NOT NULL DEFAULT 'unmatched'
                 CHECK (match_state IN ('unmatched', 'matched', 'manual', 'failed')),
    added_at     INTEGER NOT NULL
);
CREATE INDEX movies_norm ON movies(norm_title, year);
CREATE INDEX movies_sort ON movies(sort_title);

CREATE TABLE shows (
    id             INTEGER PRIMARY KEY,
    title          TEXT NOT NULL,
    norm_title     TEXT NOT NULL,
    sort_title     TEXT NOT NULL,
    year           INTEGER,
    folder_path    TEXT,                 -- show root folder, if the files live in one
    tmdb_id        INTEGER UNIQUE,
    imdb_id        TEXT,
    overview       TEXT,
    status         TEXT,                 -- TMDB status; 'Returning Series' => refreshable
    poster_path    TEXT,
    fanart_path    TEXT,
    match_state    TEXT NOT NULL DEFAULT 'unmatched'
                   CHECK (match_state IN ('unmatched', 'matched', 'manual', 'failed')),
    added_at       INTEGER NOT NULL,
    last_refreshed INTEGER
);
CREATE INDEX shows_norm ON shows(norm_title, year);
CREATE INDEX shows_sort ON shows(sort_title);

CREATE TABLE seasons (
    id            INTEGER PRIMARY KEY,
    show_id       INTEGER NOT NULL REFERENCES shows(id) ON DELETE CASCADE,
    season_number INTEGER NOT NULL,      -- 0 = specials
    title         TEXT,
    overview      TEXT,
    poster_path   TEXT,
    UNIQUE (show_id, season_number)
);

CREATE TABLE episodes (
    id             INTEGER PRIMARY KEY,
    season_id      INTEGER NOT NULL REFERENCES seasons(id) ON DELETE CASCADE,
    episode_number INTEGER NOT NULL,
    title          TEXT,
    overview       TEXT,
    air_date       TEXT,
    still_path     TEXT,
    UNIQUE (season_id, episode_number)
);

CREATE TABLE files (
    id           INTEGER PRIMARY KEY,
    path         TEXT NOT NULL UNIQUE,
    size         INTEGER NOT NULL,
    mtime        INTEGER NOT NULL,       -- unix seconds; fingerprint = (path, size, mtime)
    library_root TEXT NOT NULL,
    movie_id     INTEGER REFERENCES movies(id) ON DELETE SET NULL,
    missing      INTEGER NOT NULL DEFAULT 0,
    added_at     INTEGER NOT NULL
);
CREATE INDEX files_movie ON files(movie_id);
CREATE INDEX files_root ON files(library_root);

-- One file can hold several episodes (S01E01-E02); one episode can have several files.
CREATE TABLE file_episodes (
    file_id    INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    episode_id INTEGER NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
    PRIMARY KEY (file_id, episode_id)
) WITHOUT ROWID;
CREATE INDEX file_episodes_episode ON file_episodes(episode_id);

-- Keyed to the item, not the file, so replacing/upgrading a file keeps progress.
CREATE TABLE watch_state (
    id          INTEGER PRIMARY KEY,
    movie_id    INTEGER UNIQUE REFERENCES movies(id) ON DELETE CASCADE,
    episode_id  INTEGER UNIQUE REFERENCES episodes(id) ON DELETE CASCADE,
    position_s  REAL NOT NULL DEFAULT 0,
    duration_s  REAL,
    watched     INTEGER NOT NULL DEFAULT 0,
    last_played INTEGER,
    CHECK ((movie_id IS NULL) <> (episode_id IS NULL))
);
