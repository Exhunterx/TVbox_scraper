//! Relevance scoring. Pure functions only, so they are cheap to unit-test and
//! never touch the network or the database.

pub const KEYWORD_GROUPS: &[(&str, &[&str])] = &[
    ("ai", &["llm", "gpt", "claude", "ai agent", "agentic", "mcp", "openai", "prompt injection"]),
    ("skills", &["skill.md", "agent skills", "claude skills", "skills/"]),
    ("bypass", &["bypass", "amsi", "etw", "edr", "waf", "av evasion", "uac", "403", "csp"]),
    ("payloads", &["payload", "wordlist", "shellcode", "reverse shell", "xss", "sqli"]),
    ("poc", &["cve-", "poc", "exploit", "vulnerability"]),
    ("nuclei", &["nuclei"]),
    ("recon", &["recon", "enumeration", "osint", "scanner", "fuzzing"]),
];

const BOOST_TERMS: &[&str] = &["awesome", "curated", "collection", "list of", "resources"];
const PENALTY_TERMS: &[&str] = &[
    "archived",
    "deprecated",
    "forked",
    "dataset",
    "cheatsheet",
    "cheat sheet",
    "course",
    "tutorial",
];

/// Returns the matched tag groups, in declaration order, without duplicates.
pub fn matches(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut tags = Vec::new();
    for (tag, terms) in KEYWORD_GROUPS.iter() {
        if terms.iter().any(|t| lower.contains(*t)) {
            tags.push((*tag).to_string());
        }
    }
    tags
}

/// `score = weight * (stars + recency + keywords + boost) * penalty`
pub fn score_text(
    stars: i64,
    pushed: Option<i64>,
    text: &str,
    weight: f64,
    now: i64,
) -> (f64, Vec<String>) {
    let lower = text.to_lowercase();
    let tags = matches(text);

    let stars_c = ((1.0 + stars.max(0) as f64).log10() * 2.0).min(10.0);

    let recency_c = match pushed {
        Some(p) => {
            let days = ((now - p) as f64 / 86400.0).max(0.0);
            ((1.0 - days / 180.0).max(0.0)) * 3.0
        }
        None => 0.0,
    };

    let kw_c = (tags.len() as f64 * 0.5).min(3.0);
    let boost = if BOOST_TERMS.iter().any(|t| lower.contains(*t)) { 1.5 } else { 0.0 };

    let mut score = weight * (stars_c + recency_c + kw_c + boost);
    if PENALTY_TERMS.iter().any(|t| lower.contains(*t)) {
        score *= 0.4;
    }
    ((score * 1000.0).round() / 1000.0, tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn keywords_produce_tags() {
        let tags = matches("AI agent with AMSI bypass and CVE-2024-1234 PoC");
        assert!(tags.contains(&"ai".to_string()));
        assert!(tags.contains(&"bypass".to_string()));
        assert!(tags.contains(&"poc".to_string()));
    }

    #[test]
    fn star_and_recency_ordering() {
        let (hot, _) = score_text(500, Some(NOW - 86_400), "waf bypass toolkit", 1.0, NOW);
        let (cold, _) = score_text(5, Some(NOW - 300 * 86_400), "waf bypass toolkit", 1.0, NOW);
        assert!(hot > cold, "hot={hot} cold={cold}");
    }

    #[test]
    fn penalty_is_applied() {
        let (plain, _) = score_text(100, Some(NOW - 86_400), "bypass toolkit", 1.0, NOW);
        let (marked, _) = score_text(100, Some(NOW - 86_400), "bypass toolkit (deprecated)", 1.0, NOW);
        assert!(marked < plain);
    }

    #[test]
    fn zero_stars_no_push_is_finite() {
        let (s, _) = score_text(0, None, "", 1.0, NOW);
        assert!(s.is_finite() && s >= 0.0);
    }

    #[test]
    fn weight_scales_linearly() {
        let (a, _) = score_text(10, Some(NOW - 86_400), "poc exploit", 1.0, NOW);
        let (b, _) = score_text(10, Some(NOW - 86_400), "poc exploit", 2.0, NOW);
        assert!((b - a * 2.0).abs() < 0.01);
    }
}
