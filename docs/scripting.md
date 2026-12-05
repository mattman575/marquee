# Scripting and plugins (M7) — design proposal

> **Status: proposal, not implemented.** This describes the planned plugin API so
> it can be reviewed before any code is written. Names may still change until
> `api_version = 1` ships.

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
  flags, user tags), and **add CLI commands**. Later: GUI views, filters, themes.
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
  and `marquee plugins` / the GUI explain what's pending.
  `marquee plugins approve anilist` copies the manifest's request into the config
  (after showing it); the GUI gets the same as a dialog.
- A plugin whose `version` changes and asks for *more* needs approval again.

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
  - no `dofile`, no `loadfile`;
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
- Limits: 64 MB of Lua memory per plugin; an instruction-count hook enforces a
  **CPU time** limit per call (event hooks 250 ms, parser calls 50 ms each, provider
  calls 2 s). Time spent waiting on the network is **not** counted: the Lua call
  is suspended while marquee does the request.
- Network only through `marquee.http`, only to approved hosts, HTTPS only, response
  size cap (10 MB), no cookies, no raw sockets. HTTP has **its own timeout**:
  10 s per request by default (`timeout` option, max 60 s), and at most 120 s of
  total network wait per provider call. A timed-out request returns
  `nil, "timeout"` to Lua instead of raising.
- File reads only through `marquee.fs`, only inside approved `read` folders and the
  plugin's own folder. No writes except `marquee.storage`.

## Failure handling

- Plugins load on a background thread **after** the library is on screen. A slow or
  failing load never delays startup.
- Every call into Lua is wrapped: an error or time-out is logged as
  `[plugin anilist] on_item_added: init.lua:42: attempt to index nil` (to stderr,
  the GUI status line, and `~/.local/state/marquee/plugins.log`).
- A load error disables the plugin for the session. Runtime errors are counted:
  after **3 errors** (or 1 CPU time-out) the plugin is disabled until
  restart, and the GUI says so. Parser and provider failures fall back to the
  built-in parser / TMDB, so the library is never left half-done.
- All Lua runs on one **plugin host thread** (states are never shared between
  threads). The scanner, sync and UI talk to it over channels with deadlines; if the
  host doesn't answer in time, the built-in behaviour is used.

## The `marquee` API (Lua)

### Events — `marquee.on(event, fn)`

Fire-and-forget, delivered in order on the plugin thread; return values are ignored.
Events are queued, so a slow handler delays later events but never the scan, the
player or the UI (if the queue passes 10,000 events, the oldest
`playback_progress` events are dropped first).

| Event | Argument (table) | When |
|-------|------------------|------|
| `scan_complete` | `{ libraries = { {root, kind, added, updated, missing, unknown} }, duration_ms }` | after each scan |
| `item_added` | `{ items = { {kind = "movie"\|"show"\|"episode", id, title, year, path}, … } }` | new library items were created; sent in **batches** (one per scan transaction, ≤ 500 items) |
| `playback_start` | `{ kind, id, title, path, position }` | playback begins (embedded or external) |
| `playback_progress` | `{ kind, id, position, duration, paused, reason = "tick"\|"pause"\|"resume"\|"seek" }` | throttled: about every 10 s while playing (the save cadence), plus right away on pause/resume and after a seek |
| `playback_stop` | `{ kind, id, position, duration, finished }` | playback ends; progress is already saved |
| `watched` | `{ kind, id, watched }` | an item becomes watched / unwatched (by playback or by hand) |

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
  priority = 50,                 -- higher runs first; TMDB is 0
  -- optional: only consider items this function accepts
  applies = function(item) return item.path:find("/Anime/") ~= nil end,

  search = function(q)           -- q = { title, year, kind }
    -- return candidates, best first: { { id = "21", title = "...", year = 2013, score = 0.97 } }
  end,

  details = function(id, kind)   -- id from search
    return {
      title = "...", original_title = "...", year = 2013, overview = "...",
      genres = { "Action" }, rating = 8.5, tags = { "..." },
      poster_url = "https://...", fanart_url = "https://...",
      external_ids = { tmdb = 1429, imdb = "tt2560140" },   -- optional, lets TMDB fill gaps
      seasons = { { number = 1, episodes = { { number = 1, title = "...", air_date = "2013-04-07", overview = "..." } } } },
    }
  end,
}
```

- Order: for each unmatched item, providers whose `kinds` and `applies` match are
  tried by priority; the first confident `search` result (score ≥ 0.8, or the user's
  pick in "Fix match") wins. TMDB is the built-in provider at priority 0.
- Results are stored with their source (`anilist:21`), so the item is never
  searched again; "Fix match" lists candidates from every provider.
- Artwork URLs go through the same download-and-resize image cache (the provider's
  approved `network` hosts must cover the image host).

### Parser overrides — `marquee.parser{...}`

For naming schemes the built-in parser doesn't know. Called **before** the
built-in parser, only for paths matching `pattern` (a Lua pattern, checked in Rust
cheaply first), so scans stay fast.

```lua
marquee.parser {
  name = "daily-shows",
  pattern = "%d%d%d%d[%.%-]%d%d[%.%-]%d%d",       -- e.g. Show.2024.01.05.mkv
  parse = function(path, kind)                       -- path relative to the library folder
    local show, y, m, d = path:match("([^/]+)/[^/]*(%d%d%d%d)[%.%-](%d%d)[%.%-](%d%d)")
    if not show then return nil end                   -- nil = let the built-in parser try
    return { type = "episode", show = show, season = tonumber(y),
             episodes = { tonumber(m .. d) }, title = nil }
    -- or { type = "movie", title = "...", year = 2001 }, or { type = "ignore" }
  end,
}
```

Changing a parser plugin (or its version) re-parses the library once, like a
built-in parser update.

### Library — `marquee.library`

Read-only queries return plain tables (copies, never live rows):

```lua
marquee.library.movies { favorite = true, watched = false, tag = "heist" }  -- all filters optional
marquee.library.shows {}
marquee.library.episodes(show_id)          -- { {id, season, episode, title, watched, position} }
marquee.library.item("movie", id)          -- full details incl. files, cast, scores
marquee.library.watch_state("episode", id) -- { position, duration, watched, last_played }
marquee.library.search("heat")             -- same matching as the search box
```

Limited writes (each needs `library_write` approval):

```lua
marquee.library.set_watched("movie", id, true)     -- "watched"
marquee.library.add_tag("movie", id, "comfort")    -- "tags": user tags, kept apart from
marquee.library.remove_tag("movie", id, "comfort") --        TMDB keywords; filterable in the GUI
```

No deletes, no renames, no SQL.

### CLI commands — `marquee.command{...}`

```lua
marquee.command {
  name = "anilist-sync",
  help = "Push watched anime to AniList",
  run = function(args)                -- args = { "--dry-run", ... }
    marquee.print("done")              -- stdout; return a number for the exit code
  end,
}
```

Runs as `marquee anilist-sync [args]`. Built-in commands always win a name clash;
`marquee help` lists plugin commands under their plugin.

### Utilities

| Function | Notes |
|----------|-------|
| `marquee.log.debug/info/warn/error(msg)` | prefixed with the plugin name |
| `marquee.http.get(url, {headers, timeout})`, `marquee.http.post(url, body, opts)` | returns `{status, headers, body}`, or `nil, err` on timeout/network error; approved hosts only; `timeout` in seconds (default 10, max 60) |
| `marquee.json.encode(v)`, `marquee.json.decode(s)` | |
| `marquee.fs.read(path)`, `marquee.fs.list(dir)` | approved folders only |
| `marquee.storage.get(key)`, `.set(key, value)` | small per-plugin key/value store, kept in the database |
| `marquee.settings` | the `[plugins.<name>].settings` table from the config |
| `marquee.version`, `marquee.api_version`, `marquee.has(name)` | feature detection |

A `marquee.d.lua` file with [LuaLS](https://luals.github.io) annotations ships in
`docs/` for editor completion.

### Later (GUI milestone)

- `marquee.view{ name, icon, items = function() ... end }` — a sidebar entry
  showing a filtered/sorted set of items.
- `marquee.filter{ name, test = function(item) ... end }` — extra grid filters.
- `marquee.theme{ accent = "#e5a00d", dark = true, ... }` — colours and spacing.

## How it fits into the code

```
crates/core/src/hooks.rs      NEW  Event enum + trait Hooks (no-op default):
                                   emit(event), parse_override(path, kind) -> Option<Parsed>
crates/meta/src/provider.rs   NEW  trait MetadataProvider (search, details); TMDB becomes
                                   the built-in implementation
crates/scripting/             NEW  marquee-scripting: implements Hooks + MetadataProvider
  src/lib.rs                       PluginHost: discover, check manifest/approval, start thread
  src/manifest.rs                  plugin.toml, api_version range
  src/sandbox.rs                   Lua state setup, stdlib allowlist, memory/time limits
  src/host.rs                      plugin thread, channels with deadlines, error counting
  src/api/{events,providers,parsers,library,commands,http,fs,storage,log,json}.rs
  tests/                           fixture plugins (good, erroring, looping, over-asking)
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

None of these are needed for the current milestone, and none break existing
behaviour; the config one should land first so the file format is settled.

## Implementation order

M7 lands as separate commits/PRs, each leaving the app fully working:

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

## Example plugins (to ship with M7)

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
an `Anime` folder that queries `https://graphql.anilist.co` (search by title, details
by id, cover art), with TMDB filling in what AniList lacks via `external_ids`.
