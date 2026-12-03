//! SQLite persistence: upserts with stable keys, run bookkeeping, retention.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

use crate::dt;
use crate::github::{CodeHit, RepoRec};
use crate::report::Entry;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS runs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  started_at TEXT NOT NULL,
  finished_at TEXT,
  status TEXT NOT NULL,
  queries_ok INTEGER NOT NULL DEFAULT 0,
  queries_failed INTEGER NOT NULL DEFAULT 0,
  new_repos INTEGER NOT NULL DEFAULT 0,
  new_items INTEGER NOT NULL DEFAULT 0,
  net_requests INTEGER NOT NULL DEFAULT 0,
  error TEXT
);

CREATE TABLE IF NOT EXISTS repos (
  github_id INTEGER PRIMARY KEY,
  full_name TEXT NOT NULL UNIQUE,
  url TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  stars INTEGER NOT NULL DEFAULT 0,
  forks INTEGER NOT NULL DEFAULT 0,
  language TEXT NOT NULL DEFAULT '',
  topics TEXT NOT NULL DEFAULT '[]',
  pushed_at TEXT,
  created_at TEXT,
  archived INTEGER NOT NULL DEFAULT 0,
  default_branch TEXT NOT NULL DEFAULT 'main',
  enumerated INTEGER NOT NULL DEFAULT 0,
  enumerated_at TEXT,
  score REAL NOT NULL DEFAULT 0,
  tags TEXT NOT NULL DEFAULT '[]',
  first_seen TEXT NOT NULL,
  last_seen TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_repos_score ON repos(score DESC);
CREATE INDEX IF NOT EXISTS idx_repos_last_seen ON repos(last_seen);

CREATE TABLE IF NOT EXISTS items (
  uid TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  repo_full_name TEXT NOT NULL DEFAULT '',
  path TEXT NOT NULL DEFAULT '',
  url TEXT NOT NULL,
  title TEXT NOT NULL DEFAULT '',
  snippet TEXT NOT NULL DEFAULT '',
  query TEXT NOT NULL DEFAULT '',
  score REAL NOT NULL DEFAULT 0,
  first_seen TEXT NOT NULL,
  last_seen TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_items_last_seen ON items(last_seen);

CREATE TABLE IF NOT EXISTS kv (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
"#;

pub struct Store {
    conn: Connection,
    pub path: String,
}

/// Brings a database created by an older build up to the current schema.
/// `CREATE TABLE IF NOT EXISTS` does not add columns to existing tables, and
/// the index on the TV box is long-lived, so every new column is added here.
fn migrate(conn: &Connection) -> Result<()> {
    ensure_column(conn, "repos", "default_branch", "TEXT NOT NULL DEFAULT 'main'")?;
    ensure_column(conn, "repos", "enumerated", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(conn, "repos", "enumerated_at", "TEXT")?;
    Ok(())
}

fn ensure_column(conn: &Connection, table: &str, column: &str, decl: &str) -> Result<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    let mut found = false;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == column {
            found = true;
            break;
        }
    }
    drop(rows);
    drop(stmt);
    if !found {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))?;
    }
    Ok(())
}

pub struct RunSummary {
    pub ok: usize,
    pub failed: usize,
    pub new_repos: usize,
    pub new_items: usize,
    pub requests: usize,
}

/// A repository worth walking for skill files.
#[derive(Debug, Clone)]
pub struct EnumerateCandidate {
    pub full_name: String,
    pub branch: String,
    pub description: String,
    pub stars: i64,
    pub pushed_at: Option<String>,
    pub tags: Vec<String>,
    pub score: f64,
}

impl Store {
    pub fn open(path: &str) -> Result<Self> {
        if let Some(parent) = std::path::Path::new(path).parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
        }
        let conn = Connection::open(path).with_context(|| format!("opening {path}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=5000;
             PRAGMA temp_store=MEMORY;
             PRAGMA auto_vacuum=INCREMENTAL;",
        )?;
        conn.execute_batch(SCHEMA)?;
        migrate(&conn)?;
        Ok(Self { conn, path: path.to_string() })
    }

    pub fn begin_run(&self, started_at: &str) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO runs (started_at, status) VALUES (?1, 'running')",
            params![started_at],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn finish_run(&self, id: i64, s: &RunSummary, error: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE runs SET finished_at=?2, status=?3, queries_ok=?4, queries_failed=?5,
             new_repos=?6, new_items=?7, net_requests=?8, error=?9 WHERE id=?1",
            params![
                id,
                dt::now_iso(),
                if error.is_some() { "error" } else { "ok" },
                s.ok as i64,
                s.failed as i64,
                s.new_repos as i64,
                s.new_items as i64,
                s.requests as i64,
                error
            ],
        )?;
        Ok(())
    }

    pub fn begin_batch(&self) -> Result<()> {
        self.conn.execute_batch("BEGIN")?;
        Ok(())
    }

    pub fn end_batch(&self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        Ok(())
    }

    /// Returns true when the repository is new to the index.
    pub fn upsert_repo(
        &self,
        r: &RepoRec,
        score: f64,
        tags: &[String],
        now_iso: &str,
    ) -> Result<bool> {
        let existing: Option<i64> = self
            .conn
            .query_row("SELECT github_id FROM repos WHERE github_id=?1", params![r.id], |row| {
                row.get(0)
            })
            .optional()?;

        let topics = serde_json::to_string(&r.topics)?;
        let tags_json = serde_json::to_string(tags)?;

        self.conn.execute(
            "INSERT INTO repos
               (github_id, full_name, url, description, stars, forks, language, topics,
                pushed_at, created_at, archived, default_branch, score, tags, first_seen, last_seen)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?15)
             ON CONFLICT(github_id) DO UPDATE SET
               full_name=excluded.full_name,
               url=excluded.url,
               description=excluded.description,
               stars=excluded.stars,
               forks=excluded.forks,
               language=excluded.language,
               topics=excluded.topics,
               pushed_at=excluded.pushed_at,
               archived=excluded.archived,
               default_branch=excluded.default_branch,
               score=excluded.score,
               tags=excluded.tags,
               last_seen=excluded.last_seen",
            params![
                r.id,
                r.full_name,
                r.url,
                r.description,
                r.stars,
                r.forks,
                r.language,
                topics,
                r.pushed_at,
                r.created_at,
                r.archived as i32,
                r.default_branch,
                score,
                tags_json,
                now_iso
            ],
        )?;
        Ok(existing.is_none())
    }

    /// Returns true when the code hit is new to the index.
    pub fn upsert_code_hit(
        &self,
        uid: &str,
        hit: &CodeHit,
        score: f64,
        query: &str,
        now_iso: &str,
    ) -> Result<bool> {
        self.upsert_item(
            uid,
            "code",
            &hit.repo_full_name,
            &hit.path,
            &hit.url,
            &hit.name,
            &hit.fragment,
            query,
            score,
            now_iso,
        )
    }

    /// Returns true when the skill file is new to the index.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_skill_hit(
        &self,
        uid: &str,
        repo: &str,
        path: &str,
        url: &str,
        title: &str,
        snippet: &str,
        score: f64,
        now_iso: &str,
    ) -> Result<bool> {
        self.upsert_item(uid, "skill", repo, path, url, title, snippet, "tree", score, now_iso)
    }

    #[allow(clippy::too_many_arguments)]
    fn upsert_item(
        &self,
        uid: &str,
        kind: &str,
        repo: &str,
        path: &str,
        url: &str,
        title: &str,
        snippet: &str,
        query: &str,
        score: f64,
        now_iso: &str,
    ) -> Result<bool> {
        let existing: Option<String> = self
            .conn
            .query_row("SELECT uid FROM items WHERE uid=?1", params![uid], |row| row.get(0))
            .optional()?;

        self.conn.execute(
            "INSERT INTO items
               (uid, kind, repo_full_name, path, url, title, snippet, query, score,
                first_seen, last_seen)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10)
             ON CONFLICT(uid) DO UPDATE SET
               kind=excluded.kind,
               score=excluded.score,
               snippet=excluded.snippet,
               last_seen=excluded.last_seen",
            params![uid, kind, repo, path, url, title, snippet, query, score, now_iso],
        )?;
        Ok(existing.is_none())
    }

    /// Repos to walk next: never enumerated, stale, or pushed since the last
    /// walk. Ordered by score so the most promising trees are fetched first.
    pub fn repos_to_enumerate(
        &self,
        limit: usize,
        min_score: f64,
        stale_before: &str,
    ) -> Result<Vec<EnumerateCandidate>> {
        let mut stmt = self.conn.prepare(
            "SELECT full_name, default_branch, description, stars, pushed_at, tags, score
             FROM repos
             WHERE (enumerated=0 OR enumerated_at IS NULL OR enumerated_at < ?1
                    OR (pushed_at IS NOT NULL AND pushed_at > enumerated_at))
               AND (score >= ?2 OR tags LIKE '%\"agent-skill\"%')
               AND (tags LIKE '%\"agent-skill\"%' OR tags LIKE '%\"mcp\"%'
                    OR tags LIKE '%\"agent\"%' OR tags LIKE '%\"prompt\"%'
                    OR tags LIKE '%\"ai\"%'
                    OR lower(description) LIKE '%skill%'
                    OR lower(description) LIKE '%mcp%'
                    OR lower(description) LIKE '%agent%')
             ORDER BY (CASE WHEN tags LIKE '%\"agent-skill\"%' THEN 1 ELSE 0 END) DESC, score DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![stale_before, min_score, limit as i64], |r| {
            let tags_json: String = r.get(5)?;
            let branch: Option<String> = r.get(1)?;
            Ok(EnumerateCandidate {
                full_name: r.get(0)?,
                branch: branch.unwrap_or_else(|| "main".into()),
                description: r.get(2)?,
                stars: r.get(3)?,
                pushed_at: r.get(4)?,
                tags: serde_json::from_str(&tags_json).unwrap_or_default(),
                score: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn mark_enumerated(&self, full_name: &str, now_iso: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE repos SET enumerated=1, enumerated_at=?2 WHERE full_name=?1",
            params![full_name, now_iso],
        )?;
        Ok(())
    }

    /// Remembers the branch that actually served the git tree, so later cycles
    /// do not repeat a failing request against the wrong default branch.
    pub fn set_default_branch(&self, full_name: &str, branch: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE repos SET default_branch=?2 WHERE full_name=?1",
            params![full_name, branch],
        )?;
        Ok(())
    }

    pub fn counts(&self) -> Result<(i64, i64)> {
        let repos: i64 = self.conn.query_row("SELECT COUNT(*) FROM repos", [], |r| r.get(0))?;
        let items: i64 = self.conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))?;
        Ok((repos, items))
    }

    pub fn skill_count(&self) -> Result<i64> {
        self.conn
            .query_row("SELECT COUNT(*) FROM items WHERE kind='skill'", [], |r| r.get(0))
            .map_err(Into::into)
    }

    /// Skill rows with the repository metadata needed to re-apply the security
    /// gate without any network access.
    pub fn skill_refs(&self) -> Result<Vec<(String, String, String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT i.repo_full_name, i.path, COALESCE(r.description,''), COALESCE(r.tags,'[]')
             FROM items i LEFT JOIN repos r ON r.full_name=i.repo_full_name
             WHERE i.kind='skill'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn delete_skill(&self, repo: &str, path: &str) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM items WHERE kind='skill' AND repo_full_name=?1 AND path=?2",
            params![repo, path],
        )?)
    }

    pub fn last_run(&self) -> Result<Option<(String, String, i64, i64, i64)>> {
        let row = self
            .conn
            .query_row(
                "SELECT started_at, status, new_repos, new_items, net_requests
                 FROM runs ORDER BY id DESC LIMIT 1",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn prune(&self, cutoff_iso: &str) -> Result<usize> {
        let removed = self
            .conn
            .execute("DELETE FROM items WHERE last_seen < ?1", params![cutoff_iso])?;
        self.conn.execute_batch("PRAGMA incremental_vacuum;")?;
        Ok(removed)
    }

    pub fn kv_get(&self, key: &str) -> Result<Option<String>> {
        let v = self
            .conn
            .query_row("SELECT value FROM kv WHERE key=?1", params![key], |r| r.get(0))
            .optional()?;
        Ok(v)
    }

    pub fn kv_set(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO kv (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn db_bytes(&self) -> u64 {
        let mut total = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        for suffix in ["-wal", "-shm"] {
            total += std::fs::metadata(format!("{}{suffix}", self.path))
                .map(|m| m.len())
                .unwrap_or(0);
        }
        total
    }

    pub fn top_entries(&self, limit: usize, max_desc: usize) -> Result<Vec<Entry>> {
        let mut stmt = self.conn.prepare(
            "SELECT full_name, url, description, stars, score, tags, pushed_at
             FROM repos ORDER BY score DESC LIMIT ?1",
        )?;
        let now = dt::now_secs();
        let rows = stmt.query_map(params![limit as i64], |r| {
            let tags_json: String = r.get(5)?;
            let pushed: Option<String> = r.get(6)?;
            Ok(Entry {
                kind: "repo".into(),
                name: r.get::<_, String>(0)?,
                url: r.get::<_, String>(1)?,
                desc: truncate(&r.get::<_, String>(2)?, max_desc),
                stars: r.get::<_, i64>(3)?,
                score: r.get::<_, f64>(4)?,
                tags: serde_json::from_str(&tags_json).unwrap_or_default(),
                age_days: pushed
                    .as_deref()
                    .and_then(dt::parse_iso)
                    .map(|p| dt::days_between(p, now))
                    .unwrap_or(-1),
                is_new: false,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Broad pre-selection of repositories that might be CVE PoC collections.
    /// The caller applies `skills::is_poc_repo` for the precise test, so this
    /// stays a cheap indexed scan. Skill repositories are excluded: they are
    /// already represented in the skills section of the digest.
    pub fn poc_repo_candidates(&self, limit: usize, max_desc: usize) -> Result<Vec<Entry>> {
        let mut stmt = self.conn.prepare(
            "SELECT full_name, url, description, stars, score, pushed_at
             FROM repos
             WHERE (lower(full_name || ' ' || COALESCE(description,'')) LIKE '%poc%'
                    OR lower(full_name || ' ' || COALESCE(description,'')) LIKE '%cve%')
               AND full_name NOT IN (SELECT DISTINCT repo_full_name FROM items WHERE kind='skill')
               AND tags NOT LIKE '%\"agent-skill\"%'
             ORDER BY score DESC LIMIT ?1",
        )?;
        let now = dt::now_secs();
        let rows = stmt.query_map(params![limit as i64], |r| {
            let pushed: Option<String> = r.get(5)?;
            Ok(Entry {
                kind: "poc".into(),
                name: r.get::<_, String>(0)?,
                url: r.get::<_, String>(1)?,
                desc: truncate(&r.get::<_, String>(2)?, max_desc),
                stars: r.get::<_, i64>(3)?,
                score: r.get::<_, f64>(4)?,
                tags: vec!["cve-poc".into()],
                age_days: pushed
                    .as_deref()
                    .and_then(dt::parse_iso)
                    .map(|p| dt::days_between(p, now))
                    .unwrap_or(-1),
                is_new: false,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn top_skill_entries(&self, limit: usize, max_desc: usize) -> Result<Vec<Entry>> {
        let mut stmt = self.conn.prepare(
            "SELECT i.title, i.url, i.snippet, i.score, COALESCE(r.stars,0), r.pushed_at
             FROM items i LEFT JOIN repos r ON r.full_name=i.repo_full_name
             WHERE i.kind='skill' ORDER BY i.score DESC LIMIT ?1",
        )?;
        let now = dt::now_secs();
        let rows = stmt.query_map(params![limit as i64], |r| {
            let pushed: Option<String> = r.get(5)?;
            Ok(Entry {
                kind: "skill".into(),
                name: r.get::<_, String>(0)?,
                url: r.get::<_, String>(1)?,
                desc: truncate(&r.get::<_, String>(2)?, max_desc),
                stars: r.get::<_, i64>(4)?,
                score: r.get::<_, f64>(3)?,
                tags: vec!["agent-skill".into()],
                age_days: pushed
                    .as_deref()
                    .and_then(dt::parse_iso)
                    .map(|p| dt::days_between(p, now))
                    .unwrap_or(-1),
                is_new: false,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn export_jsonl(&self, path: &str, since: Option<&str>) -> Result<usize> {
        if let Some(parent) = std::path::Path::new(path).parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let mut stmt = self.conn.prepare(
            "SELECT github_id, full_name, url, description, stars, language, tags, score, first_seen
             FROM repos WHERE (?1 IS NULL OR first_seen >= ?1) ORDER BY score DESC",
        )?;
        let rows = stmt.query_map(params![since], |r| {
            Ok(serde_json::json!({
                "kind": "repo",
                "id": r.get::<_, i64>(0)?,
                "full_name": r.get::<_, String>(1)?,
                "url": r.get::<_, String>(2)?,
                "description": r.get::<_, String>(3)?,
                "stars": r.get::<_, i64>(4)?,
                "language": r.get::<_, String>(5)?,
                "tags": serde_json::from_str::<serde_json::Value>(&r.get::<_, String>(6)?).unwrap_or(serde_json::Value::Null),
                "score": r.get::<_, f64>(7)?,
                "first_seen": r.get::<_, String>(8)?,
            }))
        })?;

        let mut out = String::new();
        let mut n = 0usize;
        for row in rows {
            out.push_str(&row?.to_string());
            out.push('\n');
            n += 1;
        }

        let mut stmt = self.conn.prepare(
            "SELECT kind, uid, repo_full_name, path, url, title, snippet, query, score, first_seen
             FROM items WHERE (?1 IS NULL OR first_seen >= ?1) ORDER BY score DESC",
        )?;
        let rows = stmt.query_map(params![since], |r| {
            Ok(serde_json::json!({
                "kind": r.get::<_, String>(0)?,
                "uid": r.get::<_, String>(1)?,
                "repo": r.get::<_, String>(2)?,
                "path": r.get::<_, String>(3)?,
                "url": r.get::<_, String>(4)?,
                "title": r.get::<_, String>(5)?,
                "snippet": r.get::<_, String>(6)?,
                "query": r.get::<_, String>(7)?,
                "score": r.get::<_, f64>(8)?,
                "first_seen": r.get::<_, String>(9)?,
            }))
        })?;
        for row in rows {
            out.push_str(&row?.to_string());
            out.push('\n');
            n += 1;
        }

        std::fs::write(path, out)?;
        Ok(n)
    }
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(name: &str) -> String {
        let dir = std::env::temp_dir().join(format!("harvest-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("t.db").to_string_lossy().to_string()
    }

    fn repo(id: i64, name: &str, stars: i64) -> RepoRec {
        RepoRec {
            id,
            full_name: name.to_string(),
            url: format!("https://github.com/{name}"),
            description: "waf bypass".into(),
            stars,
            forks: 0,
            language: "Rust".into(),
            topics: vec!["security".into()],
            pushed_at: Some("2026-01-01T00:00:00Z".into()),
            created_at: Some("2025-01-01T00:00:00Z".into()),
            archived: false,
            fork: false,
            default_branch: "main".into(),
        }
    }

    #[test]
    fn upsert_is_idempotent() {
        let path = temp_db("idem");
        let store = Store::open(&path).unwrap();
        let r = repo(1, "a/b", 10);
        assert!(store.upsert_repo(&r, 5.0, &["poc".into()], "2026-01-01T00:00:00Z").unwrap());
        assert!(!store.upsert_repo(&r, 6.0, &["poc".into()], "2026-01-01T00:00:01Z").unwrap());
        assert_eq!(store.counts().unwrap().0, 1);

        let score: f64 = store
            .conn
            .query_row("SELECT score FROM repos WHERE github_id=1", [], |x| x.get(0))
            .unwrap();
        assert_eq!(score, 6.0);
        let _ = std::fs::remove_dir_all(std::path::Path::new(&path).parent().unwrap());
    }

    #[test]
    fn code_hits_dedupe_by_uid() {
        let path = temp_db("code");
        let store = Store::open(&path).unwrap();
        let hit = CodeHit {
            repo_full_name: "a/b".into(),
            path: "SKILL.md".into(),
            url: "https://github.com/a/b/blob/main/SKILL.md".into(),
            name: "SKILL.md".into(),
            fragment: "pentest".into(),
        };
        assert!(store.upsert_code_hit("u1", &hit, 1.0, "q", "2026-01-01T00:00:00Z").unwrap());
        assert!(!store.upsert_code_hit("u1", &hit, 2.0, "q", "2026-01-01T00:00:01Z").unwrap());
        assert_eq!(store.counts().unwrap().1, 1);
        let _ = std::fs::remove_dir_all(std::path::Path::new(&path).parent().unwrap());
    }

    #[test]
    fn skill_hits_dedupe_by_uid() {
        let path = temp_db("skill");
        let store = Store::open(&path).unwrap();
        let uid = "same-file";
        assert!(store
            .upsert_skill_hit(
                uid,
                "a/b",
                "skills/ssrf/SKILL.md",
                "https://github.com/a/b/blob/main/skills/ssrf/SKILL.md",
                "a/b · ssrf",
                "ssrf testing skill",
                5.0,
                "2026-01-01T00:00:00Z",
            )
            .unwrap());
        assert!(!store
            .upsert_skill_hit(
                uid,
                "a/b",
                "skills/ssrf/SKILL.md",
                "https://github.com/a/b/blob/deadbeef/skills/ssrf/SKILL.md",
                "a/b · ssrf",
                "ssrf testing skill",
                6.0,
                "2026-01-01T00:00:01Z",
            )
            .unwrap());
        assert_eq!(store.skill_count().unwrap(), 1);
        let _ = std::fs::remove_dir_all(std::path::Path::new(&path).parent().unwrap());
    }

    #[test]
    fn prune_respects_cutoff() {
        let path = temp_db("prune");
        let store = Store::open(&path).unwrap();
        let hit = CodeHit {
            repo_full_name: "a/b".into(),
            path: "SKILL.md".into(),
            url: "https://x/1".into(),
            name: "SKILL.md".into(),
            fragment: "".into(),
        };
        store.upsert_code_hit("old", &hit, 1.0, "q", "2020-01-01T00:00:00Z").unwrap();
        assert_eq!(store.prune("2021-01-01T00:00:00Z").unwrap(), 1);
        let _ = std::fs::remove_dir_all(std::path::Path::new(&path).parent().unwrap());
    }
}
