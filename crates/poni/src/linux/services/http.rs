//! HTTPS requests on Linux, with the same small API as the Windows and Mac
//! apps' `services/http.rs`, so the shared lyrics, Apple Music, add-on, Oyenza
//! and Stocks code runs unchanged.
//!
//! The work is done by `curl` (on every Linux Mint; the package depends on
//! it): no TLS stack inside the app, and the system's certificates and proxy
//! settings apply. Every call blocks until the response (headers and body)
//! has arrived or the timeout has passed, so use it on worker threads only,
//! never on the main thread. Waiting costs no CPU.

use std::fmt;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Budget for one request: connect + headers + body.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(8);

/// Bodies larger than this are refused (nothing Oyenza Studio fetches comes close).
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// How often a download in progress ([`Client::get_bytes`]) says how far it got.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// The methods [`Client::send`] speaks.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Delete,
}

/// A complete response.
#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    /// The body decoded as UTF-8 (BOM stripped, invalid bytes replaced).
    pub body: String,
    /// Seconds the server asked us to wait (`Retry-After`, delta seconds).
    pub retry_after_s: Option<u64>,
}

/// Why a request produced no response.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchError {
    /// Nothing arrived within the timeout; the request was cancelled.
    Timeout,
    /// DNS, connect or TLS failure: no working path to the server.
    Network(String),
    /// Anything else (bad URL, oversized or unreadable body, …).
    Other(String),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FetchError::Timeout => f.write_str("timed out"),
            FetchError::Network(s) | FetchError::Other(s) => f.write_str(s),
        }
    }
}

/// The Windows app keeps its worker threads in a COM apartment; Linux needs
/// nothing of the kind.
pub struct MtaGuard;

impl MtaGuard {
    pub fn new() -> Self {
        MtaGuard
    }
}

impl Default for MtaGuard {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Client {
    user_agent: String,
    /// Redirects are followed (the shared client) or turned down, so a 3xx
    /// comes back as the answer and no header goes on to another host.
    follow: bool,
    /// Ask caches along the way for a fresh answer.
    uncached: bool,
}

static NEXT: AtomicU64 = AtomicU64::new(1);

impl Client {
    pub fn new(user_agent: &str) -> Result<Self, FetchError> {
        Ok(Client { user_agent: user_agent.to_string(), follow: true, uncached: false })
    }

    /// A client of its own that never follows a redirect.
    pub fn private(user_agent: &str) -> Result<Self, FetchError> {
        Ok(Client { user_agent: user_agent.to_string(), follow: false, uncached: false })
    }

    /// A client whose requests always go to the server, never to a cache.
    pub fn uncached(user_agent: &str) -> Result<Self, FetchError> {
        Ok(Client { user_agent: user_agent.to_string(), follow: true, uncached: true })
    }

    pub fn get(&self, url: &str, timeout: Duration) -> Result<Response, FetchError> {
        self.send(Method::Get, url, &[], None, timeout)
    }

    pub fn get_with_headers(&self, url: &str, headers: &[(&str, &str)], timeout: Duration) -> Result<Response, FetchError> {
        self.send(Method::Get, url, headers, None, timeout)
    }

    pub fn send(&self, method: Method, url: &str, headers: &[(&str, &str)], json: Option<&str>, timeout: Duration) -> Result<Response, FetchError> {
        let mut hs: Vec<(&str, &str)> = headers.to_vec();
        if json.is_some() {
            hs.push(("Content-Type", "application/json"));
        }
        let (status, body, retry) = self.run(method, url, &hs, json.map(|j| j.as_bytes()), timeout, MAX_BODY_BYTES as u64, &mut |_| {})?;
        Ok(response(status, body, retry))
    }

    pub fn post_bytes(&self, url: &str, headers: &[(&str, &str)], body: &[u8], content_type: &str, timeout: Duration) -> Result<Response, FetchError> {
        let mut hs: Vec<(&str, &str)> = headers.to_vec();
        hs.push(("Content-Type", content_type));
        let (status, out, retry) = self.run(Method::Post, url, &hs, Some(body), timeout, MAX_BODY_BYTES as u64, &mut |_| {})?;
        Ok(response(status, out, retry))
    }

    /// A body of up to `max_bytes` (an add-on's file), `progress` saying how
    /// many bytes arrived so far (about every 100 ms). The budget is for the
    /// whole download.
    pub fn get_bytes(&self, url: &str, timeout: Duration, max_bytes: u64, mut progress: impl FnMut(u64) + Send + 'static) -> Result<(u16, Vec<u8>), FetchError> {
        let (status, body, _) = self.run(Method::Get, url, &[], None, timeout, max_bytes, &mut progress)?;
        Ok((status, body))
    }

    #[allow(clippy::too_many_arguments)]
    fn run(&self, method: Method, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>, timeout: Duration, max_bytes: u64, progress: &mut dyn FnMut(u64)) -> Result<(u16, Vec<u8>, Option<u64>), FetchError> {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err(FetchError::Other(format!("not an http(s) address: {url}")));
        }
        let header_file = crate::paths::cache_dir().join(format!("http-{}-{}.hdr", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::create_dir_all(crate::paths::cache_dir());
        let secs = timeout.as_secs().max(1);
        let mut cmd = Command::new("curl");
        cmd.arg("--silent").arg("--show-error").arg("--max-time").arg(secs.to_string()).arg("--connect-timeout").arg(secs.min(15).to_string());
        cmd.arg("--user-agent").arg(&self.user_agent).arg("--dump-header").arg(&header_file).arg("--max-filesize").arg(max_bytes.to_string());
        if self.follow {
            cmd.arg("--location").arg("--max-redirs").arg("5");
        }
        if self.uncached {
            cmd.arg("-H").arg("Cache-Control: no-cache").arg("-H").arg("Pragma: no-cache");
        }
        match method {
            Method::Get => {}
            Method::Post => {
                cmd.arg("--request").arg("POST");
            }
            Method::Delete => {
                cmd.arg("--request").arg("DELETE");
            }
        }
        for (k, v) in headers {
            cmd.arg("-H").arg(format!("{k}: {v}"));
        }
        if body.is_some() {
            cmd.arg("--data-binary").arg("@-");
        }
        cmd.arg("--").arg(url);
        cmd.stdin(if body.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| FetchError::Other(format!("curl is not installed ({e})")))?;
        if let (Some(b), Some(mut stdin)) = (body, child.stdin.take()) {
            let b = b.to_vec();
            std::thread::spawn(move || {
                let _ = stdin.write_all(&b);
            });
        }
        let mut stderr = child.stderr.take();
        let err_thread = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(e) = stderr.as_mut() {
                let _ = e.read_to_string(&mut s);
            }
            s
        });
        let mut out = child.stdout.take().ok_or_else(|| FetchError::Other("no output".into()))?;
        let mut data = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        let mut last = Instant::now();
        loop {
            match out.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    data.extend_from_slice(&buf[..n]);
                    if data.len() as u64 > max_bytes {
                        let _ = child.kill();
                        let _ = std::fs::remove_file(&header_file);
                        return Err(FetchError::Other("the response is too large".into()));
                    }
                    if last.elapsed() >= PROGRESS_EVERY {
                        progress(data.len() as u64);
                        last = Instant::now();
                    }
                }
                Err(_) => break,
            }
        }
        progress(data.len() as u64);
        let status = child.wait().map_err(|e| FetchError::Other(e.to_string()))?;
        let err = err_thread.join().unwrap_or_default();
        let headers = std::fs::read_to_string(&header_file).unwrap_or_default();
        let _ = std::fs::remove_file(&header_file);
        if !status.success() {
            return Err(match status.code() {
                Some(28) => FetchError::Timeout,
                Some(5 | 6 | 7 | 35 | 51 | 52 | 56 | 58 | 59 | 60 | 77) => FetchError::Network(err.trim().to_string()),
                _ => FetchError::Other(err.trim().to_string()),
            });
        }
        // The last block of headers is the final response (after redirects).
        let last_block = headers.rsplit("\r\n\r\n").find(|b| b.trim_start().starts_with("HTTP/")).or_else(|| headers.rsplit("\n\n").find(|b| b.trim_start().starts_with("HTTP/")));
        let block = last_block.unwrap_or("");
        let code = block.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|c| c.parse::<u16>().ok()).ok_or_else(|| FetchError::Other("no status line".into()))?;
        let retry = block.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("retry-after")).and_then(|(_, v)| v.trim().parse::<u64>().ok()));
        Ok((code, data, retry))
    }
}

fn response(status: u16, body: Vec<u8>, retry_after_s: Option<u64>) -> Response {
    let text = String::from_utf8_lossy(&body);
    Response { status, body: text.trim_start_matches('\u{feff}').to_string(), retry_after_s }
}

/// A one-off download of a small file (an image, say).
pub fn get_bytes(url: &str, user_agent: &str, timeout: Duration) -> Result<Vec<u8>, FetchError> {
    let c = Client::new(user_agent)?;
    let (status, body) = c.get_bytes(url, timeout, MAX_BODY_BYTES as u64, |_| {})?;
    if (200..300).contains(&status) { Ok(body) } else { Err(FetchError::Other(format!("HTTP {status}"))) }
}
