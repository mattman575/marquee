//! Lua plugins in the CLI: started only when a plugin is enabled, so plain
//! commands stay as fast as before. Without the `scripting` feature this is a stub.

use std::path::Path;
use std::sync::Arc;
#[cfg(feature = "scripting")]
use std::time::Duration;

use anyhow::Result;
#[cfg(feature = "scripting")]
use anyhow::{Context, bail};
use marquee_core::config::Config;
use marquee_core::hooks::SharedHooks;
use marquee_meta::provider::MetadataProvider;

/// The CLI's own command names (plugins can't take them).
pub const RESERVED: &[&str] = &[
    "folders", "add", "remove", "scan", "match", "sync", "watch", "fix", "play", "refresh", "list", "stats", "paths",
    "help", "plugins",
];

/// Running plugins, if any are enabled.
pub struct Plugins {
    #[cfg(feature = "scripting")]
    host: Option<marquee_scripting::PluginHost>,
}

impl Plugins {
    /// No plugins (commands that don't need them).
    pub fn none() -> Plugins {
        Plugins {
            #[cfg(feature = "scripting")]
            host: None,
        }
    }

    /// Start enabled plugins (no-op if none are).
    #[cfg_attr(not(feature = "scripting"), allow(unused_variables))]
    pub fn start(cfg: &Config, db_path: &Path) -> Plugins {
        #[cfg(feature = "scripting")]
        {
            if !cfg.plugins.entries.values().any(|e| e.enabled) {
                return Plugins { host: None };
            }
            let mut opts = marquee_scripting::HostOptions::new(cfg.clone(), db_path.to_owned());
            opts.reserved_commands = RESERVED.iter().map(|s| (*s).to_owned()).collect();
            let host = marquee_scripting::PluginHost::start(opts);
            host.wait_loaded(Duration::from_secs(30));
            Plugins { host: Some(host) }
        }
        #[cfg(not(feature = "scripting"))]
        Plugins {}
    }

    /// Hooks for the scanner and player.
    pub fn hooks(&self) -> SharedHooks {
        #[cfg(feature = "scripting")]
        if let Some(h) = &self.host {
            return h.hooks();
        }
        SharedHooks::default()
    }

    /// Plugin metadata providers.
    pub fn providers(&self) -> Vec<Arc<dyn MetadataProvider>> {
        #[cfg(feature = "scripting")]
        if let Some(h) = &self.host {
            return h.providers();
        }
        Vec::new()
    }

    /// Run a plugin command; None if no plugin has one called `name`.
    #[cfg_attr(not(feature = "scripting"), allow(unused_variables))]
    pub fn run_command(&self, name: &str, args: &[String]) -> Option<Result<i32>> {
        #[cfg(feature = "scripting")]
        if let Some(h) = &self.host {
            return h.run_command(name, args.to_vec()).map(|r| r.map_err(anyhow::Error::msg));
        }
        None
    }

    /// One line per plugin command, for `help`.
    pub fn command_help(&self) -> Vec<String> {
        #[cfg(feature = "scripting")]
        if let Some(h) = &self.host {
            return h.commands().iter().map(|c| format!("    {:<26} {} [{}]", c.name, c.help, c.plugin)).collect();
        }
        Vec::new()
    }

    /// Let plugins finish handling queued events (e.g. `scan_complete`).
    pub fn finish(self) {
        #[cfg(feature = "scripting")]
        if let Some(h) = self.host {
            h.shutdown(Duration::from_secs(10));
        }
    }
}

/// `marquee plugins [list|approve|enable|disable] …`
#[cfg(feature = "scripting")]
pub fn command(cfg: &Config, cfg_path: &Path, rest: &[String]) -> Result<()> {
    use marquee_core::config;
    use marquee_scripting::Status;
    use marquee_scripting::manifest::{self, Found};

    let found = manifest::discover(cfg);
    let find = |name: Option<&String>| -> Result<&Found> {
        let name = name.context("which plugin? (see `marquee plugins`)")?;
        found.iter().find(|f| &f.name == name).with_context(|| {
            format!("no plugin '{name}' in {}", cfg.plugins_dir().map(|d| d.display().to_string()).unwrap_or_default())
        })
    };
    match rest.first().map(String::as_str).unwrap_or("list") {
        "list" => {
            let dir = cfg.plugins_dir()?;
            if found.is_empty() {
                println!("no plugins in {} (each plugin is a folder with plugin.toml and init.lua)", dir.display());
                return Ok(());
            }
            println!("plugins in {}", dir.display());
            for f in &found {
                let (version, about) = f.manifest.as_ref().map_or((String::new(), String::new()), |m| {
                    (format!(" {}", m.version), m.description.as_ref().map(|d| format!(" — {d}")).unwrap_or_default())
                });
                println!("  {}{version}  [{}]{about}", f.name, f.status.describe());
            }
        }
        "approve" => {
            let f = find(rest.get(1))?;
            let m = f.manifest.as_ref().with_context(|| format!("{}: {}", f.name, f.status.describe()))?;
            let asked = m.permissions.describe();
            println!("{} {} asks for:", m.name, m.version);
            if asked.is_empty() {
                println!("  nothing beyond the sandbox");
            }
            for p in &asked {
                println!("  • {p}");
            }
            if !rest.iter().any(|a| a == "--yes" || a == "-y") {
                use std::io::Write;
                print!("Allow and enable it? [y/N] ");
                std::io::stdout().flush()?;
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if !matches!(answer.trim(), "y" | "Y" | "yes") {
                    println!("not changed");
                    return Ok(());
                }
            }
            config::set_plugin(cfg_path, &m.name, Some(true), Some(&m.permissions))?;
            println!("enabled {} (in {})", m.name, cfg_path.display());
        }
        "enable" => {
            let f = find(rest.get(1))?;
            if let Status::NeedsApproval(missing) = &f.status {
                bail!(
                    "{} needs approval first: {} — run `marquee plugins approve {}`",
                    f.name,
                    missing.join("; "),
                    f.name
                );
            }
            let m = f.manifest.as_ref().with_context(|| format!("{}: {}", f.name, f.status.describe()))?;
            let granted = cfg.plugins.entries.get(&m.name).map(|e| e.approved.clone()).unwrap_or_default();
            if !manifest::missing_permissions(&m.permissions, &granted).is_empty() {
                bail!("{} needs approval first — run `marquee plugins approve {}`", m.name, m.name);
            }
            config::set_plugin(cfg_path, &m.name, Some(true), None)?;
            println!("enabled {}", m.name);
        }
        "disable" => {
            let name = rest.get(1).context("which plugin? (see `marquee plugins`)")?;
            if !cfg.plugins.entries.get(name).is_some_and(|e| e.enabled) {
                println!("{name} is not enabled");
                return Ok(());
            }
            config::set_plugin(cfg_path, name, Some(false), None)?;
            println!("disabled {name}");
        }
        other => bail!("unknown plugins command '{other}' (list, approve, enable, disable)"),
    }
    Ok(())
}

/// Without scripting support.
#[cfg(not(feature = "scripting"))]
pub fn command(_: &Config, _: &Path, _: &[String]) -> Result<()> {
    anyhow::bail!("this marquee was built without plugin support (the `scripting` feature)")
}
