-- Milestone 2: TMDB metadata + image cache.
--   tmdb_*  : remote TMDB image paths (so the cache can be rebuilt without searching)
--   *_cache : cache stem; files live at {cache}/images/{stem}_{width}.webp
--   match_attempted_at / match_error : network is only hit for unmatched rows;
--             'failed' rows are retried only on request (`marquee match --retry-failed`).

ALTER TABLE movies ADD COLUMN original_title TEXT;
ALTER TABLE movies ADD COLUMN tagline TEXT;
ALTER TABLE movies ADD COLUMN genres TEXT;            -- ", "-joined
ALTER TABLE movies ADD COLUMN rating REAL;
ALTER TABLE movies ADD COLUMN release_date TEXT;
ALTER TABLE movies ADD COLUMN tmdb_poster TEXT;
ALTER TABLE movies ADD COLUMN tmdb_fanart TEXT;
ALTER TABLE movies ADD COLUMN poster_cache TEXT;
ALTER TABLE movies ADD COLUMN fanart_cache TEXT;
ALTER TABLE movies ADD COLUMN match_attempted_at INTEGER;
ALTER TABLE movies ADD COLUMN match_error TEXT;

ALTER TABLE shows ADD COLUMN original_title TEXT;
ALTER TABLE shows ADD COLUMN genres TEXT;
ALTER TABLE shows ADD COLUMN rating REAL;
ALTER TABLE shows ADD COLUMN first_air_date TEXT;
ALTER TABLE shows ADD COLUMN tmdb_poster TEXT;
ALTER TABLE shows ADD COLUMN tmdb_fanart TEXT;
ALTER TABLE shows ADD COLUMN poster_cache TEXT;
ALTER TABLE shows ADD COLUMN fanart_cache TEXT;
ALTER TABLE shows ADD COLUMN match_attempted_at INTEGER;
ALTER TABLE shows ADD COLUMN match_error TEXT;

ALTER TABLE seasons ADD COLUMN air_date TEXT;
ALTER TABLE seasons ADD COLUMN tmdb_poster TEXT;
ALTER TABLE seasons ADD COLUMN poster_cache TEXT;

ALTER TABLE episodes ADD COLUMN runtime_min INTEGER;
ALTER TABLE episodes ADD COLUMN tmdb_still TEXT;
ALTER TABLE episodes ADD COLUMN still_cache TEXT;
ALTER TABLE episodes ADD COLUMN fetched_at INTEGER;   -- NULL = needs TMDB episode metadata

CREATE INDEX movies_match ON movies(match_state);
CREATE INDEX shows_match ON shows(match_state);
