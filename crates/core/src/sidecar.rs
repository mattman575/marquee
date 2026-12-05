//! Kodi/Jellyfin sidecars: `.nfo` metadata and local `poster`/`fanart` images.
//! These win over filename parsing and over the network.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use quick_xml::Reader;
use quick_xml::events::Event;
use regex_lite::Regex;

/// The fields marquee reads from a Kodi-style `.nfo` file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Nfo {
    /// Title.
    pub title: Option<String>,
    /// Year.
    pub year: Option<u16>,
    /// TMDB id (`<uniqueid type="tmdb">` or `<tmdbid>`).
    pub tmdb_id: Option<u32>,
    /// IMDb id.
    pub imdb_id: Option<String>,
    /// Plot summary.
    pub plot: Option<String>,
}

static TMDB_URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"themoviedb\.org/(?:movie|tv)/(\d+)").unwrap());
static IMDB_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(tt\d{7,9})\b").unwrap());

fn year_of(s: &str) -> Option<u16> {
    let y: u16 = s.trim().get(..4)?.parse().ok()?;
    (1880..=2100).contains(&y).then_some(y)
}

fn set_once<T>(slot: &mut Option<T>, v: Option<T>) {
    if slot.is_none() {
        *slot = v;
    }
}

/// Parse an `.nfo` file; None if it is unreadable or not XML.
pub fn read_nfo(path: &Path) -> Option<Nfo> {
    let bytes = std::fs::read(path).ok()?;
    Some(parse_nfo(&String::from_utf8_lossy(&bytes)))
}

/// Parse NFO XML (`<movie>`, `<tvshow>`, `<episodedetails>`). Only direct children
/// of the root are read. Files that are just a TMDB/IMDb URL are handled too.
pub fn parse_nfo(text: &str) -> Nfo {
    let text = text.trim_start_matches('\u{feff}');
    let mut nfo = Nfo::default();
    let mut reader = Reader::from_str(text);

    let mut depth = 0usize;
    let mut field: Option<String> = None; // current depth-2 element name
    let mut uniqueid_type: Option<String> = None;
    let mut buf = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                depth += 1;
                if depth == 2 {
                    let name = e.local_name().as_ref().to_ascii_lowercase();
                    uniqueid_type = None;
                    if name == "uniqueid"
                        && let Ok(Some(attr)) = e.try_get_attribute("type")
                    {
                        uniqueid_type = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .ok()
                            .map(|v| v.to_ascii_lowercase());
                    }
                    field = Some(name);
                    buf.clear();
                }
            }
            Ok(Event::Text(t)) if depth == 2 => buf.push_str(&t.xml10_content()),
            Ok(Event::CData(t)) if depth == 2 => buf.push_str(&t.xml10_content()),
            Ok(Event::GeneralRef(r)) if depth == 2 => {
                if let Ok(Some(c)) = r.resolve_char_ref() {
                    buf.push(c);
                } else {
                    buf.push_str(match &*r.xml10_content() {
                        "amp" => "&",
                        "lt" => "<",
                        "gt" => ">",
                        "quot" => "\"",
                        "apos" => "'",
                        _ => "",
                    });
                }
            }
            Ok(Event::End(_)) => {
                if depth == 2
                    && let Some(name) = field.take()
                {
                    apply_field(&mut nfo, &name, uniqueid_type.as_deref(), buf.trim());
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }

    // Plain-URL nfo (or extra URL lines after the XML).
    if nfo.tmdb_id.is_none() {
        nfo.tmdb_id = TMDB_URL.captures(text).and_then(|c| c[1].parse().ok());
    }
    if nfo.imdb_id.is_none() {
        nfo.imdb_id = IMDB_ID.captures(text).map(|c| c[1].to_owned());
    }
    nfo
}

fn apply_field(nfo: &mut Nfo, name: &str, uniqueid_type: Option<&str>, value: &str) {
    if value.is_empty() {
        return;
    }
    match name {
        "title" => set_once(&mut nfo.title, Some(value.to_owned())),
        "year" => set_once(&mut nfo.year, year_of(value)),
        "premiered" | "releasedate" | "aired" => set_once(&mut nfo.year, year_of(value)),
        "plot" => set_once(&mut nfo.plot, Some(value.to_owned())),
        "tmdbid" => set_once(&mut nfo.tmdb_id, value.parse().ok()),
        "imdbid" | "imdb_id" => set_once(&mut nfo.imdb_id, Some(value.to_owned())),
        "id" if value.starts_with("tt") => set_once(&mut nfo.imdb_id, Some(value.to_owned())),
        "uniqueid" => match uniqueid_type {
            Some("tmdb") => set_once(&mut nfo.tmdb_id, value.parse().ok()),
            Some("imdb") => set_once(&mut nfo.imdb_id, Some(value.to_owned())),
            _ => {}
        },
        _ => {}
    }
}

/// One `read_dir` per folder, looked up case-insensitively.
#[derive(Debug, Default)]
pub struct DirListing {
    entries: HashMap<String, PathBuf>,
}

const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp"];

/// Kind of local artwork.
#[derive(Debug, Clone, Copy)]
pub enum Art {
    /// poster / folder / cover image.
    Poster,
    /// fanart / backdrop image.
    Fanart,
}

impl DirListing {
    /// List a folder once (missing folder = empty listing).
    pub fn read(dir: &Path) -> Self {
        let entries = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .filter_map(|e| Some((e.file_name().to_str()?.to_lowercase(), e.path())))
            .collect();
        DirListing { entries }
    }

    /// A file in the folder by lower-case name.
    pub fn get(&self, name: &str) -> Option<&Path> {
        self.entries.get(&name.to_lowercase()).map(PathBuf::as_path)
    }

    /// `<stem>.nfo`, then (if the folder belongs to this item) `fallback` (e.g. `movie.nfo`).
    pub fn nfo(&self, stem: Option<&str>, fallback: Option<&str>) -> Option<Nfo> {
        let by_stem = stem.and_then(|s| self.get(&format!("{s}.nfo")));
        by_stem.or_else(|| fallback.and_then(|f| self.get(f))).and_then(read_nfo)
    }

    /// `<stem>-poster.jpg` first; folder-wide names only if `own_folder`.
    pub fn art(&self, which: Art, stem: Option<&str>, own_folder: bool) -> Option<String> {
        let (suffix, names): (&str, &[&str]) = match which {
            Art::Poster => ("poster", &["poster", "folder", "cover"]),
            Art::Fanart => ("fanart", &["fanart", "backdrop", "background"]),
        };
        let mut bases: Vec<String> = stem.map(|s| format!("{s}-{suffix}")).into_iter().collect();
        if own_folder {
            bases.extend(names.iter().map(|n| n.to_string()));
        }
        bases
            .iter()
            .flat_map(|b| IMAGE_EXTS.iter().map(move |ext| format!("{b}.{ext}")))
            .find_map(|name| self.get(&name))
            .and_then(|p| p.to_str().map(str::to_owned))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movie_nfo() {
        let nfo = parse_nfo(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes" ?>
            <movie>
              <title>Heat &amp; Dust</title>
              <originaltitle>Ignored</originaltitle>
              <year>1983</year>
              <plot><![CDATA[Two stories.]]></plot>
              <uniqueid type="imdb" default="false">tt0085672</uniqueid>
              <uniqueid type="tmdb" default="true">42</uniqueid>
              <actor><name>Not A Title</name><title>nope</title></actor>
            </movie>"#,
        );
        assert_eq!(nfo.title.as_deref(), Some("Heat & Dust"));
        assert_eq!(nfo.year, Some(1983));
        assert_eq!(nfo.tmdb_id, Some(42));
        assert_eq!(nfo.imdb_id.as_deref(), Some("tt0085672"));
        assert_eq!(nfo.plot.as_deref(), Some("Two stories."));
    }

    #[test]
    fn legacy_tags_and_premiered() {
        let nfo = parse_nfo(
            "<tvshow><title>Lost</title><premiered>2004-09-22</premiered>\
             <tmdbid>4607</tmdbid><id>tt0411008</id></tvshow>",
        );
        assert_eq!(nfo.year, Some(2004));
        assert_eq!(nfo.tmdb_id, Some(4607));
        assert_eq!(nfo.imdb_id.as_deref(), Some("tt0411008"));
    }

    #[test]
    fn url_only_nfo() {
        let nfo = parse_nfo("https://www.themoviedb.org/movie/603-the-matrix\n");
        assert_eq!(nfo.tmdb_id, Some(603));
        let nfo = parse_nfo("https://www.imdb.com/title/tt0133093/");
        assert_eq!(nfo.imdb_id.as_deref(), Some("tt0133093"));
    }

    #[test]
    fn broken_xml_keeps_what_it_got() {
        let nfo = parse_nfo("<movie><title>Half</title><year>20");
        assert_eq!(nfo.title.as_deref(), Some("Half"));
    }
}
