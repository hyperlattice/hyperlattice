use std::collections::HashMap;
use std::time::Instant;

fn main() {
    let windows = 256usize;
    let panes_per_window = 4usize;
    let panes = windows * panes_per_window;
    let pane_ids: Vec<String> = (0..panes).map(|i| format!("pane-{i:05}")).collect();
    let window_members: Vec<Vec<String>> = pane_ids
        .chunks(panes_per_window)
        .map(|chunk| chunk.to_vec())
        .collect();
    let index: HashMap<String, usize> = pane_ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id.clone(), i / panes_per_window))
        .collect();

    let rounds = 1000usize;
    let start = Instant::now();
    let mut matched = 0usize;
    for _ in 0..rounds {
        for pane in &pane_ids {
            if let Some(window_index) = window_members
                .iter()
                .position(|members| members.iter().any(|member| member == pane))
            {
                matched += window_index;
            }
        }
    }
    let scan = start.elapsed() / (rounds * panes) as u32;

    let start = Instant::now();
    for _ in 0..rounds {
        for pane in &pane_ids {
            if let Some(window_index) = index.get(pane) {
                matched += window_index;
            }
        }
    }
    let indexed = start.elapsed() / (rounds * panes) as u32;

    let scan_memory: usize = window_members
        .iter()
        .flatten()
        .map(|member| member.len())
        .sum();
    let indexed_memory: usize = pane_ids[panes - 1].len();
    println!(
        "windows={windows} panes={panes} rounds={rounds} matched={matched}, \
         membership scan={scan:?} indexed={indexed:?} speedup={:.1}x, \
         scan-memory={scan_memory}B indexed-memory={indexed_memory}B reduction={:.1}x",
        scan.as_nanos() as f64 / indexed.as_nanos().max(1) as f64,
        scan_memory as f64 / indexed_memory as f64
    );
}
