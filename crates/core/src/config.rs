//! `~/.config/marquee/config.toml`. `TMDB_API_KEY` in the environment overrides the file.

use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::Deserialize;

use crate::{Error, Result};

/// The commented example config (also the starter file written on first run).
pub const EXAMPLE: &str = include_str!("../../../config.example.toml");

/// What a library folder holds; decides how files are parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LibraryKind {
    /// Only movies.
    Movies,
    /// Only TV shows.
    Tv,
    /// Both (decided per file).
    Mixed,
}

impl LibraryKind {
    /// Every value, in the order the UI offers them.
    pub const ALL: [LibraryKind; 3] = [LibraryKind::Mixed, LibraryKind::Movies, LibraryKind::Tv];

    /// Human-readable name for the UI.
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

    /// The value as written in `config.toml`.
    pub fn as_str(self) -> &'static str {
        match self {
            LibraryKind::Movies => "movies",
            LibraryKind::Tv => "tv",
            LibraryKind::Mixed => "mixed",
        }
    }
}

/// One `[[library]]` folder.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Library {
    /// Folder path (`~` expanded).
    pub path: PathBuf,
    /// What the folder holds.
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

/// How the GUI plays files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlayerMode {
    /// Embedded libmpv if it loads, else a separate mpv window.
    #[default]
    Auto,
    /// Embedded libmpv only.
    Embedded,
    /// Always a separate mpv window.
    External,
}

/// The parsed `config.toml`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// TMDB v3 API key or v4 read token (`TMDB_API_KEY` overrides it).
    #[serde(default)]
    pub tmdb_api_key: Option<String>,
    /// OMDb key (free at omdbapi.com) for Rotten Tomatoes, IMDb and Metacritic
    /// scores. Optional: without it those scores are just not shown.
    #[serde(default)]
    pub omdb_api_key: Option<String>,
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
    /// Library folders (`[[library]]` blocks).
    #[serde(default, rename = "library")]
    pub libraries: Vec<Library>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            tmdb_api_key: None,
            omdb_api_key: None,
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

impl PlayerMode {
    /// Every value, in the order the UI offers them.
    pub const ALL: [PlayerMode; 3] = [PlayerMode::Auto, PlayerMode::Embedded, PlayerMode::External];

    /// The value as written in `config.toml`.
    pub fn as_str(self) -> &'static str {
        match self {
            PlayerMode::Auto => "auto",
            PlayerMode::Embedded => "embedded",
            PlayerMode::External => "external",
        }
    }

    /// Human-readable name for the UI.
    pub fn label(self) -> &'static str {
        match self {
            PlayerMode::Auto => "Built-in, or mpv window if libmpv is missing",
            PlayerMode::Embedded => "Built-in only",
            PlayerMode::External => "Separate mpv window",
        }
    }
}

/// Limits enforced when saving settings.
pub const CONCURRENCY_RANGE: std::ops::RangeInclusive<usize> = 1..=32;

/// XDG config / data / cache directories for marquee.
pub fn project_dirs() -> Result<ProjectDirs> {
    ProjectDirs::from("", "", "marquee").ok_or_else(|| Error::Config("could not determine home directory".into()))
}

/// `~/.config/marquee/config.toml`.
pub fn default_config_path() -> Result<PathBuf> {
    Ok(project_dirs()?.config_dir().join("config.toml"))
}

impl Config {
    /// Read and parse a config file, applying the `TMDB_API_KEY` override.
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

    /// The file's own values (no `TMDB_API_KEY` override): what the settings
    /// screen edits.
    pub fn load_file(path: &Path) -> Result<Self> {
        Self::parse(&read_or_starter(path)?)
    }

    /// Parse config text (expands `~`, drops empty keys).
    pub fn parse(text: &str) -> Result<Self> {
        let mut cfg: Config = toml::from_str(text)?;
        for lib in &mut cfg.libraries {
            lib.path = expand_tilde(&lib.path);
        }
        if let Some(p) = &cfg.db_path {
            cfg.db_path = Some(expand_tilde(p));
        }
        cfg.tmdb_api_key = cfg.tmdb_api_key.filter(|k| !k.trim().is_empty());
        cfg.omdb_api_key = cfg.omdb_api_key.filter(|k| !k.trim().is_empty());
        Ok(cfg)
    }

    /// The database file: `db_path` if set, else the XDG data dir.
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
            return Err(Error::Config(format!(
                "{} is inside the library folder {}",
                folder.display(),
                lib.path.display()
            )));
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

/// Write every top-level setting of `new` into the config file at `path`.
/// Lines for settings that didn't change are left alone, as are comments and
/// the `[[library]]` blocks; a setting that isn't in the file yet is added
/// next to its commented-out example (or at the end of the top section), but
/// only if it differs from the default.
pub fn save_settings(path: &Path, new: &Config) -> Result<()> {
    if new.language.trim().is_empty() {
        return Err(Error::Config("language can't be empty (e.g. en-US)".into()));
    }
    if !CONCURRENCY_RANGE.contains(&new.tmdb_concurrency) {
        return Err(Error::Config(format!(
            "concurrent requests must be {}–{}",
            CONCURRENCY_RANGE.start(),
            CONCURRENCY_RANGE.end()
        )));
    }
    if new.mpv_path.trim().is_empty() {
        return Err(Error::Config("mpv program can't be empty".into()));
    }
    let text = read_or_starter(path)?;
    let old = Config::parse(&text)?;
    let d = Config::default();
    let s = |v: &str| toml::Value::String(v.to_owned()).to_string();
    let b = |v: bool| v.to_string();
    let path_str = |p: &Option<PathBuf>| -> Result<Option<String>> {
        p.as_ref()
            .map(|p| p.to_str().map(s).ok_or_else(|| Error::Config("database path is not valid UTF-8".into())))
            .transpose()
    };
    // (key, changed, value to write (None = remove the line), is default)
    let fields: Vec<(&str, bool, Option<String>, bool)> = vec![
        (
            "tmdb_api_key",
            old.tmdb_api_key != new.tmdb_api_key,
            Some(s(new.tmdb_api_key.as_deref().unwrap_or("").trim())),
            new.tmdb_api_key.is_none(),
        ),
        (
            "omdb_api_key",
            old.omdb_api_key != new.omdb_api_key,
            Some(s(new.omdb_api_key.as_deref().unwrap_or("").trim())),
            new.omdb_api_key.is_none(),
        ),
        ("language", old.language != new.language, Some(s(new.language.trim())), new.language == d.language),
        (
            "tmdb_concurrency",
            old.tmdb_concurrency != new.tmdb_concurrency,
            Some(new.tmdb_concurrency.to_string()),
            new.tmdb_concurrency == d.tmdb_concurrency,
        ),
        (
            "download_stills",
            old.download_stills != new.download_stills,
            Some(b(new.download_stills)),
            new.download_stills,
        ),
        ("player", old.player != new.player, Some(s(new.player.as_str())), new.player == d.player),
        ("mpv_path", old.mpv_path != new.mpv_path, Some(s(new.mpv_path.trim())), new.mpv_path == d.mpv_path),
        (
            "mpv_args",
            old.mpv_args != new.mpv_args,
            Some(toml::Value::Array(new.mpv_args.iter().map(|a| toml::Value::String(a.clone())).collect()).to_string()),
            new.mpv_args.is_empty(),
        ),
        ("watch", old.watch != new.watch, Some(b(new.watch)), new.watch),
        (
            "follow_symlinks",
            old.follow_symlinks != new.follow_symlinks,
            Some(b(new.follow_symlinks)),
            !new.follow_symlinks,
        ),
        ("db_path", old.db_path != new.db_path, path_str(&new.db_path)?, new.db_path.is_none()),
    ];
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    for (key, changed, value, is_default) in fields {
        if changed {
            set_top_level(&mut lines, key, value.as_deref(), is_default);
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    let check = Config::parse(&out)?;
    let mut expect = new.clone();
    expect.libraries = old.libraries.clone();
    expect.tmdb_api_key = expect.tmdb_api_key.filter(|k| !k.trim().is_empty()).map(|k| k.trim().to_owned());
    expect.omdb_api_key = expect.omdb_api_key.filter(|k| !k.trim().is_empty()).map(|k| k.trim().to_owned());
    expect.language = expect.language.trim().to_owned();
    expect.mpv_path = expect.mpv_path.trim().to_owned();
    if check != expect {
        return Err(Error::Config("could not update the config file safely; edit it by hand".into()));
    }
    write_atomic(path, &out)
}

/// `key = value` in the top-level section (before the first `[table]`).
fn set_top_level(lines: &mut Vec<String>, key: &str, value: Option<&str>, is_default: bool) {
    let top_end = lines.iter().position(|l| l.trim_start().starts_with('[')).unwrap_or(lines.len());
    let assigns = |line: &str, commented: bool| {
        let mut t = line.trim_start();
        if commented {
            let Some(rest) = t.strip_prefix('#') else { return false };
            t = rest.trim_start();
        }
        t.strip_prefix(key).is_some_and(|rest| rest.trim_start().starts_with('='))
    };
    if let Some(i) = (0..top_end).find(|&i| assigns(&lines[i], false)) {
        // A multi-line array runs until its brackets balance.
        let mut end = i;
        let mut depth = 0i32;
        loop {
            depth += bracket_depth(&lines[end]);
            if depth <= 0 || end + 1 >= top_end {
                break;
            }
            end += 1;
        }
        match value {
            Some(v) => {
                lines.splice(i..=end, [format!("{key} = {v}")]);
            }
            None => {
                lines.drain(i..=end);
            }
        }
        return;
    }
    let Some(v) = value.filter(|_| !is_default) else { return };
    let line = format!("{key} = {v}");
    match (0..top_end).find(|&i| assigns(&lines[i], true)) {
        Some(i) => lines.insert(i + 1, line),
        None => {
            // End of the top section, before its trailing blank/comment lines
            // (they usually introduce the first table).
            let mut at = top_end;
            while at > 0 && (lines[at - 1].trim().is_empty() || lines[at - 1].trim_start().starts_with('#')) {
                at -= 1;
            }
            lines.insert(at, line);
        }
    }
}

/// Net `[` minus `]` outside strings and comments.
fn bracket_depth(line: &str) -> i32 {
    let mut depth = 0;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in line.chars() {
        match quote {
            Some(q) => {
                if escaped {
                    escaped = false;
                } else if c == '\\' && q == '"' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' => quote = Some(c),
                '#' => break,
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            },
        }
    }
    depth
}

/// Split an mpv argument string the way a shell would (spaces separate,
/// quotes group, backslash escapes).
pub fn split_args(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') | (None, '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                has = true;
            }
            (None, c) if c.is_whitespace() => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                has = false;
            }
            (None, c) => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Inverse of `split_args` (quotes only where needed).
pub fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if !a.is_empty() && !a.contains(|c: char| c.is_whitespace() || "\"'\\".contains(c)) {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', "'\"'\"'"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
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
        std::fs::write(
            &path,
            format!("{text}\n[[library]]\npath = {:?}\nkind = \"movies\"\n", ghost_parent.join("Gone")),
        )
        .unwrap();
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
    fn save_settings_edits_only_what_changed() {
        let dir = std::env::temp_dir().join(format!("marquee-set-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let original = format!(
            "{}\nmpv_args = [\n  \"--fs\", # full\n  \"--a=[x]\",\n]\n# keep me\n\n[[library]]\npath = \"/m\"\nkind = \"movies\"\n",
            EXAMPLE
                .replace("tmdb_api_key = \"\"", "tmdb_api_key = \"old\"   # my key")
                .split("# kind = ")
                .next()
                .unwrap()
        );
        std::fs::write(&path, &original).unwrap();
        let mut c = Config::load_file(&path).unwrap();
        assert_eq!(c.mpv_args, ["--fs", "--a=[x]"]);

        // Unchanged → file untouched.
        save_settings(&path, &c).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        c.tmdb_api_key = Some(" new ".into());
        c.language = "de-DE".into();
        c.player = PlayerMode::External;
        c.mpv_args = vec!["--hwdec=auto".into(), "--title=a b".into()];
        c.follow_symlinks = true;
        c.db_path = Some(dir.join("x.db"));
        c.libraries.clear(); // ignored: folders are edited separately
        save_settings(&path, &c).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let back = Config::parse(&text).unwrap();
        assert_eq!(back.tmdb_api_key.as_deref(), Some("new"));
        assert_eq!((back.language.as_str(), back.player, back.follow_symlinks), ("de-DE", PlayerMode::External, true));
        assert_eq!(back.mpv_args, ["--hwdec=auto", "--title=a b"]);
        assert_eq!(back.libraries.len(), 1);
        assert!(text.contains("# keep me") && text.contains("# player = \"auto\"\nplayer = \"external\""), "{text}");
        assert!(!text.contains("\"--fs\", # full"), "old multi-line array fully replaced");

        // Back to defaults: present lines are rewritten, db_path removed.
        let mut d = Config { libraries: back.libraries.clone(), ..Default::default() };
        save_settings(&path, &d).unwrap();
        let back = Config::load_file(&path).unwrap();
        assert_eq!(back, d);
        assert!(!std::fs::read_to_string(&path).unwrap().lines().any(|l| l.starts_with("db_path")));

        d.tmdb_concurrency = 0;
        assert!(save_settings(&path, &d).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn args_round_trip() {
        let args = split_args(r#"--fs  --title="a b" --x='it''s' c\ d """#);
        assert_eq!(args, ["--fs", "--title=a b", "--x=its", "c d", ""]);
        let tricky = vec!["--a=it's".to_owned(), "b c".into(), "".into(), "--plain".into()];
        assert_eq!(split_args(&join_args(&tricky)), tricky);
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
