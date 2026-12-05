-- Metadata providers (M7). TMDB stays the built-in provider; plugins can add others.
--   external_ids : the ids an item is known by, per provider ('tmdb', 'anilist'…).
--                  (provider, external_id) is unique per kind, so two rows that resolve
--                  to the same item are merged, whichever provider matched them.
--   source       : the provider whose metadata the row shows ('tmdb' unless a plugin
--                  provider matched it). movies.tmdb_id / shows.tmdb_id stay as the
--                  TMDB id (used for TMDB art and refreshes) and are mirrored here.

CREATE TABLE external_ids (
    item_kind   TEXT NOT NULL CHECK (item_kind IN ('movie', 'show')),
    item_id     INTEGER NOT NULL,
    provider    TEXT NOT NULL,
    external_id TEXT NOT NULL,
    PRIMARY KEY (item_kind, item_id, provider),
    UNIQUE (item_kind, provider, external_id)
) WITHOUT ROWID;

ALTER TABLE movies ADD COLUMN source TEXT NOT NULL DEFAULT 'tmdb';
ALTER TABLE shows ADD COLUMN source TEXT NOT NULL DEFAULT 'tmdb';

INSERT OR IGNORE INTO external_ids SELECT 'movie', id, 'tmdb', tmdb_id FROM movies WHERE tmdb_id IS NOT NULL;
INSERT OR IGNORE INTO external_ids SELECT 'show', id, 'tmdb', tmdb_id FROM shows WHERE tmdb_id IS NOT NULL;

-- external_ids can point at either table, so it has no foreign key; clean up by trigger.
CREATE TRIGGER movies_external_ids_delete AFTER DELETE ON movies BEGIN
    DELETE FROM external_ids WHERE item_kind = 'movie' AND item_id = OLD.id;
END;
CREATE TRIGGER shows_external_ids_delete AFTER DELETE ON shows BEGIN
    DELETE FROM external_ids WHERE item_kind = 'show' AND item_id = OLD.id;
END;
