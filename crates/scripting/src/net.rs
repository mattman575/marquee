//! HTTPS for plugins: only to the hosts the user approved, with timeouts, a
//! response size cap, no cookies, and redirects checked against the same list.

use std::io::Read;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use reqwest::Url;
use reqwest::blocking::Client;
use reqwest::redirect::Policy;

/// Largest response body a plugin can read.
pub const MAX_BODY: u64 = 10 * 1024 * 1024;
/// Default and maximum per-request timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest timeout a plugin can ask for.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(60);

/// A response.
#[derive(Debug, Clone)]
pub struct Response {
    /// HTTP status.
    pub status: u16,
    /// Headers (lower-case names).
    pub headers: Vec<(String, String)>,
    /// Body bytes.
    pub body: Vec<u8>,
}

/// One plugin's network permission. Cheap to clone.
#[derive(Clone)]
pub struct NetPolicy {
    hosts: Arc<Vec<String>>,
    client: Arc<OnceLock<Result<Client, String>>>,
    /// Plain HTTP to 127.0.0.1 is allowed for tests.
    allow_local_http: bool,
}

impl NetPolicy {
    /// Allow `hosts` (exact host names, case-insensitive).
    pub fn new(hosts: &[String]) -> Self {
        NetPolicy {
            hosts: Arc::new(hosts.iter().map(|h| h.to_ascii_lowercase()).collect()),
            client: Arc::new(OnceLock::new()),
            allow_local_http: false,
        }
    }

    /// For tests: also allow `http://127.0.0.1`.
    #[doc(hidden)]
    pub fn allowing_local_http(mut self) -> Self {
        self.allow_local_http = true;
        self
    }

    /// No network at all.
    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }

    fn allowed(hosts: &[String], local: bool, url: &Url) -> Result<(), String> {
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        if local && url.scheme() == "http" && host == "127.0.0.1" {
            return Ok(());
        }
        if url.scheme() != "https" {
            return Err(format!("only https:// URLs are allowed, not {}", url.scheme()));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err("URLs with credentials are not allowed".into());
        }
        if hosts.contains(&host) {
            Ok(())
        } else {
            Err(format!("host '{host}' is not in the plugin's approved network permissions"))
        }
    }

    /// Check a URL without fetching it.
    pub fn check(&self, url: &str) -> Result<Url, String> {
        let url = Url::parse(url).map_err(|e| format!("bad URL '{url}': {e}"))?;
        Self::allowed(&self.hosts, self.allow_local_http, &url)?;
        Ok(url)
    }

    fn client(&self) -> Result<&Client, String> {
        self.client
            .get_or_init(|| {
                let (hosts, local) = (Arc::clone(&self.hosts), self.allow_local_http);
                Client::builder()
                    .user_agent(concat!("marquee-plugin/", env!("CARGO_PKG_VERSION")))
                    .connect_timeout(Duration::from_secs(10))
                    .redirect(Policy::custom(move |attempt| {
                        if attempt.previous().len() >= 5 {
                            attempt.error("too many redirects")
                        } else if let Err(e) = Self::allowed(&hosts, local, attempt.url()) {
                            attempt.error(format!("redirect blocked: {e}"))
                        } else {
                            attempt.follow()
                        }
                    }))
                    .build()
                    .map_err(|e| e.to_string())
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// GET or POST. `timeout` is clamped to `MAX_TIMEOUT`. Errors are strings
    /// meant for the plugin ("timeout", "host … not approved", …).
    pub fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
        timeout: Option<Duration>,
    ) -> Result<Response, String> {
        let url = self.check(url)?;
        let client = self.client()?;
        let mut req = match method {
            "GET" => client.get(url),
            "POST" => client.post(url),
            m => return Err(format!("unsupported method {m}")),
        };
        req = req.timeout(timeout.unwrap_or(DEFAULT_TIMEOUT).min(MAX_TIMEOUT));
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("cookie") || k.eq_ignore_ascii_case("host") {
                return Err(format!("header '{k}' is not allowed"));
            }
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(b) = body {
            req = req.body(b);
        }
        let resp = req.send().map_err(|e| {
            if e.is_timeout() {
                "timeout".to_owned()
            } else if e.is_redirect() {
                format!("{e}")
            } else {
                format!("network error: {e}")
            }
        })?;
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect();
        let mut body = Vec::new();
        resp.take(MAX_BODY + 1).read_to_end(&mut body).map_err(|e| {
            if e.to_string().contains("timed out") { "timeout".to_owned() } else { format!("network error: {e}") }
        })?;
        if body.len() as u64 > MAX_BODY {
            return Err(format!("response larger than {} MiB", MAX_BODY / 1024 / 1024));
        }
        Ok(Response { status, headers, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_approved_https_hosts() {
        let p = NetPolicy::new(&["api.example.org".into()]);
        assert!(p.check("https://api.example.org/v1?q=1").is_ok());
        assert!(p.check("https://API.example.org/").is_ok());
        assert!(p.check("http://api.example.org/").unwrap_err().contains("https"));
        assert!(p.check("https://evil.org/").unwrap_err().contains("not in"));
        assert!(p.check("https://api.example.org.evil.org/").is_err());
        assert!(p.check("https://user:pw@api.example.org/").is_err());
        assert!(p.check("file:///etc/passwd").is_err());
        assert!(p.check("http://127.0.0.1:8000/").is_err(), "local http only in tests");
        assert!(p.allowing_local_http().check("http://127.0.0.1:8000/").is_ok());
        assert!(NetPolicy::new(&[]).check("https://api.example.org/").is_err());
    }
}
