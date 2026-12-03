//! Digest rendering: Markdown for reading/pushing, self-contained HTML for LAN.

use anyhow::Result;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::dt;
use crate::github::{CodeHit, RepoRec};
use crate::skills;
use crate::store::truncate;

pub const DIGEST_CAP: usize = 60;
/// PoC repositories get their own section and do not consume skill slots.
pub const MAX_POCS: usize = 15;
/// No single repository may fill the digest. A skill pack with 200 files should
/// not push every other project out of the top 60.
pub const MAX_PER_REPO: usize = 4;

#[derive(Debug, Clone)]
pub struct Entry {
    pub kind: String,
    pub name: String,
    pub url: String,
    pub desc: String,
    pub stars: i64,
    pub score: f64,
    pub tags: Vec<String>,
    pub age_days: i64,
    pub is_new: bool,
}

impl Entry {
    pub fn from_repo(r: &RepoRec, score: f64, tags: Vec<String>, max_desc: usize) -> Self {
        Self {
            kind: "repo".into(),
            name: r.full_name.clone(),
            url: r.url.clone(),
            desc: truncate(&r.description, max_desc),
            stars: r.stars,
            score,
            tags,
            age_days: r
                .pushed_at
                .as_deref()
                .and_then(dt::parse_iso)
                .map(|p| dt::days_between(p, dt::now_secs()))
                .unwrap_or(-1),
            is_new: true,
        }
    }

    pub fn from_code(hit: &CodeHit, score: f64, tags: Vec<String>, max_desc: usize) -> Self {
        Self {
            kind: "code".into(),
            name: format!("{}/{}", hit.repo_full_name, hit.path),
            url: hit.url.clone(),
            desc: truncate(&hit.fragment, max_desc),
            stars: 0,
            score,
            tags,
            age_days: -1,
            is_new: true,
        }
    }

    /// A skill file found inside a repository, e.g.
    /// `awarexone/Agentic-Bug-Hunter · cloud-pentest`.
    #[allow(clippy::too_many_arguments)]
    pub fn from_skill(
        repo: &str,
        path: &str,
        url: String,
        desc: String,
        stars: i64,
        pushed_at: Option<&str>,
        score: f64,
        tags: Vec<String>,
        max_desc: usize,
    ) -> Self {
        Self {
            kind: "skill".into(),
            name: skills::skill_label(repo, path),
            url,
            desc: truncate(&desc, max_desc),
            stars,
            score,
            tags,
            age_days: pushed_at
                .and_then(dt::parse_iso)
                .map(|p| dt::days_between(p, dt::now_secs()))
                .unwrap_or(-1),
            is_new: true,
        }
    }
}

fn fmt_stars(stars: i64) -> String {
    if stars >= 1000 {
        format!("{:.1}k", stars as f64 / 1000.0)
    } else {
        stars.to_string()
    }
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn stamp(cycle_iso: &str) -> String {
    let digits: String = cycle_iso.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 12 {
        format!("{}-{}", &digits[0..8], &digits[8..12])
    } else {
        "unknown".to_string()
    }
}

pub fn render_digest(entries: &[Entry], pocs: &[Entry], cycle_iso: &str, header: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("# harvest — {cycle_iso}\n\n{header}\n\n"));

    if entries.is_empty() && pocs.is_empty() {
        out.push_str("_No new items this cycle._\n");
        return out;
    }

    let mut groups: BTreeMap<String, Vec<&Entry>> = BTreeMap::new();
    let mut per_repo: BTreeMap<&str, usize> = BTreeMap::new();
    let mut selected: Vec<&Entry> = Vec::new();
    for entry in entries {
        if selected.len() >= DIGEST_CAP {
            break;
        }
        let repo = entry.name.split(" · ").next().unwrap_or(entry.name.as_str());
        let used = per_repo.entry(repo).or_insert(0);
        if *used >= MAX_PER_REPO {
            continue;
        }
        *used += 1;
        selected.push(entry);
    }
    for entry in selected {
        let key = entry
            .tags
            .first()
            .cloned()
            .unwrap_or_else(|| "other".to_string());
        groups.entry(key).or_default().push(entry);
    }
    let selected_len = groups.values().map(|v| v.len()).sum::<usize>();

    for (tag, list) in groups {
        out.push_str(&format!("## {tag} ({})\n\n", list.len()));
        for e in list {
            render_entry(&mut out, e);
        }
        out.push('\n');
    }

    if !pocs.is_empty() {
        out.push_str(&format!("## cve-poc ({})\n\n", pocs.len()));
        for e in pocs {
            render_entry(&mut out, e);
        }
        out.push('\n');
    }

    if entries.len() > selected_len {
        out.push_str(&format!(
            "_+{} more in `out/index.html` and the SQLite index._\n",
            entries.len() - selected_len
        ));
    }
    out
}

fn render_entry(out: &mut String, e: &Entry) {
    let age = if e.age_days >= 0 {
        format!(" · {}d", e.age_days)
    } else {
        String::new()
    };
    let stars = if e.stars > 0 {
        format!(" · ★{}", fmt_stars(e.stars))
    } else {
        String::new()
    };
    let kind = match e.kind.as_str() {
        "code" => " · code",
        "skill" => " · skill",
        _ => "",
    };
    out.push_str(&format!(
        "- **{:.1}** [{}]({}){}{}{}\n",
        e.score, e.name, e.url, stars, age, kind
    ));
    if !e.desc.is_empty() {
        out.push_str(&format!("  {}\n", e.desc.replace('\n', " ")));
    }
}

pub fn write_digest(
    out_dir: &str,
    entries: &[Entry],
    pocs: &[Entry],
    cycle_iso: &str,
    header: &str,
) -> Result<PathBuf> {
    let dir = Path::new(out_dir);
    std::fs::create_dir_all(dir)?;
    let text = render_digest(entries, pocs, cycle_iso, header);
    let path = dir.join(format!("digest-{}.md", stamp(cycle_iso)));
    std::fs::write(&path, &text)?;
    std::fs::write(dir.join("latest.md"), &text)?;
    Ok(path)
}

pub fn write_html(out_dir: &str, entries: &[Entry], generated_iso: &str) -> Result<PathBuf> {
    let dir = Path::new(out_dir);
    std::fs::create_dir_all(dir)?;

    let mut rows = String::new();
    for e in entries {
        let tag = e.tags.first().cloned().unwrap_or_else(|| "other".into());
        let age = if e.age_days >= 0 {
            format!("{}d", e.age_days)
        } else {
            "—".to_string()
        };
        rows.push_str(&format!(
            "<tr class=\"{}\"><td class=\"s\">{:.1}</td><td><a href=\"{}\">{}</a><div class=\"d\">{}</div></td>\
             <td class=\"n\">{}</td><td class=\"n\">{}</td><td>{}</td></tr>\n",
            if e.is_new { "new" } else { "" },
            e.score,
            esc(&e.url),
            esc(&e.name),
            esc(&e.desc),
            fmt_stars(e.stars),
            age,
            esc(&tag)
        ));
    }

    let html = format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>harvest index</title>
<style>
:root{{color-scheme:dark}}
body{{margin:0;padding:16px;background:#0f1115;color:#d7dae0;
      font:14px/1.45 -apple-system,Segoe UI,Roboto,sans-serif}}
h1{{font-size:18px;margin:0 0 4px}}
p.meta{{color:#8b93a1;margin:0 0 16px;font-size:12px}}
table{{width:100%;border-collapse:collapse}}
th{{text-align:left;font-size:11px;text-transform:uppercase;letter-spacing:.06em;
    color:#8b93a1;border-bottom:1px solid #242834;padding:6px 8px}}
td{{padding:8px;border-bottom:1px solid #1a1e27;vertical-align:top}}
td.s{{font-variant-numeric:tabular-nums;color:#6ee7a8;font-weight:600;width:44px}}
td.n{{color:#8b93a1;white-space:nowrap;font-size:12px;width:56px}}
a{{color:#7cc4ff;text-decoration:none}}a:hover{{text-decoration:underline}}
.d{{color:#8b93a1;font-size:12px;margin-top:2px}}
tr.new td.s::after{{content:"NEW";display:block;font-size:9px;color:#f0b429}}
</style></head><body>
<h1>harvest</h1>
<p class="meta">generated {gen} · {n} indexed repos (top by score)</p>
<table><thead><tr><th>score</th><th>repository</th><th>stars</th><th>age</th><th>tag</th></tr></thead>
<tbody>
{rows}</tbody></table>
<p class="meta">Metadata index only — nothing here is downloaded or executed.</p>
</body></html>
"#,
        gen = esc(generated_iso),
        n = entries.len(),
        rows = rows
    );

    let path = dir.join("index.html");
    std::fs::write(&path, html)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, score: f64, tags: &[&str]) -> Entry {
        Entry {
            kind: "repo".into(),
            name: name.into(),
            url: format!("https://github.com/{name}"),
            desc: "desc <script>".into(),
            stars: 1200,
            score,
            tags: tags.iter().map(|s| s.to_string()).collect(),
            age_days: 3,
            is_new: true,
        }
    }

    #[test]
    fn digest_groups_and_caps() {
        let entries: Vec<Entry> = (0..80)
            .map(|i| entry(&format!("o/r{i}"), 10.0 - i as f64 / 10.0, &["poc"]))
            .collect();
        let md = render_digest(&entries, &[], "2026-12-02T20:00:00Z", "cycle 1");
        assert!(md.contains("## poc (60)"));
        assert!(md.contains("+20 more"));
        assert!(md.matches("- **").count() == 60);
    }

    #[test]
    fn digest_caps_entries_per_repo() {
        let entries: Vec<Entry> = (0..10)
            .map(|i| entry("o/r", 10.0 - i as f64, &["agent-skill"]))
            .collect();
        let md = render_digest(&entries, &[], "2026-12-02T20:00:00Z", "cycle 1");
        assert_eq!(md.matches("- **").count(), MAX_PER_REPO);
        assert!(md.contains("+6 more"));
    }

    #[test]
    fn empty_digest_is_explicit() {
        let md = render_digest(&[], &[], "2026-12-02T20:00:00Z", "cycle 1");
        assert!(md.contains("No new items"));
    }

    #[test]
    fn poc_section_is_separate_from_skill_cap() {
        let entries: Vec<Entry> = (0..70)
            .map(|i| entry(&format!("o/r{i}"), 10.0 - i as f64 / 10.0, &["agent-skill"]))
            .collect();
        let pocs: Vec<Entry> = (0..3)
            .map(|i| {
                let mut e = entry(&format!("cv/e{i}"), 5.0 - i as f64, &["cve-poc"]);
                e.kind = "poc".into();
                e
            })
            .collect();
        let md = render_digest(&entries, &pocs, "2026-12-02T20:00:00Z", "cycle 1");
        assert!(md.contains("## agent-skill (60)"));
        assert!(md.contains("## cve-poc (3)"));
        assert_eq!(md.matches("- **").count(), 63);
    }

    #[test]
    fn html_escapes_content() {
        let dir = std::env::temp_dir().join(format!("harvest-html-{}", std::process::id()));
        let d = dir.to_string_lossy().to_string();
        let path = write_html(&d, &[entry("a/b", 1.0, &["poc"])], "now").unwrap();
        let html = std::fs::read_to_string(path).unwrap();
        assert!(html.contains("desc &lt;script&gt;"));
        assert!(!html.contains("<script>"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stamp_is_filename_safe() {
        assert_eq!(stamp("2026-12-02T20:05:00Z"), "20261202-2005");
    }
}
