-- Richer movie info, favorites, playlists, file quality.
--   details_fetched_at : NULL = credits / certification / keywords not fetched yet
--                        (also set for movies matched before this migration, so they backfill once)
--   ratings_fetched_at : NULL = OMDb (Rotten Tomatoes / IMDb / Metacritic) not asked yet

ALTER TABLE movies ADD COLUMN certification TEXT;      -- "PG-13", for the language setting's country (else US)
ALTER TABLE movies ADD COLUMN directors TEXT;          -- ", "-joined
ALTER TABLE movies ADD COLUMN writers TEXT;            -- ", "-joined
ALTER TABLE movies ADD COLUMN studios TEXT;            -- ", "-joined
ALTER TABLE movies ADD COLUMN cast_list TEXT;          -- one "Name<TAB>Character" per line, billing order
ALTER TABLE movies ADD COLUMN language TEXT;           -- original language, English name
ALTER TABLE movies ADD COLUMN keywords TEXT;           -- ", "-joined TMDB keywords (tags)
ALTER TABLE movies ADD COLUMN details_fetched_at INTEGER;
ALTER TABLE movies ADD COLUMN rt_score INTEGER;        -- Rotten Tomatoes Tomatometer, percent
ALTER TABLE movies ADD COLUMN imdb_rating REAL;
ALTER TABLE movies ADD COLUMN metascore INTEGER;
ALTER TABLE movies ADD COLUMN ratings_fetched_at INTEGER;
ALTER TABLE movies ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0;
ALTER TABLE shows ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0;

-- Read from the file itself (ffprobe) the first time a movie page is opened.
ALTER TABLE files ADD COLUMN width INTEGER;
ALTER TABLE files ADD COLUMN height INTEGER;
ALTER TABLE files ADD COLUMN video_codec TEXT;
ALTER TABLE files ADD COLUMN hdr TEXT;                 -- "HDR10", "Dolby Vision", "HLG"; NULL = SDR
ALTER TABLE files ADD COLUMN audio_codec TEXT;
ALTER TABLE files ADD COLUMN audio_channels INTEGER;
ALTER TABLE files ADD COLUMN probed_at INTEGER;        -- NULL = not probed (or ffprobe missing)

CREATE TABLE playlists (
    id         INTEGER PRIMARY KEY,
    name       TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE playlist_items (
    playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    movie_id    INTEGER NOT NULL REFERENCES movies(id) ON DELETE CASCADE,
    position    INTEGER NOT NULL,
    PRIMARY KEY (playlist_id, movie_id)
) WITHOUT ROWID;
CREATE INDEX playlist_items_movie ON playlist_items(movie_id);
