# marquee

A lightweight local media library for Linux: scans your folders, identifies
movies and TV episodes from Jellyfin/Kodi-style names and sidecars, caches
everything in SQLite, and (later milestones) fetches TMDB metadata once and
plays files with mpv.

**Core rule:** startup reads only the local DB. The network is hit only for
new/unmatched items; a background scan diffs disk vs DB.

## Status

- [x] M1 — workspace, config, scanner, filename parser, SQLite schema, CLI
- [ ] M2 — TMDB matching + image cache
- [ ] M3 — egui poster grid + detail view
- [ ] M4 — mpv launch + resume tracking
- [ ] M5 — file watcher, fix match, search/filter
- [ ] M6 — embedded libmpv

## Usage

```sh
cargo build --release
./target/release/marquee scan          # first run writes ~/.config/marquee/config.toml
./target/release/marquee list          # movies + shows (DB only, no disk walk)
./target/release/marquee list episodes
./target/release/marquee list unknown  # files the parser couldn't identify
./target/release/marquee stats
```

See `config.example.toml` for the config format.

## Layout

```
crates/core   library: config, db (schema + migrations + queries), parse, sidecar, scanner
crates/cli    `marquee` binary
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
