# marquee

A lightweight local media library for Linux: scans your folders, identifies
movies and TV episodes from Jellyfin/Kodi-style names and sidecars, caches
everything in SQLite, and (later milestones) fetches TMDB metadata once and
plays files with mpv.

**Core rule:** startup reads only the local DB. The network is hit only for
new/unmatched items; a background scan diffs disk vs DB.

## Status

- [x] M1 — workspace, config, scanner, filename parser, SQLite schema, CLI
- [x] M2 — TMDB matching + image cache
- [x] M3 — egui poster grid + detail view
- [x] M4 — mpv launch + resume tracking
- [ ] M5 — file watcher, fix match, search/filter
- [ ] M6 — embedded libmpv

## Usage

```sh
cargo build --release
./target/release/marquee-gui           # the app: shows the DB instantly, syncs in the background
./target/release/marquee scan          # first run writes ~/.config/marquee/config.toml
./target/release/marquee match         # TMDB metadata + artwork for new/unmatched items only
./target/release/marquee sync          # scan + match
./target/release/marquee play "heat"   # play with mpv, resuming where you left off (--from-start)
./target/release/marquee refresh       # re-fetch ongoing shows (or: refresh "Title", refresh --all)
./target/release/marquee match --retry-failed
./target/release/marquee list          # movies + shows (DB only, no disk walk)
./target/release/marquee list episodes
./target/release/marquee list unknown  # files the parser couldn't identify
./target/release/marquee list unmatched # items TMDB matching couldn't resolve
./target/release/marquee stats
```

See `config.example.toml` for the config format.

## Layout

```
crates/core   sync library: config, db (schema + migrations + queries), parse, sidecar,
              scanner, image-cache layout
crates/meta   TMDB client, match scoring, image download/resize, async orchestration
crates/cli    `marquee` binary
crates/gui    `marquee-gui` (eframe/egui, glow renderer)
```

## Scanning rules

- Fingerprint = (path, size, mtime); unchanged files are never re-parsed.
- Video extensions: mkv mp4 avi m4v mov webm ts wmv.
- Skipped: dirs named sample(s)/extras/featurettes/trailers/behind the scenes and
  hidden dirs; files ending `-sample`; symlinks unless `follow_symlinks = true`.
- Vanished files are soft-deleted (`missing = 1`). A library whose root is
  missing, or whose walk finds zero files, is skipped with a warning instead.
- `.nfo` (`<stem>.nfo`, `movie.nfo`, `tvshow.nfo`) and local `poster`/`fanart`
  images take priority over filename parsing.

## Metadata rules

- The network is only used for unmatched movies/shows, episodes without metadata,
  and explicit `refresh`. Matched movies are never re-fetched.
- Lookup order: tmdb id (from `.nfo` or a `[tmdbid-N]` folder tag) → IMDb id via
  `/find` → title search (with year, then without), scored on normalized title
  and year. No confident match → `failed` (retried only with `--retry-failed`);
  network errors leave the item `unmatched` for the next run.
- Rows that resolve to the same tmdb id are merged (files and watch state move).
- Requests are semaphore-limited (`tmdb_concurrency`, default 8) and retried on
  429/5xx/network errors with exponential backoff (honours `Retry-After`).
- Images: local `poster`/`fanart` sidecars win over TMDB art. Everything is
  resized once into `~/.cache/marquee/images/{stem}_{width}.webp` (lossy, q82):
  posters 200/400/780, fanart 640/1280, season posters 200/400, stills 300.
  The DB stores the stem, not blobs.

## GUI

- Startup reads only the DB (≈40 ms to first frame with 3,000 movies), then a
  background sync runs scan → match and refreshes the grid when it's done.
- The UI thread never touches disk or network: a reader thread (own SQLite
  connection) answers library/detail queries, a sync thread (second connection,
  WAL) does scan + TMDB, and a small decode pool loads artwork — all report back
  over channels and wake the UI with `request_repaint`. Idle = no frames drawn.
- Poster grid is virtualised (`ScrollArea::show_rows`); only visible cards
  request art, the request queue is replaced every frame (scrolled-past requests
  are dropped), and GPU textures live in an LRU (300 entries; textures drawn this
  frame are never evicted).
- `Esc` or mouse back button returns to the grid. Wayland app id: `marquee`.
- `MARQUEE_SCREENSHOTS=<dir> marquee-gui` saves screenshots of grid/detail pages,
  prints startup time and RSS, then exits (used for visual checks).

## Playback

- `mpv` is spawned with `--input-ipc-server`; marquee polls `time-pos` once a
  second over the JSON IPC socket, observes `duration`, and saves progress every
  10 s and when mpv exits. ≥ 90 % watched (or end of file) marks the item watched
  and clears its resume point. Resume is offered from 30 s onwards.
- Watch state belongs to the movie/episode, not the file: replacing a file keeps
  progress, and a multi-episode file updates every episode in it.
- marquee passes `--resume-playback=no` so its DB, not mpv's watch_later, decides
  where playback starts. Extra flags: `mpv_args = ["--fs"]`; binary: `mpv_path`.
- GUI: Play / Resume / Play from start / Mark (un)watched on movie pages; "next up"
  on show pages; click an episode still to play it, right-click for more. Grid
  cards show a watched check, a progress bar, or a show's unwatched count.
- Integration test with the real mpv (headless):
  `cargo test -p marquee-core real_mpv -- --ignored`
