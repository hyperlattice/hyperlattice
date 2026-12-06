use chrono::Utc;
use hl_core::AccountSlot;
use hl_engine::history::{AccountRef, Stores};
use hl_engine::spend::Ledger;
use std::fs;
use std::time::Instant;

fn main() {
    let root = std::env::temp_dir().join("hl-spend-bench");
    let _ = fs::remove_dir_all(&root);
    let sessions = root.join("codex/sessions/2026/01");
    fs::create_dir_all(&sessions).unwrap();
    let now = Utc::now().to_rfc3339();
    for index in 0..400 {
        let mut text = String::new();
        for line in 0..700 {
            if line == 600 {
                text.push_str(&format!(
                    "{{\"timestamp\":\"{now}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":{}}}}}}}}}\n",
                    1000 + line
                ));
            } else {
                text.push_str(&format!(
                    "{{\"type\":\"noise\",\"line\":{line},\"text\":\"{}\"}}\n",
                    "x".repeat(120)
                ));
            }
        }
        fs::write(sessions.join(format!("rollout-{index:04}.jsonl")), text).unwrap();
    }
    let bytes: u64 = fs::read_dir(&sessions)
        .unwrap()
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .map(|metadata| metadata.len())
        .sum();
    println!("log_bytes={bytes} files=400 lines_per_file=700");
    let stores = Stores {
        codex: vec![(
            AccountRef::from_slot(AccountSlot::CodexMain),
            root.join("codex"),
        )],
        claude: Vec::new(),
        devin: None,
        cursor: None,
    };
    let cache = root.join("token-spend.json");
    let start = Instant::now();
    let mut cold = Ledger::default();
    cold.tally(&stores, Utc::now());
    cold.save(&cache);
    println!("cold_scan_and_save_ms={:.3}", elapsed(start));
    for round in 0..5 {
        let start = Instant::now();
        let mut ledger = Ledger::load(&cache);
        let (_, changed) = ledger.tally(&stores, Utc::now());
        if changed {
            ledger.save(&cache);
        }
        println!("warm round={round} elapsed_ms={:.3}", elapsed(start));
    }
    let _ = fs::remove_dir_all(&root);
}

fn elapsed(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}
