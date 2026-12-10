use std::hint::black_box;
use std::time::{Duration, Instant};

use hashbrown::HashMap;
use hl_mux::model::{PaneId, WindowId};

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
    let windows = 384usize;
    let panes_per_window = 4usize;
    let rounds = 1000usize;

    let ids: Vec<WindowId> = (0..windows).map(|_| WindowId::new()).collect();
    let labels: Vec<Option<String>> = (0..windows)
        .map(|index| Some(format!("win{index:03}")))
        .collect();
    let layouts: Vec<Vec<PaneId>> = (0..windows)
        .map(|_| (0..panes_per_window).map(|_| PaneId::new()).collect())
        .collect();
    let target = labels[windows - 1].clone().unwrap();
    assert_eq!(target.len(), 6);

    let mut index = HashMap::new();
    for (position, (id, label)) in ids.iter().zip(&labels).enumerate() {
        index.insert(id.short().to_owned(), position);
        index.insert(
            id.suffix()
                .chars()
                .filter(|ch| *ch != '-')
                .take(6)
                .collect::<String>(),
            position,
        );
        if let Some(label) = label {
            index.insert(label.clone(), position);
        }
    }

    let mut scan_time = Duration::MAX;
    let mut scan_checksum = 0usize;
    for _ in 0..rounds {
        let begin = Instant::now();
        let mut resolved = None;
        for (position, ((id, label), layout)) in ids.iter().zip(&labels).zip(&layouts).enumerate() {
            if id.as_str() == target
                || label.as_deref() == Some(target.as_str())
                || matches_id(id.as_str(), target.as_str())
            {
                resolved = Some(position);
                break;
            }
            if let Some(_pane) = layout
                .iter()
                .find(|pane| matches_id(pane.as_str(), target.as_str()))
            {
                resolved = Some(position);
                break;
            }
        }
        scan_checksum += resolved.unwrap_or(0);
        scan_time = scan_time.min(begin.elapsed());
    }
    black_box(scan_checksum);

    let mut indexed_time = Duration::MAX;
    let mut indexed_checksum = 0usize;
    for _ in 0..rounds {
        let begin = Instant::now();
        indexed_checksum += index.get(target.as_str()).copied().unwrap_or(0);
        indexed_time = indexed_time.min(begin.elapsed());
    }
    black_box(indexed_checksum);

    let scan_memory = ids.iter().map(|id| id.as_str().len()).sum::<usize>()
        + labels.iter().flatten().map(String::len).sum::<usize>()
        + layouts
            .iter()
            .flatten()
            .map(|id| id.as_str().len())
            .sum::<usize>();
    let indexed_memory = target.len() + ids[windows - 1].as_str().len();
    println!(
        "windows={windows} rounds={rounds}\nfocus-resolve scan={scan_time:?} indexed={indexed_time:?} speedup={:.1}x\nresolve-memory scan={scan_memory}B indexed={indexed_memory}B reduction={:.1}x",
        scan_time.as_secs_f64() / indexed_time.as_secs_f64(),
        scan_memory as f64 / indexed_memory as f64,
    );
}
