//! The `marquee` table each plugin sees. See `docs/scripting.md`.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use marquee_core::config::{Permissions, valid_plugin_name};
use marquee_core::db::plugins::{self, MovieFilter};
use marquee_core::db::watch;
use marquee_meta::provider::ItemKind;
use mlua::{Function, Lua, MultiValue, Table, Value};
use regex_lite::Regex;
use serde_json::Value as Json;

use crate::convert::{self, EVENTS, from_lua, to_lua};
use crate::host::{Level, Services};
use crate::manifest::API_VERSION;
use crate::net::NetPolicy;
use crate::sandbox::Budget;
use crate::ui::{self, FilterDef, Theme, ViewDef};

/// What `marquee.has(name)` knows about.
pub const FEATURES: &[&str] = &[
    "on",
    "provider",
    "parser",
    "command",
    "view",
    "filter",
    "theme",
    "log",
    "print",
    "http.get",
    "http.post",
    "json.encode",
    "json.decode",
    "fs.read",
    "fs.list",
    "storage.get",
    "storage.set",
    "settings",
    "library.movies",
    "library.shows",
    "library.episodes",
    "library.item",
    "library.watch_state",
    "library.search",
    "library.tags",
    "library.set_watched",
    "library.add_tag",
    "library.remove_tag",
];

/// A registered metadata provider.
pub struct ProviderDef {
    pub name: String,
    pub kinds: Vec<ItemKind>,
    pub priority: i32,
    pub applies: Option<Function>,
    pub search: Function,
    pub details: Function,
}

/// A registered filename parser.
pub struct ParserDef {
    pub name: String,
    pub pattern: Regex,
    pub parse: Function,
}

/// A registered CLI command.
pub struct CommandDef {
    pub name: String,
    pub help: String,
    pub run: Function,
}

/// What a plugin registered while loading.
#[derive(Default)]
pub struct Registry {
    pub handlers: Vec<(String, Function)>,
    pub providers: Vec<ProviderDef>,
    pub parsers: Vec<ParserDef>,
    pub commands: Vec<CommandDef>,
    pub views: Vec<ViewDef>,
    pub filters: Vec<FilterDef>,
    pub themes: Vec<Theme>,
}

/// One plugin's view of the world (stored in its Lua state).
pub struct PluginCtx {
    pub name: String,
    pub version: String,
    pub dir: PathBuf,
    /// What the manifest asks for (and the config granted).
    pub perms: Permissions,
    /// Folders `marquee.fs` may read (canonical): the plugin's own + approved ones.
    pub read_roots: Vec<PathBuf>,
    pub net: NetPolicy,
    pub settings: Json,
    pub services: Rc<Services>,
    pub loading: Cell<bool>,
    pub registry: RefCell<Registry>,
    pub budget: Rc<Budget>,
}

impl PluginCtx {
    fn log(&self, level: Level, msg: &str) {
        self.services.log(&self.name, level, msg);
    }

    fn need_write(&self, what: &str) -> mlua::Result<()> {
        if self.perms.library_write.iter().any(|w| w == what) {
            Ok(())
        } else {
            Err(mlua::Error::runtime(format!(
                "permission '{what}' not granted: add library_write = [\"{what}\"] to [permissions] in plugin.toml"
            )))
        }
    }

    fn registering(&self, what: &str) -> mlua::Result<()> {
        if self.loading.get() {
            Ok(())
        } else {
            Err(mlua::Error::runtime(format!("marquee.{what} can only be called while the plugin loads (in init.lua)")))
        }
    }
}

fn ctx(lua: &Lua) -> Rc<PluginCtx> {
    Rc::clone(&lua.app_data_ref::<Rc<PluginCtx>>().expect("plugin context"))
}

fn rt(msg: impl Into<String>) -> mlua::Error {
    mlua::Error::runtime(msg.into())
}

/// Lua values -> one string, like `print` does.
fn join(args: MultiValue) -> mlua::Result<String> {
    let parts: Vec<String> = args.into_iter().map(|v| v.to_string()).collect::<mlua::Result<_>>()?;
    Ok(parts.join(" "))
}

fn kind_arg(kind: &str) -> mlua::Result<&'static str> {
    match kind {
        "movie" => Ok("movie"),
        "show" => Ok("show"),
        "episode" => Ok("episode"),
        _ => Err(rt(format!("unknown item kind '{kind}' (movie, show or episode)"))),
    }
}

/// Build the `marquee` global.
pub fn install(lua: &Lua, plugin_ctx: Rc<PluginCtx>) -> mlua::Result<()> {
    lua.set_app_data(Rc::clone(&plugin_ctx));
    let c0 = &plugin_ctx;
    let m = lua.create_table()?;
    m.set("version", env!("CARGO_PKG_VERSION"))?;
    m.set("api_version", API_VERSION)?;
    let plugin = lua.create_table()?;
    plugin.set("name", c0.name.as_str())?;
    plugin.set("version", c0.version.as_str())?;
    plugin.set("dir", c0.dir.to_string_lossy().as_ref())?;
    m.set("plugin", plugin)?;
    m.set("has", lua.create_function(|_, name: String| Ok(FEATURES.contains(&name.as_str())))?)?;
    m.set("settings", to_lua(lua, &c0.settings)?)?;

    // ---------------------------------------------------------------- registration
    m.set(
        "on",
        lua.create_function(|lua, (event, f): (String, Function)| {
            let c = ctx(lua);
            c.registering("on")?;
            if !EVENTS.contains(&event.as_str()) {
                return Err(rt(format!("unknown event '{event}' (known: {})", EVENTS.join(", "))));
            }
            c.registry.borrow_mut().handlers.push((event, f));
            Ok(())
        })?,
    )?;
    m.set(
        "provider",
        lua.create_function(|lua, t: Table| {
            let c = ctx(lua);
            c.registering("provider")?;
            let name: String = t.get("name").map_err(|_| rt("provider needs a name"))?;
            if !valid_plugin_name(&name) || matches!(name.as_str(), "tmdb" | "imdb" | "local") {
                return Err(rt(format!(
                    "provider name '{name}': use lowercase letters, digits and '-' (not tmdb/imdb)"
                )));
            }
            let kinds: Vec<ItemKind> = match t.get::<Option<Vec<String>>>("kinds")? {
                None => vec![ItemKind::Movie, ItemKind::Show],
                Some(k) => k
                    .iter()
                    .map(|k| convert::item_kind(k).ok_or_else(|| rt(format!("provider kinds: '{k}' (movie or show)"))))
                    .collect::<mlua::Result<_>>()?,
            };
            let priority: i32 = t.get::<Option<i32>>("priority")?.unwrap_or(10);
            let def = ProviderDef {
                kinds,
                priority,
                applies: t.get("applies")?,
                search: t.get("search").map_err(|_| rt(format!("provider '{name}' needs a search function")))?,
                details: t.get("details").map_err(|_| rt(format!("provider '{name}' needs a details function")))?,
                name,
            };
            let mut reg = c.registry.borrow_mut();
            if reg.providers.iter().any(|p| p.name == def.name) {
                return Err(rt(format!("provider '{}' registered twice", def.name)));
            }
            reg.providers.push(def);
            Ok(())
        })?,
    )?;
    m.set(
        "parser",
        lua.create_function(|lua, t: Table| {
            let c = ctx(lua);
            c.registering("parser")?;
            let name: String = t.get("name").map_err(|_| rt("parser needs a name"))?;
            let pattern: String =
                t.get("pattern").map_err(|_| rt(format!("parser '{name}' needs a pattern (a regular expression)")))?;
            let pattern = Regex::new(&pattern).map_err(|e| rt(format!("parser '{name}': bad pattern: {e}")))?;
            let parse: Function = t.get("parse").map_err(|_| rt(format!("parser '{name}' needs a parse function")))?;
            c.registry.borrow_mut().parsers.push(ParserDef { name, pattern, parse });
            Ok(())
        })?,
    )?;
    m.set(
        "view",
        lua.create_function(|lua, t: Table| {
            let c = ctx(lua);
            c.registering("view")?;
            let name = ui::display_name(&t, "view").map_err(rt)?;
            let kind = ui::kind_field(&t, &format!("view '{name}'")).map_err(rt)?;
            let icon: Option<String> = t.get::<Option<String>>("icon")?.filter(|i| !i.trim().is_empty());
            if icon.as_ref().is_some_and(|i| i.chars().count() > 4) {
                return Err(rt(format!("view '{name}': icon is one emoji or symbol")));
            }
            let items: Function = t.get("items").map_err(|_| rt(format!("view '{name}' needs an items function")))?;
            let mut reg = c.registry.borrow_mut();
            if reg.views.iter().any(|v| v.name == name) {
                return Err(rt(format!("view '{name}' registered twice")));
            }
            reg.views.push(ViewDef { name, icon, kind, items });
            Ok(())
        })?,
    )?;
    m.set(
        "filter",
        lua.create_function(|lua, t: Table| {
            let c = ctx(lua);
            c.registering("filter")?;
            let name = ui::display_name(&t, "filter").map_err(rt)?;
            let kind = ui::kind_field(&t, &format!("filter '{name}'")).map_err(rt)?;
            let test: Function = t.get("test").map_err(|_| rt(format!("filter '{name}' needs a test function")))?;
            let mut reg = c.registry.borrow_mut();
            if reg.filters.iter().any(|f| f.name == name && f.kind == kind) {
                return Err(rt(format!("filter '{name}' registered twice")));
            }
            reg.filters.push(FilterDef { name, kind, test });
            Ok(())
        })?,
    )?;
    m.set(
        "theme",
        lua.create_function(|lua, t: Table| {
            let c = ctx(lua);
            c.registering("theme")?;
            let theme = ui::theme(&t, &c.name).map_err(rt)?;
            let mut reg = c.registry.borrow_mut();
            if reg.themes.iter().any(|th| th.name == theme.name) {
                return Err(rt(format!("theme '{}' registered twice", theme.name)));
            }
            reg.themes.push(theme);
            Ok(())
        })?,
    )?;
    m.set(
        "command",
        lua.create_function(|lua, t: Table| {
            let c = ctx(lua);
            c.registering("command")?;
            if !c.perms.commands {
                return Err(rt(
                    "permission 'commands' not granted: add commands = true to [permissions] in plugin.toml",
                ));
            }
            let name: String = t.get("name").map_err(|_| rt("command needs a name"))?;
            if !valid_plugin_name(&name) {
                return Err(rt(format!("command name '{name}': use lowercase letters, digits and '-'")));
            }
            let help: String = t.get::<Option<String>>("help")?.unwrap_or_default();
            let run: Function = t.get("run").map_err(|_| rt(format!("command '{name}' needs a run function")))?;
            c.registry.borrow_mut().commands.push(CommandDef { name, help, run });
            Ok(())
        })?,
    )?;

    // ---------------------------------------------------------------- log / print
    let log = lua.create_table()?;
    for (name, level) in
        [("debug", Level::Debug), ("info", Level::Info), ("warn", Level::Warn), ("error", Level::Error)]
    {
        log.set(
            name,
            lua.create_function(move |lua, args: MultiValue| {
                ctx(lua).log(level, &join(args)?);
                Ok(())
            })?,
        )?;
    }
    m.set("log", log)?;
    m.set(
        "print",
        lua.create_function(|lua, args: MultiValue| {
            let c = ctx(lua);
            (c.services.print)(&join(args)?);
            Ok(())
        })?,
    )?;

    // ---------------------------------------------------------------- json
    let json = lua.create_table()?;
    json.set(
        "encode",
        lua.create_function(|lua, v: Value| {
            let j = from_lua(lua, v).map_err(|e| rt(format!("json.encode: {e}")))?;
            Ok(j.to_string())
        })?,
    )?;
    json.set(
        "decode",
        lua.create_function(|lua, s: mlua::LuaString| {
            let j: Json = serde_json::from_slice(&s.as_bytes()).map_err(|e| rt(format!("json.decode: {e}")))?;
            to_lua(lua, &j)
        })?,
    )?;
    m.set("json", json)?;

    // ---------------------------------------------------------------- http
    let http = lua.create_table()?;
    http.set(
        "get",
        lua.create_function(|lua, (url, opts): (String, Option<Table>)| request(lua, "GET", &url, None, opts))?,
    )?;
    http.set(
        "post",
        lua.create_function(|lua, (url, body, opts): (String, mlua::LuaString, Option<Table>)| {
            request(lua, "POST", &url, Some(body.as_bytes().to_vec()), opts)
        })?,
    )?;
    m.set("http", http)?;

    // ---------------------------------------------------------------- fs
    let fs = lua.create_table()?;
    fs.set(
        "read",
        lua.create_function(|lua, path: String| {
            let p = readable(&ctx(lua), &path)?;
            let meta = std::fs::metadata(&p).map_err(|e| rt(format!("fs.read {path}: {e}")))?;
            if meta.len() > crate::net::MAX_BODY {
                return Err(rt(format!("fs.read {path}: larger than 10 MiB")));
            }
            let bytes = std::fs::read(&p).map_err(|e| rt(format!("fs.read {path}: {e}")))?;
            lua.create_string(bytes)
        })?,
    )?;
    fs.set(
        "list",
        lua.create_function(|lua, path: String| {
            let p = readable(&ctx(lua), &path)?;
            let out = lua.create_table()?;
            let mut entries: Vec<_> = std::fs::read_dir(&p)
                .map_err(|e| rt(format!("fs.list {path}: {e}")))?
                .flatten()
                .filter_map(|e| Some((e.file_name().into_string().ok()?, e.metadata().ok()?)))
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (i, (name, md)) in entries.into_iter().take(10_000).enumerate() {
                let t = lua.create_table()?;
                t.set("name", name)?;
                t.set("dir", md.is_dir())?;
                t.set("size", md.len())?;
                out.raw_set(i + 1, t)?;
            }
            Ok(out)
        })?,
    )?;
    m.set("fs", fs)?;

    // ---------------------------------------------------------------- storage
    let storage = lua.create_table()?;
    storage.set(
        "get",
        lua.create_function(|lua, key: String| {
            let c = ctx(lua);
            let v = c.services.with_db(|conn| plugins::storage_get(conn, &c.name, &key))?;
            match v {
                Some(s) => to_lua(lua, &serde_json::from_str::<Json>(&s).unwrap_or(Json::Null)),
                None => Ok(Value::Nil),
            }
        })?,
    )?;
    storage.set(
        "set",
        lua.create_function(|lua, (key, value): (String, Value)| {
            let c = ctx(lua);
            if key.is_empty() || key.len() > 200 {
                return Err(rt("storage keys are 1–200 characters"));
            }
            let json = if value.is_nil() { None } else { Some(from_lua(lua, value)?.to_string()) };
            c.services.with_db(|conn| plugins::storage_set(conn, &c.name, &key, json.as_deref()))
        })?,
    )?;
    m.set("storage", storage)?;

    // ---------------------------------------------------------------- library
    let lib = lua.create_table()?;
    lib.set(
        "movies",
        lua.create_function(|lua, f: Option<Table>| {
            let mut filter = MovieFilter::default();
            if let Some(f) = f {
                filter.favorite = f.get("favorite")?;
                filter.watched = f.get("watched")?;
                filter.tag = f.get("tag")?;
                filter.genre = f.get("genre")?;
                filter.limit = f.get("limit")?;
            }
            let v = ctx(lua).services.with_db(|conn| plugins::movies(conn, &filter))?;
            to_lua(lua, &v)
        })?,
    )?;
    lib.set(
        "shows",
        lua.create_function(|lua, f: Option<Table>| {
            let (favorite, limit) = match f {
                Some(f) => (f.get("favorite")?, f.get("limit")?),
                None => (None, None),
            };
            let v = ctx(lua).services.with_db(|conn| plugins::shows(conn, favorite, limit))?;
            to_lua(lua, &v)
        })?,
    )?;
    lib.set(
        "episodes",
        lua.create_function(|lua, show_id: i64| {
            let v = ctx(lua).services.with_db(|conn| plugins::episodes(conn, show_id))?;
            to_lua(lua, &v)
        })?,
    )?;
    lib.set(
        "item",
        lua.create_function(|lua, (kind, id): (String, i64)| {
            let kind = kind_arg(&kind)?;
            let v = ctx(lua).services.with_db(|conn| plugins::item(conn, kind, id))?;
            to_lua(lua, &v)
        })?,
    )?;
    lib.set(
        "watch_state",
        lua.create_function(|lua, (kind, id): (String, i64)| {
            let kind = kind_arg(&kind)?;
            let v = ctx(lua).services.with_db(|conn| plugins::watch_state(conn, kind, id))?;
            to_lua(lua, &v)
        })?,
    )?;
    lib.set(
        "search",
        lua.create_function(|lua, q: String| {
            let v = ctx(lua).services.with_db(|conn| plugins::search(conn, &q))?;
            to_lua(lua, &v)
        })?,
    )?;
    lib.set(
        "tags",
        lua.create_function(|lua, (kind, id): (String, i64)| {
            let kind = kind_arg(&kind)?;
            ctx(lua).services.with_db(|conn| plugins::tags(conn, kind, id))
        })?,
    )?;
    lib.set(
        "set_watched",
        lua.create_function(|lua, (kind, id, watched): (String, i64, bool)| {
            let c = ctx(lua);
            c.need_write("watched")?;
            let kind = kind_arg(&kind)?;
            let changed = c.services.with_db(|conn| {
                let Some(target) = plugins::watch_target(conn, kind, id)? else { return Ok(None) };
                let before = watch::watch_state(conn, &target)?.is_some_and(|s| s.watched);
                watch::set_watched(conn, &target, watched)?;
                Ok(Some(before != watched))
            })?;
            match changed {
                None => Ok(false),
                Some(changed) => {
                    if changed {
                        let k = if kind == "movie" {
                            marquee_core::hooks::ItemKind::Movie
                        } else {
                            marquee_core::hooks::ItemKind::Episode
                        };
                        c.services.emit(marquee_core::hooks::Event::Watched { kind: k, id, watched });
                        c.services.library_changed();
                    }
                    Ok(true)
                }
            }
        })?,
    )?;
    for (name, add) in [("add_tag", true), ("remove_tag", false)] {
        lib.set(
            name,
            lua.create_function(move |lua, (kind, id, tag): (String, i64, String)| {
                let c = ctx(lua);
                c.need_write("tags")?;
                let kind = kind_arg(&kind)?;
                let done = c.services.with_db(|conn| {
                    if add { plugins::add_tag(conn, kind, id, &tag) } else { plugins::remove_tag(conn, kind, id, &tag) }
                })?;
                if done {
                    c.services.library_changed();
                }
                Ok(done)
            })?,
        )?;
    }
    m.set("library", lib)?;

    lua.globals().set("marquee", m)?;
    Ok(())
}

/// `marquee.http.get/post`: returns `response` or `nil, error`.
fn request(lua: &Lua, method: &str, url: &str, body: Option<Vec<u8>>, opts: Option<Table>) -> mlua::Result<MultiValue> {
    let c = ctx(lua);
    let fail = |msg: String| -> mlua::Result<MultiValue> {
        Ok(MultiValue::from_vec(vec![Value::Nil, Value::String(lua.create_string(msg)?)]))
    };
    if c.net.is_empty() {
        return Err(rt("network permission not granted: add network = [\"host\"] to [permissions] in plugin.toml"));
    }
    if let Err(e) = c.net.check(url) {
        return Err(rt(e));
    }
    let mut headers = Vec::new();
    let mut timeout = None;
    if let Some(o) = &opts {
        if let Some(h) = o.get::<Option<Table>>("headers")? {
            for pair in h.pairs::<String, String>() {
                headers.push(pair?);
            }
        }
        if let Some(t) = o.get::<Option<f64>>("timeout")? {
            timeout = Some(Duration::from_secs_f64(t.clamp(0.1, 60.0)));
        }
    }
    let left = c.budget.network_left();
    if left < Duration::from_millis(100) {
        return fail("network time for this call is used up".into());
    }
    let timeout = Some(timeout.unwrap_or(crate::net::DEFAULT_TIMEOUT).min(left));
    let started = Instant::now();
    let result = c.net.request(method, url, &headers, body, timeout);
    c.budget.network(started.elapsed());
    match result {
        Ok(r) => {
            let t = lua.create_table()?;
            t.set("status", r.status)?;
            let h = lua.create_table()?;
            for (k, v) in r.headers {
                h.set(k, v)?;
            }
            t.set("headers", h)?;
            t.set("body", lua.create_string(r.body)?)?;
            Ok(MultiValue::from_vec(vec![Value::Table(t)]))
        }
        Err(e) => fail(e),
    }
}

/// `path` if it's inside a folder the plugin may read.
fn readable(c: &PluginCtx, path: &str) -> mlua::Result<PathBuf> {
    let p = Path::new(path);
    let p = if p.is_absolute() { p.to_owned() } else { c.dir.join(p) };
    let real = p.canonicalize().map_err(|e| rt(format!("{path}: {e}")))?;
    if c.read_roots.iter().any(|r| real.starts_with(r)) {
        Ok(real)
    } else {
        Err(rt(format!("{path} is outside the folders this plugin may read (its own folder and [permissions] read)")))
    }
}
