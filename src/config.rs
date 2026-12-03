//! Configuration loading, defaults and environment overrides.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub github: Github,
    pub schedule: Schedule,
    pub filters: Filters,
    pub storage: Storage,
    pub notify: Notify,
    pub enumerate: Enumerate,
    pub packs: Vec<Pack>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Github {
    pub token: Option<String>,
    pub per_page: u32,
    pub max_pages: u32,
    pub timeout_connect_secs: u64,
    pub timeout_read_secs: u64,
    pub user_agent: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Schedule {
    pub interval_minutes: u64,
    pub jitter_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Filters {
    pub min_stars: i64,
    pub exclude_archived: bool,
    pub exclude_forks: bool,
    pub blocked_owners: Vec<String>,
    pub max_description_chars: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Storage {
    pub db_path: String,
    pub out_dir: String,
    pub retention_days: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Notify {
    pub enabled: bool,
    pub telegram_bot_token: Option<String>,
    pub telegram_chat_id: Option<String>,
    pub top_n: usize,
}

/// Skill enumeration: after repository search, walk the git tree of promising
/// repos and index the `SKILL.md` / `AGENTS.md` / `skills/**` artifacts inside
/// them. A skill is a file in a repo, so repository search alone cannot find it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Enumerate {
    pub enabled: bool,
    /// Git tree requests per cycle. The core REST limit is 60/hour anonymous,
    /// so this must stay well below that when several cycles run back to back.
    pub max_repos_per_cycle: usize,
    /// Only repos scoring at least this much are worth a tree request.
    pub min_score: f64,
    /// Re-walk a repo after this many days even if it has not been pushed to.
    pub recheck_days: i64,
    /// Guard against repos that vendor thousands of nested skill files.
    pub max_skills_per_repo: usize,
    /// Also index reference files under `skills/**` (payloads, bypass notes).
    pub include_references: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Pack {
    pub id: String,
    pub kind: String,
    pub query: String,
    pub min_stars: i64,
    pub weight: f64,
    pub tags: Vec<String>,
    pub enabled: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            github: Github::default(),
            schedule: Schedule::default(),
            filters: Filters::default(),
            storage: Storage::default(),
            notify: Notify::default(),
            enumerate: Enumerate::default(),
            packs: default_packs(),
        }
    }
}

impl Default for Github {
    fn default() -> Self {
        Self {
            token: None,
            per_page: 100,
            max_pages: 3,
            timeout_connect_secs: 10,
            timeout_read_secs: 30,
            user_agent: format!("harvest/{}", env!("CARGO_PKG_VERSION")),
        }
    }
}

impl Default for Schedule {
    fn default() -> Self {
        Self { interval_minutes: 180, jitter_seconds: 300 }
    }
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            min_stars: 0,
            exclude_archived: true,
            exclude_forks: true,
            blocked_owners: Vec::new(),
            max_description_chars: 300,
        }
    }
}

impl Default for Storage {
    fn default() -> Self {
        Self { db_path: "data/harvest.db".into(), out_dir: "out".into(), retention_days: 90 }
    }
}

impl Default for Notify {
    fn default() -> Self {
        Self { enabled: true, telegram_bot_token: None, telegram_chat_id: None, top_n: 15 }
    }
}

impl Default for Enumerate {
    fn default() -> Self {
        Self {
            enabled: true,
            max_repos_per_cycle: 10,
            min_score: 4.0,
            recheck_days: 14,
            max_skills_per_repo: 200,
            include_references: true,
        }
    }
}

impl Default for Pack {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: "repo".into(),
            query: String::new(),
            min_stars: 0,
            weight: 1.0,
            tags: Vec::new(),
            enabled: true,
        }
    }
}

fn pack(id: &str, kind: &str, query: &str, min_stars: i64, weight: f64, tags: &[&str]) -> Pack {
    Pack {
        id: id.into(),
        kind: kind.into(),
        query: query.into(),
        min_stars,
        weight,
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        enabled: true,
    }
}

/// Packs target *agent capabilities* — the skill/instruction/tool artifacts that
/// let an AI agent perform pentesting — with bypass research and CVE PoCs kept as
/// secondary discovery.
///
/// `kind: "code"` packs are the ones that actually find agent skills (`SKILL.md`,
/// `AGENTS.md`), but GitHub code search requires an authenticated token, so they
/// self-skip in anonymous mode.
///
/// Repo packs use implicit AND only: GitHub caps a query at 5 boolean operators
/// and gives OR an unexpectedly low precedence, so OR groups either 422 or blow
/// up into hundreds of thousands of irrelevant hits.
pub fn default_packs() -> Vec<Pack> {
    vec![
        pack(
            "skill-md-pentest",
            "code",
            "filename:SKILL.md (pentest OR security OR recon)",
            0,
            1.5,
            &["agent-skill"],
        ),
        pack(
            "skill-md-offsec",
            "code",
            "filename:SKILL.md (exploit OR \"red team\" OR bugbounty)",
            0,
            1.5,
            &["agent-skill"],
        ),
        // README search works anonymously, while code search needs a token.
        // This query finds skill-bearing repos by their README (calibrated:
        // 1,212 repos, exemplar Agentic-Bug-Hunter in the top 100).
        pack(
            "skill-md-bugbounty-readme",
            "repo",
            "\"SKILL.md\" \"bug bounty\" in:readme",
            3,
            1.5,
            &["agent-skill"],
        ),
        pack(
            "agents-md-pentest",
            "code",
            "filename:AGENTS.md (pentest OR exploit OR recon)",
            0,
            1.3,
            &["agent-skill"],
        ),
        pack(
            "claude-skills-sec",
            "repo",
            "claude skills security in:name,description",
            1,
            1.3,
            &["agent-skill"],
        ),
        pack(
            "agent-skills-pentest",
            "repo",
            "\"agent skills\" pentest in:name,description",
            1,
            1.3,
            &["agent-skill"],
        ),
        pack("mcp-pentest", "repo", "mcp pentest in:name,description", 1, 1.2, &["mcp"]),
        pack("mcp-security", "repo", "mcp security in:name,description", 15, 0.9, &["mcp"]),
        pack(
            "ai-agent-pentest",
            "repo",
            "\"ai agent\" pentest in:name,description",
            2,
            1.3,
            &["agent"],
        ),
        pack("llm-pentest", "repo", "llm pentest in:name,description", 3, 1.1, &["agent"]),
        pack("prompt-pentest", "repo", "prompt pentest in:name,description", 1, 1.0, &["prompt"]),
        pack(
            "awesome-ai-security",
            "repo",
            "awesome ai security in:name,description",
            5,
            1.0,
            &["awesome"],
        ),
        pack("waf-bypass", "repo", "waf bypass in:name,description", 5, 0.9, &["bypass"]),
        pack("amsi-bypass", "repo", "amsi bypass in:name,description", 2, 0.9, &["bypass"]),
        pack(
            "cve-poc",
            "repo",
            "\"CVE-\" poc in:name,description pushed:>={30_days_ago}",
            0,
            0.8,
            &["poc"],
        ),
    ]
}

fn expand(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{}/{}", home.trim_end_matches('/'), rest);
        }
    }
    path.to_string()
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read config at {}", path.display()))?;
        let mut cfg: Config = serde_json::from_str(&raw)
            .with_context(|| format!("cannot parse config at {}", path.display()))?;

        if let Ok(t) = std::env::var("GITHUB_TOKEN") {
            if !t.trim().is_empty() {
                cfg.github.token = Some(t.trim().to_string());
            }
        }
        if let Ok(t) = std::env::var("HARVEST_TELEGRAM_TOKEN") {
            if !t.trim().is_empty() {
                cfg.notify.telegram_bot_token = Some(t.trim().to_string());
            }
        }
        if let Ok(t) = std::env::var("HARVEST_TELEGRAM_CHAT") {
            if !t.trim().is_empty() {
                cfg.notify.telegram_chat_id = Some(t.trim().to_string());
            }
        }

        cfg.storage.db_path = expand(&cfg.storage.db_path);
        cfg.storage.out_dir = expand(&cfg.storage.out_dir);

        if cfg.packs.is_empty() {
            bail!("config has no query packs");
        }
        for p in &cfg.packs {
            if p.kind != "repo" && p.kind != "code" {
                bail!("pack '{}' has invalid kind '{}' (expected repo|code)", p.id, p.kind);
            }
            if p.query.trim().is_empty() {
                bail!("pack '{}' has an empty query", p.id);
            }
        }
        if cfg.github.per_page == 0 || cfg.github.per_page > 100 {
            cfg.github.per_page = 100;
        }
        if cfg.github.max_pages == 0 || cfg.github.max_pages > 10 {
            cfg.github.max_pages = 3;
        }
        Ok(cfg)
    }

    pub fn authenticated(&self) -> bool {
        self.github.token.as_deref().map(|t| !t.trim().is_empty()).unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_parse_from_empty_object() {
        let cfg: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg.schedule.interval_minutes, 180);
        assert!(!cfg.packs.is_empty());
        assert_eq!(cfg.github.per_page, 100);
    }

    #[test]
    fn partial_override_keeps_defaults() {
        let cfg: Config = serde_json::from_str(r#"{"schedule":{"interval_minutes":15}}"#).unwrap();
        assert_eq!(cfg.schedule.interval_minutes, 15);
        assert_eq!(cfg.schedule.jitter_seconds, 300);
    }

    #[test]
    fn every_default_pack_is_valid() {
        for p in default_packs() {
            assert!(p.kind == "repo" || p.kind == "code");
            assert!(!p.query.is_empty());
            assert!(!p.id.is_empty());
        }
    }

    /// GitHub rejects a query with more than five boolean operators, and OR is
    /// dangerous, so repo packs must stay AND-only and code packs stay under the cap.
    #[test]
    fn packs_respect_github_query_limits() {
        let mut ids = std::collections::HashSet::new();
        for p in default_packs() {
            assert!(ids.insert(p.id.clone()), "duplicate pack id {}", p.id);
            let ops = p.query.matches(" OR ").count() + p.query.matches(" NOT ").count();
            assert!(ops <= 4, "pack {} uses {} boolean ops", p.id, ops);
            if p.kind == "repo" {
                assert!(!p.query.contains(" OR "), "repo pack {} must be AND-only", p.id);
            }
        }
    }

    #[test]
    fn agent_skill_discovery_is_present() {
        let packs = default_packs();
        assert!(
            packs.iter().any(|p| p.kind == "code" && p.query.contains("filename:SKILL.md")),
            "SKILL.md code search must exist: it is the primary way to find agent skills"
        );
        assert!(packs.iter().any(|p| p.id == "mcp-pentest"));
    }
}
