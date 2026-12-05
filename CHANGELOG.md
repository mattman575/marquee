# Changelog

All notable changes are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/) (pre-1.0: minor versions may break things).

## [Unreleased]

### Planned
- M7: Lua scripting / plugins — see [docs/scripting.md](docs/scripting.md).

## [0.1.0] — first public release

### Added
- **Library**: Cargo workspace (`core`, `meta`, `cli`, `gui`); `config.toml` with
  line-preserving edits; scanner with `(path, size, mtime)` diffing, soft deletes,
  excluded folders, unmounted-drive protection; SQLite store with forward-only
  migrations.
- **Parser**: Jellyfin/Kodi layouts, scene names, `1x02`, multi-episode files,
  specials, anime fansub names, `[tmdbid-N]` tags, `.nfo` and local artwork;
  season folders named after the show (`Show Season 2`, `Show (2017) S02`,
  `2nd Season`), whole-show packs, spin-off folders, absolute episode numbers
  inside season folders; one-time re-parse when the parser improves.
- **Metadata**: TMDB matching (tmdb id → IMDb id → scored title search), retries
  and rate limiting, merging of duplicates, manual "Fix match"; movie certification,
  directors, writers, studios, cast, language and keywords; optional Rotten
  Tomatoes / IMDb / Metacritic scores via OMDb; WebP image cache.
- **App** (egui): virtualised poster grid, movie and show pages, search (titles,
  directors, cast), filters (watched state, favorites, genre, age rating, tag),
  sorting (incl. Rotten Tomatoes), favorites, movie playlists with "Play all",
  file quality via ffprobe, settings screen for every option, folder picker.
- **Playback**: embedded libmpv player with controls, track menus and fullscreen,
  or external mpv; resume points and watched state per movie/episode.
- **Watcher**: inotify-based automatic sync.
- **CLI**: `add`, `remove`, `folders`, `scan`, `match`, `sync`, `watch`, `play`,
  `fix`, `refresh`, `list`, `stats`, `paths`.
