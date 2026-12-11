use hashbrown::HashMap;
use std::hint::black_box;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use hl_mux::model::PaneId;

fn starts_with_ignoring_hyphens(value: &str, target: &str) -> bool {
    let mut expected = target.chars();
    for actual in value.chars().filter(|ch| *ch != '-') {
        match expected.next() {
            Some(ch) if ch == actual => {}
            None => return true,
            _ => return false,
        }
    }
    expected.next().is_none()
}

fn matches_id(id: &str, target: &str) -> bool {
    id == target
        || id.ends_with(target)
        || id
            .split_once(':')
            .is_some_and(|(_, suffix)| starts_with_ignoring_hyphens(suffix, target))
}

fn scan_resolve(ids: &[PaneId], labels: &[RwLock<Option<String>>], target: &str) -> Option<usize> {
    let mut found = None;
    for (index, id) in ids.iter().enumerate() {
        if id.as_str() == target
            || labels[index].read().unwrap().as_deref() == Some(target)
            || matches_id(id.as_str(), target)
        {
            if found.is_some() {
                return None;
            }
            found = Some(index);
        }
    }
    found
}

fn main() {
    let panes = 256usize;
    let rounds = 1_000usize;
    let ids = (0..panes).map(|_| PaneId::new()).collect::<Vec<_>>();
    let labels = (0..panes)
        .map(|index| RwLock::new(Some(format!("label{index:03}"))))
        .collect::<Vec<_>>();
    let target = ids[panes - 1].short().to_owned();
    let mut suffix_index = HashMap::new();
    let mut prefix_index = HashMap::new();
    for (index, id) in ids.iter().enumerate() {
        suffix_index.insert(id.short().to_owned(), index);
        prefix_index.insert(
            id.suffix()
                .chars()
                .filter(|ch| *ch != '-')
                .take(6)
                .collect::<String>(),
            index,
        );
    }

    let mut scan_time = Duration::MAX;
    let mut scan_checksum = 0usize;
    for _ in 0..rounds {
        let begin = Instant::now();
        scan_checksum += scan_resolve(&ids, &labels, &target).unwrap();
        scan_time = scan_time.min(begin.elapsed());
    }
    black_box(scan_checksum);

    let mut indexed_time = Duration::MAX;
    let mut indexed_checksum = 0usize;
    for _ in 0..rounds {
        let begin = Instant::now();
        let resolved = suffix_index
            .get(target.as_str())
            .or_else(|| prefix_index.get(target.as_str()))
            .copied();
        indexed_checksum += resolved.unwrap();
        indexed_time = indexed_time.min(begin.elapsed());
    }
    black_box(indexed_checksum);

    let scan_memory = ids.iter().map(|id| id.as_str().len()).sum::<usize>()
        + labels
            .iter()
            .map(|label| label.read().unwrap().as_deref().map_or(0, str::len))
            .sum::<usize>();
    let indexed_memory = target.len() + ids[panes - 1].as_str().len();
    println!(
        "panes={panes} rounds={rounds}\npane-resolve scan={scan_time:?} indexed={indexed_time:?} speedup={:.1}x\nresolve-memory scan={scan_memory}B indexed={indexed_memory}B reduction={:.1}x",
        scan_time.as_secs_f64() / indexed_time.as_secs_f64(),
        scan_memory as f64 / indexed_memory as f64,
    );
}
