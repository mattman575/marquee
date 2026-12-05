//! Minimal TMDB v3 client: semaphore-limited concurrency, retry with backoff.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use reqwest::StatusCode;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::Semaphore;

const API: &str = "https://api.themoviedb.org/3";
const IMAGES: &str = "https://image.tmdb.org/t/p";
/// Test hooks: point the client at a mock server.
const API_ENV: &str = "MARQUEE_TMDB_API";
const IMAGES_ENV: &str = "MARQUEE_TMDB_IMAGES";
const MAX_ATTEMPTS: u32 = 5;

#[derive(Debug, Clone)]
pub enum TmdbError {
    NotFound,
    Unauthorized,
    Http(u16),
    Network(String),
    Decode(String),
    /// A plugin metadata provider failed (the item is retried next run).
    Provider(String),
}

impl fmt::Display for TmdbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TmdbError::NotFound => write!(f, "not found on TMDB"),
            TmdbError::Unauthorized => write!(f, "TMDB rejected the API key"),
            TmdbError::Http(s) => write!(f, "TMDB HTTP {s}"),
            TmdbError::Network(e) => write!(f, "network error: {e}"),
            TmdbError::Decode(e) => write!(f, "unexpected TMDB response: {e}"),
            TmdbError::Provider(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for TmdbError {}

#[derive(Clone)]
enum Auth {
    /// v3 API key, sent as `?api_key=`.
    Key(String),
    /// v4 read access token (a JWT), sent as a bearer header.
    Bearer(String),
}

/// Cheap to clone; clones share the HTTP connection pool and the request semaphore.
#[derive(Clone)]
pub struct Tmdb {
    http: reqwest::Client,
    auth: Auth,
    language: String,
    sem: Arc<Semaphore>,
    api: Arc<str>,
    images: Arc<str>,
}

// ---------------------------------------------------------------- response types

#[derive(Debug, Deserialize)]
struct Page<T> {
    #[serde(default = "Vec::new")]
    results: Vec<T>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MovieHit {
    pub id: u32,
    pub title: String,
    pub original_title: Option<String>,
    pub release_date: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TvHit {
    pub id: u32,
    pub name: String,
    pub original_name: Option<String>,
    pub first_air_date: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FindResults {
    #[serde(default)]
    movie_results: Vec<MovieHit>,
    #[serde(default)]
    tv_results: Vec<TvHit>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Genre {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MovieDetails {
    pub id: u32,
    pub title: String,
    pub original_title: Option<String>,
    pub overview: Option<String>,
    pub tagline: Option<String>,
    pub runtime: Option<u32>,
    pub release_date: Option<String>,
    #[serde(default)]
    pub genres: Vec<Genre>,
    pub vote_average: Option<f64>,
    pub imdb_id: Option<String>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub original_language: Option<String>,
    #[serde(default)]
    pub spoken_languages: Vec<SpokenLanguage>,
    #[serde(default)]
    pub production_companies: Vec<Company>,
    // Appended sub-requests (`append_to_response`); absent from search lookups.
    pub credits: Option<Credits>,
    pub release_dates: Option<ReleaseDates>,
    pub keywords: Option<Keywords>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpokenLanguage {
    pub iso_639_1: String,
    pub english_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Company {
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Credits {
    #[serde(default)]
    pub cast: Vec<CastCredit>,
    #[serde(default)]
    pub crew: Vec<CrewCredit>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CastCredit {
    pub name: String,
    pub character: Option<String>,
    #[serde(default)]
    pub order: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CrewCredit {
    pub name: String,
    #[serde(default)]
    pub job: String,
    #[serde(default)]
    pub department: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ReleaseDates {
    #[serde(default)]
    pub results: Vec<CountryReleases>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CountryReleases {
    pub iso_3166_1: String,
    #[serde(default)]
    pub release_dates: Vec<Release>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    #[serde(default)]
    pub certification: String,
    /// 1 premiere, 2 limited theatrical, 3 theatrical, 4 digital, 5 physical, 6 TV.
    #[serde(rename = "type", default)]
    pub kind: u8,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Keywords {
    #[serde(default)]
    pub keywords: Vec<Keyword>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Keyword {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExternalIds {
    pub imdb_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TvDetails {
    pub id: u32,
    pub name: String,
    pub original_name: Option<String>,
    pub overview: Option<String>,
    pub first_air_date: Option<String>,
    pub status: Option<String>,
    #[serde(default)]
    pub genres: Vec<Genre>,
    pub vote_average: Option<f64>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub external_ids: Option<ExternalIds>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SeasonDetails {
    pub season_number: u32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub poster_path: Option<String>,
    #[serde(default)]
    pub episodes: Vec<EpisodeDetails>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EpisodeDetails {
    pub episode_number: u32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub runtime: Option<u32>,
    pub still_path: Option<String>,
}

// ---------------------------------------------------------------- client

impl Tmdb {
    pub fn new(api_key: &str, language: &str, concurrency: usize) -> Result<Self, TmdbError> {
        let key = api_key.trim();
        let auth = if key.starts_with("eyJ") { Auth::Bearer(key.into()) } else { Auth::Key(key.into()) };
        let http = reqwest::Client::builder()
            .user_agent(concat!("marquee/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| TmdbError::Network(e.to_string()))?;
        let api = std::env::var(API_ENV).unwrap_or_else(|_| API.into());
        let images = std::env::var(IMAGES_ENV).unwrap_or_else(|_| IMAGES.into());
        Ok(Tmdb {
            http,
            auth,
            language: language.into(),
            sem: Arc::new(Semaphore::new(concurrency.max(1))),
            api: api.into(),
            images: images.into(),
        })
    }

    /// GET with retries: 429 (honouring Retry-After), 5xx and network errors back
    /// off exponentially; other errors return immediately. The semaphore permit is
    /// released while sleeping.
    async fn send(&self, url: &str, query: &[(&str, String)]) -> Result<reqwest::Response, TmdbError> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let wait = {
                let _permit = self.sem.acquire().await.expect("semaphore never closed");
                let mut req = self.http.get(url).query(query);
                if url.starts_with(&*self.api) {
                    req = match &self.auth {
                        Auth::Key(k) => req.query(&[("api_key", k)]),
                        Auth::Bearer(t) => req.bearer_auth(t),
                    };
                }
                match req.send().await {
                    Ok(resp) if resp.status().is_success() => return Ok(resp),
                    Ok(resp) => match resp.status() {
                        StatusCode::NOT_FOUND => return Err(TmdbError::NotFound),
                        StatusCode::UNAUTHORIZED => return Err(TmdbError::Unauthorized),
                        StatusCode::TOO_MANY_REQUESTS => {
                            let after = resp
                                .headers()
                                .get("retry-after")
                                .and_then(|v| v.to_str().ok())
                                .and_then(|v| v.parse::<u64>().ok());
                            if attempt >= MAX_ATTEMPTS {
                                return Err(TmdbError::Http(429));
                            }
                            after.map_or_else(|| backoff(attempt), |s| Duration::from_secs(s.min(30)))
                        }
                        s if s.is_server_error() && attempt < MAX_ATTEMPTS => backoff(attempt),
                        s => return Err(TmdbError::Http(s.as_u16())),
                    },
                    Err(e) if attempt < MAX_ATTEMPTS && (e.is_timeout() || e.is_connect() || e.is_request()) => {
                        backoff(attempt)
                    }
                    Err(e) => return Err(TmdbError::Network(e.to_string())),
                }
            };
            tokio::time::sleep(wait).await;
        }
    }

    async fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Result<T, TmdbError> {
        let mut q: Vec<(&str, String)> = query.to_vec();
        q.push(("language", self.language.clone()));
        let resp = self.send(&format!("{}{path}", self.api), &q).await?;
        resp.json::<T>().await.map_err(|e| TmdbError::Decode(e.to_string()))
    }

    pub async fn search_movie(&self, title: &str, year: Option<u16>) -> Result<Vec<MovieHit>, TmdbError> {
        let mut q = vec![("query", title.to_owned()), ("include_adult", "false".to_owned())];
        if let Some(y) = year {
            q.push(("year", y.to_string()));
        }
        Ok(self.get::<Page<MovieHit>>("/search/movie", &q).await?.results)
    }

    pub async fn search_tv(&self, title: &str, year: Option<u16>) -> Result<Vec<TvHit>, TmdbError> {
        let mut q = vec![("query", title.to_owned()), ("include_adult", "false".to_owned())];
        if let Some(y) = year {
            q.push(("first_air_date_year", y.to_string()));
        }
        Ok(self.get::<Page<TvHit>>("/search/tv", &q).await?.results)
    }

    /// Resolve an IMDb id to a TMDB (movie id, tv id).
    pub async fn find_imdb(&self, imdb_id: &str) -> Result<(Option<u32>, Option<u32>), TmdbError> {
        let r: FindResults = self.get(&format!("/find/{imdb_id}"), &[("external_source", "imdb_id".into())]).await?;
        Ok((r.movie_results.first().map(|m| m.id), r.tv_results.first().map(|t| t.id)))
    }

    /// Details plus credits, certifications and keywords, in one request.
    pub async fn movie(&self, id: u32) -> Result<MovieDetails, TmdbError> {
        self.get(&format!("/movie/{id}"), &[("append_to_response", "credits,release_dates,keywords".into())]).await
    }

    pub async fn tv(&self, id: u32) -> Result<TvDetails, TmdbError> {
        self.get(&format!("/tv/{id}"), &[("append_to_response", "external_ids".into())]).await
    }

    pub async fn season(&self, tv_id: u32, season: u32) -> Result<SeasonDetails, TmdbError> {
        self.get(&format!("/tv/{tv_id}/season/{season}"), &[]).await
    }

    /// Download an image, e.g. `size = "w780"`, `path = "/abc.jpg"`.
    pub async fn image(&self, size: &str, path: &str) -> Result<Vec<u8>, TmdbError> {
        let resp = self.send(&format!("{}/{size}{path}", self.images), &[]).await?;
        let bytes = resp.bytes().await.map_err(|e| TmdbError::Network(e.to_string()))?;
        Ok(bytes.to_vec())
    }
}

fn backoff(attempt: u32) -> Duration {
    // 0.5s, 1s, 2s, 4s (+ up to 25% jitter so parallel tasks don't retry in lockstep)
    let base = 500u64 << (attempt - 1).min(4);
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() as u64);
    Duration::from_millis(base + nanos % (base / 4 + 1))
}

/// "2010-07-15" -> 2010. Empty strings (TMDB's "unknown") -> None.
pub fn year_of(date: Option<&str>) -> Option<u16> {
    date.and_then(|d| d.get(..4)).and_then(|y| y.parse().ok())
}

/// TMDB uses "" for missing strings; normalize to None.
pub fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.trim().is_empty())
}
