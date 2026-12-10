//! The one HTTP client every source uses: a descriptive User-Agent, a pause
//! between requests to the same host, bounded retries, a size cap, and a
//! daily request budget for hosts that ration anonymous callers.

use std::collections::{BTreeMap, HashMap};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::catalog::TIME_ZONE;

/// Sent with every request. It names the software and carries no personal
/// details; a deployment can override it with `--user-agent`.
pub const DEFAULT_USER_AGENT: &str = concat!(
    "phillydata/",
    env!("CARGO_PKG_VERSION"),
    " (regional economic data site generator)"
);

/// Smallest gap between two requests to one host.
const HOST_GAP: Duration = Duration::from_millis(1100);
const ATTEMPTS: u32 = 3;
/// Default cap on a response body held in memory.
const DEFAULT_LIMIT: u64 = 64 * 1024 * 1024;

/// Requests allowed per calendar day (Eastern time) to hosts that ration
/// anonymous use. The BLS API allows 25 a day without a key; stopping at 20
/// leaves room for a person running the tool by hand on the same address.
const DAILY_CAPS: [(&str, u32); 1] = [("api.bls.gov", 20)];

/// How many requests a rationed host has been sent on one day.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaUse {
    /// Calendar day in Eastern time, `2026-12-09`.
    pub day: String,
    pub used: u32,
}

/// Per-host daily use, kept in the run ledger between runs.
pub type Ledger = BTreeMap<String, QuotaUse>;

pub struct Fetcher {
    agent: Option<ureq::Agent>,
    /// For downloads too large to hold in memory, which are read as they
    /// arrive and so need far longer than an ordinary request is allowed.
    stream_agent: Option<ureq::Agent>,
    last_hit: HashMap<String, Instant>,
    ledger: Ledger,
}

/// What identifies one version of a remote file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileStamp {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

impl FileStamp {
    /// One string to remember and compare; `None` if the server gave nothing.
    pub fn key(&self) -> Option<String> {
        match (&self.etag, &self.last_modified) {
            (None, None) => None,
            (etag, modified) => Some(format!(
                "{}|{}",
                etag.as_deref().unwrap_or(""),
                modified.as_deref().unwrap_or("")
            )),
        }
    }
}

#[derive(Debug)]
pub struct Fetched {
    pub url: String,
    pub bytes: Vec<u8>,
}

enum Request<'a> {
    Get,
    PostJson(&'a [u8]),
}

impl Fetcher {
    pub fn new(user_agent: &str, ledger: Ledger) -> Self {
        let config = ureq::Agent::config_builder()
            .user_agent(user_agent)
            .timeout_global(Some(Duration::from_secs(120)))
            .build();
        let stream_config = ureq::Agent::config_builder()
            .user_agent(user_agent)
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(120)))
            .timeout_recv_body(Some(Duration::from_secs(45 * 60)))
            .build();
        Fetcher {
            agent: Some(config.into()),
            stream_agent: Some(stream_config.into()),
            last_hit: HashMap::new(),
            ledger,
        }
    }

    /// A fetcher that refuses every request, for `--offline` runs.
    pub fn offline() -> Self {
        Fetcher {
            agent: None,
            stream_agent: None,
            last_hit: HashMap::new(),
            ledger: Ledger::new(),
        }
    }

    /// Daily use so far, to be written back to the run ledger.
    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// Download a whole document into memory.
    pub fn get(&mut self, url: &str) -> Result<Fetched> {
        self.request(url, Request::Get, DEFAULT_LIMIT)
    }

    /// Download a document that may not exist yet, such as next year's
    /// file: `None` if the server says 404, an error for anything else.
    pub fn get_if_exists(&mut self, url: &str) -> Result<Option<Fetched>> {
        match self.get(url) {
            Ok(got) => Ok(Some(got)),
            Err(e) if e.downcast_ref::<HttpStatus>().is_some_and(|s| s.0 == 404) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Open a large download for reading as it arrives, without holding it
    /// in memory. There is no retry here: a failure partway through is the
    /// caller's to report, and the next run starts the download again.
    pub fn open(&mut self, url: &str) -> Result<Box<dyn std::io::Read>> {
        let Some(agent) = self.stream_agent.clone() else {
            bail!("offline: not fetching {url}");
        };
        let host = host_of(url).ok_or_else(|| anyhow!("{url} has no host"))?.to_string();
        charge(&mut self.ledger, &host, &today()?)?;
        self.pace(&host);
        let response = agent.get(url).call().map_err(|e| match e {
            ureq::Error::StatusCode(code) => anyhow::Error::new(HttpStatus(code)),
            other => anyhow!(other),
        });
        let response = response.with_context(|| format!("fetching {url}"))?;
        Ok(Box::new(response.into_body().into_reader()))
    }

    /// Ask what a file's server says about it (its entity tag and when it
    /// last changed) without downloading it.
    pub fn head(&mut self, url: &str) -> Result<FileStamp> {
        let Some(agent) = self.agent.clone() else {
            bail!("offline: not fetching {url}");
        };
        let host = host_of(url).ok_or_else(|| anyhow!("{url} has no host"))?.to_string();
        charge(&mut self.ledger, &host, &today()?)?;
        self.pace(&host);
        let response = agent.head(url).call().map_err(|e| match e {
            ureq::Error::StatusCode(code) => anyhow::Error::new(HttpStatus(code)),
            other => anyhow!(other),
        });
        let response = response.with_context(|| format!("asking about {url}"))?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        Ok(FileStamp {
            etag: header("etag"),
            last_modified: header("last-modified"),
        })
    }

    /// POST a JSON body and return the response body.
    pub fn post_json(&mut self, url: &str, body: &serde_json::Value) -> Result<Fetched> {
        let bytes = serde_json::to_vec(body)?;
        self.request(url, Request::PostJson(&bytes), DEFAULT_LIMIT)
    }

    fn request(&mut self, url: &str, request: Request<'_>, limit: u64) -> Result<Fetched> {
        let Some(agent) = self.agent.clone() else {
            bail!("offline: not fetching {url}");
        };
        let host = host_of(url).ok_or_else(|| anyhow!("{url} has no host"))?.to_string();
        let mut last_err = None;
        for attempt in 1..=ATTEMPTS {
            // Every attempt counts against the budget: the host counts them all.
            charge(&mut self.ledger, &host, &today()?)?;
            self.pace(&host);
            match attempt_once(&agent, url, &request, limit) {
                Ok(bytes) => {
                    return Ok(Fetched {
                        url: url.to_string(),
                        bytes,
                    });
                }
                Err(Failure::Permanent(e)) => return Err(e.context(format!("fetching {url}"))),
                Err(Failure::Transient(e)) => {
                    last_err = Some(e);
                    if attempt < ATTEMPTS {
                        sleep(Duration::from_secs(2u64.pow(attempt)));
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("no attempt made")))
            .with_context(|| format!("fetching {url} ({ATTEMPTS} attempts)"))
    }

    fn pace(&mut self, host: &str) {
        if let Some(last) = self.last_hit.get(host) {
            let since = last.elapsed();
            if since < HOST_GAP {
                sleep(HOST_GAP - since);
            }
        }
        self.last_hit.insert(host.to_string(), Instant::now());
    }
}

/// Today's date where the rationing hosts are: Eastern time.
fn today() -> Result<String> {
    let local = Timestamp::now()
        .in_tz(TIME_ZONE)
        .with_context(|| format!("loading time zone {TIME_ZONE}"))?;
    Ok(local.date().to_string())
}

/// Count one request to `host` on `day`, or refuse it if the host's daily
/// budget is spent. Hosts without a budget are never refused or recorded.
fn charge(ledger: &mut Ledger, host: &str, day: &str) -> Result<()> {
    let Some(&(_, cap)) = DAILY_CAPS.iter().find(|(h, _)| *h == host) else {
        return Ok(());
    };
    let entry = ledger.entry(host.to_string()).or_default();
    if entry.day != day {
        *entry = QuotaUse {
            day: day.to_string(),
            used: 0,
        };
    }
    if entry.used >= cap {
        bail!("today's request budget for {host} is spent ({cap} of {cap}); it resets at midnight Eastern");
    }
    entry.used += 1;
    Ok(())
}

/// The status of a response the server refused.
#[derive(Debug)]
pub struct HttpStatus(pub u16);

impl std::fmt::Display for HttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "server answered HTTP {}", self.0)
    }
}

impl std::error::Error for HttpStatus {}

enum Failure {
    /// Worth another attempt: the network, or the server having a bad moment.
    Transient(anyhow::Error),
    /// The server answered and the answer will not change by asking again.
    Permanent(anyhow::Error),
}

fn attempt_once(
    agent: &ureq::Agent,
    url: &str,
    request: &Request<'_>,
    limit: u64,
) -> std::result::Result<Vec<u8>, Failure> {
    let result = match request {
        Request::Get => agent.get(url).call(),
        Request::PostJson(body) => agent.post(url).content_type("application/json").send(*body),
    };
    let mut response = match result {
        Ok(r) => r,
        Err(ureq::Error::StatusCode(code)) => {
            let err = anyhow::Error::new(HttpStatus(code));
            return Err(if code == 429 || code >= 500 {
                Failure::Transient(err)
            } else {
                Failure::Permanent(err)
            });
        }
        Err(e) => return Err(Failure::Transient(anyhow!(e))),
    };
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|e| Failure::Transient(anyhow!(e).context("reading the response body")))
}

/// The host part of an absolute URL.
pub fn host_of(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    if host.is_empty() { None } else { Some(host) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_is_extracted_from_urls() {
        assert_eq!(
            host_of("https://www.philadelphiafed.org/-/media/x.csv"),
            Some("www.philadelphiafed.org")
        );
        assert_eq!(
            host_of("https://phl.carto.com/api/v2/sql?q=select"),
            Some("phl.carto.com")
        );
        assert_eq!(host_of("https://example.org"), Some("example.org"));
        assert_eq!(host_of("not a url"), None);
        assert_eq!(host_of("file:///tmp/x"), None);
    }

    #[test]
    fn offline_fetcher_refuses_without_touching_the_network() {
        let mut f = Fetcher::offline();
        let err = f.get("https://example.org/").unwrap_err();
        assert!(err.to_string().contains("offline"));
        let err = f.post_json("https://example.org/", &serde_json::json!({})).unwrap_err();
        assert!(err.to_string().contains("offline"));
        assert!(f.open("https://example.org/big.csv").is_err());
        assert!(f.head("https://example.org/big.csv").is_err());
    }

    #[test]
    fn a_file_stamp_gives_one_key_or_none() {
        let both = FileStamp {
            etag: Some("\"abc\"".into()),
            last_modified: Some("Tue, 08 Dec 2026 07:03:24 GMT".into()),
        };
        assert_eq!(both.key().unwrap(), "\"abc\"|Tue, 08 Dec 2026 07:03:24 GMT");
        assert_eq!(FileStamp::default().key(), None);
    }

    #[test]
    fn a_rationed_host_is_refused_once_its_daily_budget_is_spent() {
        let mut ledger = Ledger::new();
        let cap = DAILY_CAPS[0].1;
        for _ in 0..cap {
            charge(&mut ledger, "api.bls.gov", "2026-12-09").unwrap();
        }
        let err = charge(&mut ledger, "api.bls.gov", "2026-12-09").unwrap_err();
        assert!(err.to_string().contains("budget"), "{err}");
        assert_eq!(ledger["api.bls.gov"].used, cap);
    }

    #[test]
    fn the_budget_starts_again_on_a_new_day() {
        let mut ledger = Ledger::new();
        for _ in 0..DAILY_CAPS[0].1 {
            charge(&mut ledger, "api.bls.gov", "2026-12-09").unwrap();
        }
        charge(&mut ledger, "api.bls.gov", "2026-12-10").unwrap();
        assert_eq!(
            ledger["api.bls.gov"],
            QuotaUse {
                day: "2026-12-10".into(),
                used: 1
            }
        );
    }

    #[test]
    fn hosts_without_a_budget_are_not_counted() {
        let mut ledger = Ledger::new();
        for _ in 0..100 {
            charge(&mut ledger, "www.philadelphiafed.org", "2026-12-09").unwrap();
        }
        assert!(ledger.is_empty());
    }
}
