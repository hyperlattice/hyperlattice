use chrono::{TimeZone, Utc};
use hl_core::AccountSlot;
use hl_engine::history::search::SearchIndex;
use hl_engine::history::{AccountRef, Found, Source};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Instant;

fn codex_line(role: &str, text: &str) -> String {
    let kind = if role == "user" {
        "input_text"
    } else {
        "output_text"
    };
    format!(
        "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"{role}\",\"content\":[{{\"type\":\"{kind}\",\"text\":\"{text}\"}}]}}}}\n"
    )
}

fn marker(index: usize, adjacent: bool) -> &'static str {
    if adjacent {
        "alpha omega"
    } else if index.is_multiple_of(2) {
        "alpha"
    } else {
        "omega"
    }
}

fn write_fixture(
    root: &Path,
    sessions: usize,
    events: usize,
    event_bytes: usize,
    adjacent: bool,
) -> Vec<Found> {
    let mut found = Vec::new();
    for session in 0..sessions {
        let path = root.join(format!("session-{session:04}.jsonl"));
        let mut text = String::from("{\"type\":\"session_meta\",\"payload\":{\"id\":\"x\"}}\n");
        for event in 0..events {
            let marker = marker(event, adjacent);
            let filler =
                format!("filler session{session:04} event{event:04} parser retry backoff ");
            let mut body = String::new();
            while body.len() + marker.len() + 2 < event_bytes {
                body.push_str(&filler);
            }
            body.truncate(event_bytes.saturating_sub(marker.len() + 2));
            body.push(' ');
            body.push_str(marker);
            body.push(' ');
            text.push_str(&codex_line("assistant", &body));
        }
        std::fs::write(&path, text).unwrap();
        found.push(Found {
            account: AccountRef::from_slot(AccountSlot::CodexMain),
            native_id: format!("native-{session}"),
            title: format!("Search bench {session}"),
            cwd: PathBuf::from("/code"),
            updated_at: Utc
                .timestamp_opt(1_800_000_000 + session as i64, 0)
                .unwrap(),
            source: Source::Codex(path),
        });
    }
    found
}

fn digest_hits(hits: &[hl_core::HistorySearchHit], snippets: bool) -> String {
    let mut digest = Sha256::new();
    for hit in hits {
        digest.update(hit.session.to_string());
        digest.update(hit.title.as_bytes());
        digest.update(hit.title_match.to_string().as_bytes());
        if snippets {
            digest.update(hit.snippet.as_deref().unwrap_or("").as_bytes());
        }
    }
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn main() {
    let mut sessions = 64;
    let mut events = 64;
    let mut event_bytes = 1024;
    let mut iterations = 20;
    let mut adjacent = true;
    let mut query = "alpha".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sessions" => sessions = args.next().unwrap().parse().unwrap(),
            "--events" => events = args.next().unwrap().parse().unwrap(),
            "--event-bytes" => event_bytes = args.next().unwrap().parse().unwrap(),
            "--iterations" => iterations = args.next().unwrap().parse().unwrap(),
            "--scattered" => adjacent = false,
            "--query" => query = args.next().unwrap(),
            _ => panic!("unknown argument {arg}"),
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let found = write_fixture(dir.path(), sessions, events, event_bytes, adjacent);
    let mut index = SearchIndex::new();
    index.refresh(&found);
    let mut times = Vec::new();
    let mut identity = String::new();
    let mut snippet_identity = String::new();
    let mut count = 0;
    for _ in 0..iterations {
        let start = Instant::now();
        let hits = index.search(&query, 500);
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        count = hits.len();
        identity = digest_hits(&hits, false);
        snippet_identity = digest_hits(&hits, true);
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let median = times[times.len() / 2];
    let spread = times[times.len() - 1] - times[0];
    println!(
        "query={query:?} hits={count} hit_hash={identity} snippet_hash={snippet_identity} median_ms={median:.3} min_ms={:.3} max_ms={:.3} spread_ms={spread:.3}",
        times[0],
        times[times.len() - 1]
    );
}
