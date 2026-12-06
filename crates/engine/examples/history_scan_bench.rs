use hl_core::AccountSlot;
use hl_engine::history::{AccountRef, Stores, scan, scan_cached};
use std::fs;
use std::path::Path;
use std::time::Instant;

fn main() {
    let count = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(200);
    let root = std::env::temp_dir().join(format!("hl-history-scan-bench-{count}"));
    let _ = fs::remove_dir_all(&root);
    let codex = root.join("codex");
    let claude = root.join("claude/projects/project");
    fs::create_dir_all(codex.join("sessions/2026/01")).unwrap();
    fs::create_dir_all(&claude).unwrap();
    write_codex(&codex.join("sessions/2026/01"), count);
    write_claude(&claude, count);
    let stores = Stores {
        codex: vec![(AccountRef::from_slot(AccountSlot::CodexMain), codex.clone())],
        claude: vec![(
            AccountRef::from_slot(AccountSlot::ClaudeMain),
            root.join("claude"),
        )],
        devin: None,
        cursor: None,
    };
    for round in 0..5 {
        let start = Instant::now();
        let found = scan(&stores);
        println!(
            "uncached count={count} round={round} sessions={} elapsed_ms={:.3}",
            found.len(),
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
    let cache = root.join("history-scan");
    for round in 0..5 {
        let start = Instant::now();
        let found = scan_cached(&stores, &cache);
        println!(
            "cached count={count} round={round} sessions={} elapsed_ms={:.3}",
            found.len(),
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
    use std::io::Write as _;
    let mut appended = fs::OpenOptions::new()
        .append(true)
        .open(codex.join("sessions/2026/01/rollout-2026-01-01T00-00-0000.jsonl"))
        .unwrap();
    writeln!(appended, "{{\"type\":\"noise\",\"payload\":\"appended\"}}").unwrap();
    drop(appended);
    for round in 0..3 {
        let start = Instant::now();
        let found = scan_cached(&stores, &cache);
        println!(
            "appended round={round} sessions={} elapsed_ms={:.3}",
            found.len(),
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
    let _ = fs::remove_dir_all(&root);
}

fn write_codex(dir: &Path, count: usize) {
    for index in 0..count {
        let mut text = format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"session-{index}\",\"cwd\":\"/tmp/project\"}}}}\n"
        );
        for line in 0..350 {
            text.push_str(&format!("{{\"type\":\"noise\",\"payload\":{{\"line\":{line},\"text\":\"{}\",\"index\":{index}}}}}\n", "x".repeat(120)));
        }
        text.push_str("{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\" investigate the benchmark implementation \"}]}}\n");
        fs::write(
            dir.join(format!("rollout-2026-01-01T00-00-{index:04}.jsonl")),
            text,
        )
        .unwrap();
    }
}

fn write_claude(dir: &Path, count: usize) {
    for index in 0..count {
        let mut text = String::new();
        for line in 0..350 {
            text.push_str(&format!(
                "{{\"type\":\"noise\",\"line\":{line},\"text\":\"{}\"}}\n",
                "x".repeat(120)
            ));
        }
        text.push_str("{\"type\":\"user\",\"cwd\":\"/tmp/project\",\"isSidechain\":false,\"isMeta\":false,\"message\":{\"content\":[{\"type\":\"text\",\"text\":\" investigate the benchmark implementation \"}]}}\n");
        fs::write(dir.join(format!("session-{index:04}.jsonl")), text).unwrap();
    }
}
