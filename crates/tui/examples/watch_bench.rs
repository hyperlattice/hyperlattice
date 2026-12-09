use eyre::{Result, bail};
use hyperlattice::watch::FsWatcher;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn value(args: &[String], name: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
}

fn number<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> Result<T> {
    match value(args, name) {
        Some(text) => text
            .parse()
            .map_err(|_| eyre::eyre!("invalid numeric value for {name}")),
        None => Ok(default),
    }
}

fn write_file(path: &Path, bytes: usize, seed: usize) {
    let mut data = Vec::with_capacity(bytes);
    while data.len() < bytes {
        data.extend_from_slice(format!("watch benchmark write {seed}\n").as_bytes());
    }
    data.truncate(bytes);
    std::fs::write(path, data).unwrap();
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(root) = value(&args, "--root").map(PathBuf::from) else {
        bail!("missing --root");
    };
    let writes: usize = number(&args, "--writes", 20)?;
    let files: usize = number(&args, "--files", 20)?;
    let generated_writes: usize = number(&args, "--generated-writes", 0)?;
    let ignored_writes: usize = number(&args, "--ignored-writes", 0)?;
    let write_bytes: usize = number(&args, "--write-bytes", 256)?;
    let debounce_ms: u64 = number(&args, "--debounce-ms", 50)?;
    let settle_ms: u64 = number(&args, "--settle-ms", 150)?;
    let unicode = args.iter().any(|arg| arg == "--unicode");

    let ignores = ["ignored/**".to_owned()];
    let mut watcher = FsWatcher::watch(&root, false, &ignores)?;
    tokio::time::sleep(Duration::from_millis(settle_ms)).await;
    loop {
        match tokio::time::timeout(
            Duration::from_millis(50),
            watcher.wait_for_change(Duration::from_millis(20)),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => return Err(error),
            Err(_) => break,
        }
    }

    let start = Instant::now();
    for index in 0..generated_writes {
        let directory = if index % 2 == 0 {
            "target"
        } else {
            "node_modules"
        };
        write_file(
            &root.join(directory).join(format!("generated-{index}.txt")),
            write_bytes,
            index,
        );
    }
    for index in 0..ignored_writes {
        write_file(
            &root.join("ignored").join(format!("ignored-{index}.txt")),
            write_bytes,
            generated_writes + index,
        );
    }
    for index in 0..writes {
        let file_index = index % files.max(1);
        let name = if unicode {
            format!("caf\u{00e9}-{file_index}.txt")
        } else {
            format!("file-{file_index}.txt")
        };
        write_file(
            &root.join("src").join(name),
            write_bytes,
            generated_writes + ignored_writes + index,
        );
    }
    let write_elapsed = start.elapsed();
    let changed = watcher
        .wait_for_change(Duration::from_millis(debounce_ms))
        .await?;
    let elapsed = start.elapsed();

    let canonical_root = root.canonicalize()?;
    let mut names: Vec<String> = changed
        .iter()
        .filter(|path| path.as_path() != canonical_root.as_path())
        .map(|path| {
            path.strip_prefix(&canonical_root)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    let mut digest = Sha256::new();
    for name in &names {
        digest.update(name.as_bytes());
        digest.update([0]);
    }
    println!(
        "{}",
        serde_json::json!({
            "elapsed_ms": elapsed.as_secs_f64() * 1000.0,
            "write_ms": write_elapsed.as_secs_f64() * 1000.0,
            "changed_count": changed.len(),
            "changed_hash": digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect::<String>(),
            "changed_names": names,
        })
    );
    Ok(())
}
