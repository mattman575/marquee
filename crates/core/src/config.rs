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
    pub const ALL: [LibraryKind; 3] = [LibraryKind::Mixed, LibraryKind::Movies, LibraryKind::Tv];

    pub fn label(self) -> &'static str {
        match self {
            LibraryKind::Movies => "Movies",
            LibraryKind::Tv => "TV shows",
            LibraryKind::Mixed => "Movies and TV (detect)",
        }
    }

    /// Best guess from a folder's name ("TV Shows" → Tv, "Films" → Movies).
    pub fn guess(path: &Path) -> LibraryKind {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| name.split(|c: char| !c.is_alphanumeric()).any(|t| t == *w));
        if has(&["tv", "shows", "show", "series", "serien", "anime"]) {
            LibraryKind::Tv
        } else if has(&["movies", "movie", "films", "film", "cinema"]) {
            LibraryKind::Movies
        } else {
            LibraryKind::Mixed
        }
    }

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

// ---------------------------------------------------------------- editing

/// A new config file: the documented example without its sample libraries.
pub fn starter() -> String {
    let cut = EXAMPLE.find("# kind = ").unwrap_or(EXAMPLE.len());
    format!("{}# Library folders (added from the app, or by hand):\n", &EXAMPLE[..cut])
}

fn write_atomic(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Create `path` from `starter()` if it doesn't exist. Returns true if created.
pub fn ensure_exists(path: &Path) -> Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    write_atomic(path, &starter())?;
    Ok(true)
}

fn read_or_starter(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(starter()),
        Err(e) => Err(e.into()),
    }
}

/// Add a library folder to the config file at `path`, keeping everything else
/// (comments included) as it is. Refuses folders that are already a library,
/// inside one, or contain one (files would belong to two libraries) — except
/// configured folders that don't exist (e.g. the sample ones): those are
/// replaced. Returns the folders that were replaced.
pub fn add_library(path: &Path, folder: &Path, kind: LibraryKind) -> Result<Vec<PathBuf>> {
    let folder = expand_tilde(folder);
    let mut replaced = Vec::new();
    if path.exists() {
        let cfg = Config::parse(&std::fs::read_to_string(path)?)?;
        for lib in cfg.libraries {
            let overlaps = lib.path == folder || folder.starts_with(&lib.path) || lib.path.starts_with(&folder);
            if overlaps && !lib.path.exists() && remove_library(path, &lib.path)? {
                replaced.push(lib.path);
            }
        }
    }
    let text = read_or_starter(path)?;
    let cfg = Config::parse(&text)?;
    if !folder.is_absolute() {
        return Err(Error::Config(format!("{} is not an absolute path", folder.display())));
    }
    if !folder.is_dir() {
        return Err(Error::Config(format!("{} is not a folder", folder.display())));
    }
    for lib in &cfg.libraries {
        if lib.path == folder {
            return Err(Error::Config(format!("{} is already a library folder", folder.display())));
        }
        if folder.starts_with(&lib.path) {
            return Err(Error::Config(format!("{} is inside the library folder {}", folder.display(), lib.path.display())));
        }
        if lib.path.starts_with(&folder) {
            return Err(Error::Config(format!(
                "{} contains the library folder {} — remove that one first",
                folder.display(),
                lib.path.display()
            )));
        }
    }
    let path_str = folder.to_str().ok_or_else(|| Error::Config("folder path is not valid UTF-8".into()))?;
    let mut new = text.trim_end().to_owned();
    new.push_str(&format!(
        "\n\n[[library]]\npath = {}\nkind = \"{}\"\n",
        toml::Value::String(path_str.to_owned()),
        kind.as_str()
    ));
    let check = Config::parse(&new)?;
    if check.libraries.len() != cfg.libraries.len() + 1 {
        return Err(Error::Config("could not add the folder to the config file; edit it by hand".into()));
    }
    write_atomic(path, &new)?;
    Ok(replaced)
}

/// Remove the `[[library]]` block for `folder` from the config file.
/// Returns false if there was none.
pub fn remove_library(path: &Path, folder: &Path) -> Result<bool> {
    let text = std::fs::read_to_string(path)?;
    let before = Config::parse(&text)?;
    // Split into blocks at table headers; a block is its header line + body.
    let mut blocks: Vec<String> = vec![String::new()];
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with('[') {
            blocks.push(String::new());
        }
        blocks.last_mut().expect("non-empty").push_str(line);
    }
    let target = expand_tilde(folder);
    let before_len = blocks.len();
    blocks.retain(|b| {
        if b.trim_start().starts_with("[[library]]")
            && let Ok(c) = Config::parse(b)
        {
            return !c.libraries.iter().any(|l| l.path == target);
        }
        true
    });
    if blocks.len() == before_len {
        return Ok(false);
    }
    let new = blocks.concat();
    let after = Config::parse(&new)?;
    if after.libraries.len() + 1 != before.libraries.len() {
        return Err(Error::Config("could not remove the folder from the config file; edit it by hand".into()));
    }
    write_atomic(path, &new)?;
    Ok(true)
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
    fn add_and_remove_libraries_keep_the_rest() {
        let dir = std::env::temp_dir().join(format!("marquee-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (movies, tv, inner) = (dir.join("Movies"), dir.join("TV \"Shows\""), dir.join("Movies/Sub"));
        for d in [&movies, &tv, &inner] {
            std::fs::create_dir_all(d).unwrap();
        }
        let path = dir.join("config.toml");

        // A missing config starts from the documented starter (no sample libraries).
        assert!(ensure_exists(&path).unwrap());
        assert!(Config::load(&path).unwrap().libraries.is_empty());
        std::fs::write(&path, format!("{}\n# my note\nlanguage = \"de-DE\"\n", starter())).unwrap();

        add_library(&path, &movies, LibraryKind::Movies).unwrap();
        add_library(&path, &tv, LibraryKind::Tv).unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.libraries.len(), 2);
        assert_eq!(cfg.libraries[1].path, tv, "quotes in the path survive");
        assert_eq!(cfg.language, "de-DE");

        for bad in [&movies, &inner, &dir, &dir.join("nope")] {
            assert!(add_library(&path, bad, LibraryKind::Mixed).is_err(), "{}", bad.display());
        }

        // A configured folder that doesn't exist doesn't block its parent: it's replaced.
        let ghost_parent = dir.join("Videos");
        std::fs::create_dir_all(&ghost_parent).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{text}\n[[library]]\npath = {:?}\nkind = \"movies\"\n", ghost_parent.join("Gone"))).unwrap();
        assert_eq!(add_library(&path, &ghost_parent, LibraryKind::Mixed).unwrap(), vec![ghost_parent.join("Gone")]);
        assert!(remove_library(&path, &ghost_parent).unwrap());

        assert!(remove_library(&path, &movies).unwrap());
        assert!(!remove_library(&path, &movies).unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my note"));
        let cfg = Config::parse(&text).unwrap();
        assert_eq!(cfg.libraries.len(), 1);
        assert_eq!(cfg.libraries[0].kind, LibraryKind::Tv);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn kind_guesses() {
        assert_eq!(LibraryKind::guess(Path::new("/m/TV Shows")), LibraryKind::Tv);
        assert_eq!(LibraryKind::guess(Path::new("/m/Films")), LibraryKind::Movies);
        assert_eq!(LibraryKind::guess(Path::new("/m/Media")), LibraryKind::Mixed);
        assert_eq!(LibraryKind::guess(Path::new("/m/Television")), LibraryKind::Mixed);
    }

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
