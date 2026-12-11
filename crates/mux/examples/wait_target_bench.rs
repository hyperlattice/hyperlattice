use std::hint::black_box;
use std::time::{Duration, Instant};

use hashbrown::HashMap;
use hl_mux::model::PaneId;

fn matches_id(id: &str, target: &str) -> bool {
    id == target
        || id.ends_with(target)
        || id
            .split_once(':')
            .is_some_and(|(_, suffix)| starts_with_ignoring_hyphens(suffix, target))
}

fn starts_with_ignoring_hyphens(value: &str, target: &str) -> bool {
    let mut value_chars = value.chars().filter(|ch| *ch != '-');
    target.chars().all(|ch| value_chars.next() == Some(ch))
}

fn main() {
    let panes = 256usize;
    let tombstones = 1024usize;
    let rounds = 1000usize;

    let pane_ids: Vec<PaneId> = (0..panes).map(|_| PaneId::new()).collect();
    let tombstone_ids: Vec<String> = (0..tombstones)
        .map(|_| PaneId::new().as_str().to_owned())
        .collect();
    let target = tombstone_ids[tombstones - 1]
        .split_once(':')
        .unwrap()
        .1
        .chars()
        .filter(|ch| *ch != '-')
        .take(6)
        .collect::<String>();

    let mut short_index = HashMap::new();
    let mut prefix_index = HashMap::new();
    for id in &tombstone_ids {
        let start = id.len().saturating_sub(6);
        short_index.insert(id[start..].to_owned(), id.clone());
        let suffix = id.split_once(':').map_or(id.as_str(), |(_, suffix)| suffix);
        prefix_index.insert(
            suffix
                .chars()
                .filter(|ch| *ch != '-')
                .take(6)
                .collect::<String>(),
            id.clone(),
        );
    }

    let mut scan_time = Duration::MAX;
    let mut scan_hits = 0usize;
    for _ in 0..rounds {
        let begin = Instant::now();
        let mut hit = false;
        for pane in &pane_ids {
            if matches_id(pane.as_str(), target.as_str()) {
                hit = true;
                break;
            }
        }
        if !hit {
            for id in &tombstone_ids {
                if matches_id(id, target.as_str()) {
                    hit = true;
                    break;
                }
            }
        }
        scan_hits += hit as usize;
        scan_time = scan_time.min(begin.elapsed());
    }
    black_box(scan_hits);

    let mut indexed_time = Duration::MAX;
    let mut indexed_hits = 0usize;
    for _ in 0..rounds {
        let begin = Instant::now();
        let hit = short_index
            .get(target.as_str())
            .or_else(|| prefix_index.get(target.as_str()))
            .is_some();
        indexed_hits += hit as usize;
        indexed_time = indexed_time.min(begin.elapsed());
    }
    black_box(indexed_hits);

    let scan_memory = pane_ids.iter().map(|id| id.as_str().len()).sum::<usize>()
        + tombstone_ids.iter().map(String::len).sum::<usize>();
    let indexed_memory = target.len() + tombstone_ids[tombstones - 1].len();
    println!(
        "panes={panes} tombstones={tombstones} rounds={rounds}\nwait-target scan={scan_time:?} indexed={indexed_time:?} speedup={:.1}x\nresolve-memory scan={scan_memory}B indexed={indexed_memory}B reduction={:.1}x",
        scan_time.as_secs_f64() / indexed_time.as_secs_f64(),
        scan_memory as f64 / indexed_memory as f64,
    );
}
