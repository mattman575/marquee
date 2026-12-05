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
- [x] M5 — file watcher, fix match, search/filter
- [x] M6 — embedded libmpv

## Usage

```sh
cargo build --release
./target/release/marquee-gui           # the app: first run asks for your media folder
./target/release/marquee add ~/Videos  # or add folders from the CLI (--kind movies|tv|mixed)
./target/release/marquee folders       # list library folders (remove FOLDER to drop one)
./target/release/marquee scan          # scan library folders into the DB
./target/release/marquee match         # TMDB metadata + artwork for new/unmatched items only
./target/release/marquee sync          # scan + match
./target/release/marquee play "heat"   # play with mpv, resuming where you left off (--from-start)
./target/release/marquee watch         # sync, then re-sync whenever library folders change
./target/release/marquee fix movie "heat"              # list TMDB candidates
./target/release/marquee fix movie "heat" --tmdb 949   # re-match (also: --search QUERY --year Y)
./target/release/marquee refresh       # re-fetch ongoing shows (or: refresh "Title", refresh --all)
./target/release/marquee match --retry-failed
./target/release/marquee list          # movies + shows (DB only, no disk walk)
./target/release/marquee list episodes
./target/release/marquee list unknown  # files the parser couldn't identify
./target/release/marquee list unmatched # items TMDB matching couldn't resolve
./target/release/marquee stats
```

Library folders live in `~/.config/marquee/config.toml` (created on first run;
see `config.example.toml`). The app's **Folders** button and `marquee add/remove`
edit only the `[[library]]` blocks, keeping your other settings and comments.
Removing a folder hides its items; watch progress stays in the DB and comes back
if the folder is added again. Folders can't overlap (one inside another).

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
  and explicit `refresh`. Matched movies are fetched once more only if a newer
  version adds fields (credits etc.), and once for OMDb scores if a key is set.
- Movie details come in one TMDB request (`append_to_response=credits,release_dates,keywords`):
  age rating for the language's country (else US), directors, writers, studios,
  top 20 cast, original language, and keywords (shown as tags).
- Rotten Tomatoes, IMDb and Metacritic scores come from OMDb (TMDB doesn't have
  them): set `omdb_api_key` (free key, 1,000 requests a day). One request per movie,
  once. A refused key or quota stops OMDb for the rest of that sync.
- Quality: the first time a movie page opens, `ffprobe` (from ffmpeg) reads each
  file's resolution, HDR, video and audio codec and channels, stored per file. The
  release name ("BluRay", "WEB-DL", "Atmos"…) fills in the source and anything
  ffprobe can't say, or everything if ffprobe isn't installed.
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
- **Settings** (top bar, or `Ctrl+,`) covers everything in `config.toml`:
  library folders and scanning, TMDB key (with a "Test key" button), language,
  thumbnails and request limit, player mode, mpv program and options, database
  location, plus "Retry failed matches", "Refresh show info" and the file
  locations. Saving rewrites only the changed lines (comments are kept) and
  applies at once; only a new database location needs a restart.
- **Choose media folder…** (top bar, and on an empty library) opens the folder
  browser; Settings > Library > Manage folders removes them. Configured folders
  that don't exist (like the samples) are replaced when you pick their parent.
  The browser is built in (works on any compositor, no portal needed); "System dialog…"
  uses zenity/kdialog when installed. The kind (movies / TV / both) is guessed
  from the folder name. The watcher restarts on the new set and a sync runs.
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

## Watching, fixing, finding

- **Watcher**: inotify on every folder under the library roots (new folders are
  picked up as they appear; excluded folders are skipped). Only video files and
  folders count, not sidecars or subtitles. Events are collapsed until 3 s of quiet
  (at most 30 s during a long copy), then the normal incremental sync runs. On by
  default in the GUI (`watch = false` to disable); `marquee watch` for headless use.
  inotify can't see changes made by other machines on NFS/SMB mounts — press Sync.
- **Fix match**: "Fix match…" / "Identify…" on a detail page (or `marquee fix`)
  searches TMDB by title + year, or takes a `tmdb:ID` / themoviedb.org link. Choosing
  a result fetches everything first and only then replaces the old match in one
  transaction, dropping the wrong art and episode titles. The item is marked
  `manual` and never auto-matched again. If the library already has that TMDB
  entry, the two are merged (files and watch state move over).
- **Search / filter**: `/` or Ctrl+F focuses search; Esc clears it. Matches word
  prefixes of the title, original title and year, ignoring case, punctuation and
  accents ("leon" finds "Léon"). Filters: unwatched / in progress / watched /
  favorites / unmatched, genre, age rating, a tag (click one on a movie page); sort
  by title, newest, recently added, rating, Rotten Tomatoes. Search also matches
  directors and the main cast; clicking a name on a movie page searches for it.
  Everything runs in memory on the loaded rows, so it never touches the DB.
- **Favorites**: the heart button on a movie or show page; favorites get a heart on
  their poster and a filter of their own.
- **Playlists** (movies): "Add to playlist" on a movie page, or the Playlists tab.
  Reorder, rename, delete; "Play all" plays them in order, starting each movie only
  if the one before was watched to the end, so stopping early ends the playlist.

## Embedded player

- The GUI plays inside its own window through libmpv's OpenGL render API.
  libmpv is loaded with `dlopen` on the first Play, so startup and memory are
  unchanged until then and building needs no mpv headers. Without libmpv
  (`libmpv.so.2`, shipped with mpv), `player = "auto"` falls back to spawning mpv.
  `player = "external"` always spawns mpv; the CLI always does.
- mpv renders into an offscreen framebuffer only when it has a new frame, and egui
  copies that into the window with the controls drawn on top. While paused nothing
  repaints.
- Your `~/.config/mpv/mpv.conf` applies (languages, hwdec, profiles); its scripts
  and OSC don't, and marquee forces the few options it relies on (`vo=libmpv`,
  `keep-open=no`, `resume-playback=no`, no default key bindings).
  `mpv_args` apply too, as `--name=value`.
- Controls: click pauses, double-click toggles fullscreen; Space/K pause,
  ←/→ ±10 s (Shift ±60 s), ↑/↓ volume, M mute, S next subtitle, F fullscreen,
  Esc leaves fullscreen and then stops. Audio/subtitle menus list embedded and
  external tracks. Subtitles move up while the controls are visible.
- Progress tracking is the same `Tracker` as the external player: saved every
  10 s, at the end of the file (≥ 90 % or EOF marks watched) and when you stop.
  Closing the window mid-playback stops and saves first.
