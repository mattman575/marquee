use std::path::PathBuf;
use std::sync::LazyLock;

use regex_lite::Regex;

use super::EpisodeGuess;
use super::clean::{clean_title, normalize_separators, tmdb_hint};
use crate::config::LibraryKind;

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
static SPECIALS_DIR: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^specials?$"));
static VERSION_PREFIX: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^v\d+\b"));

/// "Season 01" -> 1, "S2" -> 2, "Specials" -> 0.
pub fn season_from_dir(name: &str) -> Option<u32> {
    let name = name.trim();
    if SPECIALS_DIR.is_match(name) {
        return Some(0);
    }
    SEASON_DIR.captures(name).and_then(|c| c[1].parse().ok())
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

pub fn parse(dirs: &[String], stem: &str, kind: LibraryKind) -> Option<EpisodeGuess> {
    let season_dir = dirs.last().and_then(|d| season_from_dir(d));
    let m = strong_match(stem).or_else(|| weak_match(stem, season_dir.is_some()))?;

    if kind == LibraryKind::Mixed && !m.strong && season_dir.is_none() && !m.has_group {
        return None;
    }

    // Which folder names the show?
    let show_idx = if season_dir.is_some() {
        dirs.len().checked_sub(2)
    } else if kind == LibraryKind::Tv {
        (!dirs.is_empty()).then_some(0)
    } else {
        dirs.len().checked_sub(1)
    };

    let mut show = None;
    if let Some(i) = show_idx {
        let (t, y) = clean_title(&dirs[i]);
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
    Some(EpisodeGuess {
        show,
        show_year,
        show_tmdb_id,
        show_dir,
        season: m.season.or(season_dir).unwrap_or(1),
        episodes: m.episodes,
        title,
    })
}
