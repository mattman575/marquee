//! `~/.config/marquee/config.toml`. `TMDB_API_KEY` in the environment overrides the file.

use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::Deserialize;

use crate::{Error, Result};

pub const EXAMPLE: &str = include_str!("../../../config.example.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LibraryKind {
    Movies,
    Tv,
    Mixed,
}

impl LibraryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LibraryKind::Movies => "movies",
            LibraryKind::Tv => "tv",
            LibraryKind::Mixed => "mixed",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Library {
    pub path: PathBuf,
    pub kind: LibraryKind,
}

fn default_language() -> String {
    "en-US".into()
}
fn default_concurrency() -> usize {
    8
}
fn default_mpv() -> String {
    "mpv".into()
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlayerMode {
    #[default]
    Auto,
    Embedded,
    External,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub tmdb_api_key: Option<String>,
    /// Follow symlinks while scanning. Off by default (avoids loops and double-counting).
    #[serde(default)]
    pub follow_symlinks: bool,
    /// Override the database location (default: XDG data dir).
    #[serde(default)]
    pub db_path: Option<PathBuf>,
    /// TMDB metadata language (default "en-US").
    #[serde(default = "default_language")]
    pub language: String,
    /// Max concurrent TMDB requests (default 8).
    #[serde(default = "default_concurrency")]
    pub tmdb_concurrency: usize,
    /// Download episode stills (one small image per owned episode; default true).
    #[serde(default = "default_true")]
    pub download_stills: bool,
    /// mpv binary (default "mpv").
    #[serde(default = "default_mpv")]
    pub mpv_path: String,
    /// Extra mpv arguments, e.g. ["--fs", "--profile=gpu-hq"].
    #[serde(default)]
    pub mpv_args: Vec<String>,
    /// GUI playback: "auto" (embedded libmpv if it loads, else external mpv),
    /// "embedded" or "external".
    #[serde(default)]
    pub player: PlayerMode,
    /// Watch library folders and sync when files appear/disappear (default true).
    #[serde(default = "default_true")]
    pub watch: bool,
    #[serde(default, rename = "library")]
    pub libraries: Vec<Library>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            tmdb_api_key: None,
            follow_symlinks: false,
            db_path: None,
            language: default_language(),
            tmdb_concurrency: default_concurrency(),
            download_stills: true,
            mpv_path: default_mpv(),
            mpv_args: Vec::new(),
            watch: true,
            player: PlayerMode::Auto,
            libraries: Vec::new(),
        }
    }
}

pub fn project_dirs() -> Result<ProjectDirs> {
    ProjectDirs::from("", "", "marquee")
        .ok_or_else(|| Error::Config("could not determine home directory".into()))
}

pub fn default_config_path() -> Result<PathBuf> {
    Ok(project_dirs()?.config_dir().join("config.toml"))
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let mut cfg = Self::parse(&text)?;
        if let Ok(key) = std::env::var("TMDB_API_KEY")
            && !key.trim().is_empty()
        {
            cfg.tmdb_api_key = Some(key.trim().to_owned());
        }
        Ok(cfg)
    }

    pub fn parse(text: &str) -> Result<Self> {
        let mut cfg: Config = toml::from_str(text)?;
        for lib in &mut cfg.libraries {
            lib.path = expand_tilde(&lib.path);
        }
        if let Some(p) = &cfg.db_path {
            cfg.db_path = Some(expand_tilde(p));
        }
        cfg.tmdb_api_key = cfg.tmdb_api_key.filter(|k| !k.trim().is_empty());
        Ok(cfg)
    }

    pub fn db_path(&self) -> Result<PathBuf> {
        match &self.db_path {
            Some(p) => Ok(p.clone()),
            None => Ok(project_dirs()?.data_dir().join("library.db")),
        }
    }
}

fn expand_tilde(p: &Path) -> PathBuf {
    if let Ok(rest) = p.strip_prefix("~")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    p.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_parses() {
        let cfg = Config::parse(EXAMPLE).unwrap();
        assert_eq!(cfg.libraries.len(), 2);
        assert_eq!(cfg.libraries[1].kind, LibraryKind::Tv);
        assert!(!cfg.follow_symlinks);
        assert!(cfg.tmdb_api_key.is_none());
        assert_eq!(cfg.language, "en-US");
        assert_eq!(cfg.tmdb_concurrency, 8);
        assert!(cfg.download_stills);
        assert_eq!(cfg.mpv_path, "mpv");
        assert!(cfg.mpv_args.is_empty());
        assert!(cfg.watch);
        assert_eq!(cfg.player, PlayerMode::Auto);
        assert_eq!(Config::parse("player = \"external\"").unwrap().player, PlayerMode::External);
    }
}
