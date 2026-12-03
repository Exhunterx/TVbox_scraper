//! Optional Telegram delivery. Failures are logged, never fatal.

use anyhow::Result;
use std::time::Duration;

use crate::config::Config;
use crate::report::Entry;

const CHUNK_LIMIT: usize = 3800;

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn send(cfg: &Config, entries: &[Entry]) -> Result<()> {
    if !cfg.notify.enabled || entries.is_empty() {
        return Ok(());
    }
    let token = match cfg.notify.telegram_bot_token.as_deref() {
        Some(t) if !t.trim().is_empty() => t.trim().to_string(),
        _ => return Ok(()),
    };
    let chat = match cfg.notify.telegram_chat_id.as_deref() {
        Some(c) if !c.trim().is_empty() => c.trim().to_string(),
        _ => return Ok(()),
    };

    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::from("<b>harvest</b>\n");
    for entry in entries.iter().take(cfg.notify.top_n) {
        let line = format!(
            "• <a href=\"{}\">{}</a> <i>{:.1}</i>{}\n",
            esc(&entry.url),
            esc(&entry.name),
            entry.score,
            if entry.stars > 0 { format!(" ★{}", entry.stars) } else { String::new() }
        );
        if current.len() + line.len() > CHUNK_LIMIT {
            chunks.push(current);
            current = String::new();
        }
        current.push_str(&line);
    }
    if !current.is_empty() {
        chunks.push(current);
    }

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(20))
        .build();
    let endpoint = format!("https://api.telegram.org/bot{token}/sendMessage");

    for chunk in chunks {
        let payload = serde_json::json!({
            "chat_id": chat,
            "text": chunk,
            "parse_mode": "HTML",
            "disable_web_page_preview": true
        })
        .to_string();

        let mut sent = false;
        for attempt in 1..=3u32 {
            match agent
                .post(&endpoint)
                .set("Content-Type", "application/json")
                .send_string(&payload)
            {
                Ok(_) => {
                    sent = true;
                    break;
                }
                Err(e) => {
                    log::warn!("telegram attempt {attempt} failed: {e}");
                    std::thread::sleep(Duration::from_secs(2 * attempt as u64));
                }
            }
        }
        if !sent {
            log::warn!("telegram: giving up on a chunk after 3 attempts");
        }
    }
    Ok(())
}
