use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hl_mux::model::Event;
use hl_mux::wire::AutomationInfo;

fn measure<T>(f: impl FnOnce() -> T) -> (Duration, T) {
    let begin = Instant::now();
    let result = black_box(f());
    (begin.elapsed(), result)
}

fn automation(index: usize) -> AutomationInfo {
    AutomationInfo {
        id: format!("automation-{index}"),
        name: format!("Automation {index}"),
        event: "pane_output".into(),
        session: None,
        once: false,
        command: vec!["/bin/true".into()],
        runs: 0,
        last_exit_status: None,
        last_error: None,
    }
}

fn main() {
    let jobs = 128usize;
    let rounds = 30usize;
    let automations = (0..jobs).map(automation).collect::<Vec<_>>();
    let mut event = Event::new("pane_output");
    event.data = serde_json::json!({
        "text": "x".repeat(16 * 1024),
        "activity": {"state": "working", "detail": "large structured terminal status payload"},
    });

    let mut cloned_time = Duration::MAX;
    let mut cloned_memory = 0usize;
    for _ in 0..rounds {
        let (time, (checksum, memory)) = measure(|| {
            let matches: Vec<AutomationInfo> = automations
                .iter()
                .filter(|automation| automation.event == "*" || automation.event == event.kind)
                .cloned()
                .collect();
            let payloads: Vec<String> = matches
                .iter()
                .map(|_| serde_json::to_string(&event).unwrap_or_default())
                .collect();
            let memory = payloads
                .iter()
                .map(|payload| std::mem::size_of::<String>() + payload.len())
                .sum::<usize>();
            black_box((
                matches.len() + payloads.iter().map(String::len).sum::<usize>(),
                memory,
            ))
        });
        black_box(checksum);
        cloned_time = cloned_time.min(time);
        cloned_memory = cloned_memory.max(memory);
    }

    struct AutomationMatch {
        id: String,
        once: bool,
        command: Vec<String>,
    }

    let mut shared_time = Duration::MAX;
    let mut shared_memory = 0usize;
    for _ in 0..rounds {
        let (time, (checksum, memory)) = measure(|| {
            let matches: Vec<AutomationMatch> = automations
                .iter()
                .filter(|automation| automation.event == "*" || automation.event == event.kind)
                .map(|automation| AutomationMatch {
                    id: automation.id.clone(),
                    once: automation.once,
                    command: automation.command.clone(),
                })
                .collect();
            let event_json: Arc<str> = serde_json::to_string(&event).unwrap_or_default().into();
            let payloads: Vec<Arc<str>> = matches.iter().map(|_| Arc::clone(&event_json)).collect();
            let memory = event_json.len() + payloads.len() * std::mem::size_of::<Arc<str>>();
            black_box((
                matches.len()
                    + usize::from(matches.iter().any(|automation| automation.once))
                    + matches
                        .iter()
                        .map(|automation| {
                            automation.id.len()
                                + automation.command.iter().map(String::len).sum::<usize>()
                        })
                        .sum::<usize>()
                    + payloads.iter().map(|payload| payload.len()).sum::<usize>(),
                memory,
            ))
        });
        black_box(checksum);
        shared_time = shared_time.min(time);
        shared_memory = shared_memory.max(memory);
    }

    println!(
        "automations={jobs} rounds={rounds}\nautomation-match clone-per-job={cloned_time:?} shared-event={shared_time:?} speedup={:.1}x\nevent-memory clone-per-job={cloned_memory}B shared-event={shared_memory}B reduction={:.1}x",
        cloned_time.as_secs_f64() / shared_time.as_secs_f64(),
        cloned_memory.max(1) as f64 / shared_memory.max(1) as f64,
    );
}
