//! `hyperlattice daemon`, `hyperlattice threads`, and `hyperlattice watch`.

use crate::paths::Paths;
use chrono::{DateTime, Local, Utc};
use clap::{Args, Subcommand};
use eyre::{Result, bail, eyre};
use hl_core::{
    Author, Body, Certainty, ChangeKind, Event, EventBody, FileChange, Opaque, SessionId, Thread,
    ThreadState, Worktree, WorktreeId,
};
use hl_daemon::client::{Client, Error};
use hl_daemon::launch;
use hl_daemon::protocol::{Call, ChangeQuery, Cursor, Message, Status, Subscribed};
use hl_daemon::server::{self, Home};
use hl_engine::accounts::Profiles;
use hl_engine::history::Stores;
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{IsTerminal as _, Write as _, stdout};
use std::path::Path;
use std::time::Duration;

const RECONNECT: Duration = Duration::from_millis(500);

#[derive(Debug, Subcommand)]
pub enum DaemonCommand {
    #[command(about = "Start the daemon in the background")]
    Start,
    #[command(about = "Show whether the daemon is running and what it sees")]
    Status {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Stop the daemon")]
    Stop,
    #[command(about = "Run the daemon in the foreground")]
    Run,
}

#[derive(Debug, Args)]
pub struct ThreadsArgs {
    #[arg(long, help = "Include threads idle for more than a day")]
    all: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub struct WatchArgs {
    #[arg(help = "The start of a thread's ID, or part of its title")]
    thread: String,
    #[arg(long, help = "First print what changed since the thread started")]
    from_start: bool,
    #[arg(long, help = "Print events as JSON, one per line")]
    json: bool,
}

pub fn home(paths: &Paths) -> Home {
    Home {
        config: paths.config.clone(),
        data: paths.data.clone(),
    }
}

/// Hands a command to the app's server, which has its own.
pub async fn app(paths: &Paths, arguments: &[OsString]) -> Result<()> {
    let status = server::app(&home(paths), arguments)
        .await
        .map_err(|error| eyre!(error))?;
    std::process::exit(status.code().unwrap_or(1))
}

pub async fn run(paths: &Paths, command: DaemonCommand) -> Result<()> {
    let home = home(paths);
    match command {
        DaemonCommand::Start => {
            let config = std::path::absolute(&paths.config)?;
            let data = std::path::absolute(&paths.data)?;
            let arguments = [
                Path::new("--config-dir"),
                &config,
                Path::new("--data-dir"),
                &data,
                Path::new("daemon"),
                Path::new("run"),
            ];
            let program = std::env::current_exe()?;
            let (mut client, started) = launch::ensure(&home, &program, &arguments)
                .await
                .map_err(|error| eyre!(error))?;
            let status: Status = client.call(Call::Status).await?;
            println!(
                "The daemon {} (process {}).",
                if started {
                    "is running"
                } else {
                    "was already running"
                },
                status.pid
            );
        }
        DaemonCommand::Stop => {
            if launch::stop(&home).await.map_err(|error| eyre!(error))? {
                println!("The daemon has stopped.");
            } else {
                println!("The daemon was not running.");
            }
        }
        DaemonCommand::Status { json } => {
            let mut client = Client::connect(&home).await?;
            let status: Status = client.call(Call::Status).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
                return Ok(());
            }
            let threads: Vec<Thread> = client.call(Call::Threads).await?;
            let working = threads
                .iter()
                .filter(|thread| thread.state == ThreadState::Working)
                .count();
            println!(
                "{} is running version {} (process {}){}.",
                status.machine.name,
                status.version,
                status.pid,
                if status.paused { " and is paused" } else { "" }
            );
            println!("{working} of {} known threads are working.", threads.len());
            println!("Log: {}", home.log().display());
        }
        DaemonCommand::Run => {
            serve(paths).await?;
        }
    }
    Ok(())
}

/// Runs the daemon in this process until it is stopped.
pub async fn serve(paths: &Paths) -> Result<()> {
    let data = paths.data.clone();
    let stores = move || Stores::discover(&Profiles::load(data.clone(), true));
    server::run(home(paths), Box::new(stores))
        .await
        .map_err(|error| eyre!(error))
}

pub async fn threads(paths: &Paths, args: ThreadsArgs) -> Result<()> {
    let mut client = Client::connect(&home(paths)).await?;
    let mut threads: Vec<Thread> = client.call(Call::Threads).await?;
    let now = Utc::now();
    if !args.all {
        threads.retain(|thread| now - thread.updated_at < chrono::Duration::days(1));
    }
    let mut out = stdout().lock();
    if args.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&threads)?)?;
        return Ok(());
    }
    if threads.is_empty() {
        writeln!(out, "No threads were active in the last day.")?;
        return Ok(());
    }
    let trees = worktrees(&mut client).await?;
    writeln!(
        out,
        "{:8}  {:11}  {:7}  {:>6}  {:24}  TITLE",
        "ID", "TOOL", "STATE", "ACTIVE", "WHERE"
    )?;
    for thread in threads {
        let place = thread.worktrees.first().and_then(|id| trees.get(id));
        writeln!(
            out,
            "{:8}  {:11}  {:7}  {:>6}  {:24}  {}",
            short(thread.id),
            thread.tool,
            match thread.state {
                ThreadState::Working => "working",
                ThreadState::Blocked => "blocked",
                ThreadState::Idle => "idle",
            },
            age(now - thread.updated_at),
            fit(
                &place.map_or_else(
                    || {
                        let cwd = thread.cwd.as_ref();
                        cwd.map_or_else(String::new, |cwd| cwd.display().to_string())
                    },
                    describe
                ),
                24
            ),
            visible(&thread.title),
        )?;
    }
    Ok(())
}

async fn worktrees(client: &mut Client) -> Result<HashMap<WorktreeId, Worktree>, Error> {
    let trees: Vec<Worktree> = client.call(Call::Worktrees).await?;
    Ok(trees.into_iter().map(|tree| (tree.id, tree)).collect())
}

pub async fn watch(paths: &Paths, args: WatchArgs) -> Result<()> {
    let home = home(paths);
    let mut client = Client::connect(&home).await?;
    let threads: Vec<Thread> = client.call(Call::Threads).await?;
    let mut view = View {
        thread: find(&threads, &args.thread)?.id,
        threads: threads
            .into_iter()
            .map(|thread| (thread.id, thread))
            .collect(),
        trees: worktrees(&mut client).await?,
        shown: HashMap::new(),
        json: args.json,
        color: stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
    };
    let subscribed: Subscribed = client.call(Call::Subscribe { after: None }).await?;
    let mut cursor = subscribed.cursor;
    if args.from_start {
        view.history(&mut client, cursor.seq).await?;
    }
    if !args.json {
        eprintln!("Watching {}. Press Ctrl-C to stop.", view.name(view.thread));
    }
    loop {
        match client.next().await {
            Ok(Message::Event(event)) => {
                cursor.seq = event.seq;
                view.show(event)?;
            }
            Ok(Message::Reset(next)) => {
                cursor = next;
                eprintln!("Some changes were dropped from the log before they could be shown.");
            }
            Ok(_) => {}
            Err(Error::Closed) => {
                eprintln!("The daemon stopped. Waiting for it to come back.");
                client = reconnect(&home, &mut cursor).await?;
                eprintln!("The daemon is back.");
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// Continues a subscription where the last connection ended.
async fn reconnect(home: &Home, cursor: &mut Cursor) -> Result<Client> {
    loop {
        tokio::time::sleep(RECONNECT).await;
        let mut client = match Client::connect(home).await {
            Ok(client) => client,
            Err(Error::NotRunning | Error::Closed) => continue,
            Err(error) => return Err(error.into()),
        };
        let after = Some(cursor.clone());
        match client.call::<Subscribed>(Call::Subscribe { after }).await {
            Ok(subscribed) => {
                if subscribed.reset {
                    eprintln!("Some changes were dropped from the log before they could be shown.");
                }
                *cursor = subscribed.cursor;
                return Ok(client);
            }
            Err(Error::NotRunning | Error::Closed) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

pub(crate) fn find<'a>(threads: &'a [Thread], query: &str) -> Result<&'a Thread> {
    let wanted = query.to_lowercase();
    let by_id: Vec<&Thread> = threads
        .iter()
        .filter(|thread| {
            thread.id.to_string().starts_with(&wanted)
                || thread.native_id.to_lowercase().starts_with(&wanted)
        })
        .collect();
    let found = if by_id.is_empty() {
        threads
            .iter()
            .filter(|thread| thread.title.to_lowercase().contains(&wanted))
            .collect()
    } else {
        by_id
    };
    match found[..] {
        [thread] => Ok(thread),
        [] => bail!("no thread matches `{query}`; list them with `hyperlattice threads --all`"),
        _ => bail!(
            "`{query}` matches several threads:\n{}",
            found
                .iter()
                .map(|thread| format!("  {}  {}", short(thread.id), visible(&thread.title)))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    }
}

struct View {
    thread: SessionId,
    threads: HashMap<SessionId, Thread>,
    trees: HashMap<WorktreeId, Worktree>,
    /// Changes already printed, in case their author is settled later.
    shown: HashMap<u64, (String, Author)>,
    json: bool,
    color: bool,
}

impl View {
    /// Prints the changes from the thread's start up to `until`.
    async fn history(&mut self, client: &mut Client, until: u64) -> Result<()> {
        let mut after = 0;
        loop {
            let query = ChangeQuery {
                around: Some(self.thread),
                after,
                ..Default::default()
            };
            let events: Vec<Event> = client.call(Call::Changes(query)).await?;
            let Some(last) = events.last() else {
                return Ok(());
            };
            after = last.seq;
            for event in events {
                if event.seq > until {
                    return Ok(());
                }
                self.show(event)?;
            }
        }
    }

    fn concerns(&self, change: &FileChange) -> bool {
        change.author.thread() == Some(self.thread)
            || self
                .threads
                .get(&self.thread)
                .is_some_and(|thread| thread.worktrees.contains(&change.worktree))
    }

    fn show(&mut self, event: Event) -> Result<()> {
        let wanted = match &event.body {
            EventBody::Change(change) => self.concerns(change),
            EventBody::Attribution { change, .. } => self.shown.contains_key(change),
            EventBody::Thread(thread) => thread.id == self.thread,
            EventBody::Worktree(_) | EventBody::Loop { .. } => false,
        };
        if self.json && wanted {
            writeln!(stdout().lock(), "{}", serde_json::to_string(&event)?)?;
        }
        let text = match event.body {
            EventBody::Change(change) => {
                if !wanted {
                    return Ok(());
                }
                let text = self.describe_change(event.at, &change);
                self.shown.insert(event.seq, (change.path, change.author));
                text
            }
            EventBody::Attribution { change, author } => {
                let Some((path, known)) = self.shown.get_mut(&change) else {
                    return Ok(());
                };
                let same = known.thread() == author.thread();
                *known = author;
                if same {
                    return Ok(());
                }
                let path = visible(path);
                format!("          {path} was written by {}\n", self.author(&author))
            }
            EventBody::Thread(thread) => {
                self.threads.insert(thread.id, thread);
                return Ok(());
            }
            EventBody::Worktree(tree) => {
                self.trees.insert(tree.id, tree);
                return Ok(());
            }
            EventBody::Loop { .. } => return Ok(()),
        };
        if !self.json {
            let mut out = stdout().lock();
            out.write_all(text.as_bytes())?;
            out.flush()?;
        }
        Ok(())
    }

    fn describe_change(&self, at: DateTime<Utc>, change: &FileChange) -> String {
        let place = self
            .trees
            .get(&change.worktree)
            .map_or_else(String::new, |tree| format!("{}/", visible(&tree.repo.name)));
        let (added, removed) = count(&change.body);
        let mut text = format!(
            "{}  {}  {} +{added} -{removed}  {}\n",
            at.with_timezone(&Local).format("%H:%M:%S"),
            self.paint("1", &format!("{place}{}", visible(&change.path))),
            match change.kind {
                ChangeKind::Added => "added",
                ChangeKind::Modified => "modified",
                ChangeKind::Deleted => "deleted",
            },
            self.author(&change.author),
        );
        match &change.body {
            Body::Hunks(hunks) => {
                for hunk in hunks {
                    let header = format!(
                        "@@ -{},{} +{},{} @@",
                        hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
                    );
                    text.push_str(&self.paint("36", &header));
                    text.push('\n');
                    for line in &hunk.lines {
                        let line = visible(line);
                        text.push_str(&match line.as_bytes().first() {
                            Some(b'+') => self.paint("32", &line),
                            Some(b'-') => self.paint("31", &line),
                            _ => line,
                        });
                        text.push('\n');
                    }
                }
            }
            Body::Opaque(Opaque::Binary) => text.push_str("(binary file)\n"),
            Body::Opaque(Opaque::TooLarge) => text.push_str("(too large to show)\n"),
        }
        text.push('\n');
        text
    }

    fn paint(&self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn author(&self, author: &Author) -> String {
        match author {
            Author::Thread { thread, certainty } => format!(
                "{}{}",
                match certainty {
                    Certainty::Certain => "",
                    Certainty::Likely => "probably ",
                },
                self.name(*thread)
            ),
            Author::Unknown => "unknown author".into(),
        }
    }

    fn name(&self, thread: SessionId) -> String {
        match self.threads.get(&thread) {
            Some(thread) => format!("{}: {}", thread.tool, visible(&thread.title)),
            None => format!("thread {}", short(thread)),
        }
    }
}

fn count(body: &Body) -> (usize, usize) {
    let Body::Hunks(hunks) = body else {
        return (0, 0);
    };
    let starting = |sign| {
        hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .filter(|line| line.starts_with(sign))
            .count()
    };
    (starting('+'), starting('-'))
}

fn describe(tree: &Worktree) -> String {
    match &tree.branch {
        Some(branch) => format!("{} ({branch})", tree.repo.name),
        None => tree.repo.name.clone(),
    }
}

fn short(id: SessionId) -> String {
    id.to_string().chars().take(8).collect()
}

fn age(age: chrono::Duration) -> String {
    match age.num_seconds().max(0) {
        seconds @ 0..60 => format!("{seconds}s"),
        seconds @ 60..3600 => format!("{}m", seconds / 60),
        seconds @ 3600..86400 => format!("{}h", seconds / 3600),
        seconds => format!("{}d", seconds / 86400),
    }
}

fn fit(text: &str, width: usize) -> String {
    let text = visible(text);
    if text.chars().count() <= width {
        return text;
    }
    text.chars().take(width - 1).chain(['…']).collect()
}

/// Titles and file contents can hold escape sequences that would act on the terminal. Shows
/// control characters as symbols instead.
pub(crate) fn visible(text: &str) -> String {
    text.chars()
        .map(|char| match char {
            '\t' => char,
            '\0'..' ' => char::from_u32(0x2400 + u32::from(char)).unwrap_or('?'),
            '\x7f' => '\u{2421}',
            '\u{80}'..='\u{9f}' => '\u{fffd}',
            _ => char,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::Tool;

    fn thread(id: u128, native_id: &str, title: &str) -> Thread {
        Thread {
            id: SessionId::from_u128(id),
            machine: hl_core::MachineId::from_u128(1),
            tool: Tool::Codex,
            agent: None,
            native_id: native_id.into(),
            is_subagent: false,
            title: title.into(),
            state: ThreadState::Idle,
            cwd: Some("x".into()),
            worktrees: Vec::new(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn threads_are_found_by_id_or_title() {
        let threads = [
            thread(0xaaaa << 112, "n1", "Fix the login"),
            thread(0xaabb << 112, "n2", "Fix the logout"),
        ];
        assert_eq!(find(&threads, "aabb").unwrap().native_id, "n2");
        assert_eq!(find(&threads, "N1").unwrap().native_id, "n1");
        assert_eq!(find(&threads, "logout").unwrap().native_id, "n2");
        assert!(find(&threads, "fix the").is_err());
        assert!(find(&threads, "zzz").is_err());
    }

    #[test]
    fn control_characters_cannot_reach_the_terminal() {
        assert_eq!(visible("a\tb"), "a\tb");
        assert_eq!(visible("\x1b[2J\u{9b}x\x7f"), "␛[2J\u{fffd}x␡");
    }
}
