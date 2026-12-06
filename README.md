# marquee

A lightweight local media library for Linux — a small, fast alternative to
Jellyfin/Plex for watching your own movies and shows on the machine they live on.

marquee scans your folders, recognises movies and TV episodes from
Jellyfin/Kodi-style names (and the messier names real downloads have), fetches
posters and details from TMDB **once**, keeps everything in a local SQLite
database, and plays files with mpv — embedded in its own window or in a separate
mpv window — remembering where you stopped.

**Core rule:** startup reads only the local database. The network is used only for
new or unmatched items; a background scan diffs disk against the database.

![The movie grid](docs/screenshots/movies.webp)

<table>
  <tr>
    <td><img src="docs/screenshots/movie.webp" alt="A movie's page"></td>
    <td><img src="docs/screenshots/show.webp" alt="A show's page with its episodes"></td>
  </tr>
  <tr>
    <td align="center">A movie</td>
    <td align="center">A show, with next-up and watched episodes</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/plugin-view.webp" alt="An &quot;Up next&quot; tab added by a plugin"></td>
    <td><img src="docs/screenshots/theme-amber.webp" alt="The Amber theme with a plugin filter"></td>
  </tr>
  <tr>
    <td align="center">A plugin view: an extra "Up next" tab</td>
    <td align="center">Plugin theme "Amber" and filter "Under 100 minutes"</td>
  </tr>
  <tr>
    <td colspan="2"><img src="docs/screenshots/theme-paper-settings.webp" alt="Settings, Plugins section, with the light Paper theme"></td>
  </tr>
  <tr>
    <td colspan="2" align="center">Settings → Plugins, with the light "Paper" theme</td>
  </tr>
</table>

<sub>The titles and artwork are made up for these screenshots; the plugin tabs,
filter and themes come from <a href="examples/plugins/collections"><code>examples/plugins/collections</code></a>.</sub>

## Features

- **Fast and small**: first frame in ~40 ms with thousands of movies, ~120 MB RSS,
  no background server, no browser. Idle = no CPU.
- **Folder scanning** that understands Jellyfin/Kodi layouts, scene release names,
  anime fansub names, season folders named after the show, multi-episode files,
  specials, `.nfo` sidecars and local artwork. See [docs/naming.md](docs/naming.md).
- **Metadata from TMDB**: posters, backdrops, overviews, genres, age rating,
  directors, writers, studios, cast, language, keywords (shown as tags), episode
  titles and stills. Optional **Rotten Tomatoes / IMDb / Metacritic** scores via OMDb.
- **File quality** read with `ffprobe` (resolution, HDR / Dolby Vision, codecs,
  audio channels) plus the release name (Blu-ray, WEB-DL, Atmos…).
- **Playback with mpv**: embedded libmpv player with its own controls, or external
  mpv. Resume points, watched flags, "next up" for shows.
- **Browse**: search titles, directors and cast; filter by watched state, favorites,
  genre, age rating, tag; sort by title, year, recently added, rating, Rotten Tomatoes.
- **Favorites and playlists** ("Play all" continues only after a finished movie).
- **Folder watcher**: new files show up by themselves (inotify).
- **Fix match**: pick the right TMDB entry when automatic matching gets it wrong.
- **CLI** for everything headless: scan, match, list, play, fix, watch.
- **Lua plugins** (sandboxed, opt-in, with permissions you approve): react to
  scans and playback, add metadata sources, teach the scanner new naming schemes,
  tag items, add CLI commands, and add grid tabs, filters and themes to the app.
  See [docs/scripting.md](docs/scripting.md).
- **Settings screen** for every config option; the config file stays hand-editable.

## Status / roadmap

- [x] **M1** — workspace, config, scanner, filename parser, SQLite schema, CLI
- [x] **M2** — TMDB matching + image cache
- [x] **M3** — egui poster grid + detail view
- [x] **M4** — mpv launch + resume tracking
- [x] **M5** — file watcher, fix match, search/filter
- [x] **M6** — embedded libmpv; settings screen; movie details, favorites, playlists
- [x] **M7** — Lua plugins: event hooks, metadata providers, parser overrides, user
  tags, CLI commands ([docs/scripting.md](docs/scripting.md))
- [x] Plugin views, filters and themes in the app

## Install / build

marquee is Linux-only (it uses inotify and XDG paths) and is built from source.

**Requirements**

| What | Why | Arch / CachyOS | Debian / Ubuntu | Fedora |
|------|-----|----------------|-----------------|--------|
| Rust ≥ 1.95 (via [rustup](https://rustup.rs)) | build | `rustup` | `rustup` | `rustup` |
| C compiler, `pkg-config` | bundled SQLite and TLS crypto (rustls; no OpenSSL needed) | `base-devel` | `build-essential pkg-config` | `gcc pkg-config` |
| mpv (includes `libmpv.so.2`) | playback | `mpv` | `mpv libmpv2` | `mpv mpv-libs` |
| ffmpeg (`ffprobe`), optional | file quality | `ffmpeg` | `ffmpeg` | `ffmpeg` |

libmpv is loaded at runtime with `dlopen`, so building needs no mpv headers; without
it the app falls back to launching `mpv`. No system Lua is needed: Lua 5.4 is
compiled in for plugins (build with `--no-default-features` to leave plugin support
out).

```sh
git clone https://github.com/mattman575/marquee
cd marquee
cargo build --release
./target/release/marquee-gui     # the app; first run asks for your media folder
./target/release/marquee help    # the CLI
```

Copy the two binaries anywhere on your `PATH` if you like (`~/.local/bin`). The
Wayland app id is `marquee`.

## Configuration

The config file is `~/.config/marquee/config.toml`. It's created on first run with
comments; [`config.example.toml`](config.example.toml) shows every option. Everything
in it can also be changed in the app's **Settings** (`Ctrl+,`), which rewrites only
the lines you changed and keeps your comments.

```toml
tmdb_api_key = "your key"          # or set TMDB_API_KEY in the environment
# omdb_api_key = ""                 # optional: Rotten Tomatoes / IMDb / Metacritic scores
# language = "en-US"                # TMDB language (also picks the age-rating country)
# player = "auto"                   # auto | embedded | external
# mpv_args = ["--hwdec=auto"]

[[library]]
path = "~/Videos/Movies"
kind = "movies"                     # movies | tv | mixed

[[library]]
path = "/srv/media"                 # a folder with both, e.g. Movies/ and Shows/ inside
kind = "mixed"
```

Data lives in standard places: the database in `~/.local/share/marquee/library.db`,
resized artwork in `~/.cache/marquee/images/`. `marquee paths` prints them.

### TMDB API key

Posters, descriptions and episode info come from [The Movie Database](https://www.themoviedb.org).
A key is free:

1. Create an account at themoviedb.org.
2. Go to **Settings → API** and request a key (choose "Developer", personal use).
3. Paste the **API Key (v3)** — or the longer **API Read Access Token (v4)**, both
   work — into Settings → Metadata in the app (with a **Test key** button), or into
   `tmdb_api_key` in the config.

Without a key marquee still scans and plays everything; it just shows file names
instead of posters.

### OMDb key (optional)

TMDB has no Rotten Tomatoes scores. With a free [OMDb](https://www.omdbapi.com/apikey.aspx)
key (1,000 requests a day) set as `omdb_api_key`, marquee fetches Rotten Tomatoes,
IMDb and Metacritic scores once per movie.

## Naming your files

marquee is forgiving, but these layouts work best:

```
Movies/
  Inception (2010)/Inception (2010).mkv
  Heat (1995) [tmdbid-949]/Heat (1995) - 2160p.mkv     # a TMDB id tag skips the search
  The.Dark.Knight.2008.1080p.BluRay.x264-GRP.mkv       # scene names are fine too
Shows/
  Breaking Bad (2008)/Season 01/Breaking Bad - S01E01 - Pilot.mkv
  Attack on Titan/Attack on Titan Season 2/[Group] Attack on Titan - 26.mkv
  Friends/Season 10/Friends - 10x17-18 - The Last One.avi
  Doctor Who (2005)/Specials/Doctor Who - S00E01.mkv
```

The full list of what's understood (and what isn't) is in [docs/naming.md](docs/naming.md).
Files it can't place are listed by `marquee list unknown`; "Fix match…" corrects a
wrong TMDB match.

## CLI

```sh
marquee add ~/Videos [--kind movies|tv|mixed]   # add a library folder (kind guessed if omitted)
marquee folders                                 # list library folders
marquee remove ~/Videos                         # hide a folder's items (progress is kept)
marquee scan                                    # scan folders into the database
marquee match [--retry-failed]                  # TMDB metadata for new/unmatched items only
marquee sync                                    # scan + match
marquee watch                                   # sync, then re-sync when folders change
marquee play "heat" [--from-start]              # play with mpv, resuming where you left off
marquee fix movie "heat"                        # list TMDB candidates
marquee fix movie "heat" --tmdb 949             # re-match (also --search QUERY --year Y)
marquee refresh ["Title"] [--all]               # re-fetch ongoing shows
marquee list [movies|shows|episodes|unknown|unmatched]
marquee stats                                   # library counts
marquee paths                                   # config / database / cache locations
marquee plugins                                 # Lua plugins and their state
marquee plugins approve NAME [--yes]            # show what a plugin asks for, allow + enable it
marquee plugins enable|disable NAME
```

`list`, `stats` and `paths` read only the database. Every command takes
`--config PATH` and `--db PATH`. Enabled plugins can add commands of their own;
`marquee help` lists them.

## Plugins

Plugins are folders in `~/.config/marquee/plugins/` with a `plugin.toml` and an
`init.lua`. They are off until you approve them, and only get what they asked for
(network hosts, folders to read, watched/tag writes, CLI commands):

```sh
cp -r examples/plugins/hook-logger ~/.config/marquee/plugins/
marquee plugins approve hook-logger
```

Plugins run sandboxed (no `io`, no `os.execute`, time and memory limits) on their
own thread; a broken one is turned off and never stalls the app. Settings → Plugins
in the app lists them and picks a plugin theme. Try
[`examples/plugins/collections`](examples/plugins/collections) for views, filters and
two themes. The API is in [docs/scripting.md](docs/scripting.md), with
editor completion from [docs/marquee.d.lua](docs/marquee.d.lua).

## Using the app

- **Grid**: Movies / Shows / Playlists tabs. `/` or `Ctrl+F` searches, `Esc` clears
  or goes back (the mouse back button too). Cards show a watched check, a progress
  bar, an unwatched-episode count, or a heart for favorites.
- **Movie page**: play / resume / mark watched, favorite, add to playlist, scores,
  director / writers / studio / language / quality, cast and tags (click a name or
  tag to see matching movies), files, and "Fix match…".
- **Show page**: "next up", seasons, episodes with stills; click a still to play,
  right-click for more.
- **Player**: click pauses, double-click toggles fullscreen; Space/K pause, ←/→
  ±10 s (Shift ±60 s), ↑/↓ volume, M mute, S next subtitle, F fullscreen, Esc
  leaves fullscreen then stops. Audio and subtitle menus. Your `mpv.conf` applies.
- Progress is saved every 10 s and when you stop; ≥ 90 % (or the end of the file)
  marks an item watched. Watch state belongs to the movie/episode, not the file,
  so replacing a file keeps it.

## How it works

See [ARCHITECTURE.md](ARCHITECTURE.md): crate layout, data flow, database schema,
threading, and the network rules.

## Contributing

Bug reports, parser test cases for names marquee gets wrong, and pull requests are
welcome — see [CONTRIBUTING.md](CONTRIBUTING.md). Changes are listed in
[CHANGELOG.md](CHANGELOG.md).

## License

Dual-licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE),
at your option. Unless you state otherwise, any contribution you submit is
dual-licensed the same way, without additional terms.

marquee uses the TMDB API but is not endorsed or certified by TMDB.
