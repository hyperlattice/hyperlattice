use chrono::{TimeZone, Utc};
use hl_core::AccountSlot;
use hl_engine::history::search::SearchIndex;
use hl_engine::history::{AccountRef, Found, Source};
use sha2::{Digest, Sha256};
use std::io::Write;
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

fn fixture_found(root: &Path, sessions: usize) -> Vec<Found> {
    (0..sessions)
        .map(|session| Found {
            account: AccountRef::from_slot(AccountSlot::CodexMain),
            native_id: format!("native-{session}"),
            title: format!("Search bench {session}"),
            cwd: PathBuf::from("/code"),
            updated_at: Utc
                .timestamp_opt(1_800_000_000 + session as i64, 0)
                .unwrap(),
            source: Source::Codex(root.join(format!("session-{session:04}.jsonl"))),
        })
        .collect()
}

fn write_fixture(
    root: &Path,
    sessions: usize,
    events: usize,
    event_bytes: usize,
    adjacent: bool,
    varied: bool,
) -> Vec<Found> {
    for session in 0..sessions {
        let path = root.join(format!("session-{session:04}.jsonl"));
        let mut text = String::from("{\"type\":\"session_meta\",\"payload\":{\"id\":\"x\"}}\n");
        for event in 0..events {
            let marker = marker(event, adjacent);
            let mut body = String::new();
            if varied {
                const WORDS: [&str; 16] = [
                    "parser", "retry", "backoff", "compile", "cache", "index", "render", "query",
                    "worker", "stream", "memory", "socket", "branch", "kernel", "search", "write",
                ];
                let mut state = (session as u64) << 32 | event as u64;
                let mut position = 0_usize;
                while body.len() + marker.len() + 16 < event_bytes {
                    state = state
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    body.push_str(WORDS[(state >> 32) as usize % WORDS.len()]);
                    body.push_str(&(position % 997).to_string());
                    body.push(' ');
                    position += 1;
                }
            } else {
                let filler =
                    format!("filler session{session:04} event{event:04} parser retry backoff ");
                while body.len() + marker.len() + 2 < event_bytes {
                    body.push_str(&filler);
                }
            }
            body.truncate(event_bytes.saturating_sub(marker.len() + 2));
            body.push(' ');
            body.push_str(marker);
            body.push(' ');
            text.push_str(&codex_line("assistant", &body));
        }
        std::fs::write(&path, text).unwrap();
    }
    fixture_found(root, sessions)
}

fn append_fixture(
    root: &Path,
    sessions: usize,
    events: usize,
    event_bytes: usize,
) -> Vec<(PathBuf, u64)> {
    let mut original_lengths = Vec::new();
    for session in 0..sessions {
        let path = root.join(format!("session-{session:04}.jsonl"));
        original_lengths.push((path.clone(), std::fs::metadata(&path).unwrap().len()));
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        for event in 0..events {
            let filler =
                format!("incremental session{session:04} append{event:04} parser retry backoff ");
            let mut body = String::new();
            while body.len() + 1 < event_bytes {
                body.push_str(&filler);
            }
            body.truncate(event_bytes.saturating_sub(1));
            body.push(' ');
            file.write_all(codex_line("assistant", &body).as_bytes())
                .unwrap();
        }
    }
    original_lengths
}

fn restore_fixture(original_lengths: &[(PathBuf, u64)]) {
    for (path, len) in original_lengths {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_len(*len)
            .unwrap();
    }
}

fn digest_field(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_be_bytes());
    digest.update(bytes);
}

fn digest_hits(hits: &[hl_core::HistorySearchHit], snippets: bool) -> String {
    let mut digest = Sha256::new();
    for hit in hits {
        digest_field(&mut digest, hit.session.to_string().as_bytes());
        digest_field(&mut digest, hit.title.as_bytes());
        digest_field(
            &mut digest,
            hit.updated_at
                .timestamp_nanos_opt()
                .unwrap_or(0)
                .to_be_bytes()
                .as_slice(),
        );
        digest.update([u8::from(hit.title_match)]);
        if snippets {
            match &hit.snippet {
                Some(snippet) => {
                    digest.update([1]);
                    digest_field(&mut digest, snippet.as_bytes());
                }
                None => digest.update([0]),
            }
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
    let mut fixture_root = None::<PathBuf>;
    let mut write_fixture_only = false;
    let mut varied = false;
    let mut append_events = 0_usize;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sessions" => sessions = args.next().unwrap().parse().unwrap(),
            "--events" => events = args.next().unwrap().parse().unwrap(),
            "--event-bytes" => event_bytes = args.next().unwrap().parse().unwrap(),
            "--iterations" => iterations = args.next().unwrap().parse().unwrap(),
            "--scattered" => adjacent = false,
            "--query" => query = args.next().unwrap(),
            "--fixture-root" => fixture_root = Some(PathBuf::from(args.next().unwrap())),
            "--write-fixture-only" => write_fixture_only = true,
            "--varied" => varied = true,
            "--append-events" => append_events = args.next().unwrap().parse().unwrap(),
            _ => panic!("unknown argument {arg}"),
        }
    }
    let dir = fixture_root
        .is_none()
        .then(tempfile::tempdir)
        .transpose()
        .unwrap();
    let root = fixture_root
        .as_deref()
        .or_else(|| dir.as_ref().map(|dir| dir.path()))
        .unwrap();
    if write_fixture_only {
        write_fixture(root, sessions, events, event_bytes, adjacent, varied);
        return;
    }
    let found = if fixture_root.is_some() {
        fixture_found(root, sessions)
    } else {
        write_fixture(root, sessions, events, event_bytes, adjacent, varied)
    };
    let mut index = SearchIndex::new();
    index.refresh(&found);
    let mut append_refresh_ms = 0.0;
    let appended_files = if append_events > 0 {
        let files = append_fixture(root, sessions, append_events, event_bytes);
        let start = Instant::now();
        index.refresh(&found);
        append_refresh_ms = start.elapsed().as_secs_f64() * 1000.0;
        files
    } else {
        Vec::new()
    };
    let warmup = index.search(&query, 500);
    drop(warmup);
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
    restore_fixture(&appended_files);
    times.sort_by(|a, b| a.total_cmp(b));
    let median = if times.len() % 2 == 0 {
        (times[times.len() / 2 - 1] + times[times.len() / 2]) / 2.0
    } else {
        times[times.len() / 2]
    };
    let spread = times[times.len() - 1] - times[0];
    println!(
        "query={query:?} hits={count} hit_hash={identity} snippet_hash={snippet_identity} median_ms={median:.3} min_ms={:.3} max_ms={:.3} spread_ms={spread:.3} append_refresh_ms={append_refresh_ms:.3}",
        times[0],
        times[times.len() - 1]
    );
}
