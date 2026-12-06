//! Between Rust and Lua: events and queries go in as plain tables, provider and
//! parser results come back and are checked here.

use std::path::{Path, PathBuf};

use marquee_core::config::LibraryKind;
use marquee_core::hooks::{Event, ParseOverride};
use marquee_core::parse::{EpisodeGuess, MovieGuess, Parsed};
use marquee_meta::provider::{Candidate, Details, EpisodeDetails, ItemKind, Query, SeasonDetails};
use mlua::{Lua, LuaSerdeExt, Table, Value};
use serde::Deserialize;
use serde_json::{Value as Json, json};

/// JSON -> Lua, with JSON `null` as Lua `nil` (so `if item.overview then` works).
pub fn to_lua(lua: &Lua, v: &Json) -> mlua::Result<Value> {
    let opts = mlua::serde::SerializeOptions::new().serialize_none_to_null(false).serialize_unit_to_null(false);
    lua.to_value_with(v, opts)
}

/// Lua -> JSON (for `json.encode` and `storage`).
pub fn from_lua(lua: &Lua, v: Value) -> mlua::Result<Json> {
    lua.from_value(v)
}

/// The Lua event name and its argument.
pub fn event(e: &Event) -> (&'static str, Json) {
    match e {
        Event::ScanComplete { libraries, duration_ms } => (
            "scan_complete",
            json!({
                "libraries": libraries.iter().map(|l| json!({
                    "root": l.root, "kind": l.kind.as_str(), "added": l.added, "updated": l.updated,
                    "missing": l.missing, "unknown": l.unknown, "skipped": l.skipped,
                })).collect::<Vec<_>>(),
                "duration_ms": duration_ms,
            }),
        ),
        Event::ItemsAdded { items } => (
            "item_added",
            json!({
                "items": items.iter().map(|i| json!({
                    "kind": i.kind.as_str(), "id": i.id, "title": i.title, "year": i.year, "path": i.path,
                    "show_id": i.show_id, "show": i.show, "season": i.season, "episode": i.episode,
                })).collect::<Vec<_>>(),
            }),
        ),
        Event::PlaybackStart { kind, id, episode_ids, title, path, position } => (
            "playback_start",
            json!({ "kind": kind.as_str(), "id": id, "episode_ids": episode_ids, "title": title, "path": path,
                    "position": position }),
        ),
        Event::PlaybackProgress { kind, id, position, duration, paused, reason } => (
            "playback_progress",
            json!({ "kind": kind.as_str(), "id": id, "position": position, "duration": duration, "paused": paused,
                    "reason": reason.as_str() }),
        ),
        Event::PlaybackStop { kind, id, position, duration, finished } => (
            "playback_stop",
            json!({ "kind": kind.as_str(), "id": id, "position": position, "duration": duration,
                    "finished": finished }),
        ),
        Event::Watched { kind, id, watched } => {
            ("watched", json!({ "kind": kind.as_str(), "id": id, "watched": watched }))
        }
    }
}

/// Every event name plugins can subscribe to.
pub const EVENTS: &[&str] =
    &["scan_complete", "item_added", "playback_start", "playback_progress", "playback_stop", "watched"];

/// A provider query as a Lua table.
pub fn query(lua: &Lua, q: &Query) -> mlua::Result<Value> {
    to_lua(
        lua,
        &json!({ "kind": q.kind.as_str(), "title": q.title, "year": q.year, "path": q.path, "imdb_id": q.imdb_id }),
    )
}

/// A string or whole-number id.
fn id_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.to_str().ok()?.to_owned()).filter(|s| !s.is_empty()),
        Value::Integer(i) => Some(i.to_string()),
        Value::Number(n) if n.fract() == 0.0 && n.is_finite() => Some((*n as i64).to_string()),
        _ => None,
    }
}

fn year_of(v: Option<i64>) -> Option<u16> {
    v.and_then(|y| u16::try_from(y).ok()).filter(|y| (1800..=2200).contains(y))
}

/// `search`'s return: a list of `{ id, title, year, score }` (nil = nothing).
pub fn candidates(v: Value) -> Result<Vec<Candidate>, String> {
    let t = match v {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        other => return Err(format!("search must return a list of candidates, not a {}", other.type_name())),
    };
    let mut out = Vec::new();
    for (i, entry) in t.sequence_values::<Table>().enumerate() {
        let c = entry.map_err(|_| format!("candidate {} is not a table", i + 1))?;
        let id = id_of(&c.get::<Value>("id").unwrap_or(Value::Nil))
            .ok_or_else(|| format!("candidate {} has no id (a string or number)", i + 1))?;
        let title: Option<String> = c.get("title").map_err(|e| format!("candidate {}: title: {e}", i + 1))?;
        let year: Option<i64> = c.get("year").map_err(|e| format!("candidate {}: year: {e}", i + 1))?;
        let score: Option<f64> = c.get("score").map_err(|e| format!("candidate {}: score: {e}", i + 1))?;
        out.push(Candidate {
            id,
            title: title.unwrap_or_default(),
            year: year_of(year),
            score: score.unwrap_or(1.0).clamp(0.0, 1.0),
        });
    }
    Ok(out)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LuaEpisode {
    number: Option<i64>,
    episode: Option<i64>,
    title: Option<String>,
    overview: Option<String>,
    air_date: Option<String>,
    runtime: Option<i64>,
    still_url: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LuaSeason {
    number: Option<i64>,
    title: Option<String>,
    overview: Option<String>,
    air_date: Option<String>,
    poster_url: Option<String>,
    episodes: Vec<LuaEpisode>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LuaDetails {
    title: Option<String>,
    original_title: Option<String>,
    year: Option<i64>,
    overview: Option<String>,
    tagline: Option<String>,
    genres: Vec<String>,
    rating: Option<f64>,
    tags: Vec<String>,
    runtime: Option<i64>,
    certification: Option<String>,
    status: Option<String>,
    release_date: Option<String>,
    poster_url: Option<String>,
    fanart_url: Option<String>,
    tmdb_id: Option<i64>,
    imdb_id: Option<String>,
    external_ids: std::collections::HashMap<String, Json>,
    seasons: Vec<LuaSeason>,
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn count(v: Option<i64>) -> Option<u32> {
    v.and_then(|n| u32::try_from(n).ok())
}

/// `details`' return.
pub fn details(lua: &Lua, v: Value) -> Result<Details, String> {
    if !matches!(v, Value::Table(_)) {
        return Err(format!("details must return a table, not a {}", v.type_name()));
    }
    let d: LuaDetails = lua.from_value(v).map_err(|e| format!("details: {e}"))?;
    let ext = |k: &str| d.external_ids.get(k).cloned();
    let tmdb_id = d
        .tmdb_id
        .or_else(|| match ext("tmdb") {
            Some(Json::Number(n)) => n.as_i64(),
            Some(Json::String(s)) => s.parse().ok(),
            _ => None,
        })
        .and_then(|t| u32::try_from(t).ok())
        .filter(|t| *t > 0);
    let imdb_id = non_empty(d.imdb_id).or_else(|| ext("imdb").and_then(|v| v.as_str().map(str::to_owned)));
    let mut seasons = Vec::new();
    for (i, s) in d.seasons.into_iter().enumerate() {
        let number = count(s.number).ok_or_else(|| format!("details: season {} has no number", i + 1))?;
        let mut episodes = Vec::new();
        for (j, e) in s.episodes.into_iter().enumerate() {
            let n = count(e.number.or(e.episode))
                .ok_or_else(|| format!("details: season {number} episode {} has no number", j + 1))?;
            episodes.push(EpisodeDetails {
                number: n,
                title: non_empty(e.title),
                overview: non_empty(e.overview),
                air_date: non_empty(e.air_date),
                runtime_min: count(e.runtime),
                still_url: non_empty(e.still_url),
            });
        }
        seasons.push(SeasonDetails {
            number,
            title: non_empty(s.title),
            overview: non_empty(s.overview),
            air_date: non_empty(s.air_date),
            poster_url: non_empty(s.poster_url),
            episodes,
        });
    }
    Ok(Details {
        title: non_empty(d.title),
        original_title: non_empty(d.original_title),
        year: year_of(d.year),
        overview: non_empty(d.overview),
        tagline: non_empty(d.tagline),
        genres: d.genres,
        rating: d.rating.filter(|r| r.is_finite() && *r > 0.0).map(|r| r.min(10.0)),
        tags: d.tags,
        runtime_min: count(d.runtime),
        certification: non_empty(d.certification),
        status: non_empty(d.status),
        release_date: non_empty(d.release_date),
        poster_url: non_empty(d.poster_url),
        fanart_url: non_empty(d.fanart_url),
        tmdb_id,
        imdb_id,
        seasons,
    })
}

/// A parser's return for `rel` (nil = let the built-in parser try).
pub fn parse_result(v: Value, rel: &Path) -> Result<Option<ParseOverride>, String> {
    let t = match v {
        Value::Nil => return Ok(None),
        Value::Table(t) => t,
        other => return Err(format!("parse must return a table or nil, not a {}", other.type_name())),
    };
    let s = |k: &str| -> Result<Option<String>, String> {
        let v: Option<String> = t.get(k).map_err(|e| format!("parse result: {k}: {e}"))?;
        Ok(non_empty(v))
    };
    let n = |k: &str| -> Result<Option<i64>, String> { t.get(k).map_err(|e| format!("parse result: {k}: {e}")) };
    let kind = s("type")?.ok_or("parse result needs a type: \"movie\", \"episode\", \"unknown\" or \"ignore\"")?;
    Ok(Some(match kind.as_str() {
        "ignore" => ParseOverride::Ignore,
        "unknown" => ParseOverride::Parsed(Parsed::Unknown),
        "movie" => ParseOverride::Parsed(Parsed::Movie(MovieGuess {
            title: s("title")?.ok_or("a movie needs a title")?,
            year: year_of(n("year")?),
            tmdb_id: n("tmdb_id")?.and_then(|i| u32::try_from(i).ok()),
        })),
        "episode" => {
            let mut episodes: Vec<u32> = match t.get::<Value>("episodes").map_err(|e| e.to_string())? {
                Value::Table(list) => list
                    .sequence_values::<i64>()
                    .map(|e| e.ok().and_then(|e| u32::try_from(e).ok()).ok_or("episodes must be whole numbers"))
                    .collect::<Result<_, _>>()?,
                Value::Nil => Vec::new(),
                _ => return Err("episodes must be a list of numbers".into()),
            };
            if let Some(e) = count(n("episode")?) {
                episodes.push(e);
            }
            if episodes.is_empty() {
                return Err("an episode needs episode = N or episodes = { … }".into());
            }
            let show_dir = match s("show_dir")? {
                Some(d) => {
                    let d = PathBuf::from(d);
                    if d.is_absolute() || !rel.starts_with(&d) || d == rel {
                        return Err(format!("show_dir must be a folder of the file's path ({})", rel.display()));
                    }
                    Some(d)
                }
                None => None,
            };
            ParseOverride::Parsed(Parsed::Episode(EpisodeGuess {
                show: s("show")?.ok_or("an episode needs a show")?,
                show_year: year_of(n("year")?),
                show_tmdb_id: n("tmdb_id")?.and_then(|i| u32::try_from(i).ok()),
                show_dir,
                season: count(n("season")?).unwrap_or(1),
                episodes,
                title: s("title")?,
                season_dir: None,
            }))
        }
        other => return Err(format!("unknown parse result type '{other}'")),
    }))
}

/// "movie" / "tv" / "mixed".
pub fn library_kind(k: LibraryKind) -> &'static str {
    k.as_str()
}

/// "movie" / "show" for provider kinds.
pub fn item_kind(s: &str) -> Option<ItemKind> {
    match s {
        "movie" => Some(ItemKind::Movie),
        "show" => Some(ItemKind::Show),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_and_details() {
        let lua = Lua::new();
        let c = candidates(
            lua.load(r#"return { { id = 21, title = "A", year = 2013, score = 0.9 }, { id = "x" } }"#).eval().unwrap(),
        )
        .unwrap();
        assert_eq!(c[0], Candidate { id: "21".into(), title: "A".into(), year: Some(2013), score: 0.9 });
        assert_eq!(c[1].score, 1.0, "no score = certain");
        assert!(candidates(lua.load("return { { title = 'no id' } }").eval().unwrap()).is_err());
        assert!(candidates(lua.load("return 'nope'").eval().unwrap()).is_err());
        assert!(candidates(Value::Nil).unwrap().is_empty());

        let d = details(
            &lua,
            lua.load(
                r#"return { title = "Shingeki", year = 2013, genres = {"Action"}, tags = {},
                    external_ids = { tmdb = 1429, imdb = "tt2560140" }, rating = 85,
                    seasons = { { number = 1, episodes = { { number = 1, title = "To You" } } } } }"#,
            )
            .eval()
            .unwrap(),
        )
        .unwrap();
        assert_eq!((d.tmdb_id, d.imdb_id.as_deref(), d.rating), (Some(1429), Some("tt2560140"), Some(10.0)));
        assert_eq!(d.seasons[0].episodes[0].title.as_deref(), Some("To You"));
        assert!(details(&lua, lua.load("return { seasons = { { episodes = {} } } }").eval().unwrap()).is_err());
        assert!(details(&lua, lua.load("return { year = 'soon' }").eval().unwrap()).is_err());
    }

    #[test]
    fn parse_results() {
        let lua = Lua::new();
        let rel = Path::new("Daily/2024.01.05.mkv");
        let p = |code: &str| parse_result(lua.load(code).eval().unwrap(), rel);
        assert_eq!(p("return nil").unwrap(), None);
        assert_eq!(p("return { type = 'ignore' }").unwrap(), Some(ParseOverride::Ignore));
        let Some(ParseOverride::Parsed(Parsed::Episode(e))) =
            p("return { type = 'episode', show = 'Daily', season = 2024, episode = 105, show_dir = 'Daily' }").unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (e.season, e.episodes.as_slice(), e.show_dir.as_deref()),
            (2024, &[105][..], Some(Path::new("Daily")))
        );
        assert!(p("return { type = 'episode', show = 'x', episode = 1, show_dir = '/etc' }").is_err());
        assert!(p("return { type = 'episode', show = 'x' }").is_err());
        assert!(p("return { type = 'movie' }").is_err());
        assert!(p("return { type = 'song' }").is_err());
        assert!(matches!(
            p("return { type = 'movie', title = 'Heat', year = 1995 }").unwrap(),
            Some(ParseOverride::Parsed(Parsed::Movie(MovieGuess { year: Some(1995), .. })))
        ));
    }
}
