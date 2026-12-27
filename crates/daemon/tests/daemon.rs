//! Runs the whole daemon against scripted agents: real session logs, real files, real Git.

use chrono::{SecondsFormat, Utc};
use hl_core::{AccountSlot, Worktree};
use hl_core::{Author, Certainty, Event, EventBody, FileChange, Thread, ThreadState, Tool};
use hl_daemon::client::{Client, Error};
use hl_daemon::protocol::{Base, Call, ChangeQuery, Cursor, Diff, Message, Revision, Status};
use hl_daemon::protocol::{Endpoint, Subscribed};
use hl_daemon::server::{self, Home};
use hl_daemon::settings::Settings;
use hl_engine::history::{AccountRef, Stores};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

const PATIENCE: Duration = Duration::from_secs(10);

struct Lab {
    dir: tempfile::TempDir,
    home: Home,
    stores: Stores,
}

type Running = JoinHandle<Result<(), String>>;

impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let root = PathBuf::from(root.to_str().unwrap().trim_start_matches(r"\\?\"));
        let home = Home {
            config: root.join("config"),
            data: root.join("data"),
        };
        std::fs::create_dir_all(&home.config).unwrap();
        let (claude, codex) = (root.join("claude"), root.join("codex"));
        std::fs::create_dir_all(claude.join("projects")).unwrap();
        std::fs::create_dir_all(codex.join("sessions")).unwrap();
        let account = |slot| AccountRef::from_slot(slot);
        let stores = Stores {
            claude: vec![(account(AccountSlot::ClaudeMain), claude)],
            codex: vec![(account(AccountSlot::CodexMain), codex)],
            devin: None,
            cursor: None,
            pi: None,
        };
        Self { dir, home, stores }
    }

    fn repo(&self, name: &str) -> PathBuf {
        let root = self.home.data.parent().unwrap().join(name);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(root.join("src/b.txt"), "x\n").unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "."],
            &["commit", "-q", "-m", "start"],
        ] {
            git(&root, args);
        }
        root
    }

    fn start(&self) -> Running {
        let stores = self.stores.clone();
        let run = server::run(self.home.clone(), Box::new(move || stores.clone()));
        tokio::spawn(async move {
            let result = run.await;
            // Shown when a test fails, which is usually because of this.
            println!("daemon ended: {result:?}");
            result
        })
    }

    async fn connect(&self) -> Client {
        let deadline = Instant::now() + PATIENCE;
        loop {
            match Client::connect(&self.home).await {
                Ok(client) => return client,
                Err(error) => assert!(Instant::now() < deadline, "{error}"),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn stop(&self, running: Running) {
        self.connect().await.call::<()>(Call::Stop).await.unwrap();
        running.await.unwrap().unwrap();
        assert!(self.dir.path().exists());
    }

    fn claude(&self, repo: &Path, name: &str) -> Agent {
        let log = self.stores.claude[0]
            .1
            .join("projects/p")
            .join(format!("{name}.jsonl"));
        Agent::new(log, repo, Tool::ClaudeCode)
    }

    fn codex(&self, repo: &Path, name: &str) -> Agent {
        let log = self.stores.codex[0]
            .1
            .join("sessions/2026/12/21")
            .join(format!("rollout-{name}.jsonl"));
        let agent = Agent::new(log, repo, Tool::Codex);
        agent.log(json!({"type": "session_meta", "payload": {"id": name, "cwd": repo}}));
        agent
    }
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// Writes a session log the way its tool does.
struct Agent {
    log: PathBuf,
    repo: PathBuf,
    tool: Tool,
}

impl Agent {
    fn new(log: PathBuf, repo: &Path, tool: Tool) -> Self {
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        Self {
            log,
            repo: repo.to_owned(),
            tool,
        }
    }

    fn log(&self, mut entry: Value) {
        entry["timestamp"] = Utc::now()
            .to_rfc3339_opts(SecondsFormat::Millis, true)
            .into();
        let mut file = std::fs::File::options()
            .create(true)
            .append(true)
            .open(&self.log)
            .unwrap();
        file.write_all(format!("{entry}\n").as_bytes()).unwrap();
    }

    fn prompt(&self, text: &str) {
        match self.tool {
            Tool::ClaudeCode => self.log(json!({
                "type": "user", "cwd": self.repo, "message": {"content": text}
            })),
            _ => {
                self.log(json!({"type": "event_msg", "payload": {"type": "task_started"}}));
                self.log(json!({"type": "response_item", "payload": {
                    "type": "message", "role": "user", "content": text
                }}));
            }
        }
    }

    /// Edits a file with the tool's own edit command.
    async fn edit(&self, path: &str, text: &str) {
        let call = format!("call-{}", Utc::now().timestamp_micros());
        let file = self.repo.join(path);
        match self.tool {
            Tool::ClaudeCode => {
                self.log(json!({"type": "assistant", "message": {
                    "stop_reason": "tool_use",
                    "content": [{
                        "type": "tool_use", "id": call, "name": "Edit",
                        "input": {"file_path": file}
                    }]
                }}));
                tokio::time::sleep(Duration::from_millis(30)).await;
                std::fs::write(&file, text).unwrap();
                tokio::time::sleep(Duration::from_millis(30)).await;
                self.log(json!({"type": "user", "message": {"content": [
                    {"type": "tool_result", "tool_use_id": call, "content": "ok"}
                ]}}));
            }
            _ => {
                let started = Utc::now().timestamp_millis();
                tokio::time::sleep(Duration::from_millis(30)).await;
                std::fs::write(&file, text).unwrap();
                self.log(json!({"type": "event_msg", "payload": {
                    "type": "item_completed",
                    "started_at_ms": started,
                    "completed_at_ms": Utc::now().timestamp_millis(),
                    "item": {
                        "type": "FileChange", "id": call, "status": "completed",
                        "changes": {(file.to_str().unwrap()): {"type": "update", "move_path": null}}
                    }
                }}));
            }
        }
    }

    fn finish(&self) {
        match self.tool {
            Tool::ClaudeCode => self.log(json!({"type": "assistant", "message": {
                "stop_reason": "end_turn", "content": [{"type": "text", "text": "done"}]
            }})),
            _ => self.log(json!({"type": "event_msg", "payload": {"type": "task_complete"}})),
        }
    }
}

async fn threads(client: &mut Client) -> Vec<Thread> {
    client.call(Call::Threads).await.unwrap()
}

/// Waits until `count` threads are known and every repository in `repos` is watched.
async fn settle(client: &mut Client, count: usize, repos: &[&Path]) -> Vec<Thread> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let threads = threads(client).await;
        let trees: Vec<Worktree> = client.call(Call::Worktrees).await.unwrap();
        let watched = repos.iter().all(|repo| {
            trees
                .iter()
                .any(|tree| hl_core::paths::equivalent(tree.path.as_ref().unwrap(), repo))
        });
        if threads.len() == count && watched {
            return threads;
        }
        assert!(Instant::now() < deadline, "{threads:?} {trees:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn thread_of(threads: &[Thread], title: &str) -> Thread {
    threads
        .iter()
        .find(|thread| thread.title == title)
        .unwrap_or_else(|| panic!("no thread {title} in {threads:?}"))
        .clone()
}

async fn next_event(client: &mut Client) -> Event {
    let message = tokio::time::timeout(PATIENCE, client.next()).await;
    match message.expect("no event arrived").unwrap() {
        Message::Event(event) => event,
        message => panic!("expected an event, got {message:?}"),
    }
}

async fn next_change(client: &mut Client) -> (Event, FileChange) {
    loop {
        let event = next_event(client).await;
        if let EventBody::Change(change) = &event.body {
            return (event.clone(), change.clone());
        }
    }
}

async fn changes(client: &mut Client) -> Vec<(u64, FileChange)> {
    client
        .call::<Vec<Event>>(Call::Changes(ChangeQuery::default()))
        .await
        .unwrap()
        .into_iter()
        .map(|event| match event.body {
            EventBody::Change(change) => (event.seq, change),
            body => panic!("{body:?}"),
        })
        .collect()
}

/// Waits until there are `count` changes and every one has a certain author.
async fn certain_changes(client: &mut Client, count: usize) -> Vec<(u64, FileChange)> {
    certain_when(client, |changes| changes.len() == count).await
}

async fn certain_when(
    client: &mut Client,
    done: impl Fn(&[(u64, FileChange)]) -> bool,
) -> Vec<(u64, FileChange)> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let changes = changes(client).await;
        let certain = changes
            .iter()
            .all(|(_, change)| change.author.certainty() == Some(Certainty::Certain));
        if certain && done(&changes) {
            return changes;
        }
        assert!(Instant::now() < deadline, "{changes:#?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_agents_in_two_folders_are_followed_and_told_apart() {
    let lab = Lab::new();
    let (left, right) = (lab.repo("left"), lab.repo("right"));
    let running = lab.start();
    let mut client = lab.connect().await;
    let (claude, codex) = (lab.claude(&left, "c1"), lab.codex(&right, "x1"));
    claude.prompt("improve the left side");
    codex.prompt("improve the right side");
    let found = settle(&mut client, 2, &[&left, &right]).await;
    let on_left = thread_of(&found, "improve the left side");
    let on_right = thread_of(&found, "improve the right side");
    assert_eq!(
        (on_left.tool, on_right.tool),
        (Tool::ClaudeCode, Tool::Codex)
    );
    assert_eq!(on_left.state, ThreadState::Working);
    let _: Subscribed = client.call(Call::Subscribe { after: None }).await.unwrap();

    for round in 0..3 {
        for (agent, thread) in [(&claude, &on_left), (&codex, &on_right)] {
            let text = format!("one\nround {round}\nthree\n");
            agent.edit("src/a.txt", &text).await;
            let written = Instant::now();
            let (_, change) = next_change(&mut client).await;
            assert!(
                written.elapsed() < Duration::from_secs(1),
                "{:?}",
                written.elapsed()
            );
            assert_eq!(change.path, "src/a.txt");
            assert_eq!(change.author.thread(), Some(thread.id));
        }
    }
    let changes = certain_changes(&mut client, 6).await;
    let by_left = changes
        .iter()
        .filter(|(_, change)| change.author.thread() == Some(on_left.id))
        .count();
    assert_eq!(by_left, 3);

    claude.finish();
    let deadline = Instant::now() + PATIENCE;
    while thread_of(&threads(&mut client).await, "improve the left side").state != ThreadState::Idle
    {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    lab.stop(running).await;
    while let Ok(message) = client.next().await {
        assert!(matches!(message, Message::Event(_)));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn threads_of_the_last_days_are_listed_but_not_watched() {
    let lab = Lab::new();
    let repo = lab.repo("repo");
    for (name, days) in [("two", 2), ("six", 6), ("eight", 8)] {
        let agent = lab.claude(&repo, name);
        agent.prompt(name);
        let changed = std::time::SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
        let log = std::fs::File::options()
            .append(true)
            .open(&agent.log)
            .unwrap();
        log.set_modified(changed).unwrap();
    }
    let running = lab.start();
    let mut client = lab.connect().await;
    let listed = settle(&mut client, 2, &[]).await;
    for title in ["two", "six"] {
        let thread = thread_of(&listed, title);
        assert_eq!(thread.tool, Tool::ClaudeCode);
        assert_eq!(thread.state, ThreadState::Idle);
        assert!(thread.worktrees.is_empty());
        assert!(hl_core::paths::equivalent(
            thread.cwd.as_ref().unwrap(),
            &repo
        ));
    }
    let trees: Vec<Worktree> = client.call(Call::Worktrees).await.unwrap();
    assert!(trees.is_empty());

    // One that goes on is followed like any other.
    lab.claude(&repo, "six").prompt("go on");
    let threads = settle(&mut client, 2, &[&repo]).await;
    assert_eq!(thread_of(&threads, "six").state, ThreadState::Working);
    lab.stop(running).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agents_sharing_a_worktree_are_told_apart_and_a_person_is_not_blamed_on_them() {
    let lab = Lab::new();
    let repo = lab.repo("shared");
    let running = lab.start();
    let mut client = lab.connect().await;
    let (claude, codex) = (lab.claude(&repo, "c1"), lab.codex(&repo, "x1"));
    claude.prompt("work on a");
    codex.prompt("work on b");
    let threads = settle(&mut client, 2, &[&repo]).await;
    let (on_a, on_b) = (
        thread_of(&threads, "work on a").id,
        thread_of(&threads, "work on b").id,
    );
    tokio::join!(
        async {
            for round in 0..5 {
                claude.edit("src/a.txt", &format!("a {round}\n")).await;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        },
        async {
            for round in 0..5 {
                codex.edit("src/b.txt", &format!("b {round}\n")).await;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    );
    // On a busy machine two writes to one file can be recorded as one change.
    let last = |text: &str| Some(hl_daemon::diff::Content::new(text.as_bytes()).hash);
    let (last_a, last_b) = (last("a 4\n"), last("b 4\n"));
    let recorded = certain_when(&mut client, |changes| {
        [&last_a, &last_b]
            .into_iter()
            .all(|last| changes.iter().any(|(_, change)| change.after == *last))
    })
    .await;
    for (_, change) in recorded {
        let expected = if change.path == "src/a.txt" {
            on_a
        } else {
            on_b
        };
        assert_eq!(change.author.thread(), Some(expected), "{change:?}");
    }

    // Two agents are working, and neither log mentions this file.
    std::fs::write(repo.join("mine.txt"), "by hand\n").unwrap();
    let deadline = Instant::now() + PATIENCE;
    loop {
        let found = changes(&mut client).await;
        if let Some((_, change)) = found.iter().find(|(_, change)| change.path == "mine.txt") {
            assert_eq!(change.author, Author::Unknown);
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    lab.stop(running).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_loses_and_repeats_nothing() {
    let lab = Lab::new();
    let repo = lab.repo("repo");
    let agent = lab.claude(&repo, "c1");
    let mut seen: Vec<Event> = Vec::new();
    let mut cursor = Cursor {
        log: String::new(),
        seq: 0,
    };
    agent.prompt("keep going");
    for round in 0..3 {
        let running = lab.start();
        let mut client = lab.connect().await;
        settle(&mut client, 1, &[&repo]).await;
        let subscribed: Subscribed = client
            .call(Call::Subscribe {
                after: (round > 0).then(|| cursor.clone()),
            })
            .await
            .unwrap();
        assert!(!subscribed.reset);
        cursor.log = subscribed.cursor.log;
        if round > 0 {
            // The edit made while no daemon was running.
            seen.push(next_change(&mut client).await.0);
        }
        // Writes to one file in quick succession may be reported as one change, so each
        // edit waits for the one before it.
        for step in 0..3 {
            agent.edit("src/a.txt", &format!("{round} {step}\n")).await;
            seen.push(next_change(&mut client).await.0);
        }
        cursor.seq = seen.last().unwrap().seq;
        lab.stop(running).await;
        // Nobody is watching this one.
        agent.edit("src/a.txt", &format!("{round} offline\n")).await;
    }
    let running = lab.start();
    let mut client = lab.connect().await;
    let _: Subscribed = client
        .call(Call::Subscribe {
            after: Some(cursor),
        })
        .await
        .unwrap();
    seen.push(next_change(&mut client).await.0);

    let hash = |text: &str| Some(hl_daemon::diff::Content::new(text.as_bytes()).hash);
    let mut expected = vec![hash("one\ntwo\nthree\n")];
    for round in 0..3 {
        expected.extend((0..3).map(|step| hash(&format!("{round} {step}\n"))));
        expected.push(hash(&format!("{round} offline\n")));
    }
    let steps: Vec<_> = seen
        .iter()
        .map(|event| match &event.body {
            EventBody::Change(change) => (change.before.clone(), change.after.clone()),
            body => panic!("{body:?}"),
        })
        .collect();
    let pairs: Vec<_> = expected
        .windows(2)
        .map(|pair| (pair[0].clone(), pair[1].clone()))
        .collect();
    assert_eq!(steps, pairs);
    assert!(seen.is_sorted_by_key(|event| event.seq));
    // The edits made while the daemon was down are credited from the session log.
    certain_changes(&mut client, 12).await;
    lab.stop(running).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diffs_and_line_authors_come_from_the_recorded_history() {
    let lab = Lab::new();
    let repo = lab.repo("repo");
    let running = lab.start();
    let mut client = lab.connect().await;
    let claude = lab.claude(&repo, "c1");
    claude.prompt("first");
    let first = settle(&mut client, 1, &[&repo]).await[0].clone();
    claude.edit("src/a.txt", "ONE\ntwo\nthree\n").await;
    certain_changes(&mut client, 1).await;
    git(&repo, &["commit", "-qam", "one"]);
    let codex = lab.codex(&repo, "x1");
    codex.prompt("second");
    let threads = settle(&mut client, 2, &[&repo]).await;
    let second = thread_of(&threads, "second");
    codex.edit("src/a.txt", "ONE\ntwo\nTHREE\n").await;
    let changes = certain_changes(&mut client, 2).await;

    let revision: Revision = client
        .call(Call::File {
            machine: None,
            change: changes[1].0,
        })
        .await
        .unwrap();
    assert_eq!(revision.before.as_deref(), Some("ONE\ntwo\nthree\n"));
    assert_eq!(revision.after.as_deref(), Some("ONE\ntwo\nTHREE\n"));
    let writers: Vec<_> = revision
        .lines
        .iter()
        .map(|line| line.and_then(|index| revision.authors[index as usize].thread()))
        .collect();
    assert_eq!(writers, [Some(first.id), None, Some(second.id)]);

    let worktree = second.worktrees[0];
    let mut diff = async |base| -> Diff {
        client
            .call(Call::Diff {
                machine: None,
                worktree,
                base,
            })
            .await
            .unwrap()
    };
    let authors = |diff: &Diff| -> Vec<_> {
        diff.files[0]
            .authors
            .iter()
            .map(|author| author.thread())
            .collect()
    };
    // The first edit is committed, so only the second differs from `HEAD`.
    let head = diff(Base::Head).await;
    assert_eq!(head.files.len(), 1);
    assert_eq!(authors(&head), [Some(second.id)]);
    let since = diff(Base::Thread(first.id)).await;
    assert_eq!(authors(&since), [Some(first.id), Some(second.id)]);
    assert_eq!(
        authors(&diff(Base::Thread(second.id)).await),
        [Some(second.id)]
    );
    lab.stop(running).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pausing_and_the_deny_list_take_effect_at_once() {
    let lab = Lab::new();
    let repo = lab.repo("repo");
    let running = lab.start();
    let mut client = lab.connect().await;
    let agent = lab.claude(&repo, "c1");
    agent.prompt("go");
    settle(&mut client, 1, &[&repo]).await;
    std::fs::write(repo.join(".env"), "KEY=1\n").unwrap();
    agent.edit("src/a.txt", "1\n").await;
    agent.edit("src/b.txt", "1\n").await;
    let recorded = certain_changes(&mut client, 2).await;
    assert!(recorded.iter().all(|(_, change)| change.path != ".env"));

    let mut settings: Settings = client.call(Call::Settings).await.unwrap();
    settings.deny = vec!["src/b.txt".into()];
    settings.paused = true;
    client
        .call::<()>(Call::SaveSettings(settings.clone()))
        .await
        .unwrap();
    let bad = Settings {
        deny: vec!["a{".into()],
        ..settings.clone()
    };
    let refused = client.call::<()>(Call::SaveSettings(bad)).await;
    assert!(matches!(refused, Err(Error::Refused(_))));
    certain_changes(&mut client, 1).await;
    agent.edit("src/a.txt", "while paused\n").await;

    let _: Subscribed = client.call(Call::Subscribe { after: None }).await.unwrap();
    settings.paused = false;
    client
        .call::<()>(Call::SaveSettings(settings))
        .await
        .unwrap();
    let status: Status = client.call(Call::Status).await.unwrap();
    assert!(!status.paused);
    // The watcher publishes its baseline in the same transaction as the worktree
    // event. A fixed delay can race Git on a loaded runner.
    tokio::time::timeout(PATIENCE, async {
        while !matches!(next_event(&mut client).await.body, EventBody::Worktree(_)) {}
    })
    .await
    .expect("the watcher did not resume");
    agent.edit("src/b.txt", "2\n").await;
    agent.edit("src/a.txt", "2\n").await;
    let changes = certain_changes(&mut client, 2).await;
    let revision: Revision = client
        .call(Call::File {
            machine: None,
            change: changes[1].0,
        })
        .await
        .unwrap();
    assert_eq!(revision.before.as_deref(), Some("while paused\n"));
    assert!(changes.iter().all(|(_, change)| change.path == "src/a.txt"));
    lab.stop(running).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_one_daemon_runs_and_only_its_user_can_connect() {
    let lab = Lab::new();
    assert!(matches!(
        Client::connect(&lab.home).await,
        Err(Error::NotRunning)
    ));
    let running = lab.start();
    let _client = lab.connect().await;
    let second = lab.start().await.unwrap();
    assert_eq!(second, Err("the daemon is already running".into()));

    let genuine = std::fs::read(lab.home.endpoint()).unwrap();
    let mut endpoint: Endpoint = serde_json::from_slice(&genuine).unwrap();
    endpoint.token = "0".repeat(64);
    std::fs::write(lab.home.endpoint(), serde_json::to_vec(&endpoint).unwrap()).unwrap();
    let refused = Client::connect(&lab.home).await;
    assert!(matches!(refused, Err(Error::Refused(message)) if message == "wrong token"));
    std::fs::write(lab.home.endpoint(), genuine).unwrap();
    lab.stop(running).await;
    assert!(!lab.home.endpoint().exists());
}
