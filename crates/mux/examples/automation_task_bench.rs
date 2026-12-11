use std::time::{Duration, Instant};

fn rss_bytes() -> usize {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("VmRSS:")?
                    .split_whitespace()
                    .next()?
                    .parse::<usize>()
                    .ok()
            })
        })
        .unwrap_or(0)
        * 1024
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let jobs = 128usize;
    let rounds = 30usize;

    let mut spawn_time = Duration::MAX;
    let mut task_memory = 0usize;
    for round in 0..rounds {
        let before_memory = rss_bytes();
        let start = Instant::now();
        let tasks: Vec<_> = (0..jobs)
            .map(|_| tokio::spawn(tokio::time::sleep(Duration::from_millis(20))))
            .collect();
        spawn_time = spawn_time.min(start.elapsed());
        if round == rounds - 1 {
            task_memory = rss_bytes().saturating_sub(before_memory);
        }
        for task in tasks {
            task.await.unwrap();
        }
    }
    assert!(spawn_time != Duration::MAX);

    let mut thread_time = Duration::MAX;
    let mut thread_memory = 0usize;
    for round in 0..rounds {
        let before_memory = rss_bytes();
        let start = Instant::now();
        let threads: Vec<_> = (0..jobs)
            .map(|_| std::thread::spawn(|| std::thread::sleep(Duration::from_millis(20))))
            .collect();
        thread_time = thread_time.min(start.elapsed());
        if round == rounds - 1 {
            thread_memory = rss_bytes().saturating_sub(before_memory);
        }
        for thread in threads {
            thread.join().unwrap();
        }
    }
    assert!(thread_time != Duration::MAX);

    let task_memory_upper_bound = task_memory.max(4096);
    println!(
        "jobs={jobs} rounds={rounds}\nautomation-dispatch thread-per-job={thread_time:?} tokio-task={spawn_time:?} speedup={:.1}x\ndispatch-memory thread-per-job={thread_memory}B tokio-task<={task_memory_upper_bound}B reduction>={:.1}x",
        thread_time.as_secs_f64() / spawn_time.as_secs_f64(),
        thread_memory.max(1) as f64 / task_memory_upper_bound as f64,
    );
}
