//! One Lua 5.4 state per plugin, stripped down:
//!
//! * libraries: base (without `dofile`, `loadfile`, `print`), `string` (without
//!   `string.dump`), `table`, `math`, `utf8`, `coroutine`; `os` has only `time`,
//!   `date` and `clock`; no `io`, `debug` or `package`;
//! * `load` only accepts text (precompiled bytecode can break the VM's checks);
//! * `require` only loads `.lua` files from the plugin's own folder;
//! * a memory limit, and a time budget per call enforced by an instruction hook.
//!   Time spent waiting on the network is not counted (see `Budget::network`).

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use mlua::chunk::ChunkMode;
use mlua::{HookTriggers, Lua, LuaOptions, StdLib, Table, Value, VmState};

/// Lua memory per plugin.
pub const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// What one kind of call may spend: Lua time, and network wait.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// Time running Lua (network waits excluded).
    pub cpu: Duration,
    /// Total time waiting on HTTP during the call.
    pub network: Duration,
}

/// Loading `init.lua`.
pub const LOAD: Limits = Limits { cpu: Duration::from_secs(1), network: Duration::from_secs(30) };
/// One event handler.
pub const EVENT: Limits = Limits { cpu: Duration::from_millis(250), network: Duration::from_secs(30) };
/// One parser call (per file).
pub const PARSER: Limits = Limits { cpu: Duration::from_millis(50), network: Duration::from_secs(5) };
/// One provider call (search or details).
pub const PROVIDER: Limits = Limits { cpu: Duration::from_secs(2), network: Duration::from_secs(120) };
/// Listing one view's items (the user just opened it).
pub const VIEW: Limits = Limits { cpu: Duration::from_secs(2), network: Duration::from_secs(30) };
/// Running one filter over the whole library (all items together).
pub const FILTER: Limits = Limits { cpu: Duration::from_secs(2), network: Duration::ZERO };
/// A CLI command (the user is waiting for it and can press Ctrl+C).
pub const COMMAND: Limits = Limits { cpu: Duration::from_secs(300), network: Duration::from_secs(1800) };

/// The running call's time budget, checked by the instruction hook.
#[derive(Debug, Default)]
pub struct Budget {
    start: Cell<Option<Instant>>,
    limits: Cell<Option<Limits>>,
    net_used: Cell<Duration>,
    timed_out: Cell<bool>,
}

impl Budget {
    /// A call begins.
    pub fn begin(&self, limits: Limits) {
        self.start.set(Some(Instant::now()));
        self.limits.set(Some(limits));
        self.net_used.set(Duration::ZERO);
        self.timed_out.set(false);
    }

    /// The call ended. Returns whether it ran out of time (even if the plugin
    /// caught the error with `pcall`).
    pub fn end(&self) -> bool {
        self.start.set(None);
        self.limits.set(None);
        self.timed_out.get()
    }

    /// Lua time used so far.
    fn cpu_used(&self) -> Duration {
        self.start.get().map_or(Duration::ZERO, |s| s.elapsed().saturating_sub(self.net_used.get()))
    }

    fn over(&self) -> bool {
        match self.limits.get() {
            Some(l) => self.timed_out.get() || self.cpu_used() > l.cpu,
            None => false,
        }
    }

    /// Network time still available in this call (zero outside a call).
    pub fn network_left(&self) -> Duration {
        self.limits.get().map_or(Duration::ZERO, |l| l.network.saturating_sub(self.net_used.get()))
    }

    /// Record time spent waiting on the network (not counted as Lua time).
    pub fn network(&self, waited: Duration) {
        self.net_used.set(self.net_used.get() + waited);
    }
}

/// A fresh sandboxed state for the plugin in `dir`.
pub fn new_state(dir: &Path, budget: Rc<Budget>) -> mlua::Result<Lua> {
    let libs = StdLib::STRING | StdLib::TABLE | StdLib::MATH | StdLib::UTF8 | StdLib::COROUTINE | StdLib::OS;
    let lua = Lua::new_with(libs, LuaOptions::new())?;
    lua.set_memory_limit(MEMORY_LIMIT)?;

    let g = lua.globals();
    for name in ["dofile", "loadfile", "print"] {
        g.raw_set(name, Value::Nil)?;
    }
    // os: only the clock and calendar.
    let os: Table = g.get("os")?;
    let safe_os = lua.create_table()?;
    for f in ["time", "date", "clock"] {
        safe_os.raw_set(f, os.get::<Value>(f)?)?;
    }
    g.raw_set("os", safe_os)?;
    lua.load(
        r#"
        local _load, _cg, _error, _tostring = load, collectgarbage, error, tostring
        -- Text chunks only; the plugin's globals are the default environment.
        load = function(chunk, name, mode, env)
            if env == nil then return _load(chunk, name, "t") end
            return _load(chunk, name, "t", env)
        end
        string.dump = nil
        collectgarbage = function(opt, ...)
            opt = opt or "collect"
            if opt == "count" or opt == "collect" or opt == "step" then return _cg(opt, ...) end
            _error("collectgarbage('" .. _tostring(opt) .. "') is not allowed", 2)
        end
    "#,
    )
    .set_name("=sandbox")
    .exec()?;

    install_require(&lua, dir)?;

    // Checked every 1000 instructions and on every call. The call hook runs before a
    // `pcall` sets up its protection, so a plugin can't catch the time-out forever
    // with `while true do pcall(f) end`.
    let hook_budget = Rc::clone(&budget);
    lua.set_global_hook(HookTriggers::new().on_calls().every_nth_instruction(1000), move |_, _| {
        if hook_budget.over() {
            hook_budget.timed_out.set(true);
            return Err(mlua::Error::runtime("time limit exceeded"));
        }
        Ok(VmState::Continue)
    })?;
    lua.set_app_data(budget);
    Ok(lua)
}

/// `require "util"` / `require "lib.json"` -> `util.lua` / `lib/json.lua` in the
/// plugin folder, never outside it.
fn install_require(lua: &Lua, dir: &Path) -> mlua::Result<()> {
    let root = dir.canonicalize().map_err(|e| mlua::Error::runtime(format!("plugin folder: {e}")))?;
    let loaded = lua.create_table()?;
    let require = lua.create_function(move |lua, name: String| {
        if let Some(v) = loaded.raw_get::<Option<Value>>(name.as_str())? {
            return Ok(v);
        }
        let path = module_path(&root, &name).map_err(mlua::Error::runtime)?;
        let code = std::fs::read(&path).map_err(|e| mlua::Error::runtime(format!("require '{name}': {e}")))?;
        let chunk_name = format!("@{}", path.strip_prefix(&root).unwrap_or(&path).display());
        let v: Value = lua.load(code).set_name(chunk_name).set_mode(ChunkMode::Text).call(name.as_str())?;
        let v = if v.is_nil() { Value::Boolean(true) } else { v };
        loaded.raw_set(name.as_str(), v.clone())?;
        Ok(v)
    })?;
    lua.globals().raw_set("require", require)
}

/// Resolve a module name inside `root` (already canonical).
pub fn module_path(root: &Path, name: &str) -> Result<PathBuf, String> {
    let ok = !name.is_empty()
        && name
            .split('.')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
    if !ok {
        return Err(format!("require '{name}': module names are like \"util\" or \"lib.json\""));
    }
    let rel: PathBuf = name.split('.').collect();
    let path = root.join(rel).with_extension("lua");
    let real =
        path.canonicalize().map_err(|_| format!("require '{name}': no {} in the plugin folder", path.display()))?;
    if !real.starts_with(root) {
        return Err(format!("require '{name}': {} is outside the plugin folder", path.display()));
    }
    Ok(real)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(name: &str) -> (Lua, Rc<Budget>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("marquee-sandbox-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        let budget = Rc::new(Budget::default());
        (new_state(&dir, Rc::clone(&budget)).unwrap(), budget, dir)
    }

    fn err(lua: &Lua, code: &str) -> String {
        lua.load(code).exec().unwrap_err().to_string()
    }

    #[test]
    fn dangerous_things_are_gone() {
        let (lua, _, _) = state("gone");
        for code in [
            "os.execute('true')",
            "io.open('/etc/passwd')",
            "dofile('/etc/passwd')",
            "loadfile('/etc/passwd')",
            "debug.getinfo(1)",
            "package.loadlib('x', 'y')",
            "string.dump(function() end)",
            "os.exit(1)",
            "os.getenv('HOME')",
            "collectgarbage('stop')",
        ] {
            assert!(lua.load(code).exec().is_err(), "{code} should fail");
        }
        let n: i64 = lua.load("return os.time() > 0 and #os.date('%Y') or 0").eval().unwrap();
        assert_eq!(n, 4);
        assert!(lua.load("local f = load('return 1 + 1'); return f()").eval::<i64>().unwrap() == 2);
    }

    #[test]
    fn load_refuses_bytecode() {
        let (lua, _, _) = state("bytecode");
        // "\27Lua" is the bytecode signature; even with mode "b" asked for, text only.
        let msg: String = lua.load(r#"local f, e = load("\27Lua\84\0", "x", "b"); return tostring(e)"#).eval().unwrap();
        assert!(msg.contains("binary"), "{msg}");
    }

    #[test]
    fn require_stays_in_the_plugin_folder() {
        let (lua, _, dir) = state("require");
        std::fs::write(dir.join("lib/util.lua"), "return { twice = function(x) return x * 2 end }").unwrap();
        std::fs::write(dir.join("side.lua"), "loaded_side = (loaded_side or 0) + 1").unwrap();
        let v: i64 = lua.load("return require('lib.util').twice(21)").eval().unwrap();
        assert_eq!(v, 42);
        lua.load("require 'side'; require 'side'").exec().unwrap();
        assert_eq!(lua.globals().get::<i64>("loaded_side").unwrap(), 1, "modules load once");
        for bad in ["require('../../etc/passwd')", "require('/etc/passwd')", "require('nope')", "require('lib..util')"]
        {
            assert!(lua.load(bad).exec().is_err(), "{bad}");
        }
        std::os::unix::fs::symlink("/etc/hostname", dir.join("escape.lua")).unwrap();
        assert!(err(&lua, "require 'escape'").contains("outside the plugin folder"));
    }

    #[test]
    fn time_budget_stops_loops_even_through_pcall_and_coroutines() {
        let (lua, budget, _) = state("time");
        for code in [
            "while true do end",
            "while true do pcall(function() while true do end end) end",
            "local co = coroutine.wrap(function() while true do end end); co()",
        ] {
            budget.begin(Limits { cpu: Duration::from_millis(50), network: Duration::ZERO });
            let t = Instant::now();
            let r = lua.load(code).exec();
            assert!(budget.end(), "{code}: timed out");
            assert!(r.is_err(), "{code}");
            assert!(t.elapsed() < Duration::from_secs(2), "{code}: stopped quickly");
        }
        // Outside a call there is no limit, and normal code is unaffected.
        assert_eq!(
            lua.load("local s = 0; for i = 1, 1e6 do s = s + 1 end; return s").eval::<i64>().unwrap(),
            1_000_000
        );
    }

    #[test]
    fn network_wait_is_not_lua_time() {
        let b = Budget::default();
        b.begin(Limits { cpu: Duration::from_millis(20), network: Duration::from_secs(1) });
        std::thread::sleep(Duration::from_millis(40));
        b.network(Duration::from_millis(40));
        assert!(!b.over());
        assert!(b.network_left() <= Duration::from_millis(960));
        b.end();
    }

    #[test]
    fn memory_is_limited() {
        let (lua, _, _) = state("memory");
        let e = err(&lua, "local t = {} for i = 1, 1e9 do t[i] = string.rep('x', 1024) .. i end");
        assert!(e.to_lowercase().contains("memory"), "{e}");
        // Still usable afterwards.
        assert_eq!(lua.load("return 1 + 1").eval::<i64>().unwrap(), 2);
    }
}
