use hl_mux::model::{Layout, PaneId, SessionId, SplitAxis, WindowId};
use hl_mux::persistence::{
    MetadataPersistence, StoredPane, StoredSession, StoredWindow, load_persisted_sessions,
};
use hl_mux::wire::SpawnRequest;
use std::time::{Duration, Instant};

const SESSIONS: usize = 512;
const ROUNDS: usize = 3;

fn pane_id(session: usize, pane: usize) -> PaneId {
    format!("pane:{session:06}-{pane}").parse().unwrap()
}

fn session_id(index: usize) -> SessionId {
    format!("session:{index:06}").parse().unwrap()
}

fn spawn(session: usize, pane: usize) -> SpawnRequest {
    SpawnRequest {
        argv: vec![
            "agent-cli".into(),
            "--model".into(),
            "fast".into(),
            "--worktree".into(),
            format!("/tmp/hyperlattice-worker-{session}-{pane}"),
        ],
        cwd: Some(format!("/tmp/project-{session}")),
        keep_open: true,
        shell: Some("/bin/bash".into()),
        shell_none: false,
        interactive: true,
        env: vec![
            "HYPERLATTICE_RUN_ID=run-benchmark".into(),
            format!("HYPERLATTICE_WORKER_ID=worker-{session}-{pane}"),
        ],
        label: Some(format!("worker-{session}-{pane}")),
        scrollback: Some(2_000),
        restore: true,
        resume_command: Some(format!(
            "agent-cli --resume session-{session}-{pane} --continue"
        )),
    }
}

fn stored_session(index: usize) -> StoredSession {
    let first = pane_id(index, 0);
    let second = pane_id(index, 1);
    StoredSession {
        id: session_id(index),
        label: Some(format!("worker-run-{index}")),
        windows: vec![StoredWindow {
            id: format!("window:{index:06}").parse::<WindowId>().unwrap(),
            label: Some("agents".into()),
            layout: Layout::Split {
                axis: SplitAxis::Horizontal,
                ratio: 55,
                first: Box::new(Layout::Pane(first.clone())),
                second: Box::new(Layout::Pane(second.clone())),
            },
            focused: first.clone(),
            previous_focused: Some(second.clone()),
            zoomed: None,
        }],
        active_window: 0,
        rows: 40,
        cols: 160,
        panes: vec![
            StoredPane {
                id: first,
                spawn: spawn(index, 0),
                input_locked: false,
            },
            StoredPane {
                id: second,
                spawn: spawn(index, 1),
                input_locked: true,
            },
        ],
    }
}

fn median(mut values: Vec<Duration>) -> Duration {
    values.sort();
    values[values.len() / 2]
}

fn bench_baseline_write(
    sessions: &[StoredSession],
    root: &std::path::Path,
) -> (Duration, usize, u64) {
    let path = root.join("baseline.json");
    let started = Instant::now();
    let mut memory = 0;
    let mut live = Vec::new();
    for session in sessions {
        live.push(session.clone());
        let bytes = serde_json::to_vec_pretty(&live).unwrap();
        memory = memory.max(bytes.len());
        std::fs::write(&path, bytes).unwrap();
    }
    let elapsed = started.elapsed();
    let bytes = std::fs::metadata(&path).unwrap().len();
    drop(live);
    (elapsed, memory, bytes)
}

fn bench_incremental_write(
    sessions: &[StoredSession],
    root: &std::path::Path,
) -> (Duration, usize, u64) {
    let started = Instant::now();
    let persistence = MetadataPersistence::open(root).unwrap();
    let mut memory = 0;
    for session in sessions {
        memory = memory.max(bincode::serialize(session).unwrap().len());
        persistence.upsert_session(session).unwrap();
    }
    persistence.write_snapshot(sessions).unwrap();
    let elapsed = started.elapsed();
    let bytes = std::fs::metadata(root.join("sessions.bin")).unwrap().len();
    drop(persistence);
    (elapsed, memory, bytes)
}

fn bench_json_restore(path: &std::path::Path) -> Duration {
    let started = Instant::now();
    let bytes = std::fs::read(path).unwrap();
    let sessions: Vec<StoredSession> = serde_json::from_slice(&bytes).unwrap();
    std::hint::black_box(&sessions);
    started.elapsed()
}

fn bench_binary_restore(root: &std::path::Path) -> Duration {
    let started = Instant::now();
    let sessions = load_persisted_sessions(root);
    std::hint::black_box(&sessions);
    started.elapsed()
}

fn ratio(before: f64, after: f64) -> f64 {
    before / after.max(f64::EPSILON)
}

fn main() {
    let sessions: Vec<_> = (0..SESSIONS).map(stored_session).collect();
    let mut baseline_writes = Vec::new();
    let mut incremental_writes = Vec::new();
    let mut baseline_write_memory = 0;
    let mut incremental_write_memory = 0;
    let mut json_bytes = 0;
    let mut binary_bytes = 0;
    let mut json_path = None;
    let mut binary_root = None;

    for _ in 0..ROUNDS {
        let baseline_temp = tempfile::tempdir().unwrap();
        let (elapsed, memory, bytes) = bench_baseline_write(&sessions, baseline_temp.path());
        baseline_writes.push(elapsed);
        baseline_write_memory = baseline_write_memory.max(memory);
        json_bytes = bytes;
        let baseline_json = baseline_temp.path().join("baseline.json");
        json_path = Some((baseline_temp, baseline_json));

        let incremental_temp = tempfile::tempdir().unwrap();
        let (elapsed, memory, bytes) = bench_incremental_write(&sessions, incremental_temp.path());
        incremental_writes.push(elapsed);
        incremental_write_memory = incremental_write_memory.max(memory);
        binary_bytes = bytes;
        binary_root = Some(incremental_temp);
    }

    let (json_temp, json_file) = json_path.unwrap();
    let binary_temp = binary_root.unwrap();
    let mut json_restores = Vec::new();
    let mut binary_restores = Vec::new();
    for _ in 0..ROUNDS {
        json_restores.push(bench_json_restore(&json_file));
        binary_restores.push(bench_binary_restore(binary_temp.path()));
    }

    let baseline_write = median(baseline_writes);
    let incremental_write = median(incremental_writes);
    let json_restore = median(json_restores);
    let binary_restore = median(binary_restores);

    println!("sessions={SESSIONS} panes={} rounds={ROUNDS}", SESSIONS * 2);
    println!(
        "write baseline={:?} incremental={:?} speedup={:.1}x",
        baseline_write,
        incremental_write,
        ratio(
            baseline_write.as_secs_f64(),
            incremental_write.as_secs_f64()
        )
    );
    println!(
        "write serialization-memory baseline={}B incremental={}B reduction={:.1}x",
        baseline_write_memory,
        incremental_write_memory,
        ratio(
            baseline_write_memory as f64,
            incremental_write_memory.max(1) as f64
        )
    );
    println!(
        "write bytes baseline-json={}B incremental-bincode={}B reduction={:.1}x",
        json_bytes,
        binary_bytes,
        ratio(json_bytes as f64, binary_bytes.max(1) as f64)
    );
    println!(
        "restore baseline-json={:?} incremental-bincode={:?} speedup={:.1}x",
        json_restore,
        binary_restore,
        ratio(json_restore.as_secs_f64(), binary_restore.as_secs_f64())
    );
    drop(json_temp);
    drop(binary_temp);
}
