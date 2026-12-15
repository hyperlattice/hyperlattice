use hl_engine::worktree;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn baseline_git(cwd: &Path, args: &[&str]) -> std::io::Result<std::process::Output> {
    // Direct runs and verification commands model the pre-change workflow,
    // which invoked plain `git` rather than the app's resolved git binary.
    std::process::Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
}

fn run_git(cwd: &Path, args: &[&str]) -> bool {
    baseline_git(cwd, args).is_ok_and(|output| output.status.success())
}

fn cleanup(root: &Path, branch: &str, target: &Path) {
    let target_text = target.to_string_lossy().into_owned();
    let _ = run_git(root, &["worktree", "remove", "--force", &target_text]);
    let _ = run_git(root, &["branch", "-D", branch]);
}

fn clean(target: &Path) -> bool {
    baseline_git(target, &["status", "--short"])
        .is_ok_and(|output| output.status.success() && output.stdout.is_empty())
}

fn main() {
    let mut args = std::env::args().skip(1);
    let root = std::path::absolute(PathBuf::from(
        args.next()
            .expect("usage: worktree_create_bench ROOT COUNT direct|cached"),
    ))
    .expect("could not resolve the repository path");
    let count: usize = args.next().expect("count").parse().unwrap();
    let cached = match args.next().as_deref() {
        Some("direct") => false,
        Some("cached") => true,
        other => panic!("unknown mode {other:?}"),
    };
    for index in 0..count {
        let branch = format!("wtbench-{}-{}", std::process::id(), index);
        let target = root.join(".worktrees").join(&branch);
        let started = Instant::now();
        let created = if cached {
            worktree::create(&root, &branch, &target)
        } else {
            let target_text = target.to_string_lossy().into_owned();
            let output = baseline_git(&root, &["worktree", "add", "-b", &branch, &target_text]);
            match output {
                Ok(output) if output.status.success() => Ok(worktree::CreatedWorktree {
                    warnings: Vec::new(),
                }),
                Ok(output) => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
                Err(error) => Err(error.to_string()),
            }
        };
        let create_ms = started.elapsed().as_secs_f64() * 1000.0;
        match created {
            Ok(_) => {
                let status_started = Instant::now();
                let clean = clean(&target);
                let status_ms = status_started.elapsed().as_secs_f64() * 1000.0;
                let cleanup_started = Instant::now();
                if std::env::var_os("HL_WTBENCH_KEEP").is_none() {
                    cleanup(&root, &branch, &target);
                }
                let cleanup_ms = cleanup_started.elapsed().as_secs_f64() * 1000.0;
                let total_ms = started.elapsed().as_secs_f64() * 1000.0;
                let cache_wait_started = Instant::now();
                worktree::drain_cache_tasks();
                let cache_wait_ms = cache_wait_started.elapsed().as_secs_f64() * 1000.0;
                println!(
                    "{{\"iteration\":{index},\"create_ms\":{create_ms:.3},\"status_ms\":{status_ms:.3},\"cleanup_ms\":{cleanup_ms:.3},\"total_ms\":{total_ms:.3},\"cache_wait_ms\":{cache_wait_ms:.3},\"clean\":{clean}}}"
                );
            }
            Err(error) => {
                if std::env::var_os("HL_WTBENCH_KEEP").is_none() {
                    cleanup(&root, &branch, &target);
                }
                worktree::drain_cache_tasks();
                println!("{{\"iteration\":{index},\"error\":{error:?}}}");
            }
        }
    }
}
