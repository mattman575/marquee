---@meta marquee
-- Type stubs for marquee's plugin API (plugin API 1), for editor completion with
-- LuaLS (lua-language-server). Point `workspace.library` at this file, e.g. in
-- your plugin folder's .luarc.json:
--   { "runtime.version": "Lua 5.4", "workspace.library": ["/path/to/marquee/docs/marquee.d.lua"] }
-- The API itself is described in docs/scripting.md.

---@alias marquee.ItemKind "movie"|"show"|"episode"
---@alias marquee.LibraryKind "movies"|"tv"|"mixed"

---@class marquee.LibrarySummary
---@field root string
---@field kind marquee.LibraryKind
---@field added integer
---@field updated integer
---@field missing integer
---@field unknown integer
---@field skipped string?  why the folder was skipped (e.g. it's missing)

---@class marquee.ScanComplete
---@field libraries marquee.LibrarySummary[]
---@field duration_ms integer

---@class marquee.AddedItem
---@field kind marquee.ItemKind
---@field id integer
---@field title string
---@field year integer?
---@field path string?
---@field show_id integer?  episodes only
---@field show string?      episodes only
---@field season integer?   episodes only
---@field episode integer?  episodes only

---@class marquee.ItemAdded
---@field items marquee.AddedItem[]  up to 500 per event

---@class marquee.PlaybackStart
---@field kind "movie"|"episode"
---@field id integer
---@field episode_ids integer[]  every episode in the file (multi-episode files)
---@field title string
---@field path string
---@field position number  seconds

---@class marquee.PlaybackProgress
---@field kind "movie"|"episode"
---@field id integer
---@field position number
---@field duration number?
---@field paused boolean
---@field reason "tick"|"pause"|"resume"|"seek"

---@class marquee.PlaybackStop
---@field kind "movie"|"episode"
---@field id integer
---@field position number
---@field duration number?
---@field finished boolean  it counted as watched

---@class marquee.Watched
---@field kind "movie"|"episode"
---@field id integer
---@field watched boolean

---@class marquee.Query
---@field kind "movie"|"show"
---@field title string
---@field year integer?
---@field path string?     the file (movies) or show folder
---@field imdb_id string?  from a .nfo

---@class marquee.Candidate
---@field id string|integer
---@field title string?
---@field year integer?
---@field score number?  0..1; ≥ 0.8 counts as a match; default 1

---@class marquee.EpisodeDetails
---@field number integer
---@field title string?
---@field overview string?
---@field air_date string?  "YYYY-MM-DD"
---@field runtime integer?  minutes
---@field still_url string?

---@class marquee.SeasonDetails
---@field number integer
---@field title string?
---@field overview string?
---@field air_date string?
---@field poster_url string?
---@field episodes marquee.EpisodeDetails[]?

---@class marquee.Details
---@field title string?
---@field original_title string?
---@field year integer?
---@field overview string?
---@field tagline string?
---@field genres string[]?
---@field rating number?  0..10
---@field tags string[]?
---@field runtime integer?  minutes
---@field certification string?
---@field status string?
---@field release_date string?
---@field poster_url string?
---@field fanart_url string?
---@field tmdb_id integer?  lets TMDB fill in what's missing
---@field imdb_id string?
---@field external_ids table<string, string|integer>?  { tmdb = 1429, imdb = "tt…" }
---@field seasons marquee.SeasonDetails[]?

---@class marquee.ProviderDef
---@field name string  lowercase letters, digits, '-'; not tmdb/imdb/local
---@field kinds ("movie"|"show")[]?  default both
---@field priority integer?  > 0 before TMDB, <= 0 only when TMDB finds nothing; default 10
---@field applies (fun(q: marquee.Query): boolean)?
---@field search fun(q: marquee.Query): marquee.Candidate[]?
---@field details fun(id: string, kind: "movie"|"show"): marquee.Details

---@class marquee.ParseResult
---@field type "movie"|"episode"|"unknown"|"ignore"
---@field title string?     movie title, or episode title
---@field year integer?     movie year, or the show's
---@field tmdb_id integer?  movie, or the show's
---@field show string?
---@field show_dir string?  relative folder holding the show (a parent of the path)
---@field season integer?   default 1
---@field episode integer?
---@field episodes integer[]?

---@class marquee.ParserDef
---@field name string
---@field pattern string  a regular expression (regex-lite syntax), matched against the relative path
---@field parse fun(path: string, kind: marquee.LibraryKind): marquee.ParseResult?

---@class marquee.CommandDef
---@field name string  `marquee <name>`; built-in commands win clashes
---@field help string?
---@field run fun(args: string[]): integer|boolean|nil  exit code (nil/true = 0, false = 1)

---@class marquee.ViewEntry
---@field kind "movie"|"show"
---@field id integer

---@class marquee.ViewDef
---@field name string  tab label, 1–40 characters
---@field icon string?  one character; left out if the app's font can't draw it
---@field kind ("movie"|"show")?  what bare ids in the result mean; default "movie"
---@field items fun(): (marquee.ViewEntry|integer|table)[]  library rows work as entries

---@class marquee.FilterDef
---@field name string  1–40 characters
---@field kind ("movie"|"show")?  which tab it filters; default "movie"
---@field test fun(item: table): any  item = a row as library.movies()/shows() returns; truthy keeps it

---@class marquee.ThemeDef
---@field name string  unique; picked in Settings > Plugins
---@field dark boolean?  dark (default) or light base
---@field accent string?  "#rrggbb" or "#rgb"
---@field background string?
---@field panel string?  dialogs and menus
---@field text string?
---@field rounding number?  corner radius in px, 0–24

---@class marquee.Response
---@field status integer
---@field headers table<string, string>  lower-case names
---@field body string

---@class marquee.HttpOptions
---@field headers table<string, string>?
---@field timeout number?  seconds; default 10, max 60

---@class marquee.DirEntry
---@field name string
---@field dir boolean
---@field size integer

---@class marquee.MovieFilter
---@field favorite boolean?
---@field watched boolean?
---@field tag string?
---@field genre string?
---@field limit integer?

---@class marquee.ShowFilter
---@field favorite boolean?
---@field limit integer?

---@class marquee.Log
local Log = {}
---@param ... any
function Log.debug(...) end
---@param ... any
function Log.info(...) end
---@param ... any
function Log.warn(...) end
---@param ... any
function Log.error(...) end

---@class marquee.Http
local Http = {}
--- Returns the response, or `nil, error` ("timeout", "network error: …").
---@param url string  https:// to an approved host
---@param opts marquee.HttpOptions?
---@return marquee.Response? response
---@return string? error
function Http.get(url, opts) end
---@param url string
---@param body string
---@param opts marquee.HttpOptions?
---@return marquee.Response? response
---@return string? error
function Http.post(url, body, opts) end

---@class marquee.Json
local Json = {}
---@param value any
---@return string
function Json.encode(value) end
---@param text string
---@return any
function Json.decode(text) end

---@class marquee.Fs
local Fs = {}
--- Read a file inside the plugin folder or an approved `read` folder (≤ 10 MB).
---@param path string  relative paths are inside the plugin folder
---@return string
function Fs.read(path) end
---@param path string
---@return marquee.DirEntry[]
function Fs.list(path) end

---@class marquee.Storage
local Storage = {}
---@param key string
---@return any
function Storage.get(key) end
--- Any JSON-able value (≤ 64 KiB; 1 MiB per plugin). `nil` deletes.
---@param key string
---@param value any
function Storage.set(key, value) end

---@class marquee.Library
local Library = {}
---@param filter marquee.MovieFilter?
---@return table[]
function Library.movies(filter) end
---@param filter marquee.ShowFilter?
---@return table[]
function Library.shows(filter) end
---@param show_id integer
---@return table[]
function Library.episodes(show_id) end
---@param kind marquee.ItemKind
---@param id integer
---@return table?
function Library.item(kind, id) end
---@param kind "movie"|"episode"
---@param id integer
---@return table?
function Library.watch_state(kind, id) end
---@param query string
---@return table[]
function Library.search(query) end
---@param kind marquee.ItemKind
---@param id integer
---@return string[]
function Library.tags(kind, id) end
--- Needs library_write = ["watched"]. False if the item doesn't exist.
---@param kind "movie"|"episode"
---@param id integer
---@param watched boolean
---@return boolean
function Library.set_watched(kind, id, watched) end
--- Needs library_write = ["tags"]. False if the item doesn't exist.
---@param kind marquee.ItemKind
---@param id integer
---@param tag string
---@return boolean
function Library.add_tag(kind, id, tag) end
--- Needs library_write = ["tags"]. True if the tag was there.
---@param kind marquee.ItemKind
---@param id integer
---@param tag string
---@return boolean
function Library.remove_tag(kind, id, tag) end

---@class marquee.Plugin
---@field name string
---@field version string
---@field dir string

---@class marquee
---@field version string      the app version, e.g. "0.1.0"
---@field api_version integer the plugin API version, e.g. 1
---@field plugin marquee.Plugin
---@field settings table      [plugins.<name>.settings] from config.toml
---@field log marquee.Log
---@field http marquee.Http
---@field json marquee.Json
---@field fs marquee.Fs
---@field storage marquee.Storage
---@field library marquee.Library
marquee = {}

---@overload fun(event: "scan_complete", handler: fun(e: marquee.ScanComplete))
---@overload fun(event: "item_added", handler: fun(e: marquee.ItemAdded))
---@overload fun(event: "playback_start", handler: fun(e: marquee.PlaybackStart))
---@overload fun(event: "playback_progress", handler: fun(e: marquee.PlaybackProgress))
---@overload fun(event: "playback_stop", handler: fun(e: marquee.PlaybackStop))
---@overload fun(event: "watched", handler: fun(e: marquee.Watched))
---@param event string
---@param handler fun(e: table)
function marquee.on(event, handler) end

---@param def marquee.ProviderDef
function marquee.provider(def) end

---@param def marquee.ParserDef
function marquee.parser(def) end

--- An extra grid tab in the app.
---@param def marquee.ViewDef
function marquee.view(def) end

--- An extra choice under "More filters" on the Movies or Shows tab.
---@param def marquee.FilterDef
function marquee.filter(def) end

--- A colour theme for the app.
---@param def marquee.ThemeDef
function marquee.theme(def) end

--- Needs `commands = true`.
---@param def marquee.CommandDef
function marquee.command(def) end

--- A line on stdout (CLI); logged in the app.
---@param ... any
function marquee.print(...) end

--- Feature detection: "http.post", "library.add_tag", …
---@param name string
---@return boolean
function marquee.has(name) end
