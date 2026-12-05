use hl_core::{AccountSlot, AgentEvent, ToolContent};
use hl_engine::history::search::{SearchIndex, search_uncached};
use hl_engine::history::{AccountRef, Found, Source, Stores, load, scan, scan_cached};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

const QUERIES: [&str; 4] = [
    "retry backoff",
    "parser.rs",
    "session 0042 handled",
    "nothing matches this",
];

fn main() {
    let count = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(200);
    let turns = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(60);
    let mode = std::env::args().nth(3).unwrap_or_else(|| "all".into());
    assert!(
        matches!(mode.as_str(), "all" | "index" | "query"),
        "mode must be all, index, or query"
    );
    let temporary;
    let root: PathBuf = if let Some(root) = std::env::var_os("HL_SEARCH_BENCH_DIR") {
        temporary = None;
        root.into()
    } else {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        temporary = Some(dir);
        root
    };
    let _temporary = temporary;
    fs::create_dir_all(&root).unwrap();
    let fixture = root.join("fixture");
    let fixture_len = || walkdir_len(&fixture.join("codex")) + walkdir_len(&fixture.join("claude"));
    let manifest_valid = fs::read_to_string(fixture.join("manifest"))
        .ok()
        .is_some_and(|manifest| {
            let mut lines = manifest.lines();
            lines.next() == Some(format!("{count}x{turns}").as_str())
                && lines.next().and_then(|len| len.parse::<u64>().ok()) == Some(fixture_len())
        });
    if !manifest_valid {
        if fixture.exists() {
            fs::remove_dir_all(&fixture).unwrap();
        }
        let codex_day = fixture.join("codex/sessions/2026/01/01");
        let claude_project = fixture.join("claude/projects/project");
        fs::create_dir_all(&codex_day).unwrap();
        fs::create_dir_all(&claude_project).unwrap();
        for index in 0..count {
            write_codex(&codex_day, index, turns);
            write_claude(&claude_project, index, turns);
        }
        fs::write(
            fixture.join("manifest"),
            format!("{count}x{turns}\n{}\n", fixture_len()),
        )
        .unwrap();
    }
    let codex = fixture.join("codex");
    let claude = fixture.join("claude");
    let stores = Stores {
        codex: vec![(AccountRef::from_slot(AccountSlot::CodexMain), codex.clone())],
        claude: vec![(
            AccountRef::from_slot(AccountSlot::ClaudeMain),
            claude.clone(),
        )],
        devin: None,
    };
    let found = scan(&stores);
    let bytes: u64 = found
        .iter()
        .filter_map(|item| match &item.source {
            Source::Codex(path) | Source::Claude(path) => fs::metadata(path).ok(),
            Source::Devin { .. } => None,
        })
        .map(|metadata| metadata.len())
        .sum();
    println!(
        "sessions={} transcript_mb={:.1} queries={}",
        found.len(),
        bytes as f64 / 1_048_576.0,
        QUERIES.len()
    );

    if mode == "all" {
        report("before load_each_history_per_query", 3, || {
            for query in QUERIES {
                std::hint::black_box(naive(&found, query));
            }
        });
        report("before uncached_scan_per_query", 3, || {
            for query in QUERIES {
                std::hint::black_box(search_uncached(&found, query, 200));
            }
        });
    }

    let index_cache = root.join("search-index-v1.bin");
    let mut index = if mode == "query" {
        SearchIndex::load_cached(&index_cache).expect("run index mode once before query mode")
    } else {
        let mut index = SearchIndex::new();
        let start = Instant::now();
        let stats = index.refresh(&found);
        println!(
            "after cold_index_build elapsed_ms={:.3} rebuilt={} read_mb={:.1}",
            ms(start),
            stats.rebuilt,
            stats.bytes_read as f64 / 1_048_576.0
        );
        index.save_cached(&index_cache);
        println!(
            "after persisted_index_mb={:.3}",
            fs::metadata(&index_cache).unwrap().len() as f64 / 1_048_576.0
        );
        index
    };
    if mode == "index" {
        return;
    }
    if mode == "query" {
        let scan_cache = root.join("history-scan");
        report("after persistent_cli_scan_load_plus_queries", 10, || {
            let found = scan_cached(&stores, &scan_cache);
            let mut loaded = SearchIndex::load_cached(&index_cache).unwrap();
            let stats = loaded.refresh(&found);
            assert_eq!(stats.bytes_read, 0);
            for query in QUERIES {
                std::hint::black_box(loaded.search(query, 200));
            }
        });
        return;
    }
    report("after warm_refresh_plus_queries", 10, || {
        let stats = index.refresh(&found);
        assert_eq!(stats.bytes_read, 0);
        for query in QUERIES {
            std::hint::black_box(index.search(query, 200));
        }
    });
    report("after queries_only", 10, || {
        for query in QUERIES {
            std::hint::black_box(index.search(query, 200));
        }
    });

    report("after common_query_limit_10", 10, || {
        std::hint::black_box(index.search("session", 10));
    });

    let typed = "session 0042 handled";
    report("after progressive_typing_22_keys", 10, || {
        for len in 1..=typed.len() {
            std::hint::black_box(index.search(&typed[..len], 200));
        }
    });

    report("after persisted_load_only", 10, || {
        std::hint::black_box(SearchIndex::load_cached(&index_cache).unwrap());
    });
    report("after persisted_load_plus_queries", 10, || {
        let mut loaded = SearchIndex::load_cached(&index_cache).unwrap();
        let stats = loaded.refresh(&found);
        assert_eq!(stats.bytes_read, 0);
        for query in QUERIES {
            std::hint::black_box(loaded.search(query, 200));
        }
    });

    let codex_paths: Vec<_> = found
        .iter()
        .filter_map(|item| match &item.source {
            Source::Codex(path) => Some(path.clone()),
            _ => None,
        })
        .collect();
    let targets = codex_paths.len().min(5);
    let mut samples = Vec::new();
    for round in 0..5 {
        for slot in 0..targets {
            append_codex(
                &codex_paths[(slot * codex_paths.len() / targets + round) % codex_paths.len()],
            );
        }
        let found = scan(&stores);
        let start = Instant::now();
        let stats = index.refresh(&found);
        for query in QUERIES {
            std::hint::black_box(index.search(query, 200));
        }
        samples.push(ms(start));
        assert_eq!(stats.appended, targets);
        assert_eq!(stats.rebuilt, 0);
        if round == 4 {
            println!(
                "after append_{targets}_sessions read_kb={:.1}",
                stats.bytes_read as f64 / 1024.0
            );
            for query in QUERIES.iter().copied().chain(["appended follow-up"]) {
                assert_eq!(
                    index.search(query, 200),
                    search_uncached(&found, query, 200),
                    "{query}"
                );
            }
        }
    }
    print_samples(
        &format!("after append_{targets}_sessions_refresh_plus_queries"),
        &mut samples,
    );
}

fn walkdir_len(root: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if let Ok(metadata) = entry.metadata() {
                    total += metadata.len();
                }
            }
        }
    }
    total
}

fn naive(found: &[Found], query: &str) -> usize {
    let query = query.to_lowercase();
    found
        .iter()
        .filter(|item| {
            item.title.to_lowercase().contains(&query)
                || load(&item.source).is_ok_and(|events| {
                    events.iter().any(|event| match event {
                        AgentEvent::UserMessage(text)
                        | AgentEvent::TextDelta(text)
                        | AgentEvent::ThoughtDelta(text) => text.to_lowercase().contains(&query),
                        AgentEvent::ToolCall(call) => call.title.to_lowercase().contains(&query),
                        AgentEvent::ToolUpdate(update) => {
                            update.content.iter().flatten().any(|part| match part {
                                ToolContent::Text(text) => text.to_lowercase().contains(&query),
                                _ => false,
                            })
                        }
                        _ => false,
                    })
                })
        })
        .count()
}

fn report(label: &str, rounds: usize, mut run: impl FnMut()) {
    let mut samples: Vec<f64> = (0..rounds)
        .map(|_| {
            let start = Instant::now();
            run();
            ms(start)
        })
        .collect();
    print_samples(label, &mut samples);
}

fn print_samples(label: &str, samples: &mut [f64]) {
    samples.sort_by(f64::total_cmp);
    println!(
        "{label} median_ms={:.3} min_ms={:.3} rounds={}",
        samples[samples.len() / 2],
        samples[0],
        samples.len()
    );
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

fn json(text: &str) -> String {
    serde_json::to_string(text).unwrap()
}

fn tool_output(index: usize, turn: usize) -> String {
    let mut output = format!("running tests for session {index:04} turn {turn}\n");
    for line in 0..24 {
        output.push_str(&format!(
            "test module_{line}::case_{turn} ... ok ({} ms) src/parser.rs:{}\n",
            line * 3 + turn,
            line + 10
        ));
    }
    output
}

fn write_codex(dir: &Path, index: usize, turns: usize) {
    let mut text = format!(
        "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"session-{index}\",\"cwd\":\"/code/project-{}\"}}}}\n",
        index % 12
    );
    for turn in 0..turns {
        let call = format!("call-{index}-{turn}");
        text.push_str(&format!("{{\"type\":\"turn_context\",\"payload\":{{\"turn_id\":\"turn-{turn}\",\"cwd\":\"/code\"}}}}\n"));
        let prompt = json(&format!(
            "Turn {turn}: please add retry backoff to the client for session {index:04} and explain why"
        ));
        text.push_str(&format!("{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":{prompt}}}]}}}}\n"));
        let thought = json(&format!(
            "**Planning** I should inspect the request path and the retry loop in turn {turn}."
        ));
        text.push_str(&format!("{{\"type\":\"response_item\",\"payload\":{{\"type\":\"reasoning\",\"summary\":[{{\"type\":\"summary_text\",\"text\":{thought}}}]}}}}\n"));
        let arguments = json(&format!(
            "{{\"cmd\":\"cargo test -p client retry_{turn}\"}}"
        ));
        text.push_str(&format!("{{\"type\":\"response_item\",\"payload\":{{\"type\":\"function_call\",\"name\":\"exec_command\",\"arguments\":{arguments},\"call_id\":\"{call}\"}}}}\n"));
        let output = json(&tool_output(index, turn));
        text.push_str(&format!("{{\"type\":\"response_item\",\"payload\":{{\"type\":\"function_call_output\",\"call_id\":\"{call}\",\"output\":{output}}}}}\n"));
        text.push_str(&format!("{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total\":{}}}}}}}\n", turn * 1000));
        let answer = json(&format!(
            "Done with turn {turn} of session {index:04} handled. I changed `src/client.rs` so requests back off exponentially with jitter, and the tests pass."
        ));
        text.push_str(&format!("{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":{answer}}}]}}}}\n"));
    }
    fs::write(
        dir.join(format!("rollout-2026-01-01T00-00-00-{index:05}.jsonl")),
        text,
    )
    .unwrap();
}

fn append_codex(path: &Path) {
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    let answer = json("An appended follow-up mentions retry backoff again.");
    writeln!(file, "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":{answer}}}]}}}}").unwrap();
}

fn write_claude(dir: &Path, index: usize, turns: usize) {
    let mut text = String::new();
    for turn in 0..turns {
        let prompt = json(&format!(
            "Turn {turn}: why does parser.rs reject the input in session {index:04}?"
        ));
        text.push_str(&format!("{{\"type\":\"user\",\"cwd\":\"/code/project\",\"isSidechain\":false,\"isMeta\":false,\"message\":{{\"role\":\"user\",\"content\":{prompt}}}}}\n"));
        let answer = json(&format!(
            "Checking the tokenizer for turn {turn}; the parser drops trailing commas."
        ));
        text.push_str(&format!("{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"thinking\",\"thinking\":\"Look at the lexer first.\"}},{{\"type\":\"text\",\"text\":{answer}}},{{\"type\":\"tool_use\",\"id\":\"t{turn}\",\"name\":\"Bash\",\"input\":{{\"command\":\"cargo test parser\"}}}}]}}}}\n"));
        let output = json(&tool_output(index, turn));
        text.push_str(&format!("{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"t{turn}\",\"content\":{output}}}]}}}}\n"));
    }
    fs::write(dir.join(format!("session-{index:05}.jsonl")), text).unwrap();
}
