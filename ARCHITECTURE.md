# Architecture

marquee is a Cargo workspace of four crates (a fifth, `crates/scripting`, is
planned — see [docs/scripting.md](docs/scripting.md)).

```
crates/core   marquee-core   no UI, no async: config, filename parser, scanner, SQLite store
                             (schema, migrations, queries), sidecars (.nfo / artwork),
                             folder watcher, playback tracking, image-cache layout, quality
crates/meta   marquee-meta   network: TMDB and OMDb clients, match scoring, image
                             download/resize, async orchestration (tokio, current-thread)
crates/cli    marquee        the `marquee` command-line tool
crates/gui    marquee-gui    the desktop app (eframe/egui, glow renderer, embedded libmpv)
```

Dependencies point one way: `cli`/`gui` → `meta` → `core`. `core` has no network
code and no async runtime, so it is easy to test and to reuse.

## The rules everything follows

1. **Startup reads only SQLite.** The GUI shows the library from the database
   before anything touches the disk walk or the network (≈40 ms to first frame).
2. **The network is only for what's new.** Unmatched movies/shows, episodes without
   metadata, details added by a newer version (fetched once), and explicit
   `refresh`/"Fix match". Matched items are never re-fetched on their own.
3. **The disk is diffed, not re-read.** A file's fingerprint is
   `(path, size, mtime)`; unchanged files are never parsed again (unless the parser
   itself changed — see `parse::VERSION`).
4. **The UI thread never blocks** on disk, network or SQLite.

## Data flow

```
 folders on disk
      │  walkdir (scanner.rs)            excluded dirs, samples, symlinks skipped
      ▼
 scan: diff (path,size,mtime) vs files table
      │  new / changed files only
      ▼
 parse (parse/): path → Movie | Episode(s) | Unknown     pure functions, no I/O
      │  + sidecars: .nfo, poster/fanart (sidecar.rs)
      ▼
 ingest: movies / shows / seasons / episodes / files rows (batched transactions)
      │
      ▼
 match (meta/sync.rs): rows needing the network → TMDB (+ OMDb)
      │  tmdb id → IMDb id → title search, scored (meta/score.rs)
      ▼
 image cache: download once, resize to fixed widths, WebP in ~/.cache/marquee/images
      │  DB stores the cache stem, never image bytes
      ▼
 UI (gui/): reader thread loads rows → poster grid / detail pages
      │  Play
      ▼
 mpv: embedded libmpv (gui/player.rs) or external process (core/player.rs)
      │  position polled each second
      ▼
 watch_state: saved every 10 s and on stop; ≥ 90 % = watched
```

## Crates in more detail

### core

| Module | What it does |
|--------|--------------|
| `config` | `config.toml` model; load, validate, and *line-preserving* edits (Settings and `marquee add` only rewrite the lines they change, keeping comments). |
| `parse` | Filename/folder → `Parsed`. `tv.rs` (episodes, season folders, anime names), `movie.rs`, `clean.rs` (junk tokens, years, `[tmdbid-N]`). Pure; covered by `parse/tests.rs`. |
| `scanner` | Walk libraries, diff against the DB, parse + ingest new/changed files, soft-delete vanished ones, one-time re-parse when `parse::VERSION` changes. |
| `sidecar` | Kodi `.nfo` reading and local poster/fanart lookup (one directory listing per folder). |
| `db` | `open` (WAL), `migrations`, `queries` (all SQL), `matching` (which rows need the network; writing results), `watch` (resume / watched). |
| `watcher` | inotify on every library folder; events are debounced (3 s quiet, ≤ 30 s) and turned into "sync now". |
| `player` | External mpv over its JSON IPC socket; the `Tracker` shared with the embedded player decides "watched" and resume points. |
| `quality` | `ffprobe` output + release-name tokens → "4K · HDR10 · HEVC · Blu-ray · TrueHD Atmos 7.1". |
| `images` | Image-cache paths and sizes. |

### meta

`Tmdb` and `Omdb` clients (reqwest with rustls — no OpenSSL; certificates come from the system store), a semaphore for
concurrency, retry with exponential backoff and `Retry-After`. `sync.rs` runs one
task per item on a current-thread tokio runtime; only the driving task touches the
`Connection`, and results are written in batches of 50 per transaction. `fix.rs`
does manual re-matching (fetch everything first, then replace in one transaction).

### gui

`app.rs` is pure presentation: every byte of data arrives over channels.
`browse.rs` filters and sorts the loaded rows in memory (no DB round-trip per
keystroke). `player.rs` drives libmpv's OpenGL render API (`dlopen`ed on first
Play); `player_ui.rs` draws the controls.

## Threading model (GUI)

```
 UI thread (egui)          never touches disk/network/SQLite; draws, sends requests
   │ ToReader                                ▲ FromBackend + request_repaint
   ▼                                         │
 reader thread             own SQLite connection: library/detail queries, playlists,
                           favorites, ffprobe of a movie's files on first view
 sync thread               own connection: scan → match, fix-match, retry/refresh
 lookup thread             TMDB searches for the Fix-match dialog (no DB)
 watcher thread            inotify → "sync" requests to the sync thread
 image decode pool (≤4)    WebP → RGBA, handed to the UI as textures (LRU of 300)
 player thread             one per external mpv session (own connection for progress)
 libmpv                    its own threads; the embedded player saves progress
                           through its own connection
```

SQLite runs in WAL mode, so readers never wait for the sync thread's writes.
Idle = no frames drawn: egui repaints only on input or a backend message.

The CLI is single-threaded except for the tokio runtime used during `match`.

## Database schema

One SQLite file (`~/.local/share/marquee/library.db`), forward-only migrations in
`crates/core/src/db/0NN_*.sql`, tracked with `PRAGMA user_version`. Shipped
migrations are never edited; new ones are appended.

| Table | Purpose |
|-------|---------|
| `movies` | One row per movie (several files may point at it). Title/year from the scan; TMDB/OMDb fields after matching: overview, tagline, runtime, genres, rating, certification, directors, writers, studios, `cast_list` (`Name<TAB>Character` per line), language, keywords, Rotten Tomatoes / IMDb / Metacritic scores, art paths and cache stems, `favorite`. `match_state` is `unmatched` → `matched` / `failed`, or `manual` after a fix. `details_fetched_at` / `ratings_fetched_at` record one-time fetches. |
| `shows` | One row per show: title, year, `folder_path` (the show's folder, used to find it again), TMDB fields, status (ongoing shows can be refreshed), art, `favorite`. |
| `seasons` | `(show_id, season_number)`; 0 = specials. TMDB name, overview, poster. |
| `episodes` | `(season_id, episode_number)`; TMDB title, overview, air date, runtime, still. `fetched_at` NULL = still needs TMDB metadata. |
| `files` | Every video file: `path` (unique), `size`, `mtime` (the fingerprint), `library_root`, `movie_id` for movies, `missing` (soft delete), `added_at`, and ffprobe results (`width`, `height`, `video_codec`, `hdr`, `audio_codec`, `audio_channels`, `probed_at`). |
| `file_episodes` | Which episodes a file holds (a file can hold several: `S01E01-E02`; an episode can have several files). |
| `watch_state` | Resume position, duration, watched flag, last played — keyed to the **movie or episode**, not the file, so replacing a file keeps progress. |
| `playlists`, `playlist_items` | User playlists of movies, ordered by `position`. |
| `meta` | Key/value library state, e.g. `parser_version:<root>` (which parser version last read every file under a library folder). |

Rows that turn out to be the same TMDB item are merged (files, watch state,
favorites and playlist entries move to the surviving row).

## Files on disk

| Path | Contents |
|------|----------|
| `~/.config/marquee/config.toml` | settings and library folders |
| `~/.local/share/marquee/library.db` (+ `-wal`, `-shm`) | the database |
| `~/.cache/marquee/images/{stem}_{width}.webp` | resized artwork: posters 200/400/780, fanart 640/1280, season posters 200/400, stills 300 |

## Testing

- `cargo test` runs the parser table tests, DB tests against in-memory SQLite,
  scanner tests on temp folders, config round-trips, and quality/OMDb parsing.
- `cargo test -p marquee-core real_mpv -- --ignored` plays a file with the real mpv.
- `MARQUEE_SCREENSHOTS=<dir> marquee-gui` walks the main screens, saves PNGs, prints
  startup time and RSS, and exits (visual checks). Variants:
  `MARQUEE_SCREENSHOTS_SETTINGS=1`, `…_PLAYLISTS=1`, `…_PLAY=1`, `…_M5=1`.
