use std::hint::black_box;
use std::time::{Duration, Instant};

use hashbrown::HashMap;
use hl_mux::model::{PaneId, SessionId, WindowId};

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
    let sessions = 256usize;
    let windows_per_session = 3usize;
    let panes = 512usize;
    let rounds = 1000usize;

    let session_ids: Vec<SessionId> = (0..sessions).map(|_| SessionId::new()).collect();
    let session_labels: Vec<Option<String>> = (0..sessions)
        .map(|index| Some(format!("s{index:05}")))
        .collect();
    let window_ids: Vec<WindowId> = (0..sessions * windows_per_session)
        .map(|_| WindowId::new())
        .collect();
    let pane_ids: Vec<PaneId> = (0..panes).map(|_| PaneId::new()).collect();
    let pane_labels: Vec<Option<String>> = (0..panes)
        .map(|index| Some(format!("p{index:05}")))
        .collect();
    let target = pane_labels[panes - 1].clone().unwrap();
    assert_eq!(target.len(), 6);

    let mut index = HashMap::new();
    for (id, label) in pane_ids.iter().zip(&pane_labels) {
        index.insert(id.short().to_owned(), id.clone());
        index.insert(
            id.suffix()
                .chars()
                .filter(|ch| *ch != '-')
                .take(6)
                .collect::<String>(),
            id.clone(),
        );
        if let Some(label) = label {
            index.insert(label.clone(), id.clone());
        }
    }

    let mut scan_time = Duration::MAX;
    let mut scan_hits = 0usize;
    for _ in 0..rounds {
        let begin = Instant::now();
        let mut hit = false;
        for (id, label) in pane_ids.iter().zip(&pane_labels) {
            if id.as_str() == target
                || label.as_deref() == Some(target.as_str())
                || matches_id(id.as_str(), target.as_str())
            {
                hit = true;
                break;
            }
        }
        if !hit {
            for id in &window_ids {
                if matches_id(id.as_str(), target.as_str()) {
                    hit = true;
                    break;
                }
            }
        }
        if !hit {
            for (id, label) in session_ids.iter().zip(&session_labels) {
                if id.as_str() == target
                    || label.as_deref() == Some(target.as_str())
                    || matches_id(id.as_str(), target.as_str())
                {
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
        indexed_hits += index.get(target.as_str()).is_some() as usize;
        indexed_time = indexed_time.min(begin.elapsed());
    }
    black_box(indexed_hits);

    let scan_memory = pane_ids.iter().map(|id| id.as_str().len()).sum::<usize>()
        + pane_labels.iter().flatten().map(String::len).sum::<usize>()
        + window_ids.iter().map(|id| id.as_str().len()).sum::<usize>()
        + session_ids
            .iter()
            .map(|id| id.as_str().len())
            .sum::<usize>()
        + session_labels
            .iter()
            .flatten()
            .map(String::len)
            .sum::<usize>();
    let indexed_memory = target.len() + pane_ids[panes - 1].as_str().len();
    println!(
        "panes={panes} rounds={rounds}\nrename-resolve scan={scan_time:?} indexed={indexed_time:?} speedup={:.1}x\nresolve-memory scan={scan_memory}B indexed={indexed_memory}B reduction={:.1}x",
        scan_time.as_secs_f64() / indexed_time.as_secs_f64(),
        scan_memory as f64 / indexed_memory as f64,
    );
}
