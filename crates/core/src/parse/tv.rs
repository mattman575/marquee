use std::path::PathBuf;
use std::sync::LazyLock;

use regex_lite::Regex;

use super::EpisodeGuess;
use super::clean::{clean_title, normalize, normalize_separators, tmdb_hint};

fn re(s: &str) -> Regex {
    Regex::new(s).unwrap()
}

// Strong patterns: they say "this is an episode" on their own.
static SXXEYY: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[^a-z0-9])(s(\d{1,4})[ ._-]?e(\d{1,4}))"));
static SXXEYY_CONT: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(?:-?s\d{1,4}e|[ ._]?-?[ ._]?e|-)(\d{1,4})(?:[^0-9]|$)"));
static NXNN: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[^a-z0-9])((\d{1,2})x(\d{2,3}))(?:[^0-9a-z]|$)"));
static NXNN_CONT: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(?:-?\d{1,2}x|-|x)(\d{2,3})(?:[^0-9]|$)"));
static WORDS: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)(?:^|[^a-z0-9])(season[ ._-]?(\d{1,3})[ ._-]*(?:episode|ep)[ ._-]?(\d{1,4}))(?:[^0-9]|$)")
});

// Weak patterns: need a season folder, a TV library, or a fansub [Group] tag.
static LEADING_GROUPS: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:\s*\[[^\]]*\])+\s*"));
static ANIME: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(.*?)[ ._]+-[ ._]+(\d{1,4})(?:v\d)?(?:[ ._\[(]|$)"));
static PREFIX_SEASON: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)[ ._-]+(?:s|season[ ._]?)(\d{1,2})$"));
static EP_ONLY: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)(?:^|[^a-z0-9])((?:episode|ep)[ ._-]?(\d{1,4})|e(\d{2,4}))(?:[^0-9]|$)")
});
static LEADING_NUM: LazyLock<Regex> = LazyLock::new(|| re(r"^(\d{1,3})(?:[ ._-]|$)"));

static SEASON_DIR: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)^(?:season|series|staffel|saison|temporada|s)[ ._-]*(\d{1,3})(?:[^0-9].*)?$")
});
static SPECIALS_DIR: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^(?:specials?|speicals?)$"));
static VERSION_PREFIX: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^v\d+\b"));
// "Show Season 2 (1080p)", "Show (2001) Season 1 S01 (...)" — but not "Season 1-6".
static SEASON_WORD: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)(?:^|[^a-z0-9])(?:season|series|staffel|saison|temporada)[ ._-]*(\d{1,3})([ ._]*[-–+&][ ._]*(?:s|season)?[ ._]*\d)?(?:[^0-9]|$)")
});
// "Legion (2017) S02", "Show.S01.COMPLETE.1080p" — but not "S01-S06" or "S01E02".
static SEASON_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[ ._(\[])s(\d{1,2})([ ._]*[-–+&][ ._]*s?\d)?(?:[ ._)\]]|$)"));
// "Frieren 2nd Season"
static NTH_SEASON: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[^a-z0-9])(\d{1,2})(?:st|nd|rd|th)[ ._-]*season(?:[^a-z]|$)"));
// Season (or season range) and everything after it, cut from a show folder name.
static SEASON_TAIL: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)[ ._\-–]*(?:(?:season|series)[ ._-]*\d{1,3}|\d{1,2}(?:st|nd|rd|th)[ ._-]*season)(?:[^0-9].*)?$")
});

/// "Season 01" -> 1, "S2" -> 2, "Specials" -> 0. Only folders that are *just* a season.
pub fn season_from_dir(name: &str) -> Option<u32> {
    let name = name.trim();
    if SPECIALS_DIR.is_match(name) {
        return Some(0);
    }
    SEASON_DIR.captures(name).and_then(|c| c[1].parse().ok())
}

/// A season named anywhere in a folder name: "Attack on Titan Season 2",
/// "Fleabag Season 1 (1080p)", "Legion (2017) S02", "Frieren 2nd Season".
/// Ranges ("Season 1-6", "S01-S03") are whole-show packs, not a season.
pub fn season_in_dir(name: &str) -> Option<u32> {
    if let Some(n) = season_from_dir(name) {
        return Some(n);
    }
    for pat in [&*SEASON_WORD, &*SEASON_TOKEN] {
        if let Some(c) = pat.captures(name) {
            if c.get(2).is_some() {
                return None; // a range
            }
            return c[1].parse().ok();
        }
    }
    NTH_SEASON.captures(name).and_then(|c| c[1].parse().ok())
}

/// "Saiki Kusuo no Psi-nan 2" inside "Saiki Kusuo no Psi-nan" -> 2.
fn sequel_number(show: &str, sub: &str) -> Option<u32> {
    let show = normalize(show);
    let (sub, _) = clean_title(sub);
    let rest = normalize(&sub).strip_prefix(&show)?.strip_prefix(' ')?.to_owned();
    rest.parse().ok().filter(|n| (2..=30).contains(n))
}

/// Show folder name without its season / season-range part.
fn strip_season(name: &str) -> &str {
    match SEASON_TAIL.find(name) {
        Some(m) if m.start() > 0 => &name[..m.start()],
        _ => name,
    }
}

#[derive(Debug)]
struct EpMatch {
    season: Option<u32>,
    episodes: Vec<u32>,
    prefix: String,
    suffix: String,
    strong: bool,
    has_group: bool,
}

/// Follow-on episode numbers after the first: `E01E02`, `E01-E03`, `E01-03`, `1x01-1x02`.
fn continue_eps(s: &str, mut pos: usize, first: u32, cont: &Regex) -> (Vec<u32>, usize) {
    let mut eps = vec![first];
    while let Some(c) = cont.captures(&s[pos..]) {
        let num = c.get(1).unwrap();
        let Ok(n) = num.as_str().parse::<u32>() else { break };
        let joiner = s[pos..pos + num.start()].to_ascii_lowercase();
        let explicit = joiner.contains('e') || joiner.contains('x');
        let last = *eps.last().unwrap();
        if n <= last || n > last + 50 || (!explicit && n > last + 20) {
            break;
        }
        if joiner.contains('-') {
            eps.extend(last + 1..=n);
        } else {
            eps.push(n);
        }
        pos += num.end();
    }
    (eps, pos)
}

fn strong_match(stem: &str) -> Option<EpMatch> {
    for (pat, cont) in [(&*SXXEYY, Some(&*SXXEYY_CONT)), (&*NXNN, Some(&*NXNN_CONT)), (&*WORDS, None)] {
        if let Some(c) = pat.captures(stem) {
            let whole = c.get(1).unwrap();
            let season = c[2].parse().ok()?;
            let first: u32 = c[3].parse().ok()?;
            let (episodes, end) = match cont {
                Some(cont) => continue_eps(stem, whole.end(), first, cont),
                None => (vec![first], whole.end()),
            };
            return Some(EpMatch {
                season: Some(season),
                episodes,
                prefix: stem[..whole.start()].to_owned(),
                suffix: stem[end..].to_owned(),
                strong: true,
                has_group: false,
            });
        }
    }
    None
}

fn weak_match(stem: &str, in_season_dir: bool) -> Option<EpMatch> {
    let (body, has_group) = match LEADING_GROUPS.find(stem) {
        Some(m) => (&stem[m.end()..], true),
        None => (stem, false),
    };

    // "[Group] Show - 05 [1080p]", "Show S2 - 13v2"
    if let Some(c) = ANIME.captures(body) {
        let num = c.get(2).unwrap();
        let n: u32 = num.as_str().parse().ok()?;
        let looks_like_year = num.as_str().len() == 4 && (1900..2100).contains(&n);
        if !looks_like_year {
            let mut prefix = c[1].to_owned();
            let mut season = None;
            if let Some(sc) = PREFIX_SEASON.captures(&prefix) {
                season = sc[1].parse().ok();
                let cut = sc.get(0).unwrap().start();
                prefix.truncate(cut);
            }
            return Some(EpMatch {
                season,
                episodes: vec![n],
                prefix,
                suffix: body[num.end()..].to_owned(),
                strong: false,
                has_group,
            });
        }
    }

    // "Show Ep 05", "Show E05"
    if let Some(c) = EP_ONLY.captures(body) {
        let whole = c.get(1).unwrap();
        let n: u32 = c.get(2).or(c.get(3))?.as_str().parse().ok()?;
        return Some(EpMatch {
            season: None,
            episodes: vec![n],
            prefix: body[..whole.start()].to_owned(),
            suffix: body[whole.end()..].to_owned(),
            strong: false,
            has_group,
        });
    }

    // "Season 1/02 - Pilot.mkv"
    if in_season_dir && let Some(c) = LEADING_NUM.captures(body) {
        let num = c.get(1).unwrap();
        return Some(EpMatch {
            season: None,
            episodes: vec![num.as_str().parse().ok()?],
            prefix: String::new(),
            suffix: body[num.end()..].to_owned(),
            strong: false,
            has_group,
        });
    }
    None
}

/// Episode title from whatever follows the SxxEyy token; None if it's only junk.
fn episode_title(suffix: &str) -> Option<String> {
    let s = suffix.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '.' | '_'));
    let s = VERSION_PREFIX.replace(s, "");
    let s = normalize_separators(&s);
    // A trailing parenthesised year after an episode title is noise, not part of it.
    let (t, _) = clean_title(&format!("x {s}"));
    let t = t.strip_prefix('x').unwrap_or(&t).trim().to_owned();
    (!t.is_empty()).then_some(t)
}

/// Where the files sit, as far as finding the show goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// One folder per show, starting at `dirs[base]` (TV library, or a "Shows" folder).
    Shows { base: usize },
    /// Anything goes (mixed library outside a "Shows" folder): be careful.
    Loose,
}

/// Episode number in a file name, ignoring folders. `None` for SxxEyy-style names,
/// which carry their own season and are never renumbered.
pub fn loose_episode_number(stem: &str) -> Option<u32> {
    if strong_match(stem).is_some() {
        return None;
    }
    weak_match(stem, true).and_then(|m| (m.season.is_none()).then(|| m.episodes[0]))
}

pub fn parse(dirs: &[String], stem: &str, layout: Layout) -> Option<EpisodeGuess> {
    // Which folder names the show?
    let show_idx = match layout {
        Layout::Shows { base } => dirs.get(base).filter(|d| season_from_dir(d).is_none()).map(|_| base),
        Layout::Loose => match dirs.iter().position(|d| season_in_dir(d).is_some()) {
            Some(0) => (season_from_dir(&dirs[0]).is_none()).then_some(0),
            Some(i) => Some(i - 1),
            None => dirs.len().checked_sub(1),
        },
    };

    // "Saiki Kusuo no Psi-nan/Saiki Kusuo no Psi-nan Kanketsu-hen/" is a spin-off with
    // its own TMDB entry, not a season: it becomes the show.
    let mut show_idx = show_idx;
    while let Some(i) = show_idx {
        let parent = normalize(&clean_title(strip_season(&dirs[i])).0);
        let spin_off = dirs.get(i + 1).filter(|d| season_in_dir(d).is_none()).is_some_and(|d| {
            let child = normalize(&clean_title(strip_season(d)).0);
            child
                .strip_prefix(&parent)
                .and_then(|r| r.strip_prefix(' '))
                .is_some_and(|rest| !rest.bytes().all(|b| b.is_ascii_digit()))
        });
        if !spin_off {
            break;
        }
        show_idx = Some(i + 1);
    }

    // Season from the folders below the show: "Specials" anywhere wins, else the deepest.
    let below = show_idx.map_or(0, |i| i + 1);
    let show_name = show_idx.map(|i| clean_title(strip_season(&dirs[i])).0);
    let mut season_dir: Option<(usize, u32)> = None;
    for (i, d) in dirs.iter().enumerate().skip(below) {
        let s = season_in_dir(d).or_else(|| show_name.as_deref().and_then(|n| sequel_number(n, d)));
        if let Some(s) = s
            && season_dir.is_none_or(|(_, prev)| prev != 0)
        {
            season_dir = Some((i, s));
        }
    }
    // "IT - Welcome to Derry - Season 1/" is both the show and its season.
    let show_season = show_idx.and_then(|i| season_in_dir(&dirs[i]));

    let in_season_dir = season_dir.is_some() || show_season.is_some();
    let m = strong_match(stem).or_else(|| weak_match(stem, in_season_dir))?;
    if layout == Layout::Loose && !m.strong && !in_season_dir && !m.has_group {
        return None;
    }

    let mut show = None;
    if let Some(i) = show_idx {
        let (t, y) = clean_title(strip_season(&dirs[i]));
        if !t.is_empty() {
            let rel: PathBuf = dirs[..=i].iter().collect();
            show = Some((t, y, Some(rel), tmdb_hint(&dirs[i])));
        }
    }
    let (show, show_year, show_dir, show_tmdb_id) = match show {
        Some(s) => s,
        None => {
            let (t, y) = clean_title(&m.prefix);
            if t.is_empty() {
                return None;
            }
            (t, y, None, tmdb_hint(&m.prefix))
        }
    };

    let title = if m.episodes.len() == 1 { episode_title(&m.suffix) } else { None };
    let (season, numbered_in) = match (m.season, season_dir) {
        (Some(s), _) => (s, None),
        (None, Some((i, s))) => (s, (!m.strong).then(|| dirs[..=i].iter().collect())),
        (None, None) => (show_season.unwrap_or(1), None),
    };
    Some(EpisodeGuess {
        show,
        show_year,
        show_tmdb_id,
        show_dir,
        season,
        episodes: m.episodes,
        title,
        season_dir: numbered_in,
    })
}
