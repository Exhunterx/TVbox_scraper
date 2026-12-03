//! Recognising agent-skill artifacts inside a repository tree.
//!
//! A "skill" is usually not a repository — it is a directory inside one:
//!
//! ```text
//! skills/bug-bounty/SKILL.md
//! skills/johnwick/references/bypass-403.md
//! .claude/skills/recon/SKILL.md
//! AGENTS.md
//! ```
//!
//! Repository search cannot see any of that, so discovered repos get their git
//! tree walked and every skill/instruction file is indexed as its own entry.

/// Files that define agent behaviour.
pub fn is_skill_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(name, "SKILL.md" | "AGENTS.md" | "CLAUDE.md" | "OPENCODE.md")
}

/// Reference material bundled next to a skill (payload tables, techniques).
/// Indexed only when it sits under a `skills/` or `.claude/` tree.
pub fn is_skill_reference(path: &str) -> bool {
    let lower = path.to_lowercase();
    if !(lower.contains("/skills/") || lower.starts_with("skills/") || lower.contains(".claude")) {
        return false;
    }
    if !(lower.ends_with(".md") || lower.ends_with(".yaml") || lower.ends_with(".yml")) {
        return false;
    }
    let name = lower.rsplit('/').next().unwrap_or("");
    matches!(
        name,
        "payloads.md"
            | "bypass-403.md"
            | "waf-bypass.md"
            | "request-smuggling.md"
            | "http-desync.md"
            | "race-conditions.md"
            | "ssrf.md"
            | "sqli.md"
            | "ssti.md"
            | "xxe.md"
            | "rce.md"
            | "chaining.md"
    )
}

/// Vocabulary that marks a repository or skill path as cybersecurity work.
///
/// Skill enumeration is gated on this list: a `SKILL.md` is only indexed when
/// the repository itself is security-related or the skill's own path says so.
/// Without this gate the index fills with frontend/design/spreadsheet skills,
/// because "agent skill" is a generic format, not a security topic.
///
/// The bare nouns "security" and "cyber" are deliberately *not* in this list:
/// a harness repo that mentions "skills, memory, security and research" is not
/// a security repository. Those words only count inside a phrase such as
/// "security scanner" or "offensive security" (see `SECURITY_PHRASES`).
pub const SECURITY_TERMS: &[&str] = &[
    "pentest",
    "pentesting",
    "penetration test",
    "appsec",
    "infosec",
    "security research",
    "vuln research",
    "exploit",
    "vulnerab",
    "cve",
    "poc",
    "proof of concept",
    "recon",
    "red team",
    "redteam",
    "blue team",
    "purple team",
    "bug bounty",
    "bugbounty",
    "bug-bounty",
    "red teaming",
    "offensive",
    "hacking",
    "hacker",
    "malware",
    "threat",
    "osint",
    "fuzzing",
    "forensic",
    "incident response",
    "siem",
    "edr",
    "av evasion",
    "xss",
    "sqli",
    "sql injection",
    "sql-injection",
    "ssrf",
    "rce",
    "lfi",
    "rfi",
    "xxe",
    "ssti",
    "csrf",
    "xsrf",
    "idor",
    "bola",
    "bfla",
    "command injection",
    "code injection",
    "prompt injection",
    "ldap injection",
    "nosql injection",
    "deserialization",
    "prototype pollution",
    "open redirect",
    "directory traversal",
    "path traversal",
    "request smuggling",
    "smuggling",
    "http desync",
    "desync",
    "web cache",
    "cache poisoning",
    "clickjacking",
    "cors misconfiguration",
    "subdomain takeover",
    "dns rebinding",
    "file upload",
    "webshell",
    "web shell",
    "privilege escalation",
    "privesc",
    "shellcode",
    "payload",
    "wordlist",
    "reverse shell",
    "bind shell",
    "c2",
    "c2 framework",
    "command and control",
    "beacon",
    "stager",
    "loader",
    "evasion",
    "obfuscation",
    "crypter",
    "exfiltration",
    "lateral movement",
    "post-exploitation",
    "active directory",
    "kerberos",
    "mimikatz",
    "bloodhound",
    "impacket",
    "crackmapexec",
    "bypass",
    "waf",
    "amsi",
    "etw",
    "av evasion",
    "edr",
    "reverse engineering",
    "binary exploitation",
    "pwn",
    "ctf",
    "attack surface",
    "attack chain",
    "kill chain",
    "killchain",
    "mitre",
    "att&ck",
    "cwe",
    "owasp",
    "nuclei",
    "metasploit",
    "sqlmap",
    "burp",
    "nmap",
    "nikto",
    "gobuster",
    "ffuf",
    "dirsearch",
    "subfinder",
    "amass",
    "shodan",
    "censys",
    "virustotal",
    "hashcat",
    "hydra",
    "john the ripper",
    "phishing",
    "credential",
    "brute force",
    "adversary",
    "red-team",
];

/// Suffixes that may follow a stem ("exploit" → "exploitation",
/// "pentest" → "pentester"). Only applied to stems of five characters or more,
/// so short acronyms like `waf` cannot match "wafer".
const SUFFIXES: &[&str] = &[
    "s", "es", "ed", "ing", "er", "ers", "ion", "ions", "ation", "ations", "ment", "ments", "y",
    "ies", "al", "ance", "ances", "ence", "ity", "ities", "ility", "ilities", "ure", "ures",
];

fn tokens(text: &str) -> Vec<&str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '&' || c == '+'))
        .filter(|t| !t.is_empty())
        .collect()
}

/// True when a term occurs as a whole word (or a stem plus a known suffix).
///
/// A plain substring search is not acceptable here: `rce` occurs inside
/// "open-sou**rce**" and `poc` inside "**poc**ket", which would let any software
/// repository through the security gate.
fn term_present(hay: &str, terms: &[&str], term: &str) -> bool {
    let t = normalize(term);
    let t = t.trim();
    if t.is_empty() {
        return false;
    }
    if t.contains(' ') {
        return substring_boundary(hay, t);
    }
    terms.iter().any(|tok| {
        *tok == t
            || (t.len() >= 5
                && tok
                    .strip_prefix(t)
                    .is_some_and(|rest| SUFFIXES.contains(&rest)))
    })
}

/// Substring search that refuses matches glued to surrounding word characters.
fn substring_boundary(hay: &str, needle: &str) -> bool {
    let mut from = 0usize;
    while let Some(idx) = hay[from..].find(needle) {
        let start = from + idx;
        let end = start + needle.len();
        let before_ok = hay[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let after_ok = hay[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

pub fn security_hits(text: &str) -> usize {
    let hay = normalize(text);
    let words = tokens(&hay);
    SECURITY_TERMS
        .iter()
        .filter(|t| term_present(&hay, &words, t))
        .count()
}

/// True when a repository collects CVE proof-of-concepts rather than agent
/// skills. A PoC repo either says "poc" outright, or pairs "cve" with an
/// exploitation word — `trickest/cve` ("newest CVEs with their PoC") and
/// `ycdxsb/PocOrExp_in_Github` both qualify, while a scanner that merely
/// mentions CVE IDs does not.
pub fn is_poc_repo(text: &str) -> bool {
    let hay = normalize(text);
    let words = tokens(&hay);
    let has = |t: &str| term_present(&hay, &words, t);
    has("poc")
        || (has("cve") && (has("exploit") || has("exp") || has("rce") || has("pwn")))
}

/// Multi-word phrases in which a weak noun ("security") really does indicate a
/// security-first project.
pub const SECURITY_PHRASES: &[&str] = &[
    "security scanner",
    "security tool",
    "security platform",
    "security research",
    "security assessment",
    "security testing",
    "security audit",
    "application security",
    "app security",
    "web security",
    "api security",
    "cloud security",
    "network security",
    "ai security",
    "agent security",
    "offensive security",
    "information security",
    "cybersecurity",
    "cyber security",
];

fn normalize(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|c| match c {
            '-' | '_' | '/' | '.' => ' ',
            other => other,
        })
        .collect()
}

fn has_security_phrase(text: &str) -> bool {
    let lower = normalize(text);
    SECURITY_PHRASES
        .iter()
        .any(|p| substring_boundary(&lower, p))
}

/// True when the repository description/name/tags read as security work.
pub fn is_security_context(repo_text: &str) -> bool {
    has_security_phrase(repo_text) || security_hits(repo_text) > 0
}

/// A skill is in scope when the repository is security-related, or when its own
/// path is. On a path even the bare word is meaningful: `skills/security-review`
/// states its subject, unlike a passing mention in a repository blurb.
pub fn is_security_skill(repo_text: &str, path: &str) -> bool {
    if is_security_context(repo_text) || is_security_context(path) {
        return true;
    }
    let hay = normalize(path);
    let words = tokens(&hay);
    term_present(&hay, &words, "security") || term_present(&hay, &words, "cyber")
}

/// Higher score for skills whose own path advertises offensive capability.
pub fn path_bonus(path: &str) -> f64 {
    let lower = path.to_lowercase();
    let mut bonus: f64 = 0.0;
    for term in [
        "pentest",
        "recon",
        "bypass",
        "exploit",
        "bug-bounty",
        "bugbounty",
        "redteam",
        "red-team",
        "offensive",
        "attack",
        "payload",
        "killchain",
        "kill-chain",
        "ssrf",
        "sqli",
        "xss",
        "injection",
        "privesc",
        "shellcode",
        "wordlist",
        "audit",
        "vuln",
        "cve",
        "mcp",
        "llm-redteam",
    ] {
        if lower.contains(term) {
            bonus += 0.4;
        }
    }
    bonus.min(2.4)
}

/// Human-readable label for a skill entry, e.g. `owner/repo · bug-bounty`.
pub fn skill_label(repo: &str, path: &str) -> String {
    let dir = path.trim_end_matches("/SKILL.md").trim_end_matches("SKILL.md");
    let dir = dir.trim_end_matches('/');
    if dir.is_empty() {
        repo.to_string()
    } else {
        let short = if let Some(idx) = dir.find("skills/") {
            &dir[idx + "skills/".len()..]
        } else {
            dir
        };
        format!("{repo} · {}", short.trim_end_matches('/'))
    }
}

pub fn blob_url(repo: &str, branch: &str, path: &str) -> String {
    let encoded: Vec<String> = path
        .split('/')
        .map(|seg| {
            seg.replace('%', "%25")
                .replace(' ', "%20")
                .replace('#', "%23")
                .replace('?', "%3F")
        })
        .collect();
    format!("https://github.com/{repo}/blob/{branch}/{}", encoded.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_skill_files_at_any_depth() {
        assert!(is_skill_path("skills/bug-bounty/SKILL.md"));
        assert!(is_skill_path("skills/johnwick/references/bypass-403.md") == false);
        assert!(is_skill_path("SKILL.md"));
        assert!(is_skill_path("AGENTS.md"));
        assert!(is_skill_path(".claude/skills/recon/CLAUDE.md"));
        assert!(!is_skill_path("README.md"));
        assert!(!is_skill_path("skills/johnwick/payloads.md"));
    }

    #[test]
    fn recognises_references_under_skills() {
        assert!(is_skill_reference("skills/johnwick/references/bypass-403.md"));
        assert!(is_skill_reference("skills/omni-killchain/payloads/ssrf-payloads.md") == false);
        assert!(!is_skill_reference("docs/bypass-403.md"));
    }

    #[test]
    fn bonus_rewards_offensive_paths() {
        assert!(path_bonus("skills/bug-bounty/SKILL.md") > path_bonus("skills/misc/SKILL.md"));
        assert!(path_bonus("skills/omni-killchain/payloads/x.md") >= 0.8);
        assert!(path_bonus("x/SKILL.md").abs() < f64::EPSILON);
    }

    #[test]
    fn security_gate_accepts_offensive_repos() {
        assert!(is_security_context(
            "AI-powered bug bounty hunting toolkit that works with or without subscription"
        ));
        assert!(is_security_context("offensive security MCP server"));
        assert!(is_security_context("web application vulnerability scanner"));
    }

    #[test]
    fn poc_repos_are_recognised() {
        assert!(is_poc_repo("trickest/cve Gather and update all available and newest CVEs with their PoC"));
        assert!(is_poc_repo("ycdxsb/PocOrExp_in_Github Automatically Collect POC or EXP from GitHub by CVE ID"));
        assert!(is_poc_repo("Some Pentest POC collection with exp for CVE-2023"));
        // A scanner that only mentions CVE IDs is not a PoC dump.
        assert!(!is_poc_repo("RuoYi vulnerability scanner for CVE-2024"));
        assert!(!is_poc_repo("agent skills for frontend design"));
    }

    #[test]
    fn security_gate_rejects_generic_skill_repos() {
        assert!(!is_security_context("Claude skills for frontend design and UI polish"));
        assert!(!is_security_context("agent skills for spreadsheet automation"));
        assert!(!is_security_context("MCP server for weather and calendar data"));
        // The word "security" in a feature list is not a security project.
        assert!(!is_security_context(
            "The agent harness performance optimization system. Skills, instincts, memory, security, and research."
        ));
        // Short acronyms must not match inside ordinary words: "open-source"
        // contains "rce", "reconnect" contains "recon".
        assert!(!is_security_context(
            "Curated map of 6,000+ open-source AI agent tools, sorted by layer"
        ));
        assert!(!is_security_context("reconnect the websocket and retry"));
        assert!(!is_security_context("pocket calendar for agents"));
    }

    #[test]
    fn short_acronyms_match_as_whole_words() {
        assert!(is_security_context("RCE in the wild"));
        assert!(is_security_context("poc for CVE 2024 1234"));
        assert!(is_security_context("xss and ssrf labs"));
    }

    #[test]
    fn security_gate_accepts_security_first_phrasing() {
        assert!(is_security_context(
            "Security scanner for AI agents, MCP servers and agent skills"
        ));
        assert!(is_security_context("Application security testing toolkit"));
        assert!(is_security_context("awesome-web-security"));
    }

    #[test]
    fn security_skill_needs_repo_or_path_signal() {
        // Opaque skill name, but the repository is unmistakably security.
        assert!(is_security_skill("bug bounty toolkit", "skills/johnwick/SKILL.md"));
        // Generic repository, but these particular skills are offensive.
        for path in [
            "skills/waf-bypass/SKILL.md",
            "skills/ssrf/SKILL.md",
            "skills/sql-injection/SKILL.md",
            "skills/xss-payloads/SKILL.md",
            "skills/deserialization/references/gadgets.md",
        ] {
            assert!(is_security_skill("misc agent skills", path), "{path}");
        }
        // Generic repository, generic skill: out of scope.
        assert!(!is_security_skill("misc agent skills", "skills/react-components/SKILL.md"));
        assert!(!is_security_skill("misc agent skills", "skills/johnwick/SKILL.md"));
    }

    #[test]
    fn label_is_readable() {
        assert_eq!(
            skill_label("awarexone/Agentic-Bug-Hunter", "skills/johnwick/SKILL.md"),
            "awarexone/Agentic-Bug-Hunter · johnwick"
        );
        assert_eq!(skill_label("a/b", "SKILL.md"), "a/b");
    }

    #[test]
    fn url_encodes_spaces() {
        assert_eq!(
            blob_url("a/b", "main", "skills/my skill/SKILL.md"),
            "https://github.com/a/b/blob/main/skills/my%20skill/SKILL.md"
        );
    }
}
