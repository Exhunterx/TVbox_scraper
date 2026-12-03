//! GitHub REST client: rate-limit governor, bounded retries, pagination.
//!
//! Deliberately blocking and single-threaded: the workload is a handful of
//! requests every few hours, so an async runtime would only add weight and
//! failure modes on a 32-bit ARM box.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use crate::config::Github;
use crate::dt;

const API: &str = "https://api.github.com";
const ACCEPT_JSON: &str = "application/vnd.github+json";
const ACCEPT_TEXT_MATCH: &str = "application/vnd.github.text-match+json";
const MAX_RESULTS: usize = 1000;

#[derive(Debug, Clone)]
pub struct RepoRec {
    pub id: i64,
    pub full_name: String,
    pub url: String,
    pub description: String,
    pub stars: i64,
    pub forks: i64,
    pub language: String,
    pub topics: Vec<String>,
    pub pushed_at: Option<String>,
    pub created_at: Option<String>,
    pub archived: bool,
    pub fork: bool,
    pub default_branch: String,
}

#[derive(Debug, Clone)]
pub struct CodeHit {
    pub repo_full_name: String,
    pub path: String,
    pub url: String,
    pub name: String,
    pub fragment: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bucket {
    Search = 0,
    Code = 1,
    Core = 2,
}

#[derive(Debug, Clone, Copy, Default)]
struct RateInfo {
    remaining: Option<i64>,
    reset: Option<i64>,
    retry_after: Option<i64>,
}

impl RateInfo {
    fn from_response(resp: &ureq::Response) -> Self {
        Self {
            remaining: header_i64(resp, "x-ratelimit-remaining"),
            reset: header_i64(resp, "x-ratelimit-reset"),
            retry_after: header_i64(resp, "retry-after"),
        }
    }

    /// Conservative number of seconds to wait before the next request.
    fn wait_secs(&self) -> i64 {
        if let Some(r) = self.retry_after {
            return r.max(1);
        }
        if let Some(reset) = self.reset {
            return (reset - dt::now_secs() + 5).max(1);
        }
        60
    }
}

fn header_i64(resp: &ureq::Response, name: &str) -> Option<i64> {
    resp.header(name).and_then(|v| v.trim().parse::<i64>().ok())
}

struct Limiter {
    next: [Instant; 3],
    intervals: [Duration; 3],
    blocked_until: i64,
}

impl Limiter {
    fn new(authenticated: bool) -> Self {
        // 30 search req/min authenticated, 10 anonymous; a small safety margin
        // keeps us clear of secondary limits.
        let search = if authenticated { 2.2 } else { 6.6 };
        Self {
            next: [Instant::now(), Instant::now(), Instant::now()],
            intervals: [
                Duration::from_secs_f64(search),
                Duration::from_secs_f64(6.6),
                Duration::from_secs_f64(1.0),
            ],
            blocked_until: 0,
        }
    }

    fn wait(&mut self, bucket: Bucket) {
        let idx = bucket as usize;
        let now = Instant::now();
        if now < self.next[idx] {
            crate::stop::sleep(self.next[idx] - now);
        }
        let now_s = dt::now_secs();
        if self.blocked_until > now_s {
            crate::stop::sleep(Duration::from_secs((self.blocked_until - now_s) as u64));
        }
        self.next[idx] = Instant::now() + self.intervals[idx];
    }
}

pub struct Client {
    agent: ureq::Agent,
    token: Option<String>,
    user_agent: String,
    per_page: u32,
    limiter: RefCell<Limiter>,
    pub requests: Cell<usize>,
}

impl Client {
    pub fn new(cfg: &Github) -> Result<Self> {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(cfg.timeout_connect_secs.max(1)))
            .timeout_read(Duration::from_secs(cfg.timeout_read_secs.max(1)))
            .build();
        let token = cfg
            .token
            .as_ref()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let limiter = Limiter::new(token.is_some());
        Ok(Self {
            agent,
            token,
            user_agent: cfg.user_agent.clone(),
            per_page: cfg.per_page,
            limiter: RefCell::new(limiter),
            requests: Cell::new(0),
        })
    }

    pub fn authenticated(&self) -> bool {
        self.token.is_some()
    }

    fn observe(&self, rate: RateInfo) {
        if rate.remaining == Some(0) {
            let until = rate.reset.map(|r| r + 5).unwrap_or_else(|| dt::now_secs() + 60);
            self.limiter.borrow_mut().blocked_until = until;
        }
    }

    fn get_json(&self, url: &str, accept: &str, bucket: Bucket) -> Result<Value> {
        let mut attempt = 0u32;
        loop {
            if crate::stop::requested() {
                bail!("shutdown requested");
            }
            attempt += 1;
            self.limiter.borrow_mut().wait(bucket);

            let mut req = self
                .agent
                .get(url)
                .set("Accept", accept)
                .set("User-Agent", &self.user_agent)
                .set("X-GitHub-Api-Version", "2022-11-28");
            if let Some(t) = self.token.as_deref() {
                req = req.set("Authorization", &format!("Bearer {t}"));
            }

            self.requests.set(self.requests.get() + 1);

            match req.call() {
                Ok(resp) => {
                    let rate = RateInfo::from_response(&resp);
                    self.observe(rate);
                    let body = resp.into_string().unwrap_or_default();
                    return serde_json::from_str(&body)
                        .with_context(|| format!("invalid JSON from {url}"));
                }
                Err(ureq::Error::Status(code, resp)) => {
                    let rate = RateInfo::from_response(&resp);
                    let body = resp.into_string().unwrap_or_default();
                    self.observe(rate);
                    let short: String = body.chars().take(300).collect();

                    if code == 403 || code == 429 {
                        if attempt >= 3 {
                            bail!("rate limited ({code}) after {attempt} attempts: {short}");
                        }
                        let wait = rate.wait_secs().max(20);
                        log::warn!("rate limited ({code}); sleeping {wait}s before retry");
                        sleep_secs(wait as u64);
                        continue;
                    }
                    if (500..=599).contains(&code) && attempt < 3 {
                        let wait = 2u64.pow(attempt);
                        log::warn!("github {code}; retrying in {wait}s");
                        sleep_secs(wait);
                        continue;
                    }
                    bail!("github returned {code}: {short}");
                }
                Err(ureq::Error::Transport(t)) => {
                    if attempt >= 3 {
                        return Err(anyhow!("transport error after {attempt} attempts: {t}"));
                    }
                    let wait = 2u64.pow(attempt);
                    log::warn!("transport error ({t}); retrying in {wait}s");
                    sleep_secs(wait);
                }
            }
        }
    }

    pub fn search_repos(&self, query: &str, max_pages: u32) -> Result<Vec<RepoRec>> {
        let mut out = Vec::new();
        for page in 1..=max_pages.max(1) {
            let url = format!(
                "{API}/search/repositories?q={}&sort=stars&order=desc&per_page={}&page={page}",
                percent_encode(query),
                self.per_page
            );
            let body = self.get_json(&url, ACCEPT_JSON, Bucket::Search)?;
            let total = body.get("total_count").and_then(|v| v.as_u64()).unwrap_or(0);
            if page == 1 && total > MAX_RESULTS as u64 {
                log::warn!(
                    "query exceeds the 1000-result cap ({total} total); narrow it with pushed:/created: windows"
                );
            }
            let items = body
                .get("items")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if items.is_empty() {
                break;
            }
            for item in &items {
                let rec = parse_repo(item);
                if rec.id != 0 && !rec.full_name.is_empty() {
                    out.push(rec);
                }
            }
            if out.len() as u64 >= total || out.len() >= MAX_RESULTS {
                break;
            }
        }
        Ok(out)
    }

    pub fn search_code(&self, query: &str, max_pages: u32) -> Result<Vec<CodeHit>> {
        let mut out = Vec::new();
        for page in 1..=max_pages.max(1) {
            let url = format!(
                "{API}/search/code?q={}&per_page={}&page={page}",
                percent_encode(query),
                self.per_page
            );
            let body = self.get_json(&url, ACCEPT_TEXT_MATCH, Bucket::Code)?;
            let total = body.get("total_count").and_then(|v| v.as_u64()).unwrap_or(0);
            let items = body
                .get("items")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if items.is_empty() {
                break;
            }
            for item in &items {
                if let Some(hit) = parse_code_hit(item) {
                    out.push(hit);
                }
            }
            if out.len() as u64 >= total || out.len() >= MAX_RESULTS {
                break;
            }
        }
        Ok(out)
    }

    /// Walks a repository tree and returns every path. Used to find skills that
    /// live *inside* a repo (skills/bug-bounty/SKILL.md), which repository
    /// search cannot see.
    pub fn tree_paths(&self, full_name: &str, branch: &str) -> Result<Vec<String>> {
        let branch = if branch.trim().is_empty() { "main" } else { branch.trim() };
        let url = format!(
            "{API}/repos/{full_name}/git/trees/{}?recursive=1",
            percent_encode(branch)
        );
        let body = self.get_json(&url, ACCEPT_JSON, Bucket::Core)?;
        if body.get("truncated").and_then(|v| v.as_bool()).unwrap_or(false) {
            log::warn!("{full_name}: git tree truncated; some skills may be missed");
        }
        Ok(body
            .get("tree")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.get("path").and_then(|p| p.as_str()).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default())
    }
}

fn sleep_secs(secs: u64) {
    crate::stop::sleep_secs(secs);
}

fn sval(v: &Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn ival(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(|x| x.as_i64()).unwrap_or(0)
}

fn opt_str(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
}

fn parse_repo(v: &Value) -> RepoRec {
    RepoRec {
        id: ival(v, "id"),
        full_name: sval(v, "full_name"),
        url: sval(v, "html_url"),
        description: sval(v, "description"),
        stars: ival(v, "stargazers_count"),
        forks: ival(v, "forks_count"),
        language: sval(v, "language"),
        topics: v
            .get("topics")
            .and_then(|t| t.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default(),
        pushed_at: opt_str(v, "pushed_at"),
        created_at: opt_str(v, "created_at"),
        archived: v.get("archived").and_then(|x| x.as_bool()).unwrap_or(false),
        fork: v.get("fork").and_then(|x| x.as_bool()).unwrap_or(false),
        default_branch: sval(v, "default_branch"),
    }
}

fn parse_code_hit(v: &Value) -> Option<CodeHit> {
    let repo_full_name = v
        .get("repository")
        .and_then(|r| r.get("full_name"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let url = sval(v, "html_url");
    if repo_full_name.is_empty() || url.is_empty() {
        return None;
    }
    let fragment = v
        .get("text_matches")
        .and_then(|m| m.as_array())
        .and_then(|a| a.first())
        .and_then(|m| m.get("fragment"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .replace(['\n', '\r'], " ");
    Some(CodeHit {
        repo_full_name,
        path: sval(v, "path"),
        url,
        name: sval(v, "name"),
        fragment,
    })
}

/// Percent-encodes a query value, leaving only RFC 3986 unreserved characters.
fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for byte in input.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding_is_rfc3986() {
        assert_eq!(percent_encode("abc-XYZ_09.~"), "abc-XYZ_09.~");
        assert_eq!(percent_encode("a b"), "a%20b");
        assert_eq!(percent_encode("in:name"), "in%3Aname");
        assert_eq!(percent_encode("CVE-2024"), "CVE-2024");
        assert_eq!(percent_encode("\"x\""), "%22x%22");
    }

    #[test]
    fn parses_repo_json() {
        let v: Value = serde_json::json!({
            "id": 42,
            "full_name": "a/b",
            "html_url": "https://github.com/a/b",
            "description": "waf bypass",
            "stargazers_count": 10,
            "forks_count": 2,
            "language": "Rust",
            "topics": ["security"],
            "pushed_at": "2026-01-01T00:00:00Z",
            "created_at": "2025-01-01T00:00:00Z",
            "archived": false,
            "fork": false
        });
        let r = parse_repo(&v);
        assert_eq!(r.id, 42);
        assert_eq!(r.stars, 10);
        assert_eq!(r.topics, vec!["security".to_string()]);
        assert!(!r.archived);
    }

    #[test]
    fn code_hit_requires_repo_and_url() {
        let bad: Value = serde_json::json!({"path": "SKILL.md"});
        assert!(parse_code_hit(&bad).is_none());

        let good: Value = serde_json::json!({
            "path": "SKILL.md",
            "html_url": "https://github.com/a/b/blob/main/SKILL.md",
            "name": "SKILL.md",
            "repository": {"full_name": "a/b"},
            "text_matches": [{"fragment": "line one\nline two"}]
        });
        let hit = parse_code_hit(&good).unwrap();
        assert_eq!(hit.repo_full_name, "a/b");
        assert!(!hit.fragment.contains('\n'));
    }
}
