use hl_engine::history::{Source, load};
use std::fs;
use std::time::Instant;

fn main() {
    let root = std::env::temp_dir().join("hl-history-load-bench");
    fs::create_dir_all(&root).unwrap();
    let path = root.join("large-rollout.jsonl");
    if !path.exists() {
        let noise = "x".repeat(12 * 1024);
        let mut text = String::new();
        for index in 0..6000 {
            text.push_str(&format!("{{\"type\":\"noise\",\"payload\":\"{noise}\"}}\n"));
            text.push_str(&format!("{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"question {index}\"}}]}}}}\n"));
            text.push_str("{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"answer\"}]}}\n");
        }
        fs::write(&path, text).unwrap();
    }
    for round in 0..5 {
        let start = Instant::now();
        let events = load(&Source::Codex(path.clone())).unwrap();
        println!(
            "round={round} events={} elapsed_ms={:.3}",
            events.len(),
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
}
