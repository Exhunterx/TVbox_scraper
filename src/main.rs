#![forbid(unsafe_code)]

mod config;
mod dt;
mod github;
mod heartbeat;
mod logging;
mod notify;
mod report;
mod score;
mod skills;
mod stop;
mod store;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

use anyhow::Result;
use config::Config;
use github::{Client, CodeHit, RepoRec};
use report::Entry;
use store::{RunSummary, Store};

const PRUNE_EVERY_SECS: i64 = 7 * 86_400;

enum Mode {
    Once,
    Loop,
    DryRun,
    Stats,
    Prune,
    Recheck,
    Render,
    Export,
}

#[derive(Default)]
struct CycleStats {
    ok: usize,
    failed: usize,
    skipped: usize,
    repos_new: usize,
    items_new: usize,
    skills_new: usize,
    requests: usize,
}

enum Incoming {
    Repo(RepoRec),
    Code(CodeHit),
}

fn main() {
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        if let Err(e) = signal_hook::flag::register(sig, std::sync::Arc::clone(stop::flag())) {
            eprintln!("warning: cannot register signal handler: {e}");
        }
    }
    let code = run();
    std::process::exit(code);
}

fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cfg_path = PathBuf::from("config.json");
    let mut verbose = false;
    let mut mode = Mode::Once;
    let mut export_fmt = String::from("jsonl");
    let mut since: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--once" => mode = Mode::Once,
            "--loop" => mode = Mode::Loop,
            "--dry-run" => mode = Mode::DryRun,
            "--stats" => mode = Mode::Stats,
            "--prune" => mode = Mode::Prune,
            "--recheck" => mode = Mode::Recheck,
            "--render" => mode = Mode::Render,
            "--export" => {
                i += 1;
                export_fmt = args.get(i).cloned().unwrap_or_else(|| "jsonl".into());
                mode = Mode::Export;
            }
            "--since" => {
                i += 1;
                since = args.get(i).cloned();
            }
            "--config" => {
                i += 1;
                match args.get(i) {
                    Some(p) => cfg_path = PathBuf::from(p),
                    None => {
                        eprintln!("--config requires a path");
                        return 2;
                    }
                }
            }
            "-v" | "--verbose" => verbose = true,
            "-h" | "--help" => {
                print_help();
                return 0;
            }
            other => {
                eprintln!("unknown argument: {other}\n");
                print_help();
                return 2;
            }
        }
        i += 1;
    }

    logging::init(verbose);

    if !cfg_path.exists() {
        eprintln!(
            "config not found: {}\nhint: cp config.example.json config.json",
            cfg_path.display()
        );
        return 1;
    }
    let cfg = match Config::load(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config error: {e:#}");
            return 1;
        }
    };

    match mode {
        Mode::DryRun => {
            print_plan(&cfg);
            0
        }
        Mode::Once => match run_cycle(&cfg, 1) {
            Ok(s) => {
                println!(
                    "cycle done: {} new repos, {} new items ({} skills), {} requests, {} pack(s) failed",
                    s.repos_new, s.items_new, s.skills_new, s.requests, s.failed
                );
                0
            }
            Err(e) => {
                eprintln!("cycle failed: {e:#}");
                1
            }
        },
        Mode::Loop => run_loop(&cfg),
        Mode::Stats => print_stats(&cfg),
        Mode::Prune => prune_now(&cfg),
        Mode::Recheck => recheck_now(&cfg),
        Mode::Render => render_now(&cfg),
        Mode::Export => export_now(&cfg, &export_fmt, since.as_deref()),
    }
}

fn run_cycle(cfg: &Config, cycle_no: u64) -> Result<CycleStats> {
    let now = dt::now_secs();
    let now_iso = dt::iso_from_secs(now);

    let store = Store::open(&cfg.storage.db_path)?;
    let run_id = store.begin_run(&now_iso)?;

    let client = Client::new(&cfg.github)?;
    if !client.authenticated() {
        log::warn!("no GitHub token: anonymous mode (10 search req/min, code search disabled)");
    }

    let mut entries: Vec<Entry> = Vec::new();
    let mut stats = CycleStats::default();

    for pack in cfg.packs.iter().filter(|p| p.enabled) {
        if stop::requested() {
            log::info!("shutdown requested; stopping between packs");
            break;
        }
        if pack.kind == "code" && !client.authenticated() {
            stats.skipped += 1;
            continue;
        }

        let query = pack.query.replace("{30_days_ago}", &dt::iso_date(now - 30 * 86_400));
        log::info!("pack {}: {}", pack.id, query);

        let fetched: Result<Vec<Incoming>> = if pack.kind == "code" {
            client
                .search_code(&query, cfg.github.max_pages)
                .map(|v| v.into_iter().map(Incoming::Code).collect())
        } else {
            client
                .search_repos(&query, cfg.github.max_pages)
                .map(|v| v.into_iter().map(Incoming::Repo).collect())
        };

        match fetched {
            Ok(items) => {
                stats.ok += 1;
                let batched = store.begin_batch().is_ok();
                for item in items {
                    if stop::requested() {
                        break;
                    }
                    match item {
                        Incoming::Repo(r) => match ingest_repo(&store, cfg, pack, &r, now, &now_iso, &mut entries) {
                            Ok(true) => stats.repos_new += 1,
                            Ok(false) => {}
                            Err(e) => log::error!("repo insert failed: {e:#}"),
                        },
                        Incoming::Code(h) => match ingest_code(&store, cfg, pack, &h, now, &now_iso, &mut entries) {
                            Ok(true) => stats.items_new += 1,
                            Ok(false) => {}
                            Err(e) => log::error!("code insert failed: {e:#}"),
                        },
                    }
                }
                if batched {
                    if let Err(e) = store.end_batch() {
                        log::warn!("commit failed: {e:#}");
                    }
                }
            }
            Err(e) => {
                stats.failed += 1;
                log::error!("pack {} failed: {e:#}", pack.id);
            }
        }
    }

    if cfg.enumerate.enabled && !stop::requested() {
        enumerate_skills(&client, &store, cfg, now, &now_iso, &mut entries, &mut stats);
    }

    entries.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    // Defensive: one URL may only appear once in a digest, whatever combination
    // of packs, code search and tree enumeration produced it.
    let mut seen = std::collections::HashSet::new();
    entries.retain(|e| seen.insert(e.url.clone()));
    stats.requests = client.requests.get();

    let header = format!(
        "cycle {cycle_no} · {} packs ok · {} failed · {} skipped · {} requests · {} new repos · {} new items ({} skills)",
        stats.ok,
        stats.failed,
        stats.skipped,
        stats.requests,
        stats.repos_new,
        stats.items_new,
        stats.skills_new
    );

    let pocs = collect_pocs(&store, cfg);
    if let Err(e) = report::write_digest(&cfg.storage.out_dir, &entries, &pocs, &now_iso, &header) {
        log::error!("digest write failed: {e:#}");
    }
    let top = store.top_entries(200, cfg.filters.max_description_chars).unwrap_or_default();
    if let Err(e) = report::write_html(&cfg.storage.out_dir, &top, &now_iso) {
        log::error!("html write failed: {e:#}");
    }

    if let Err(e) = notify::send(cfg, &entries) {
        log::warn!("telegram notify failed: {e:#}");
    }

    let summary = RunSummary {
        ok: stats.ok,
        failed: stats.failed,
        new_repos: stats.repos_new,
        new_items: stats.items_new,
        requests: stats.requests,
    };
    store.finish_run(run_id, &summary, None)?;

    maybe_prune(&store, cfg, now, &now_iso);

    let (repos, items) = store.counts().unwrap_or((0, 0));
    let next = now + cfg.schedule.interval_minutes.max(1) as i64 * 60;
    heartbeat::write(
        &cfg.storage.out_dir,
        heartbeat::Beat {
            cycle: cycle_no,
            last_ok: &now_iso,
            next_due: &dt::iso_from_secs(next),
            db_bytes: store.db_bytes(),
            repos,
            items,
            new_this_cycle: entries.len(),
            last_error: None,
        },
    )?;

    Ok(stats)
}

fn ingest_repo(
    store: &Store,
    cfg: &Config,
    pack: &config::Pack,
    r: &RepoRec,
    now: i64,
    now_iso: &str,
    entries: &mut Vec<Entry>,
) -> Result<bool> {
    if cfg.filters.exclude_archived && r.archived {
        return Ok(false);
    }
    if cfg.filters.exclude_forks && r.fork {
        return Ok(false);
    }
    if r.stars < pack.min_stars.max(cfg.filters.min_stars) {
        return Ok(false);
    }
    let lower = r.full_name.to_lowercase();
    let blocked = cfg.filters.blocked_owners.iter().any(|owner| {
        let owner = owner.to_lowercase();
        lower == owner || lower.starts_with(&format!("{owner}/"))
    });
    if blocked {
        return Ok(false);
    }

    let text = format!("{} {} {}", r.full_name, r.description, r.topics.join(" "));
    let pushed = r.pushed_at.as_deref().and_then(dt::parse_iso);
    let (score, mut tags) = score::score_text(r.stars, pushed, &text, pack.weight, now);
    for t in &pack.tags {
        if !tags.contains(t) {
            tags.push(t.clone());
        }
    }

    let is_new = store.upsert_repo(r, score, &tags, now_iso)?;
    if is_new {
        entries.push(Entry::from_repo(r, score, tags, cfg.filters.max_description_chars));
    }
    Ok(is_new)
}

fn ingest_code(
    store: &Store,
    cfg: &Config,
    pack: &config::Pack,
    hit: &CodeHit,
    now: i64,
    now_iso: &str,
    entries: &mut Vec<Entry>,
) -> Result<bool> {
    let text = format!("{} {}", hit.path, hit.fragment);
    let (score, mut tags) = score::score_text(0, None, &text, pack.weight * 0.8, now);
    for t in &pack.tags {
        if !tags.contains(t) {
            tags.push(t.clone());
        }
    }

    let uid = file_uid(&hit.repo_full_name, &hit.path);
    let is_new = store.upsert_code_hit(&uid, hit, score, &pack.id, now_iso)?;
    if is_new {
        entries.push(Entry::from_code(hit, score, tags, cfg.filters.max_description_chars));
    }
    Ok(is_new)
}

/// Walks the git tree of security-related repositories and indexes the skill
/// files inside them (`skills/*/SKILL.md`, `AGENTS.md`, `CLAUDE.md`, and
/// reference notes under `skills/**`).
///
/// Two gates keep the index on target:
///   1. the repository itself must read as cybersecurity work;
///   2. each skill file must be a skill artifact and pass the security check.
///
/// Without them, "agent skill" repos for design, spreadsheets and frontend work
/// would flood the digest, because `SKILL.md` is a generic format.
fn enumerate_skills(
    client: &Client,
    store: &Store,
    cfg: &Config,
    now: i64,
    now_iso: &str,
    entries: &mut Vec<Entry>,
    stats: &mut CycleStats,
) {
    const SKILL_WEIGHT: f64 = 1.6;

    let stale_before = dt::iso_from_secs(now - cfg.enumerate.recheck_days.max(1) * 86_400);
    let limit = cfg.enumerate.max_repos_per_cycle.max(1);
    // Over-fetch: the security gate below rejects some candidates, and reading
    // extra rows from SQLite costs nothing.
    let candidates =
        match store.repos_to_enumerate(limit * 4, cfg.enumerate.min_score, &stale_before) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("cannot list repos to enumerate: {e:#}");
                return;
            }
        };

    let mut walked = 0usize;
    for cand in candidates {
        if walked >= limit || stop::requested() {
            break;
        }

        let repo_text =
            format!("{} {} {}", cand.full_name, cand.description, cand.tags.join(" "));
        if !skills::is_security_context(&repo_text) {
            log::debug!(
                "skip {} (score {:.1}): not a cybersecurity repository",
                cand.full_name,
                cand.score
            );
            continue;
        }

        walked += 1;
        let mut branch = cand.branch.clone();
        let mut fetched = client.tree_paths(&cand.full_name, &branch);
        if fetched.is_err() {
            // Older index rows predate `default_branch`, so they assume `main`.
            // Try the other common default once instead of failing forever.
            let alt = if branch == "main" { "master" } else { "main" };
            if let Ok(p) = client.tree_paths(&cand.full_name, alt) {
                fetched = Ok(p);
                branch = alt.to_string();
                if let Err(e) = store.set_default_branch(&cand.full_name, &branch) {
                    log::warn!("cannot store branch for {}: {e:#}", cand.full_name);
                }
            }
        }
        let paths = match fetched {
            Ok(p) => p,
            Err(e) => {
                log::warn!("tree {} failed: {e:#}", cand.full_name);
                continue;
            }
        };

        let pushed = cand.pushed_at.as_deref().and_then(dt::parse_iso);
        let mut found = 0usize;
        for path in &paths {
            if found >= cfg.enumerate.max_skills_per_repo {
                break;
            }
            let skill_file = skills::is_skill_path(path);
            let reference = cfg.enumerate.include_references && skills::is_skill_reference(path);
            if !(skill_file || reference) {
                continue;
            }
            if !skills::is_security_skill(&repo_text, path) {
                continue;
            }
            found += 1;

            let url = skills::blob_url(&cand.full_name, &branch, path);
            let label = skills::skill_label(&cand.full_name, path);
            let text = format!("{label} {} {}", cand.description, cand.tags.join(" "));
            let weight = if skill_file { SKILL_WEIGHT } else { 1.0 };
            let (mut score, mut tags) = score::score_text(cand.stars, pushed, &text, weight, now);
            score += skills::path_bonus(path);
            tags.retain(|t| t != "agent-skill");
            tags.insert(0, "agent-skill".into());

            let uid = file_uid(&cand.full_name, path);
            let desc = if cand.description.trim().is_empty() {
                path.clone()
            } else {
                cand.description.clone()
            };

            match store.upsert_skill_hit(
                &uid,
                &cand.full_name,
                path,
                &url,
                &label,
                &desc,
                score,
                now_iso,
            ) {
                Ok(true) => {
                    stats.skills_new += 1;
                    stats.items_new += 1;
                    entries.push(Entry::from_skill(
                        &cand.full_name,
                        path,
                        url,
                        desc,
                        cand.stars,
                        cand.pushed_at.as_deref(),
                        score,
                        tags,
                        cfg.filters.max_description_chars,
                    ));
                }
                Ok(false) => {}
                Err(e) => log::error!("skill insert failed for {}: {e:#}", cand.full_name),
            }
        }

        if found > 0 {
            log::info!("{}: indexed {found} security skill file(s)", cand.full_name);
        }
        if let Err(e) = store.mark_enumerated(&cand.full_name, now_iso) {
            log::warn!("cannot mark {} enumerated: {e:#}", cand.full_name);
        }
    }

    if walked > 0 {
        log::info!(
            "skill enumeration: {walked} tree(s) walked, {} new skill file(s)",
            stats.skills_new
        );
    }
}

/// Stable identity for a file inside a repository, shared by code search and
/// tree enumeration. GitHub's code-search blob URL contains a commit SHA while
/// the enumerated URL contains the branch, so the URL cannot be the key: the
/// same `SKILL.md` must map to one row no matter how it was discovered.
fn file_uid(repo: &str, path: &str) -> String {
    sha256_hex(&format!(
        "file|{}|{}",
        repo.trim_end_matches('/'),
        path.trim_start_matches('/')
    ))
}

fn sha256_hex(input: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn maybe_prune(store: &Store, cfg: &Config, now: i64, now_iso: &str) {
    let last = store
        .kv_get("last_prune")
        .ok()
        .flatten()
        .and_then(|s| dt::parse_iso(&s))
        .unwrap_or(0);
    if now - last < PRUNE_EVERY_SECS {
        return;
    }
    let cutoff = dt::iso_from_secs(now - cfg.storage.retention_days.max(1) * 86_400);
    match store.prune(&cutoff) {
        Ok(n) => {
            log::info!("pruned {n} indexed items last seen before {cutoff}");
            let _ = store.kv_set("last_prune", now_iso);
        }
        Err(e) => log::warn!("prune failed: {e:#}"),
    }
}

fn run_loop(cfg: &Config) -> i32 {
    let mut cycle = 0u64;
    loop {
        if stop::requested() {
            log::info!("shutdown requested");
            break;
        }
        cycle += 1;
        let outcome = catch_unwind(AssertUnwindSafe(|| run_cycle(cfg, cycle)));
        match outcome {
            Ok(Ok(s)) => log::info!(
                "cycle {cycle} complete: {} new repos, {} new items, {} requests",
                s.repos_new,
                s.items_new,
                s.requests
            ),
            Ok(Err(e)) => log::error!("cycle {cycle} failed: {e:#}"),
            Err(_) => log::error!("cycle {cycle} panicked; supervisor will continue"),
        }

        let base = cfg.schedule.interval_minutes.max(1) * 60;
        let jitter = if cfg.schedule.jitter_seconds > 0 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos() as u64)
                .unwrap_or(0);
            nanos % cfg.schedule.jitter_seconds
        } else {
            0
        };
        let wait = base + jitter;
        log::info!("sleeping {wait}s until the next cycle");

        if stop::sleep_secs(wait) {
            log::info!("shutdown requested");
            break;
        }
    }
    0
}

fn print_plan(cfg: &Config) {
    println!("harvest {} — plan (no network calls)", env!("CARGO_PKG_VERSION"));
    println!(
        "auth:   {}",
        if cfg.authenticated() {
            "token present (30 search req/min, code search enabled)"
        } else {
            "anonymous (10 search req/min, code search disabled)"
        }
    );
    println!(
        "schedule: every {} min (+ up to {} s jitter)",
        cfg.schedule.interval_minutes, cfg.schedule.jitter_seconds
    );
    println!(
        "storage: db={} out={} retention={}d",
        cfg.storage.db_path, cfg.storage.out_dir, cfg.storage.retention_days
    );
    println!("notify:  telegram {}", if cfg.notify.telegram_bot_token.is_some() { "configured" } else { "off" });
    println!(
        "enumerate: {} ({} repos/cycle, min score {}, recheck {}d, references {})",
        if cfg.enumerate.enabled { "on" } else { "off" },
        cfg.enumerate.max_repos_per_cycle,
        cfg.enumerate.min_score,
        cfg.enumerate.recheck_days,
        if cfg.enumerate.include_references { "on" } else { "off" }
    );
    let now = dt::now_secs();
    println!("\npacks:");
    for pack in &cfg.packs {
        let state = if pack.enabled { "on " } else { "off" };
        let query = pack.query.replace("{30_days_ago}", &dt::iso_date(now - 30 * 86_400));
        println!(
            "  [{state}] {:<18} kind={:<4} weight={:<4} min_stars={:<3} {}",
            pack.id, pack.kind, pack.weight, pack.min_stars, query
        );
    }
}

fn print_stats(cfg: &Config) -> i32 {
    match Store::open(&cfg.storage.db_path) {
        Ok(store) => {
            let (repos, items) = store.counts().unwrap_or((0, 0));
            println!("db:    {}", store.path);
            println!("repos: {repos}");
            println!("items: {items}");
            println!("skills: {}", store.skill_count().unwrap_or(0));
            println!("bytes: {}", store.db_bytes());
            match store.last_run() {
                Ok(Some((started, status, nr, ni, req))) => {
                    println!("last run: {started} [{status}] +{nr} repos +{ni} items {req} requests")
                }
                Ok(None) => println!("last run: none"),
                Err(e) => println!("last run: unavailable ({e:#})"),
            }
            0
        }
        Err(e) => {
            eprintln!("{e:#}");
            1
        }
    }
}

fn prune_now(cfg: &Config) -> i32 {
    match Store::open(&cfg.storage.db_path) {
        Ok(store) => {
            let cutoff = dt::iso_from_secs(dt::now_secs() - cfg.storage.retention_days.max(1) * 86_400);
            match store.prune(&cutoff) {
                Ok(n) => {
                    println!("pruned {n} items last seen before {cutoff}");
                    0
                }
                Err(e) => {
                    eprintln!("prune failed: {e:#}");
                    1
                }
            }
        }
        Err(e) => {
            eprintln!("{e:#}");
            1
        }
    }
}

/// Re-applies the cybersecurity gate to skills already in the index. Useful
/// after the gate is tightened, or when the index predates a gate change.
fn recheck_now(cfg: &Config) -> i32 {
    let store = match Store::open(&cfg.storage.db_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e:#}");
            return 1;
        }
    };
    let refs = match store.skill_refs() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e:#}");
            return 1;
        }
    };
    let mut kept = 0usize;
    let mut removed = 0usize;
    for (repo, path, desc, tags) in refs {
        let text = format!("{repo} {desc} {tags}");
        if skills::is_security_skill(&text, &path) {
            kept += 1;
        } else {
            match store.delete_skill(&repo, &path) {
                Ok(n) => removed += n,
                Err(e) => eprintln!("delete failed for {repo} {path}: {e:#}"),
            }
        }
    }
    println!("recheck: {kept} security skill(s) kept, {removed} removed");
    0
}

/// Top PoC repositories for the digest's `cve-poc` section. Chosen from the
/// index only, so it costs no GitHub requests; skill repositories are skipped
/// because they already have their own section.
fn collect_pocs(store: &Store, cfg: &Config) -> Vec<Entry> {
    let max_desc = cfg.filters.max_description_chars;
    let mut out = Vec::new();
    for e in store.poc_repo_candidates(400, max_desc).unwrap_or_default() {
        if !skills::is_poc_repo(&format!("{} {}", e.name, e.desc)) {
            continue;
        }
        out.push(e);
        if out.len() >= report::MAX_POCS {
            break;
        }
    }
    out
}

/// Rebuilds the digest and HTML from SQLite only. No network, no rate limits —
/// useful after `--recheck` or when a cycle is sleeping on a rate-limit reset.
fn render_now(cfg: &Config) -> i32 {    let store = match Store::open(&cfg.storage.db_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e:#}");
            return 1;
        }
    };
    let max_desc = cfg.filters.max_description_chars;
    let pocs = collect_pocs(&store, cfg);
    let poc_urls: std::collections::HashSet<String> =
        pocs.iter().map(|e| e.url.clone()).collect();
    let mut entries = store.top_skill_entries(400, max_desc).unwrap_or_default();
    entries.extend(store.top_entries(100, max_desc).unwrap_or_default());
    entries.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    let mut seen = std::collections::HashSet::new();
    entries.retain(|e| seen.insert(e.url.clone()) && !poc_urls.contains(&e.url));

    let now_iso = dt::iso_from_secs(dt::now_secs());
    let skills = entries.iter().filter(|e| e.kind == "skill").count();
    let total = store.skill_count().unwrap_or(0);
    let header = format!(
        "re-rendered from the index · {skills} skills in view · {total} indexed · {} poc repos · no network calls",
        pocs.len()
    );
    if let Err(e) = report::write_digest(&cfg.storage.out_dir, &entries, &pocs, &now_iso, &header) {
        eprintln!("digest write failed: {e:#}");
        return 1;
    }
    let top: Vec<Entry> = entries.into_iter().take(200).collect();
    if let Err(e) = report::write_html(&cfg.storage.out_dir, &top, &now_iso) {
        eprintln!("html write failed: {e:#}");
        return 1;
    }
    println!(
        "rendered {} entries ({} skills) to {}/latest.md",
        top.len(),
        skills,
        cfg.storage.out_dir.trim_end_matches('/')
    );
    0
}

fn export_now(cfg: &Config, format: &str, since: Option<&str>) -> i32 {
    if format != "jsonl" {
        eprintln!("unsupported export format '{format}' (only jsonl)");
        return 2;
    }
    match Store::open(&cfg.storage.db_path) {
        Ok(store) => {
            let path = format!(
                "{}/export-{}.jsonl",
                cfg.storage.out_dir.trim_end_matches('/'),
                dt::now_secs()
            );
            match store.export_jsonl(&path, since) {
                Ok(n) => {
                    println!("exported {n} rows to {path}");
                    0
                }
                Err(e) => {
                    eprintln!("export failed: {e:#}");
                    1
                }
            }
        }
        Err(e) => {
            eprintln!("{e:#}");
            1
        }
    }
}

fn print_help() {
    println!(
        "harvest {} — 24/7 GitHub security-research indexer

USAGE:
    harvest [--config PATH] <command>

COMMANDS:
    --once          run a single cycle, then exit
    --loop          run forever (interval + jitter from config)
    --dry-run       print the resolved plan; no network, no database
    --stats         print index counters and the last run
    --prune         apply retention now
    --recheck       re-apply the cybersecurity gate to indexed skills
    --render        rebuild digest + HTML from the index (no network)
    --export FMT    export the index (jsonl); optional --since YYYY-MM-DD

OPTIONS:
    -v, --verbose   debug logging
    -h, --help      this help

ENV:
    GITHUB_TOKEN             optional but recommended
    HARVEST_TELEGRAM_TOKEN   optional
    HARVEST_TELEGRAM_CHAT    optional",
        env!("CARGO_PKG_VERSION")
    );
}

#[cfg(test)]
mod tests {
    use super::file_uid;

    #[test]
    fn same_file_has_one_identity() {
        // Code search and tree enumeration must agree on the key even though
        // their URLs differ (commit SHA vs branch).
        assert_eq!(
            file_uid("a/b", "skills/x/SKILL.md"),
            file_uid("a/b/", "/skills/x/SKILL.md")
        );
        assert_ne!(
            file_uid("a/b", "skills/x/SKILL.md"),
            file_uid("a/c", "skills/x/SKILL.md")
        );
        assert_ne!(
            file_uid("a/b", "skills/x/SKILL.md"),
            file_uid("a/b", "skills/y/SKILL.md")
        );
    }
}
