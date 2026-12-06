# Scripting and plugins (M7)

> **Status: implemented (plugin API 1).** This is both the design and the
> reference for plugin authors. Examples live in
> [`examples/plugins/`](../examples/plugins), and [`marquee.d.lua`](marquee.d.lua)
> gives editors completion for the whole API. Parts not built yet are marked
> *(later)*.

marquee embeds **Lua 5.4** (via the [`mlua`](https://crates.io/crates/mlua) crate,
with Lua compiled in — no system Lua needed). A plugin is a folder:

```
~/.config/marquee/plugins/
  anilist/
    plugin.toml      manifest: name, version, api_version, permissions
    init.lua         entry point, runs once at load
    util.lua         optional extra modules (require "util")
```

## Goals and non-goals

- Plugins can **react** (event hooks), **add metadata sources**, **fix naming**
  (parser overrides), **read the library** and make **limited writes** (watched
  flags, user tags), **add CLI commands**, and add **grid views, filters and themes**
  to the app.
- A broken or slow plugin **never** crashes marquee, blocks startup, or freezes the UI.
- Plugins are **sandboxed**: no `os.execute`, no `io`, no arbitrary file or network
  access. What they need, they declare; the user approves it once.
- Not a goal: plugins replacing the UI, running native code, or writing arbitrary
  SQL. Lua C modules can't be loaded.

## Manifest: `plugin.toml`

```toml
name = "anilist"                       # unique; [a-z0-9-]; must match the folder name
version = "0.2.0"                      # the plugin's own version (semver)
api_version = 1                        # marquee plugin API it was written for
author = "someone"
description = "Anime metadata from AniList instead of TMDB"
homepage = "https://example.org/marquee-anilist"   # optional

[permissions]                          # everything here needs the user's approval
network = ["graphql.anilist.co"]       # hosts it may reach (https only)
read = []                              # extra folders it may read (library folders are
                                       #   never readable by default either)
library_write = ["watched", "tags"]    # which limited writes it uses
commands = true                        # registers CLI commands
```

## Approval: `config.toml`

Plugins are **off until enabled**, and only get the permissions the user approved:

```toml
[plugins]
dir = "~/.config/marquee/plugins"      # default

[plugins.anilist]
enabled = true
approved = { network = ["graphql.anilist.co"], library_write = ["tags"] }
settings = { prefer_romaji = true }    # free-form; readable as marquee.settings
```

- If the manifest asks for something not in `approved`, the plugin is **not loaded**
  and `marquee plugins` / Settings → Plugins explain what's pending.
  `marquee plugins approve anilist` shows the request, asks, and copies it into the
  config (`--yes` skips the question). `marquee plugins enable|disable NAME`
  toggles an approved plugin. (An approval dialog in the GUI comes *later*; for now
  Settings → Plugins lists plugins and points to these commands.)
- Approval is checked on every start, so a plugin update that asks for *more*
  needs approval again.
- The plugin uses exactly what its manifest asks for, even if the config approves
  more.

## Versioning

- `api_version` is a single integer. marquee supports a range (initially `1..=1`).
  A plugin outside the range is not loaded, with a message saying which marquee
  version it needs.
- Additions (new functions, events, fields) do **not** bump it; plugins can check
  `marquee.has("http.post")`. Removing or changing behaviour does, and the old
  version stays supported for at least one minor release.
- Lua sees `marquee.api_version` (the API version the running marquee speaks, e.g.
  `1`) and `marquee.version` (the app version, e.g. `"0.2.0"`), so a plugin can
  adapt or bail out with a clear message:

  ```lua
  if marquee.api_version < 1 then error("needs marquee plugin API 1+") end
  ```

## Sandbox

Each plugin gets **its own Lua state** with:

- Libraries: `string`, `table`, `math`, `utf8`, `coroutine`, and a restricted `base`:
  - no `dofile`, no `loadfile`, no `print` (use `marquee.print` / `marquee.log`);
  - `collectgarbage` only accepts `"collect"`, `"count"` and `"step"`;
  - `load` accepts **text chunks only** (mode forced to `"t"`; precompiled bytecode
    can break out of the VM's safety checks), with the plugin's sandboxed
    environment as the default `env`;
  - `string.dump` is removed (so no bytecode can be produced either).
- `os` is replaced by `os.time`, `os.date`, `os.clock` only. No `io`, no `debug`,
  no `package.loadlib`, no C modules.
- `require "name"` is replaced by marquee's own loader: it resolves `name` (or
  `a.b` → `a/b.lua`) **only inside the plugin's own folder**, rejects `..`, absolute
  paths and symlinks leading outside it, and caches modules per plugin. `package.path`
  and `package.cpath` are not used.
- Limits: 64 MB of Lua memory per plugin; a hook (every 1000 instructions and on
  every function call, so `pcall` can't swallow it) enforces a **CPU time** limit
  per call: loading `init.lua` 1 s, event handlers 250 ms, parser calls 50 ms
  each, provider calls 2 s, listing a view 2 s, a filter over the whole library
  2 s (no network), CLI commands 5 min. Time spent waiting on the network
  is **not** counted: the Lua call is suspended while marquee does the request.
- Network only through `marquee.http`, only to approved hosts (redirects are
  checked too, at most 5), HTTPS only, response size cap (10 MB), no cookies, no
  `Cookie`/`Host` headers, no raw sockets. HTTP has **its own timeout**: 10 s per
  request by default (`timeout` option, max 60 s), and at most 120 s of total
  network wait per provider call (30 s per event handler, 5 s per parser call). A
  failed or timed-out request returns `nil, "timeout"` / `nil, "network error: …"`
  instead of raising; asking for a host that isn't approved raises.
- File reads only through `marquee.fs`, only inside approved `read` folders and the
  plugin's own folder (paths are resolved first, so symlinks can't lead out). Files
  over 10 MB can't be read. No writes except `marquee.storage`.
- `marquee.on`, `.provider`, `.parser` and `.command` only work while `init.lua`
  runs; everything is registered at load time.

## Failure handling

- Plugins load on a background thread **after** the library is on screen. A slow or
  failing load never delays startup.
- Every call into Lua is wrapped: an error or time-out is logged as
  `[plugin anilist] on item_added: init.lua:42: attempt to index nil` (warnings and
  errors to stderr and the GUI status line; everything to
  `~/.local/state/marquee/plugins.log`).
- A load error disables the plugin for the session. Runtime errors are counted:
  after **3 errors** (or 1 CPU time-out) the plugin is disabled until
  restart, and the GUI says so. Parser and provider failures fall back to the
  built-in parser / TMDB, so the library is never left half-done.
- All Lua runs on one **plugin host thread** (states are never shared between
  threads). The scanner, sync and UI talk to it through a queue: requests
  (parser and provider calls, commands) are answered before queued events, and
  every call has the CPU and network limits above, so an answer always comes; on
  any failure the built-in behaviour is used.
- Plugins load on that thread in the background. The scanner waits for loading
  (at most 30 s) only if a plugin is enabled, so plugin parsers apply to the first
  scan; events emitted before loading finishes are queued, not lost.

## The `marquee` API (Lua)

### Events — `marquee.on(event, fn)`

Fire-and-forget, delivered in order on the plugin thread; return values are ignored.
Events are queued, so a slow handler delays later events but never the scan, the
player or the UI (if the queue passes 10,000 events, the oldest
`playback_progress` events are dropped first).

| Event | Argument (table) | When |
|-------|------------------|------|
| `scan_complete` | `{ libraries = { {root, kind, added, updated, missing, unknown, skipped} }, duration_ms }` | after each scan (`skipped` is a reason, e.g. the folder is missing) |
| `item_added` | `{ items = { {kind = "movie"\|"show"\|"episode", id, title, year, path, show_id, show, season, episode}, … } }` | new library items were created; sent in **batches** (≤ 500 items, after each scan transaction commits). Episode fields are only set for episodes |
| `playback_start` | `{ kind = "movie"\|"episode", id, episode_ids, title, path, position }` | playback begins (embedded or external); `episode_ids` lists every episode of a multi-episode file |
| `playback_progress` | `{ kind, id, position, duration, paused, reason = "tick"\|"pause"\|"resume"\|"seek" }` | throttled: about every 10 s while playing (the save cadence), plus right away on pause/resume and after a seek |
| `playback_stop` | `{ kind, id, position, duration, finished }` | playback ends; progress is already saved |
| `watched` | `{ kind, id, watched }` | an item becomes watched / unwatched (by playback, by hand, or by a plugin) |

`item_added` batches can be **large**: the first scan of a library reports every
movie, show and episode in it (tens of thousands of items in batches of 500).
Handlers should be cheap per item. For bulk work (syncing with an online list,
rebuilding an index), use `scan_complete` and query `marquee.library` once.

```lua
marquee.on("item_added", function(e)
  for _, item in ipairs(e.items) do
    if item.kind == "movie" then marquee.log.debug("new movie: " .. item.title) end
  end
end)

marquee.on("watched", function(e)
  if e.watched then marquee.log.info("finished " .. e.kind .. " " .. e.id) end
end)
```

### Metadata providers — `marquee.provider{...}`

A provider can match items and supply their details instead of (or before) TMDB.

```lua
marquee.provider {
  name = "anilist",
  kinds = { "show" },            -- "movie" and/or "show"
  priority = 50,                 -- > 0: before TMDB; <= 0: only when TMDB finds nothing. Default 10
  -- optional: only consider queries this function accepts (same table as search gets)
  applies = function(q) return (q.path or ""):find("/Anime/") ~= nil end,

  search = function(q)           -- q = { kind, title, year, path, imdb_id } (year/path/imdb_id may be nil)
    -- return candidates, best first: { { id = "21", title = "...", year = 2013, score = 0.97 } }
  end,

  details = function(id, kind)   -- id from search (always a string)
    return {
      title = "...", original_title = "...", year = 2013, overview = "...", tagline = "...",
      genres = { "Action" }, rating = 8.5, tags = { "..." }, runtime = 24,   -- minutes
      certification = "TV-14", status = "Ended", release_date = "2013-04-07",
      poster_url = "https://...", fanart_url = "https://...",
      external_ids = { tmdb = 1429, imdb = "tt2560140" },   -- optional, lets TMDB fill gaps
      seasons = { { number = 1, episodes = { { number = 1, title = "...", air_date = "2013-04-07", overview = "..." } } } },
    }
  end,
}
```

- Order: for each unmatched item, providers whose `kinds` and `applies` match are
  tried by priority; the first confident `search` result (score ≥ 0.8; a missing
  score counts as 1) wins. TMDB is the built-in provider at priority 0. A provider
  error falls through to the next provider / TMDB.
- Results are stored with their source (`anilist 21`, in the `external_ids` table),
  so the item is never searched again, and later refreshes of a show ask the same
  provider. If `details` names a `tmdb_id`, TMDB fills in what the provider left
  empty (cast, artwork, episode stills).
- Provider names must be unique, and can't be `tmdb`, `imdb` or `local`.
- Artwork URLs go through the same download-and-resize image cache (the provider's
  approved `network` hosts must cover the image host).
- *(later)* "Fix match" still searches TMDB only.

### Parser overrides — `marquee.parser{...}`

For naming schemes the built-in parser doesn't know. Called **before** the
built-in parser, only for paths matching `pattern`, so scans stay fast: the
pattern is a **regular expression** ([regex-lite syntax](https://docs.rs/regex-lite),
e.g. `\d`, `(?i)`, no look-around) matched against the path relative to the
library folder, in Rust, before any Lua runs. (It is not a Lua pattern: Lua
patterns would have to run on the plugin thread for every file.)

```lua
marquee.parser {
  name = "daily-shows",
  pattern = [[\d{4}[.-]\d\d[.-]\d\d]],             -- e.g. Show/Show.2024.01.05.mkv
  parse = function(path, kind)                       -- path relative to the library folder;
                                                     -- kind = "movies" | "tv" | "mixed"
    local show, y, m, d = path:match("([^/]+)/[^/]*(%d%d%d%d)[%.%-](%d%d)[%.%-](%d%d)")
    if not show then return nil end                   -- nil = let the built-in parser try
    return { type = "episode", show = show, show_dir = show, season = tonumber(y),
             episodes = { tonumber(m .. d) }, title = nil }
    -- or { type = "movie", title = "...", year = 2001, tmdb_id = 949 },
    -- or { type = "unknown" } (list it as unrecognized), or { type = "ignore" } (skip the file)
  end,
}
```

Episode results take `show`, `season` (default 1), `episode = N` or
`episodes = { … }`, and optionally `title`, `year` (the show's), `tmdb_id` and
`show_dir`: the folder (relative, one of the path's parents) that holds the show,
so its episodes group under one show. If several plugin parsers match a path, the
first non-`nil` answer wins (plugins in folder-name order).

Changing which parser plugins are enabled (or their versions) re-parses the
library once, like a built-in parser update.

### Library — `marquee.library`

Read-only queries return plain tables (copies, never live rows):

```lua
marquee.library.movies { favorite = true, watched = false, tag = "heist" }  -- all filters optional
marquee.library.shows {}
marquee.library.episodes(show_id)          -- { {id, season, episode, title, watched, position} }
marquee.library.item("movie", id)          -- full details incl. files, cast, scores
marquee.library.watch_state("episode", id) -- { position, duration, watched, last_played }
marquee.library.search("heat")             -- same matching as the search box
marquee.library.tags("movie", id)          -- { "comfort", … } (user tags)
```

Limited writes (each needs `library_write` approval):

```lua
marquee.library.set_watched("movie", id, true)     -- "watched"
marquee.library.add_tag("movie", id, "comfort")    -- "tags": user tags, kept apart from
marquee.library.remove_tag("movie", id, "comfort") --        TMDB keywords
```

`set_watched` works on `"movie"` and `"episode"` and returns false if the item
doesn't exist; when the state really changes, every plugin gets a `watched` event.
Tags work on movies, shows and episodes (1–100 characters). No deletes, no
renames, no SQL. *(later)* a tag filter in the GUI grid.

### CLI commands — `marquee.command{...}`

```lua
marquee.command {
  name = "anilist-sync",
  help = "Push watched anime to AniList",
  run = function(args)                -- args = { "--dry-run", ... }
    marquee.print("done")              -- stdout; return a number for the exit code
  end,                                 -- (nothing/true = 0, false = 1)
}
```

Runs as `marquee anilist-sync [args]`. Needs the `commands` permission. Built-in
commands always win a name clash (the plugin's command is dropped, with a
warning); `marquee help` lists plugin commands under their plugin.

### Utilities

| Function | Notes |
|----------|-------|
| `marquee.log.debug/info/warn/error(...)` | prefixed with the plugin name; warn/error also reach stderr and the GUI status line |
| `marquee.print(...)` | a line on stdout (CLI commands); logged in the GUI |
| `marquee.http.get(url, {headers, timeout})`, `marquee.http.post(url, body, opts)` | returns `{status, headers, body}`, or `nil, err` on timeout/network error; approved hosts only; `timeout` in seconds (default 10, max 60) |
| `marquee.json.encode(v)`, `marquee.json.decode(s)` | JSON `null` decodes to `nil` |
| `marquee.fs.read(path)`, `marquee.fs.list(dir)` | approved folders only; relative paths are inside the plugin folder; `list` returns `{ {name, dir, size}, … }` sorted by name |
| `marquee.storage.get(key)`, `.set(key, value)` | per-plugin key/value store in the database: any JSON-able value, 64 KiB per value, 1 MiB per plugin; `set(key, nil)` deletes |
| `marquee.settings` | the `[plugins.<name>].settings` table from the config |
| `marquee.plugin.name/version/dir` | this plugin |
| `marquee.version`, `marquee.api_version`, `marquee.has(name)` | feature detection: `has("http.post")`, `has("library.add_tag")`, … |

A `marquee.d.lua` file with [LuaLS](https://luals.github.io) annotations ships in
`docs/` for editor completion.

### In the app — views, filters, themes

None of these need a permission. Like everything else, they are registered while
`init.lua` runs.

**Views** are extra tabs next to Movies / Shows / Playlists, each a poster grid of
the movies and shows a function returns, in its order:

```lua
marquee.view {
  name = "Up next",                 -- tab label, 1–40 characters
  icon = "»",                       -- optional, one character (see below)
  kind = "movie",                   -- what bare ids mean (default "movie")
  items = function()
    local out = {}
    for _, m in ipairs(marquee.library.movies { favorite = true, watched = false }) do
      out[#out + 1] = m             -- library rows carry kind and id
    end
    out[#out + 1] = { kind = "show", id = 12 }   -- or say it yourself
    out[#out + 1] = 42                            -- or a bare id of `kind`
    return out
  end,
}
```

- `items` runs on the plugin thread when the tab is opened and again whenever the
  library reloads (new files, watched changes); the old list stays on screen until
  the new one arrives. The tab also has a **Refresh** button. At most 10,000
  entries; ids that aren't in the library (or have no files) are skipped.
- An error shows on the tab (and counts toward the plugin's error limit).
- With many views or a narrow window, the tabs fold into one "Views" drop-down.
- The app's font has few symbols (`» • ◊ ∞` and similar, no emoji); an `icon` it
  can't draw is left out rather than shown as a box.

**Filters** are extra choices under "More filters" on the Movies or Shows tab, and
combine with search and the built-in filters:

```lua
marquee.filter {
  name = "Under 100 minutes",
  kind = "movie",                   -- or "show" (default "movie")
  test = function(m) return m.runtime ~= nil and m.runtime < 100 end,
}
```

- `test` gets every item once, as the same table `marquee.library.movies()` /
  `shows()` returns (movies: `id, title, year, favorite, watched, genres, rating,
  runtime, certification, keywords, language, rt_score, added_at, tags, source,
  tmdb_id`; shows: `id, title, year, favorite, genres, status, unwatched, tags,
  path, source, tmdb_id`). Anything but `nil`/`false` keeps the item.
- The whole pass runs on the plugin thread (2 s of Lua time for all items, no
  network), so typing in the search box stays instant: the app only keeps the ids
  that passed. It runs again after the library reloads.

**Themes** recolour the app. The user picks one in Settings → Plugins (saved as
`[plugins] theme = "Amber"` in the config):

```lua
marquee.theme {
  name = "Amber",                   -- unique; the first plugin (by folder name) keeps a name
  dark = true,                      -- dark (default) or light base
  accent = "#e5a00d",               -- buttons, selection, progress bars, badges
  background = "#15130f",           -- the page; buttons and fields are derived from it
  panel = "#1f1b15",                -- dialogs and menus
  text = "#e8e2d6",
  rounding = 8,                     -- corner radius in px, 0–24
}
```

Colours are `"#rrggbb"` or `"#rgb"`; an invalid one is an error at load. Anything
left out keeps marquee's own look. A theme is plain data: it keeps working even if
its plugin is later turned off for errors. If the chosen theme's plugin isn't
enabled, the app uses its own look.

*(later)* richer views (sorting/grouping controls, custom card text) and theme
fonts.

## How it fits into the code

```
crates/core/src/hooks.rs           Event enum + trait Hooks (no-op default): emit(event),
                                   parse_override(path, kind), parser_fingerprint()
crates/core/src/db/plugins.rs      what plugins read and write: library queries as JSON,
                                   user tags, plugin storage
crates/meta/src/provider.rs        trait MetadataProvider (search, details, image); TMDB
                                   stays built in, plugin providers are asked around it
crates/scripting/                  marquee-scripting: implements Hooks + MetadataProvider
  src/manifest.rs                  plugin.toml, api_version range, discovery + approval state
  src/sandbox.rs                   Lua state setup, stdlib allowlist, require, memory/time limits
  src/net.rs                       HTTPS client with the host allowlist
  src/api.rs                       the `marquee` table
  src/ui.rs                        views, filters and themes (checked at registration)
  src/convert.rs                   events/queries into Lua, provider/parser results out of it
  src/host.rs                      PluginHost: plugin thread, request/event queue, error counting
  tests/host.rs                    fixture plugins (good, erroring, looping, over-asking)
examples/plugins/
  hook-logger/                     logs every event (no permissions)
  anilist-provider/                metadata provider stub (network: graphql.anilist.co)
docs/marquee.d.lua                 LuaLS type stubs
```

`core` and `meta` only see the traits; without the scripting crate (or with no
plugins enabled) the hooks are no-ops costing a pointer check. The scripting crate
is a default Cargo feature of the `cli` and `gui` binaries, so it can be built
without (`--no-default-features`).

## What already-built code needs to change

| Area | Today | Change |
|------|-------|--------|
| **Config** | `Config` has `deny_unknown_fields` | add the `[plugins]` table, or older builds reject new configs and vice versa — needed before any plugin ships |
| **Matching** | TMDB is hard-wired: `tmdb_id` columns (UNIQUE), cache stems by TMDB id, `resolve_movie/show` | a provider trait; a new `external_ids(item, provider, id)` table and a `source` column; TMDB stays the default. Biggest change. |
| **Scanner** | `scan(conn, cfg)`; `find_or_create_*` return only an id | `scan` takes `&dyn Hooks` (parser override, events); `find_or_create_*` report whether a row was created, for `item_added` |
| **Playback** | progress handled by `Tracker`, used by external mpv (core) and the embedded player (gui) | `Tracker` emits start/progress/stop/watched through `Hooks`, so both players get events for free; "Mark watched" in the GUI emits too |
| **Tags** | only TMDB keywords (`movies.keywords`) | new `user_tags` table; grid tag filter covers both |
| **CLI** | `match` on built-in command names | unknown commands fall through to plugin commands |
| **GUI** | backend threads own all I/O | a plugin host thread alongside them; plugin errors shown in the status line and Settings |

All of these landed with M7 except the grid's user-tag filter *(later)*.

## Implementation order

M7 landed as separate commits, each leaving the app fully working:

1. **Provider refactor + migration** (its own commit): `005_external_ids.sql`
   (`external_ids(item_kind, item_id, provider, external_id)`, a `source` column on
   `movies`/`shows`, existing `tmdb_id`s copied in), the `MetadataProvider` trait in
   `meta` with TMDB as its first implementation, matching/fix-match going through it.
   No behaviour change; covered by the existing tests plus migration tests.
2. **Hooks in core**: `hooks.rs` (`Event`, `Hooks` with no-op defaults), wired into
   the scanner (batched `item_added`, `scan_complete`, parser override), the
   playback `Tracker` (start/progress/stop/watched) and the GUI's manual
   "mark watched"; the `[plugins]` config table; `user_tags` table.
3. **`crates/scripting`**: manifest + approval, sandbox, plugin host thread, the Lua
   API, `marquee plugins` CLI, example plugins, `docs/marquee.d.lua`; then GUI
   surfacing (status line, Settings → Plugins).

## Example plugins

`examples/plugins/hook-logger/plugin.toml`:

```toml
name = "hook-logger"
version = "1.0.0"
api_version = 1
author = "marquee"
description = "Logs every marquee event — a starting point for your own plugin"
```

`examples/plugins/hook-logger/init.lua`:

```lua
for _, event in ipairs { "scan_complete", "item_added", "playback_start",
                         "playback_progress", "playback_stop", "watched" } do
  marquee.on(event, function(e)
    marquee.log.info(event .. " " .. marquee.json.encode(e))
  end)
end
```

`examples/plugins/anilist-provider/` registers a `marquee.provider` for shows under
an `Anime` folder that queries `https://graphql.anilist.co`: search by title (scored
against the English and romaji titles and the year), details by id (overview,
genres, tags, score, cover and banner art, and episode titles where AniList has
them). A provider that knows the TMDB id would return it as `tmdb_id` so TMDB fills
in cast and episode stills; AniList doesn't, so this one stands alone.

To try one, copy its folder into `~/.config/marquee/plugins/` and run
`marquee plugins approve <name>`.
