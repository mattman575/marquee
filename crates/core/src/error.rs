use std::fmt;

/// Errors from marquee-core.
#[derive(Debug)]
pub enum Error {
    /// File system error.
    Io(std::io::Error),
    /// SQLite error.
    Db(rusqlite::Error),
    /// Invalid configuration or input.
    Config(String),
    /// mpv could not be started or controlled.
    Player(String),
    /// TMDB / network failure.
    Metadata(String),
}

/// `Result` with the core [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Db(e) => write!(f, "database error: {e}"),
            Error::Config(msg) => write!(f, "config error: {msg}"),
            Error::Player(msg) => write!(f, "playback error: {msg}"),
            Error::Metadata(msg) => write!(f, "metadata error: {msg}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            Error::Db(e) => Some(e),
            Error::Config(_) | Error::Player(_) | Error::Metadata(_) => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Db(e)
    }
}

impl From<toml::de::Error> for Error {
    fn from(e: toml::de::Error) -> Self {
        Error::Config(e.to_string())
    }
}
