//! `plugin.toml`, and finding plugins on disk.

use std::path::{Path, PathBuf};

use marquee_core::config::{Config, LIBRARY_WRITES, Permissions, valid_plugin_name};
use serde::Deserialize;

/// Plugin API versions this marquee can run.
pub const API_VERSIONS: std::ops::RangeInclusive<u32> = 1..=1;
/// The newest plugin API version (what `marquee.api_version` says).
pub const API_VERSION: u32 = *API_VERSIONS.end();

/// A plugin's `plugin.toml`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Unique name; must match the folder name.
    pub name: String,
    /// The plugin's own version.
    pub version: String,
    /// Plugin API version it was written for.
    pub api_version: u32,
    /// Who wrote it.
    #[serde(default)]
    pub author: Option<String>,
    /// One line about what it does.
    #[serde(default)]
    pub description: Option<String>,
    /// Where to find out more.
    #[serde(default)]
    pub homepage: Option<String>,
    /// What it needs beyond the sandbox.
    #[serde(default)]
    pub permissions: Permissions,
}

impl Manifest {
    /// Parse and check a manifest (`folder` = the plugin's folder name).
    pub fn parse(text: &str, folder: &str) -> Result<Manifest, String> {
        let m: Manifest = toml::from_str(text).map_err(|e| format!("plugin.toml: {}", e.message()))?;
        if !valid_plugin_name(&m.name) {
            return Err(format!("plugin.toml: name '{}' must be lowercase letters, digits and '-'", m.name));
        }
        if m.name != folder {
            return Err(format!("plugin.toml: name '{}' doesn't match its folder '{folder}'", m.name));
        }
        if m.version.trim().is_empty() {
            return Err("plugin.toml: version is empty".into());
        }
        for w in &m.permissions.library_write {
            if !LIBRARY_WRITES.contains(&w.as_str()) {
                return Err(format!("plugin.toml: unknown library_write '{w}' (known: {})", LIBRARY_WRITES.join(", ")));
            }
        }
        for h in &m.permissions.network {
            if h.is_empty() || h.contains(['/', ':', ' ', '*']) {
                return Err(format!("plugin.toml: network entries are host names like \"api.example.org\", not '{h}'"));
            }
        }
        for r in &m.permissions.read {
            if !(r.starts_with('/') || r.starts_with("~/")) {
                return Err(format!("plugin.toml: read folders must be absolute paths, not '{r}'"));
            }
        }
        Ok(m)
    }
}

/// Why a plugin found on disk isn't running.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// Will be (or was) loaded.
    Ready,
    /// Not enabled in the config.
    Disabled,
    /// Enabled, but asks for permissions the config doesn't grant (listed).
    NeedsApproval(Vec<String>),
    /// Written for a plugin API this marquee doesn't support.
    Incompatible(u32),
    /// `plugin.toml` is missing or invalid, or `init.lua` is missing.
    Broken(String),
    /// Loaded, then turned off after errors (reason).
    Failed(String),
    /// Enabled in the config, but there is no such folder.
    Missing,
}

impl Status {
    /// Short description for listings.
    pub fn describe(&self) -> String {
        match self {
            Status::Ready => "enabled".into(),
            Status::Disabled => "disabled".into(),
            Status::NeedsApproval(p) => format!("needs approval: {}", p.join("; ")),
            Status::Incompatible(v) => {
                format!("needs plugin API {v}; this marquee supports {}–{}", API_VERSIONS.start(), API_VERSIONS.end())
            }
            Status::Broken(e) => format!("broken: {e}"),
            Status::Failed(e) => format!("turned off after errors: {e}"),
            Status::Missing => "enabled in the config, but not installed".into(),
        }
    }
}

/// A plugin folder and what the config says about it.
#[derive(Debug, Clone)]
pub struct Found {
    /// Plugin (folder) name.
    pub name: String,
    /// Its folder.
    pub dir: PathBuf,
    /// Parsed manifest, if it parsed.
    pub manifest: Option<Manifest>,
    /// Whether it can run.
    pub status: Status,
}

/// Permissions the manifest asks for that the config doesn't grant.
pub fn missing_permissions(asked: &Permissions, granted: &Permissions) -> Vec<String> {
    let missing = Permissions {
        network: asked
            .network
            .iter()
            .filter(|h| !granted.network.iter().any(|g| g.eq_ignore_ascii_case(h)))
            .cloned()
            .collect(),
        read: asked.read.iter().filter(|r| !granted.read.contains(&expand(r))).cloned().collect(),
        library_write: asked.library_write.iter().filter(|w| !granted.library_write.contains(w)).cloned().collect(),
        commands: asked.commands && !granted.commands,
    };
    missing.describe()
}

/// `~/x` -> `$HOME/x`.
pub fn expand(p: &str) -> String {
    match (p.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => Path::new(&home).join(rest).to_string_lossy().into_owned(),
        _ => p.to_owned(),
    }
}

/// Every plugin folder in the plugin dir (sorted), plus enabled plugins that
/// aren't installed. Never fails: problems become a `Status`.
pub fn discover(cfg: &Config) -> Vec<Found> {
    let mut out = Vec::new();
    let Ok(dir) = cfg.plugins_dir() else { return out };
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    for d in dirs {
        let Some(name) = d.file_name().and_then(|n| n.to_str()).map(str::to_owned) else { continue };
        if name.starts_with('.') {
            continue;
        }
        let entry = cfg.plugins.entries.get(&name);
        let manifest = std::fs::read_to_string(d.join("plugin.toml"))
            .map_err(|e| format!("plugin.toml: {e}"))
            .and_then(|t| Manifest::parse(&t, &name));
        let status = match &manifest {
            Err(e) => Status::Broken(e.clone()),
            Ok(_) if !d.join("init.lua").is_file() => Status::Broken("init.lua is missing".into()),
            Ok(m) if !API_VERSIONS.contains(&m.api_version) => Status::Incompatible(m.api_version),
            Ok(_) if !entry.is_some_and(|e| e.enabled) => Status::Disabled,
            Ok(m) => {
                let missing =
                    missing_permissions(&m.permissions, &entry.map(|e| e.approved.clone()).unwrap_or_default());
                if missing.is_empty() { Status::Ready } else { Status::NeedsApproval(missing) }
            }
        };
        out.push(Found { name, dir: d, manifest: manifest.ok(), status });
    }
    for (name, entry) in &cfg.plugins.entries {
        if entry.enabled && !out.iter().any(|f| &f.name == name) {
            out.push(Found { name: name.clone(), dir: dir.join(name), manifest: None, status: Status::Missing });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
name = "anilist"
version = "0.2.0"
api_version = 1
author = "someone"
description = "Anime metadata"

[permissions]
network = ["graphql.anilist.co"]
library_write = ["tags"]
"#;

    #[test]
    fn manifests() {
        let m = Manifest::parse(GOOD, "anilist").unwrap();
        assert_eq!(m.permissions.network, ["graphql.anilist.co"]);
        assert!(Manifest::parse(GOOD, "other").unwrap_err().contains("doesn't match"));
        assert!(Manifest::parse(&GOOD.replace("tags", "delete"), "anilist").is_err());
        assert!(Manifest::parse(&GOOD.replace("graphql.anilist.co", "https://x.org/"), "anilist").is_err());
        assert!(Manifest::parse(&GOOD.replace("author", "authr"), "anilist").is_err(), "typos are errors");
        assert!(Manifest::parse("name = \"x\"\nversion = \"1\"\napi_version = 1\n", "x").is_ok());
    }

    #[test]
    fn missing_permissions_are_listed() {
        let asked = Permissions {
            network: vec!["a.org".into(), "b.org".into()],
            library_write: vec!["tags".into()],
            commands: true,
            ..Default::default()
        };
        let granted = Permissions { network: vec!["A.org".into()], ..Default::default() };
        assert_eq!(
            missing_permissions(&asked, &granted),
            ["network (HTTPS): b.org", "library writes: tags", "add CLI commands"]
        );
        assert!(missing_permissions(&asked, &asked).is_empty());
    }
}
