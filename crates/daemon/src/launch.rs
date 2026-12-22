//! Starts and stops the daemon as a background process.

use crate::client::{Client, Error};
use crate::protocol::{Call, VERSION};
use crate::server::Home;
use std::path::Path;
use std::time::{Duration, Instant};

const START_TIMEOUT: Duration = Duration::from_secs(20);
const STOP_TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(50);

/// Connects to the daemon, starting `program` with `arguments` if it is not running or is an
/// older version. That command must call `server::run` for the same folders. Also says
/// whether it had to be started.
pub async fn ensure(
    home: &Home,
    program: &Path,
    arguments: &[&Path],
) -> Result<(Client, bool), String> {
    match Client::connect(home).await {
        Ok(client) => return Ok((client, false)),
        Err(Error::NotRunning) => {}
        Err(Error::Version(theirs)) if theirs < VERSION => {
            stop(home).await?;
        }
        Err(error) => return Err(error.to_string()),
    }
    let mut ended =
        spawn(program, arguments).map_err(|error| format!("cannot start the daemon: {error}"))?;
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        match Client::connect(home).await {
            Ok(client) => return Ok((client, true)),
            Err(Error::NotRunning) => {}
            Err(error) => return Err(error.to_string()),
        }
        // It also ends if another one was started at the same time, which is then used.
        if (ended() && !is_running(home)) || Instant::now() > deadline {
            return Err(format!(
                "the daemon did not start; see {}{}",
                home.log().display(),
                last_note(home).map_or_else(String::new, |note| format!("\n{note}"))
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Stops the daemon and waits until it has let go of its files. Says whether one was running.
pub async fn stop(home: &Home) -> Result<bool, String> {
    let mut client = match Client::connect_any_version(home).await {
        Ok((client, _)) => client,
        Err(Error::NotRunning) if is_running(home) => {
            return Err(format!(
                "the daemon is running but does not answer; see {}",
                home.log().display()
            ));
        }
        Err(Error::NotRunning) => return Ok(false),
        Err(error) => return Err(error.to_string()),
    };
    client
        .call::<()>(Call::Stop)
        .await
        .map_err(|error| error.to_string())?;
    let deadline = Instant::now() + STOP_TIMEOUT;
    while is_running(home) {
        if Instant::now() > deadline {
            return Err("the daemon is taking too long to stop".into());
        }
        tokio::time::sleep(POLL).await;
    }
    Ok(true)
}

fn is_running(home: &Home) -> bool {
    home.folder().is_dir() && matches!(home.lock(), Ok(None))
}

fn last_note(home: &Home) -> Option<String> {
    let text = std::fs::read_to_string(home.log()).ok()?;
    text.lines().next_back().map(str::to_owned)
}

/// Starts a program that keeps running after this one ends. The result says whether that
/// program has ended.
#[cfg(not(windows))]
fn spawn(program: &Path, arguments: &[&Path]) -> Result<impl FnMut() -> bool, String> {
    use std::process::{Command, Stdio};
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Keeps Ctrl-C and a closing terminal from reaching it.
        command.process_group(0);
    }
    // Another working directory could not be deleted or unmounted while the daemon runs.
    if let Some(folder) = hl_engine::home_dir() {
        command.current_dir(folder);
    }
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    Ok(move || child.try_wait().ok().flatten().is_some())
}

/// Starts a program that keeps running after this one ends. The result says whether that
/// program has ended.
///
/// `std::process` lets a child inherit every inheritable handle. If this program's output is
/// being captured, the daemon would hold that pipe open and the reader would never finish.
#[cfg(windows)]
fn spawn(program: &Path, arguments: &[&Path]) -> Result<impl FnMut() -> bool, String> {
    use winsafe::{CreateProcess, STARTUPINFO, co};
    let program = program.to_str().ok_or("its path is not valid Unicode")?;
    let mut line = quote(program);
    for argument in arguments {
        let argument = argument.to_str().ok_or("a path is not valid Unicode")?;
        line.push(' ');
        line.push_str(&quote(argument));
    }
    let folder = hl_engine::home_dir();
    let folder = folder.as_deref().and_then(Path::to_str);
    let start = |flags| {
        CreateProcess(
            Some(program),
            Some(&line),
            None,
            None,
            false,
            flags,
            &[],
            folder,
            &mut STARTUPINFO::default(),
        )
    };
    let flags = co::CREATE::NEW_PROCESS_GROUP | co::CREATE::NO_WINDOW;
    // Editors and agents kill a whole job when they close. Leaving it is not always allowed.
    let process = start(flags | co::CREATE::BREAKAWAY_FROM_JOB)
        .or_else(|_| start(flags))
        .map_err(|error| error.to_string())?;
    Ok(move || {
        process
            .hProcess
            .WaitForSingleObject(Some(0))
            .is_ok_and(|state| state == co::WAIT::OBJECT_0)
    })
}

/// Quotes one argument the way Windows programs split them. Paths cannot contain quotes, but
/// a backslash before the closing one would escape it.
#[cfg(windows)]
fn quote(argument: &str) -> String {
    let backslashes = argument.len() - argument.trim_end_matches('\\').len();
    format!("\"{argument}{}\"", "\\".repeat(backslashes))
}
