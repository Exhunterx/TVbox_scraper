# harvest

A 24/7 GitHub indexer for offensive-security research — AI/LLM pentest tooling,
agent `SKILL.md` collections, WAF/EDR/403 bypass research, payload collections and
CVE PoCs — built as a single Rust binary for a low-power ARM box.

**Metadata index only.** It stores names, URLs, descriptions, stars and search
snippets. It never clones, downloads, extracts or executes repository content, and
it makes no write calls to GitHub. Keep `data/` and `out/` private.

## Requirements

**To run it**

| | Minimum |
|---|---|
| OS | Linux (glibc), Android/Termux, macOS. Windows is not supported |
| CPU | any 32- or 64-bit CPU; one core is enough — the bottleneck is GitHub's rate limiter |
| RAM | ~12 MB resident |
| Disk | ~3 MB for the binary, plus ~10 MB free for the index; the DB grows ~1 MB per 1,000 skills |
| Network | outbound HTTPS to `api.github.com` only — no inbound ports, no proxy required |
| Privileges | none; it runs as an unprivileged user |

**To build it**

| | |
|---|---|
| Rust | **1.82 or newer** (`rustup` recommended) |
| C toolchain | `cc` or `clang` + `make` — needed by the bundled SQLite |
| Time | ~2 minutes on ARMv7, seconds on x86_64 |

```sh
# Debian / Ubuntu
sudo apt install -y build-essential
curl https://sh.rustup.rs -sSf | sh

# Android / Termux
pkg install -y rust
```

No git, Docker, Python or system SQLite is required at runtime.

**Optional**

- A GitHub token with **no scopes**: lifts search from 10 to 30 requests/min and
  enables the `SKILL.md` code-search pack. Anonymous mode works without it.
- A supervisor (runit or systemd) for 24/7 operation. `harvest --once` runs fine
  on its own, e.g. from cron.

**Tested on:** Android 14 / Termux / ARMv7. Linux x86_64 and macOS use the same
code path and are expected to work, but have not been verified.

## Build (on the box)

```sh
pkg install -y rust          # ~120 MB download, ~500 MB installed
cd ~/harvest
cargo build --release        # 5–10 min on armv7
```

Cross-compiling is deliberately not supported: building natively avoids an NDK
toolchain and guarantees the binary matches the box.

## Install

```sh
chmod +x deploy.sh
./deploy.sh
```

That installs `$PREFIX/bin/harvest`, creates `~/.harvest/{data,out,logs}`, copies
`config.example.json` to `~/.harvest/config.json` (mode 600), and enables the runit
service.

## Token

A read-only PAT lifts you from 10 to 30 search requests/min and enables the
`filename:SKILL.md` code-search pack. Create one at
<https://github.com/settings/tokens> with **no scopes** — public read is enough.

```sh
# either put it in config.json ("github": { "token": "..." })
# or export it for the service:
echo 'export GITHUB_TOKEN=github_pat_xxx' >> ~/.harvest/env
```

If you use `~/.harvest/env`, add this to `deploy/runit/run` before the `exec`:

```sh
[ -f "$HOME/.harvest/env" ] && . "$HOME/.harvest/env"
```

## Skill discovery (the important part)

A skill is usually a **file inside a repository**, not a repository of its own —
for example `awarexone/Agentic-Bug-Hunter/skills/cloud-pentest/SKILL.md`.
Repository search cannot see it, so each cycle also:

1. selects up to `enumerate.max_repos_per_cycle` promising repos,
2. fetches their git tree (`/git/trees/<branch>?recursive=1`),
3. indexes every `SKILL.md`, `AGENTS.md`, `CLAUDE.md`, `.claude/skills/**`
   and selected `skills/**` reference note.

Two gates keep the index cybersecurity-only:

- **repository gate** — the repo name/description/tags must contain security
  vocabulary (`pentest`, `bug bounty`, `exploit`, `ssrf`, `xss`, `payload`,
  `bypass`, `recon`, …); a generic `SKILL.md` for design or spreadsheets is
  rejected;
- **skill gate** — the skill path itself may also supply the signal
  (`skills/sql-injection/SKILL.md`), which catches security skills inside
  otherwise generic skill collections.

Deduplication is by `repo + path`, not by URL: code search returns blob URLs
containing a commit SHA while tree enumeration returns the branch name, so URL
identity would index the same file twice. The digest also drops duplicate URLs
as a final guard.

Tuning (no rebuild required):

```json
"enumerate": {
  "enabled": true,
  "max_repos_per_cycle": 20,   // git tree requests per cycle
  "min_score": 4.0,
  "recheck_days": 14,
  "max_skills_per_repo": 200,
  "include_references": true
}
```

Anonymous mode allows 60 *core* requests/hour, so keep
`max_repos_per_cycle` well below that. `sv status` shows the cycle; the log
prints `indexed N security skill file(s)` per repository.

## PoC repositories

CVE proof-of-concept collections are repositories, not skill files, so they get
their own `cve-poc` section at the bottom of `latest.md` — the top 15 by score,
re-read from SQLite every cycle. This costs **zero GitHub requests**: the set is
chosen from the `cve-poc` pack's discoveries.

Selection is `skills::is_poc_repo`: a repo must say `poc`, or pair `cve` with
`exploit`/`exp`/`rce`/`pwn`. Skill packs are excluded (they already have their
own section), as are scanners that merely mention CVE IDs.

What is indexed is the repository link and its description. Individual PoC
files (`CVE-2024-1234/poc.py`) are not walked — the tree enumeration only
accepts skill artifacts.

## 24/7 survival checklist (Android will fight you)

```sh
termux-wake-lock                       # hold a partial wake lock
pkg install -y termux-services         # provides sv-enable / svlogd
```

From a PC with adb, once:

```sh
adb shell dumpsys deviceidle whitelist +com.termux
adb shell device_config put activity_manager max_phantom_processes 999
```

And for reboot survival, install **Termux:Boot** (F-Droid) and create
`~/.termux/boot/start-harvest`:

```sh
#!/data/data/com.termux/files/usr/bin/sh
termux-wake-lock
sv-enable harvest
sv up harvest
```

Watchdog (cron-ish; Termux has `crond` but a 15-minute loop is simpler):

```sh
nohup sh -c 'while true; do sh ~/.harvest/watchdog.sh; sleep 900; done' >/dev/null 2>&1 &
```

## Usage

```sh
harvest --dry-run            # resolved plan, no network
harvest --once               # one cycle
harvest --loop               # daemon
harvest --stats              # counters + last run
harvest --prune              # apply retention now
harvest --recheck            # re-apply the security gate to indexed skills
harvest --render             # rebuild digest + HTML from the index, no network
harvest --export jsonl       # out/export-<epoch>.jsonl
harvest --export jsonl --since 2026-11-01
```

Service control:

```sh
export SVDIR=$PREFIX/var/service
sv status harvest
sv restart harvest
tail -f ~/.harvest/logs/current
```

## Adding a query pack

Append to `packs` in `config.json`; no rebuild needed.

```json
{ "id": "graphql-abuse", "kind": "repo",
  "query": "graphql (introspection OR batching) security in:name,description",
  "min_stars": 5, "weight": 1.0, "tags": ["graphql"], "enabled": true }
```

GitHub search caps at **1000 results per query**. If you see the truncation warning
in the log, narrow the pack with `pushed:>={30_days_ago}` or `stars:>=N`. The
`{30_days_ago}` placeholder is substituted at run time.

## Outputs

| Path | Contents |
|---|---|
| `data/harvest.db` | SQLite index (`repos`, `items`, `runs`, `kv`) |
| `out/latest.md` | newest digest (also `digest-YYYYMMDD-HHMM.md`) |
| `out/index.html` | self-contained top-200 page, no JS/CDN |
| `out/state/heartbeat.json` | liveness/health for the watchdog |
| `logs/current` | svlogd output, 5 MB × 3 |

## Troubleshooting

- **`403` / `429` storms** — the limiter sleeps until `x-ratelimit-reset`; if it
  persists you are sharing an IP with another client. Lower `github.per_page` or
  raise `schedule.interval_minutes`.
- **Code pack silently skipped** — no token. Anonymous mode cannot use code search.
- **DB locked** — another `harvest` instance is running; `sv status harvest`.
- **Service up but nothing happens** — check `sv status` *and* the heartbeat's
  `next_due`; the first cycle runs immediately on start.
- **`proot` Alpine not needed** — the daemon runs natively in Termux.
