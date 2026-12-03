//! Heartbeat file, written atomically so a watchdog never reads a half write.

use anyhow::Result;
use std::path::Path;

pub struct Beat<'a> {
    pub cycle: u64,
    pub last_ok: &'a str,
    pub next_due: &'a str,
    pub db_bytes: u64,
    pub repos: i64,
    pub items: i64,
    pub new_this_cycle: usize,
    pub last_error: Option<&'a str>,
}

pub fn write(out_dir: &str, beat: Beat<'_>) -> Result<()> {
    let dir = Path::new(out_dir).join("state");
    std::fs::create_dir_all(&dir)?;

    let payload = serde_json::json!({
        "ts": crate::dt::now_iso(),
        "ts_epoch": crate::dt::now_secs(),
        "pid": std::process::id(),
        "version": env!("CARGO_PKG_VERSION"),
        "cycle": beat.cycle,
        "last_ok": beat.last_ok,
        "next_due": beat.next_due,
        "db_bytes": beat.db_bytes,
        "repos": beat.repos,
        "items": beat.items,
        "new_this_cycle": beat.new_this_cycle,
        "last_error": beat.last_error,
    });

    let tmp = dir.join("heartbeat.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&payload)?)?;
    std::fs::rename(&tmp, dir.join("heartbeat.json"))?;
    Ok(())
}
