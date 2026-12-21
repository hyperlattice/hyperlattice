//! The daemon's own log file, for people working out why something was not recorded.

use chrono::Utc;
use std::fmt::Display;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_BYTES: u64 = 4 * 1024 * 1024;

struct LogFile {
    path: PathBuf,
    file: File,
    written: u64,
}

static LOG: Mutex<Option<LogFile>> = Mutex::new(None);

/// Sends notes and panics to `path`. When the file is full it moves to `<path>.old`.
pub fn open(path: &Path) -> std::io::Result<()> {
    let log = append(path)?;
    *LOG.lock().unwrap_or_else(|error| error.into_inner()) = Some(log);
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        note(panic);
        default(panic);
    }));
    Ok(())
}

fn append(path: &Path) -> std::io::Result<LogFile> {
    let file = File::options().create(true).append(true).open(path)?;
    let written = file.metadata()?.len();
    Ok(LogFile {
        path: path.to_owned(),
        file,
        written,
    })
}

pub fn note(message: impl Display) {
    let line = format!(
        "{} {message}\n",
        Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    let mut log = LOG.lock().unwrap_or_else(|error| error.into_inner());
    let Some(open) = log.as_mut() else {
        eprint!("{line}");
        return;
    };
    // There is nowhere left to report a failure to write the log.
    let _ = open.file.write_all(line.as_bytes());
    open.written += line.len() as u64;
    if open.written > MAX_BYTES {
        let path = open.path.clone();
        *log = None;
        let _ = std::fs::rename(&path, path.with_extension("log.old"));
        *log = append(&path).ok();
    }
}
