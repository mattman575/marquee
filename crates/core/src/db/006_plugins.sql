-- Plugins (M7).
--   user_tags      : tags set by the user or by plugins, kept apart from TMDB keywords;
--                    the GUI's tag filter covers both.
--   plugin_storage : small per-plugin key/value store (marquee.storage in Lua).

CREATE TABLE user_tags (
    item_kind TEXT NOT NULL CHECK (item_kind IN ('movie', 'show', 'episode')),
    item_id   INTEGER NOT NULL,
    tag       TEXT NOT NULL,
    PRIMARY KEY (item_kind, item_id, tag)
) WITHOUT ROWID;
CREATE INDEX user_tags_tag ON user_tags(tag);

CREATE TRIGGER movies_user_tags_delete AFTER DELETE ON movies BEGIN
    DELETE FROM user_tags WHERE item_kind = 'movie' AND item_id = OLD.id;
END;
CREATE TRIGGER shows_user_tags_delete AFTER DELETE ON shows BEGIN
    DELETE FROM user_tags WHERE item_kind = 'show' AND item_id = OLD.id;
END;
CREATE TRIGGER episodes_user_tags_delete AFTER DELETE ON episodes BEGIN
    DELETE FROM user_tags WHERE item_kind = 'episode' AND item_id = OLD.id;
END;

CREATE TABLE plugin_storage (
    plugin TEXT NOT NULL,
    key    TEXT NOT NULL,
    value  TEXT NOT NULL,          -- JSON
    PRIMARY KEY (plugin, key)
) WITHOUT ROWID;
