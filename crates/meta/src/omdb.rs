//! OMDb (omdbapi.com): the one place Rotten Tomatoes, IMDb and Metacritic scores
//! come from (TMDB doesn't carry them). Looked up by IMDb id, one request per movie,
//! only once per movie. The free key allows 1,000 requests a day.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use marquee_core::db::matching::MovieRatings;
use serde::Deserialize;
use tokio::sync::Semaphore;

const API: &str = "https://www.omdbapi.com/";
/// Test hook: point the client at a mock server.
const API_ENV: &str = "MARQUEE_OMDB_API";

#[derive(Clone)]
pub struct Omdb {
    http: reqwest::Client,
    key: String,
    api: Arc<str>,
    sem: Arc<Semaphore>,
    /// The key was refused or today's quota is used up: stop asking for this run.
    stopped: Arc<AtomicBool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Response {
    response: Option<String>,
    error: Option<String>,
    rated: Option<String>,
    metascore: Option<String>,
    #[serde(rename = "imdbRating")]
    imdb_rating: Option<String>,
    #[serde(default)]
    ratings: Vec<Rating>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Rating {
    source: String,
    value: String,
}

#[derive(Debug)]
pub enum OmdbError {
    /// Bad key or daily limit: the message OMDb gave.
    Refused(String),
    Network(String),
}

impl std::fmt::Display for OmdbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OmdbError::Refused(m) => write!(f, "OMDb: {m}"),
            OmdbError::Network(m) => write!(f, "OMDb: {m}"),
        }
    }
}

impl Omdb {
    pub fn new(key: &str) -> Result<Self, OmdbError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("marquee/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| OmdbError::Network(e.to_string()))?;
        Ok(Omdb {
            http,
            key: key.trim().to_owned(),
            api: std::env::var(API_ENV).unwrap_or_else(|_| API.into()).into(),
            sem: Arc::new(Semaphore::new(4)),
            stopped: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    /// Scores for an IMDb id. `Ok` with no scores when OMDb doesn't know the movie.
    pub async fn ratings(&self, imdb_id: &str) -> Result<MovieRatings, OmdbError> {
        if self.stopped() {
            return Err(OmdbError::Refused("stopped for this run".into()));
        }
        let _permit = self.sem.acquire().await.expect("semaphore never closed");
        let resp = self
            .http
            .get(&*self.api)
            .query(&[("i", imdb_id), ("apikey", self.key.as_str())])
            .send()
            .await
            .map_err(|e| OmdbError::Network(e.to_string()))?;
        let status = resp.status();
        let body: Response = resp.json().await.map_err(|e| OmdbError::Network(format!("HTTP {status}: {e}")))?;
        if body.response.as_deref() == Some("False") {
            let msg = body.error.unwrap_or_else(|| "unknown error".into());
            // "Incorrect IMDb ID." / "Movie not found!" are answers; key and quota errors aren't.
            if status.as_u16() == 401 || msg.contains("API key") || msg.contains("limit") {
                self.stopped.store(true, Ordering::Relaxed);
                return Err(OmdbError::Refused(msg));
            }
            return Ok(MovieRatings::default());
        }
        Ok(parse(body))
    }
}

fn parse(r: Response) -> MovieRatings {
    let na =
        |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty() && *s != "N/A").map(str::to_owned);
    MovieRatings {
        rt_score: r
            .ratings
            .iter()
            .find(|x| x.source == "Rotten Tomatoes")
            .and_then(|x| x.value.trim().trim_end_matches('%').parse().ok())
            .filter(|&p: &u8| p <= 100),
        imdb_rating: na(&r.imdb_rating).and_then(|v| v.parse().ok()),
        metascore: na(&r.metascore).and_then(|v| v.parse().ok()).filter(|&m: &u8| m <= 100),
        rated: na(&r.rated).filter(|r| !matches!(r.as_str(), "Not Rated" | "Unrated" | "Approved" | "Passed")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_omdb_response() {
        let json = r#"{"Title":"Heat","Rated":"R","Ratings":[{"Source":"Internet Movie Database","Value":"8.3/10"},
            {"Source":"Rotten Tomatoes","Value":"84%"},{"Source":"Metacritic","Value":"76/100"}],
            "Metascore":"76","imdbRating":"8.3","Response":"True"}"#;
        let r = parse(serde_json::from_str(json).unwrap());
        assert_eq!(
            r,
            MovieRatings { rt_score: Some(84), imdb_rating: Some(8.3), metascore: Some(76), rated: Some("R".into()) }
        );
        let json = r#"{"Rated":"N/A","Metascore":"N/A","imdbRating":"N/A","Ratings":[],"Response":"True"}"#;
        assert_eq!(parse(serde_json::from_str(json).unwrap()), MovieRatings::default());
    }
}
