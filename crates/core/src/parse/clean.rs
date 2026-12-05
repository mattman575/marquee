//! Turning messy release names into a title (+ year).

use std::sync::LazyLock;

use regex_lite::Regex;

static ID_TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[\[{(]\s*(tmdbid|tmdb|imdbid|imdb|tvdbid|tvdb)\s*[-=: ]\s*([a-z0-9]+)\s*[\]})]").unwrap()
});
static BRACKETS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]]*\]|\{[^}]*\}").unwrap());
static PAREN_YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\((\d{4})\)").unwrap());
static RESOLUTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\d{3,4}[pi]$").unwrap());
static SEASON_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^s\d{1,4}(e\d+.*)?$|^\d{1,2}x\d{2,3}$").unwrap());

const JUNK: &[&str] = &[
    "4k",
    "uhd",
    "hdr",
    "hdr10",
    "hdr10+",
    "dv",
    "dovi",
    "sdr",
    "bluray",
    "blu-ray",
    "bdrip",
    "brrip",
    "bdremux",
    "remux",
    "webrip",
    "web-dl",
    "webdl",
    "web-rip",
    "hdtv",
    "hdtvrip",
    "hdrip",
    "dvdrip",
    "dvdscr",
    "dvd5",
    "dvd9",
    "xvid",
    "divx",
    "hevc",
    "avc",
    "10bit",
    "8bit",
    "aac",
    "ac3",
    "eac3",
    "dts",
    "dts-hd",
    "truehd",
    "atmos",
    "flac",
    "mp3",
    "proper",
    "repack",
    "internal",
    "limited",
    "unrated",
    "extended",
    "remastered",
    "imax",
    "multi",
    "subbed",
    "dubbed",
    "nf",
    "amzn",
    "dsnp",
    "hmax",
    "atvp",
    "hulu",
    "pcok",
    "criterion",
];
const JUNK_PREFIX: &[&str] = &["x26", "h26", "h.26", "ddp", "dd5", "dd2", "aac2", "aac5", "dts-"];

fn is_junk(token: &str) -> bool {
    let t = token.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | '-')).to_ascii_lowercase();
    if t.is_empty() {
        return false;
    }
    JUNK.contains(&t.as_str())
        || JUNK_PREFIX.iter().any(|p| t.starts_with(p))
        || RESOLUTION.is_match(&t)
        || SEASON_TOKEN.is_match(&t)
}

fn as_year(token: &str) -> Option<u16> {
    let t = token.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | '.'));
    if t.len() != 4 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let y: u16 = t.parse().ok()?;
    (1880..=2100).contains(&y).then_some(y)
}

/// `[tmdbid-123]`, `{tmdb-123}`, `(tmdb=123)` (Jellyfin/Plex/Emby folder tags).
pub fn tmdb_hint(raw: &str) -> Option<u32> {
    ID_TAG.captures_iter(raw).find_map(|c| {
        let kind = c.get(1)?.as_str().to_ascii_lowercase();
        if kind.starts_with("tmdb") { c.get(2)?.as_str().parse().ok() } else { None }
    })
}

/// Replace `.`/`_` word separators with spaces. Dots are only treated as
/// separators when they outnumber spaces, so "Mr. Robot" survives.
pub fn normalize_separators(raw: &str) -> String {
    let s = raw.replace('_', " ");
    let dots = s.matches('.').count();
    let spaces = s.matches(' ').count();
    if dots > spaces { s.replace('.', " ") } else { s }
}

fn finish(s: &str) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '_' | '.' | ',' | ':' | '('))
        .to_owned()
}

/// Clean a file stem or folder name into `(title, year)`.
///
/// Year rules: a parenthesised year wins (`2001 A Space Odyssey (1968)`); otherwise
/// the last bare year that isn't the first word (`Blade.Runner.2049.2017.1080p`,
/// but `1917.1080p` keeps 1917 as the title).
pub fn clean_title(raw: &str) -> (String, Option<u16>) {
    let s = ID_TAG.replace_all(raw, " ");
    let s = BRACKETS.replace_all(&s, " ");
    let s = normalize_separators(&s);

    if let Some(m) = PAREN_YEAR.captures_iter(&s).filter(|c| as_year(&c[1]).is_some()).last() {
        let whole = m.get(0).unwrap();
        let year = as_year(&m[1]);
        let before = &s[..whole.start()];
        let after = finish(&s[whole.end()..]);
        if !finish(before).is_empty() {
            return (cut_junk(before), year);
        }
        if after.is_empty() {
            // "(2010)" alone: a year, no title.
            return (String::new(), year);
        }
    }

    let tokens: Vec<&str> = s.split_whitespace().collect();
    let end = tokens.iter().enumerate().skip(1).find(|(_, t)| is_junk(t)).map_or(tokens.len(), |(i, _)| i);
    let tokens = &tokens[..end];

    if let Some(i) = (1..tokens.len()).rev().find(|&i| as_year(tokens[i]).is_some()) {
        return (finish(&tokens[..i].join(" ")), as_year(tokens[i]));
    }
    (finish(&tokens.join(" ")), None)
}

/// Junk-cut only, no year extraction (for episode titles and pre-year text).
pub fn cut_junk(raw: &str) -> String {
    let s = BRACKETS.replace_all(raw, " ");
    let s = normalize_separators(&s);
    let tokens: Vec<&str> = s.split_whitespace().collect();
    let end = tokens.iter().enumerate().skip(1).find(|(_, t)| is_junk(t)).map_or(tokens.len(), |(i, _)| i);
    finish(&tokens[..end].join(" "))
}

/// Dedupe key: lowercase alphanumerics, single spaces, `&` == `and`.
pub fn normalize(title: &str) -> String {
    let lower = title.to_lowercase().replace('&', " and ");
    let mut out = String::with_capacity(lower.len());
    for word in lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Sort key: normalized, leading article dropped.
pub fn sort_key(title: &str) -> String {
    let n = normalize(title);
    for article in ["the ", "a ", "an "] {
        if let Some(rest) = n.strip_prefix(article)
            && !rest.is_empty()
        {
            return rest.to_owned();
        }
    }
    n
}
