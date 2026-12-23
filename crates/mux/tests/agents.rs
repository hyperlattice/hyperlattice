use hl_mux::agents::{
    AgentExplanation, AgentInfo, AgentRequest, AgentResponse, AgentState, PaneReply, ReadSource,
    StateSource,
};
use hl_mux::client::MuxClient;
use hl_mux::detect::{
    DETECT_RECORD_ID, DetectedState, ManifestReport, ManifestSource, OVERRIDE_DIR_NAME,
};
use hl_mux::model::{
    CaptureFormat, PaneActivity, PaneActivityInfo, PaneId, PaneInfo, ProgramBlockedKind,
    ProgramState, ProgramStatusRecord,
};
use hl_mux::server::run_server;
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[cfg(windows)]
fn shell_program() -> String {
    std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())
}

#[cfg(not(windows))]
fn shell_program() -> String {
    "/bin/sh".into()
}

fn shell_spawn(dir: &Path) -> SpawnRequest {
    // `cmd` stops looking in the current directory when a parent process sets
    // `NoDefaultCurrentDirectoryInExePath`, so both platforms need the PATH entry.
    let env = vec![format!(
        "PATH={}{}{}",
        dir.display(),
        if cfg!(windows) { ";" } else { ":" },
        std::env::var("PATH").unwrap_or_default()
    )];
    SpawnRequest {
        argv: vec![shell_program()],
        cwd: Some(dir.to_string_lossy().into_owned()),
        keep_open: false,
        resume: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env,
        label: None,
        scrollback: None,
        rows: Some(24),
        cols: Some(200),
        stream_output: false,
    }
}

fn write_script(dir: &Path, name: &str, windows: &str, unix: &str) {
    if cfg!(windows) {
        let body = windows.replace('\n', "\r\n").replace("ESC", "\x1b");
        std::fs::write(dir.join(format!("{name}.cmd")), body).unwrap();
    } else {
        let path = dir.join(name);
        std::fs::write(&path, unix).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

fn write_status_script(dir: &Path) {
    write_script(
        dir,
        "hlstatus",
        "@echo ESC]7501;state=%*ESC\\\n",
        "#!/bin/sh\nprintf '\\033]7501;state=%s\\033\\\\' \"$1\"\n",
    );
}

fn write_fake_agent(dir: &Path) {
    write_script(
        dir,
        "pi",
        "@echo off\necho ESC]7501;state=idle:app=piESC\\\nset /p line=\necho ESC]7501;state=workingESC\\\necho ESC]7501;state=doneESC\\\nset /p rest=\n",
        "#!/bin/sh\nprintf '\\033]7501;state=idle:app=pi\\033\\\\'\nread line\nprintf '\\033]7501;state=working\\033\\\\'\nprintf '\\033]7501;state=done\\033\\\\'\nread rest\n",
    );
}

async fn server_client() -> (TempDir, Arc<MuxClient>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("mux");
    tokio::spawn(run_server(root.clone(), 200));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            return (temp, Arc::new(client));
        }
        assert!(Instant::now() < deadline, "server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn new_shell(client: &MuxClient, dir: &Path, label: &str) -> PaneId {
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some(label.into()),
            window_label: None,
            spawn: shell_spawn(dir),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    created.pane_ids[0].clone()
}

async fn agent(client: &MuxClient, request: AgentRequest) -> Result<AgentInfo, String> {
    match client.request(Request::Agent(request)).await {
        Ok(Response::Agent(AgentResponse::Agent(info))) => Ok(info),
        Ok(other) => panic!("unexpected response: {other:?}"),
        Err(error) => Err(error.to_string()),
    }
}

async fn agents(client: &MuxClient) -> Vec<AgentInfo> {
    match client.request(Request::Agent(AgentRequest::List)).await {
        Ok(Response::Agent(AgentResponse::Agents(agents))) => agents,
        other => panic!("unexpected response: {other:?}"),
    }
}

async fn get(client: &MuxClient, target: &str) -> Result<AgentInfo, String> {
    agent(
        client,
        AgentRequest::Get {
            target: target.into(),
        },
    )
    .await
}

async fn rename(client: &MuxClient, target: &str, name: Option<&str>) -> Result<AgentInfo, String> {
    agent(
        client,
        AgentRequest::Rename {
            target: target.into(),
            name: name.map(str::to_owned),
        },
    )
    .await
}

async fn prompt(
    client: &MuxClient,
    target: &str,
    text: &str,
    wait: bool,
    until: Vec<AgentState>,
) -> Result<AgentInfo, String> {
    agent(
        client,
        AgentRequest::Prompt {
            target: target.into(),
            text: text.into(),
            wait,
            until,
            timeout_ms: wait.then_some(20_000),
        },
    )
    .await
}

async fn start(
    client: &MuxClient,
    kind: &str,
    pane: &PaneId,
    timeout_ms: Option<u64>,
    report_to: Option<&PaneId>,
) -> Result<AgentInfo, String> {
    agent(
        client,
        AgentRequest::Start {
            name: "worker".into(),
            kind: kind.into(),
            pane: pane.to_string(),
            args: Vec::new(),
            timeout_ms,
            report_to: report_to.map(PaneId::to_string),
        },
    )
    .await
}

async fn capture(client: &MuxClient, pane: &PaneId) -> String {
    let Response::Capture(capture) = client
        .request(Request::Capture {
            pane: Some(pane.to_string()),
            session: None,
            window: None,
            format: CaptureFormat::Text,
            trim: true,
            unwrap: true,
            since_revision: None,
            lines: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    String::from_utf8_lossy(&capture.decode_bytes().unwrap()).into_owned()
}

async fn wait_for_capture(
    client: &MuxClient,
    pane: &PaneId,
    what: &str,
    matches: impl Fn(&str) -> bool,
) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = capture(client, pane).await;
        if matches(&text) {
            return text;
        }
        assert!(Instant::now() < deadline, "{what}: {text}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn report_state(client: &MuxClient, pane: &PaneId, state: &str) {
    client
        .input(pane, format!("hlstatus {state}\r").as_bytes())
        .await
        .unwrap();
}

async fn wait_for_state(client: &MuxClient, pane: &PaneId, state: AgentState) -> AgentInfo {
    agent(
        client,
        AgentRequest::Wait {
            target: pane.to_string(),
            until: vec![state],
            timeout_ms: Some(60_000),
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn names_are_unique_and_can_be_renamed_and_cleared() {
    let (temp, client) = server_client().await;
    let first = new_shell(&client, temp.path(), "first").await;
    let second = new_shell(&client, temp.path(), "second").await;

    let named = rename(&client, first.as_str(), Some("alpha"))
        .await
        .unwrap();
    assert_eq!(named.pane, first);
    assert_eq!(named.name.as_deref(), Some("alpha"));

    let by_name = get(&client, "alpha").await.unwrap();
    assert_eq!(by_name.pane, first);
    assert_eq!(get(&client, first.as_str()).await.unwrap(), by_name);

    let taken = rename(&client, second.as_str(), Some("alpha"))
        .await
        .unwrap_err();
    assert!(taken.starts_with("agent_name_taken"), "{taken}");
    let invalid = rename(&client, second.as_str(), Some("Not Valid"))
        .await
        .unwrap_err();
    assert!(invalid.starts_with("agent_name_invalid"), "{invalid}");

    let renamed = rename(&client, "alpha", Some("beta")).await.unwrap();
    assert_eq!(renamed.pane, first);
    assert_eq!(renamed.name.as_deref(), Some("beta"));
    let missing = get(&client, "alpha").await.unwrap_err();
    assert!(missing.starts_with("agent_not_found"), "{missing}");

    let listed = agents(&client).await;
    assert_eq!(listed.len(), 1);
    let json = serde_json::to_value(&listed).unwrap();
    let entry = &json[0];
    assert_eq!(entry["pane"], first.as_str());
    assert_eq!(entry["name"], "beta");
    assert!(entry["session"].is_string());
    assert!(entry["state"].is_string());
    assert!(entry["cwd"].is_string());
    for key in ["kind", "app", "blocked_kind", "report_to"] {
        assert!(entry.get(key).is_some(), "missing {key}: {entry}");
    }

    let Response::PaneActivities(activities) = client
        .request(Request::ListPaneActivities { session: None })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(activities.len(), 2);
    for activity in activities {
        let expected = (activity.id == first).then_some("beta");
        assert_eq!(activity.agent_name.as_deref(), expected);
    }

    let cleared = rename(&client, "beta", None).await.unwrap();
    assert_eq!(cleared.pane, first);
    assert_eq!(cleared.name, None);
    assert!(agents(&client).await.is_empty());
    rename(&client, second.as_str(), Some("alpha"))
        .await
        .unwrap();
}

#[tokio::test]
async fn name_is_cleared_when_the_pane_closes() {
    let (temp, client) = server_client().await;
    let keep = new_shell(&client, temp.path(), "keep").await;
    let pane = new_shell(&client, temp.path(), "close").await;
    rename(&client, pane.as_str(), Some("gone")).await.unwrap();
    client
        .request(Request::ClosePanes {
            targets: vec![pane.to_string()],
            session: None,
        })
        .await
        .unwrap();
    let missing = get(&client, "gone").await.unwrap_err();
    assert!(missing.starts_with("agent_not_found"), "{missing}");
    rename(&client, keep.as_str(), Some("gone")).await.unwrap();
}

#[tokio::test]
async fn prompt_and_keys_arrive_as_shell_input() {
    let (temp, client) = server_client().await;
    let pane = new_shell(&client, temp.path(), "prompt").await;

    let rejected = prompt(
        &client,
        pane.as_str(),
        "echo never",
        false,
        vec![AgentState::Idle],
    )
    .await
    .unwrap_err();
    assert!(rejected.starts_with("invalid_request"), "{rejected}");

    let sent = prompt(
        &client,
        pane.as_str(),
        "echo hl-prompt-marker",
        false,
        Vec::new(),
    )
    .await
    .unwrap();
    assert_eq!(sent.pane, pane);
    wait_for_capture(&client, &pane, "prompt was not executed", |text| {
        text.lines().any(|line| line.trim() == "hl-prompt-marker")
    })
    .await;

    let invalid = agent(
        &client,
        AgentRequest::SendKeys {
            target: pane.to_string(),
            keys: vec!["z".into(), "not-a-key".into()],
        },
    )
    .await
    .unwrap_err();
    assert!(invalid.starts_with("agent_key_invalid"), "{invalid}");
    let keys = "echo hl-keys-marker"
        .chars()
        .map(|ch| {
            if ch == ' ' {
                "space".into()
            } else {
                ch.to_string()
            }
        })
        .chain(["enter".to_string()])
        .collect();
    agent(
        &client,
        AgentRequest::SendKeys {
            target: pane.to_string(),
            keys,
        },
    )
    .await
    .unwrap();
    wait_for_capture(&client, &pane, "keys were not executed", |text| {
        text.lines().any(|line| line.trim() == "hl-keys-marker")
    })
    .await;
}

#[tokio::test]
async fn wait_follows_program_status_reports() {
    let (temp, client) = server_client().await;
    write_status_script(temp.path());
    let pane = new_shell(&client, temp.path(), "wait").await;

    report_state(&client, &pane, "working").await;
    let working = wait_for_state(&client, &pane, AgentState::Working).await;
    assert_eq!(working.state, AgentState::Working);

    let timed_out = agent(
        &client,
        AgentRequest::Wait {
            target: pane.to_string(),
            until: vec![AgentState::Done],
            timeout_ms: Some(300),
        },
    )
    .await
    .unwrap_err();
    assert!(timed_out.starts_with("timeout"), "{timed_out}");

    let waiter = {
        let client = Arc::clone(&client);
        let pane = pane.clone();
        tokio::spawn(async move {
            agent(
                &client,
                AgentRequest::Wait {
                    target: pane.to_string(),
                    until: vec![AgentState::Done],
                    timeout_ms: Some(20_000),
                },
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiter.is_finished(), "wait returned while working");
    report_state(&client, &pane, "done").await;
    let done = waiter.await.unwrap().unwrap();
    assert_eq!(done.state, AgentState::Done);
    assert_eq!(done.pane, pane);

    let started = Instant::now();
    let again = agent(
        &client,
        AgentRequest::Wait {
            target: pane.to_string(),
            until: Vec::new(),
            timeout_ms: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(again.state, AgentState::Done);
    assert!(started.elapsed() < Duration::from_secs(5));

    report_state(&client, &pane, "blocked:kind=permission").await;
    let blocked = wait_for_state(&client, &pane, AgentState::Blocked).await;
    assert_eq!(
        serde_json::to_value(&blocked).unwrap()["blocked_kind"],
        "permission"
    );
    let refused = prompt(
        &client,
        pane.as_str(),
        "echo hl-blocked-marker",
        false,
        Vec::new(),
    )
    .await
    .unwrap_err();
    assert!(refused.starts_with("agent_blocked"), "{refused}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!capture(&client, &pane).await.contains("hl-blocked-marker"));
}

#[tokio::test]
async fn started_agent_reports_to_the_starting_pane() {
    let (temp, client) = server_client().await;
    write_fake_agent(temp.path());
    let caller = new_shell(&client, temp.path(), "caller").await;
    let worker = new_shell(&client, temp.path(), "worker").await;

    let unknown_kind = start(&client, "nope", &worker, None, None)
        .await
        .unwrap_err();
    assert!(
        unknown_kind.starts_with("agent_kind_unknown"),
        "{unknown_kind}"
    );
    let bad_timeout = start(&client, "pi", &worker, Some(3_000), None)
        .await
        .unwrap_err();
    assert!(bad_timeout.starts_with("invalid_request"), "{bad_timeout}");

    let started = start(&client, "pi", &worker, Some(20_000), Some(&caller))
        .await
        .unwrap();
    assert_eq!(started.pane, worker);
    assert_eq!(started.name.as_deref(), Some("worker"));
    assert_eq!(started.kind.as_deref(), Some("pi"));
    assert_eq!(started.app.as_deref(), Some("pi"));
    assert_eq!(started.state, AgentState::Idle);
    assert_eq!(started.report_to.as_ref(), Some(&caller));

    let taken = start(&client, "pi", &caller, None, None).await.unwrap_err();
    assert!(taken.starts_with("agent_name_taken"), "{taken}");

    let finished = prompt(
        &client,
        "worker",
        "do the work",
        true,
        vec![AgentState::Done],
    )
    .await
    .unwrap();
    assert_eq!(finished.state, AgentState::Done);

    let done = format!("<hl-agent from=\"worker\" pane=\"{worker}\" state=\"done\"/>");
    wait_for_capture(&client, &caller, "done report did not arrive", |text| {
        text.contains(&done)
    })
    .await;

    client
        .request(Request::ClosePanes {
            targets: vec![worker.to_string()],
            session: None,
        })
        .await
        .unwrap();
    let exited = format!("<hl-agent from=\"worker\" pane=\"{worker}\" state=\"exited\"/>");
    let text = wait_for_capture(&client, &caller, "exit report did not arrive", |text| {
        text.contains(&exited)
    })
    .await;
    if cfg!(windows) {
        assert_eq!(text.matches(&done).count(), 1, "{text}");
        assert_eq!(text.matches(&exited).count(), 1, "{text}");
    }
    let missing = get(&client, "worker").await.unwrap_err();
    assert!(missing.starts_with("agent_not_found"), "{missing}");
}

const CLAUDE_IDLE: &str = include_str!("../detect/fixtures/claude/idle.txt");
const CLAUDE_WORKING: &str = include_str!("../detect/fixtures/claude/working.txt");
const CLAUDE_BLOCKED: &str = include_str!("../detect/fixtures/claude/blocked.txt");
const CODEX_BLOCKED: &str = include_str!("../detect/fixtures/codex/blocked.txt");

fn write_screens(dir: &Path) {
    for (name, text) in [
        ("screen-idle.txt", CLAUDE_IDLE),
        ("screen-working.txt", CLAUDE_WORKING),
        ("screen-blocked.txt", CLAUDE_BLOCKED),
        ("screen-codex-blocked.txt", CODEX_BLOCKED),
    ] {
        std::fs::write(dir.join(name), text).unwrap();
    }
}

fn write_screen_agent(dir: &Path) {
    write_screens(dir);
    write_script(
        dir,
        "claude",
        "@echo off\nchcp 65001 >nul\ncls\ntype \"%~dp0screen-idle.txt\"\nset /p line=\ncls\ntype \"%~dp0screen-working.txt\"\nset /p line=\ncls\ntype \"%~dp0screen-blocked.txt\"\nset /p line=\necho ESC]7501;state=workingESC\\\nset /p line=\necho ESC]7501;state=clearESC\\\nset /p line=\ncls\ntype \"%~dp0screen-idle.txt\"\nset /p line=\n",
        "#!/bin/sh\ndir=$(dirname \"$0\")\nshow() { printf '\\033[2J\\033[H'; cat \"$dir/screen-$1.txt\"; echo; }\nshow idle\nread line\nshow working\nread line\nshow blocked\nread line\nprintf '\\033]7501;state=working\\033\\\\'\nread line\nprintf '\\033]7501;state=clear\\033\\\\'\nread line\nshow idle\nread line\n",
    );
}

fn write_blocked_agent(dir: &Path) {
    write_screens(dir);
    write_script(
        dir,
        "codex",
        "@echo off\nchcp 65001 >nul\ncls\ntype \"%~dp0screen-codex-blocked.txt\"\nset /p line=\n",
        "#!/bin/sh\ndir=$(dirname \"$0\")\nprintf '\\033[2J\\033[H'\ncat \"$dir/screen-codex-blocked.txt\"\necho\nread line\n",
    );
}

fn write_titled_agent(dir: &Path) {
    write_screens(dir);
    write_script(
        dir,
        "fakeui",
        "@echo off\nchcp 65001 >nul\ntitle Claude Code\ncls\ntype \"%~dp0screen-idle.txt\"\nset /p line=\ntitle busy with a task\ncls\ntype \"%~dp0screen-working.txt\"\nset /p line=\n",
        "#!/bin/sh\ndir=$(dirname \"$0\")\nprintf '\\033]0;Claude Code\\007\\033[2J\\033[H'\ncat \"$dir/screen-idle.txt\"\necho\nread line\nprintf '\\033]0;busy with a task\\007\\033[2J\\033[H'\ncat \"$dir/screen-working.txt\"\necho\nread line\n",
    );
}

async fn enter(client: &MuxClient, pane: &PaneId) {
    client.input(pane, b"\r").await.unwrap();
}

async fn pane_info(client: &MuxClient, pane: &PaneId) -> PaneInfo {
    match client
        .request(Request::InspectPane {
            target: pane.to_string(),
            session: None,
            since_revision: None,
        })
        .await
        .unwrap()
    {
        Response::Pane(info) => info,
        other => panic!("unexpected response: {other:?}"),
    }
}

async fn pane_activity(client: &MuxClient, pane: &PaneId) -> PaneActivityInfo {
    let Response::PaneActivities(activities) = client
        .request(Request::ListPaneActivities { session: None })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    activities
        .into_iter()
        .find(|activity| activity.id == *pane)
        .unwrap()
}

async fn explain(client: &MuxClient, target: &str) -> AgentExplanation {
    match client
        .request(Request::Agent(AgentRequest::Explain {
            target: target.into(),
        }))
        .await
        .unwrap()
    {
        Response::Agent(AgentResponse::Explanation(explanation)) => *explanation,
        other => panic!("unexpected response: {other:?}"),
    }
}

async fn manifests(client: &MuxClient, reload: bool) -> ManifestReport {
    let request = if reload {
        AgentRequest::ReloadManifests
    } else {
        AgentRequest::Manifests
    };
    match client.request(Request::Agent(request)).await.unwrap() {
        Response::Agent(AgentResponse::Manifests(report)) => report,
        other => panic!("unexpected response: {other:?}"),
    }
}

fn detect_records(records: &[ProgramStatusRecord]) -> Vec<(&str, ProgramState, Option<&str>)> {
    records
        .iter()
        .map(|record| (record.id.as_str(), record.state, record.app.as_deref()))
        .collect()
}

#[tokio::test]
async fn screen_detection_drives_state_without_program_status() {
    let (temp, client) = server_client().await;
    write_screen_agent(temp.path());
    let caller = new_shell(&client, temp.path(), "caller").await;
    let worker = new_shell(&client, temp.path(), "worker").await;

    assert_eq!(pane_info(&client, &worker).await.agent_name, None);
    let started = start(&client, "claude", &worker, Some(20_000), Some(&caller))
        .await
        .unwrap();
    assert_eq!(started.state, AgentState::Idle);
    assert_eq!(started.kind.as_deref(), Some("claude"));
    assert_eq!(started.app.as_deref(), Some("claude"));

    let info = pane_info(&client, &worker).await;
    assert_eq!(info.agent_name.as_deref(), Some("worker"));
    assert_eq!(info.activity, PaneActivity::Idle);
    assert_eq!(
        detect_records(&info.program_records),
        [(DETECT_RECORD_ID, ProgramState::Idle, Some("claude"))]
    );
    assert_eq!(pane_info(&client, &caller).await.agent_name, None);
    let idle = explain(&client, "worker").await;
    assert_eq!(idle.source, StateSource::Screen);
    assert_eq!(idle.detection.agent.as_deref(), Some("claude"));
    assert_eq!(
        idle.detection.explanation.matched_rule_id(),
        Some("prompt_footer")
    );

    enter(&client, &worker).await;
    let working = wait_for_state(&client, &worker, AgentState::Working).await;
    assert_eq!(working.blocked_kind, None);
    assert_eq!(
        pane_activity(&client, &worker).await.activity,
        PaneActivity::Working
    );
    assert_eq!(
        explain(&client, "worker")
            .await
            .detection
            .explanation
            .matched_rule_id(),
        Some("interrupt_hint")
    );

    let waiter = {
        let client = Arc::clone(&client);
        tokio::spawn(async move {
            agent(
                &client,
                AgentRequest::Wait {
                    target: "worker".into(),
                    until: vec![AgentState::Blocked],
                    timeout_ms: Some(20_000),
                },
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!waiter.is_finished(), "wait returned while working");
    enter(&client, &worker).await;
    let blocked = waiter.await.unwrap().unwrap();
    assert_eq!(blocked.state, AgentState::Blocked);
    assert_eq!(blocked.blocked_kind, Some(ProgramBlockedKind::Permission));
    let activity = pane_activity(&client, &worker).await;
    assert_eq!(activity.activity, PaneActivity::WaitingForApproval);
    assert_eq!(activity.agent_name.as_deref(), Some("worker"));
    assert_eq!(
        detect_records(&activity.program_records),
        [(DETECT_RECORD_ID, ProgramState::Blocked, Some("claude"))]
    );
    let explained = explain(&client, "worker").await;
    assert_eq!(explained.agent.state, AgentState::Blocked);
    assert_eq!(explained.source, StateSource::Screen);
    assert_eq!(
        explained.detection.explanation.matched_rule_id(),
        Some("permission_prompt")
    );
    let text = explained.render_text(false);
    assert!(text.contains("matched rule: permission_prompt"), "{text}");
    let refused = prompt(&client, "worker", "nothing", false, Vec::new())
        .await
        .unwrap_err();
    assert!(refused.starts_with("agent_blocked"), "{refused}");
    let report = format!(
        "<hl-agent from=\"worker\" pane=\"{worker}\" state=\"blocked\" kind=\"permission\"/>"
    );
    wait_for_capture(&client, &caller, "blocked report did not arrive", |text| {
        text.contains(&report)
    })
    .await;

    enter(&client, &worker).await;
    let reported = wait_for_state(&client, &worker, AgentState::Working).await;
    assert_eq!(reported.blocked_kind, None);
    let info = pane_info(&client, &worker).await;
    assert_eq!(info.activity, PaneActivity::Working);
    assert_eq!(
        detect_records(&info.program_records),
        [("", ProgramState::Working, None)]
    );
    let overridden = explain(&client, "worker").await;
    assert_eq!(overridden.source, StateSource::Reported);
    assert_eq!(overridden.agent.state, AgentState::Working);
    assert_eq!(
        overridden.detection.explanation.state,
        DetectedState::Blocked(Some(ProgramBlockedKind::Permission))
    );

    enter(&client, &worker).await;
    let resumed = wait_for_state(&client, &worker, AgentState::Blocked).await;
    assert_eq!(resumed.blocked_kind, Some(ProgramBlockedKind::Permission));
    assert_eq!(explain(&client, "worker").await.source, StateSource::Screen);

    enter(&client, &worker).await;
    let done = wait_for_state(&client, &worker, AgentState::Done).await;
    assert_eq!(done.name.as_deref(), Some("worker"));
    assert_eq!(
        pane_info(&client, &worker).await.activity,
        PaneActivity::Done
    );

    rename(&client, "worker", None).await.unwrap();
    let cleared = pane_info(&client, &worker).await;
    assert_eq!(cleared.agent_name, None);
    assert_eq!(
        detect_records(&cleared.program_records),
        [(DETECT_RECORD_ID, ProgramState::Idle, Some("claude"))]
    );
}

#[tokio::test]
async fn start_fails_when_the_screen_shows_a_blocking_prompt() {
    let (temp, client) = server_client().await;
    write_blocked_agent(temp.path());
    let worker = new_shell(&client, temp.path(), "worker").await;
    let began = Instant::now();
    let error = start(&client, "codex", &worker, Some(20_000), None)
        .await
        .unwrap_err();
    assert!(error.starts_with("agent_not_ready"), "{error}");
    assert!(began.elapsed() < Duration::from_secs(15));
    let blocked = get(&client, "worker").await.unwrap();
    assert_eq!(blocked.state, AgentState::Blocked);
    assert_eq!(blocked.app.as_deref(), Some("codex"));
}

#[tokio::test]
async fn override_manifest_shadows_builtin_after_reload() {
    let (temp, client) = server_client().await;
    write_screen_agent(temp.path());
    let worker = new_shell(&client, temp.path(), "worker").await;
    start(&client, "claude", &worker, Some(20_000), None)
        .await
        .unwrap();
    wait_for_state(&client, &worker, AgentState::Idle).await;

    let before = manifests(&client, false).await;
    let dir = temp.path().join("mux").join(OVERRIDE_DIR_NAME);
    assert_eq!(Path::new(&before.override_dir), dir);
    assert!(before.warnings.is_empty(), "{:?}", before.warnings);
    let builtin = before
        .agents
        .iter()
        .find(|entry| entry.agent == "claude")
        .unwrap();
    assert_eq!(builtin.source, ManifestSource::Builtin);

    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("claude.json"),
        r#"{"agent":"claude","version":99,"rules":[{"id":"custom_busy","state":"working","region":"bottom","matcher":{"contains":"? for shortcuts"}}]}"#,
    )
    .unwrap();
    std::fs::write(dir.join("codex.json"), "{not json").unwrap();
    assert_eq!(
        get(&client, "worker").await.unwrap().state,
        AgentState::Idle
    );

    let after = manifests(&client, true).await;
    let shadow = after
        .agents
        .iter()
        .find(|entry| entry.agent == "claude")
        .unwrap();
    assert!(matches!(shadow.source, ManifestSource::File(_)));
    assert_eq!(shadow.version, 99);
    assert_eq!(shadow.shadowed_builtin_version, Some(builtin.version));
    assert_eq!(after.warnings.len(), 1, "{:?}", after.warnings);
    assert_eq!(after.warnings[0].agent.as_deref(), Some("codex"));
    assert_eq!(after, manifests(&client, false).await);

    assert_eq!(
        get(&client, "worker").await.unwrap().state,
        AgentState::Working
    );
    let explained = explain(&client, "worker").await;
    assert_eq!(
        explained.detection.explanation.matched_rule_id(),
        Some("custom_busy")
    );
    assert!(
        explained
            .detection
            .explanation
            .has_reason("local_override_shadows_builtin")
    );

    std::fs::remove_file(dir.join("claude.json")).unwrap();
    manifests(&client, true).await;
    let restored = wait_for_state(&client, &worker, AgentState::Done).await;
    assert_eq!(restored.app.as_deref(), Some("claude"));
}

#[tokio::test]
async fn title_identifies_an_unnamed_agent_and_shells_stay_undetected() {
    let (temp, client) = server_client().await;
    write_titled_agent(temp.path());
    let shell = new_shell(&client, temp.path(), "shell").await;
    let pane = new_shell(&client, temp.path(), "titled").await;
    client.input(&pane, b"fakeui\r").await.unwrap();

    // A quiet shell counts as idle too, so this first waits for the agent's title.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let info = pane_info(&client, &pane).await;
        if !info.program_records.is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the title named no agent: {:?}",
            info.title
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let idle = wait_for_state(&client, &pane, AgentState::Idle).await;
    assert_eq!(idle.name, None);
    assert_eq!(idle.kind, None);
    assert_eq!(idle.app.as_deref(), Some("claude"));
    let listed = agents(&client).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].pane, pane);

    enter(&client, &pane).await;
    let working = wait_for_state(&client, &pane, AgentState::Working).await;
    assert_eq!(working.app.as_deref(), Some("claude"));

    client
        .input(&shell, b"echo esc to interrupt\r")
        .await
        .unwrap();
    wait_for_capture(&client, &shell, "echo did not run", |text| {
        text.lines().any(|line| line.trim() == "esc to interrupt")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let plain = pane_info(&client, &shell).await;
    assert!(plain.program_records.is_empty(), "{plain:?}");
    assert_eq!(plain.activity, PaneActivity::Running);
    let unidentified = explain(&client, shell.as_str()).await;
    assert_eq!(unidentified.detection.agent, None);
    assert_eq!(unidentified.source, StateSource::OutputTiming);
    assert!(unidentified.detection.explanation.has_reason("no_manifest"));
}

fn write_cycle_agent(dir: &Path) {
    write_screens(dir);
    write_script(
        dir,
        "claude",
        "@echo off\nchcp 65001 >nul\ncls\ntype \"%~dp0screen-idle.txt\"\nset /p line=\ncls\ntype \"%~dp0screen-working.txt\"\nset /p line=\ncls\ntype \"%~dp0screen-idle.txt\"\nset /p line=\ncls\ntype \"%~dp0screen-working.txt\"\nset /p line=\ncls\ntype \"%~dp0screen-idle.txt\"\nset /p line=\n",
        "#!/bin/sh\ndir=$(dirname \"$0\")\nshow() { printf '\\033[2J\\033[H'; cat \"$dir/screen-$1.txt\"; echo; }\nshow idle\nread line\nshow working\nread line\nshow idle\nread line\nshow working\nread line\nshow idle\nread line\n",
    );
}

async fn focus_request(client: &MuxClient, pane: &PaneId) {
    let session = pane_info(client, pane).await.session;
    client
        .request(Request::Focus {
            session: Some(session.to_string()),
            target: pane.to_string(),
        })
        .await
        .unwrap();
}

async fn agent_focus(client: &MuxClient, target: &str) -> AgentInfo {
    agent(
        client,
        AgentRequest::Focus {
            target: target.into(),
        },
    )
    .await
    .unwrap()
}

async fn wait_times_out(client: &MuxClient, target: &str, until: AgentState) {
    let error = agent(
        client,
        AgentRequest::Wait {
            target: target.into(),
            until: vec![until],
            timeout_ms: Some(300),
        },
    )
    .await
    .unwrap_err();
    assert!(error.starts_with("timeout"), "{error}");
}

async fn wait_default(client: &MuxClient, target: &str) -> AgentInfo {
    agent(
        client,
        AgentRequest::Wait {
            target: target.into(),
            until: Vec::new(),
            timeout_ms: Some(20_000),
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn detected_completion_is_done_until_the_pane_is_focused() {
    let (temp, client) = server_client().await;
    write_cycle_agent(temp.path());
    let caller = new_shell(&client, temp.path(), "caller").await;
    let worker = new_shell(&client, temp.path(), "worker").await;

    let started = start(&client, "claude", &worker, Some(20_000), Some(&caller))
        .await
        .unwrap();
    assert_eq!(started.state, AgentState::Idle);
    assert_eq!(
        pane_info(&client, &worker).await.activity,
        PaneActivity::Idle
    );

    enter(&client, &worker).await;
    wait_for_state(&client, &worker, AgentState::Working).await;
    enter(&client, &worker).await;
    let done = wait_default(&client, "worker").await;
    assert_eq!(done.state, AgentState::Done);
    assert_eq!(
        pane_info(&client, &worker).await.activity,
        PaneActivity::Done
    );
    assert_eq!(
        pane_activity(&client, &worker).await.activity,
        PaneActivity::Done
    );
    wait_times_out(&client, "worker", AgentState::Idle).await;
    let report = format!("<hl-agent from=\"worker\" pane=\"{worker}\" state=\"done\"/>");
    wait_for_capture(&client, &caller, "done report did not arrive", |text| {
        text.contains(&report)
    })
    .await;

    capture(&client, &worker).await;
    let listed = agents(&client).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].state, AgentState::Done);

    focus_request(&client, &worker).await;
    let seen = get(&client, "worker").await.unwrap();
    assert_eq!(seen.state, AgentState::Idle);
    assert_eq!(
        pane_info(&client, &worker).await.activity,
        PaneActivity::Idle
    );
    wait_for_state(&client, &worker, AgentState::Idle).await;

    enter(&client, &worker).await;
    wait_for_state(&client, &worker, AgentState::Working).await;
    enter(&client, &worker).await;
    wait_for_state(&client, &worker, AgentState::Done).await;
    focus_request(&client, &caller).await;
    assert_eq!(
        get(&client, "worker").await.unwrap().state,
        AgentState::Done
    );
    let focused = agent_focus(&client, "worker").await;
    assert_eq!(focused.pane, worker);
    assert_eq!(focused.state, AgentState::Idle);
    let json = serde_json::to_value(&focused).unwrap();
    assert_eq!(json["name"], "worker");
    assert_eq!(json["state"], "idle");

    let Response::Windows(windows) = client
        .request(Request::ListWindows {
            session: Some(focused.session.to_string()),
            since_revision: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(windows[0].focused_pane.as_ref(), Some(&worker));
}

#[tokio::test]
async fn reported_completion_follows_the_seen_rule() {
    let (temp, client) = server_client().await;
    write_status_script(temp.path());
    let pane = new_shell(&client, temp.path(), "osc").await;

    report_state(&client, &pane, "working").await;
    wait_for_state(&client, &pane, AgentState::Working).await;
    report_state(&client, &pane, "done").await;
    wait_for_state(&client, &pane, AgentState::Done).await;
    let seen = agent_focus(&client, pane.as_str()).await;
    assert_eq!(seen.state, AgentState::Idle);
    assert_eq!(pane_info(&client, &pane).await.activity, PaneActivity::Idle);

    report_state(&client, &pane, "working").await;
    wait_for_state(&client, &pane, AgentState::Working).await;
    report_state(&client, &pane, "idle").await;
    let done = wait_default(&client, pane.as_str()).await;
    assert_eq!(done.state, AgentState::Done);
    wait_times_out(&client, pane.as_str(), AgentState::Idle).await;
    focus_request(&client, &pane).await;
    wait_for_state(&client, &pane, AgentState::Idle).await;

    report_state(&client, &pane, "blocked:kind=question").await;
    wait_for_state(&client, &pane, AgentState::Blocked).await;
    report_state(&client, &pane, "idle").await;
    wait_for_state(&client, &pane, AgentState::Done).await;
    report_state(&client, &pane, "working").await;
    wait_for_state(&client, &pane, AgentState::Working).await;
    focus_request(&client, &pane).await;
    report_state(&client, &pane, "idle").await;
    wait_for_state(&client, &pane, AgentState::Done).await;
}

async fn server_client_with_idle_timeout(idle: Duration) -> (TempDir, Arc<MuxClient>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("mux");
    tokio::spawn(hl_mux::server::run_server_with_idle_timeout(
        root.clone(),
        200,
        Default::default(),
        idle,
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            return (temp, Arc::new(client));
        }
        assert!(Instant::now() < deadline, "server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn output_timing_completion_applies_to_named_panes_only() {
    let (temp, client) = server_client_with_idle_timeout(Duration::from_millis(700)).await;
    let named = new_shell(&client, temp.path(), "named").await;
    let plain = new_shell(&client, temp.path(), "plain").await;
    rename(&client, named.as_str(), Some("helper"))
        .await
        .unwrap();
    for pane in [&named, &plain] {
        client.input(pane, b"echo hl-timing\r").await.unwrap();
    }
    let done = wait_for_state(&client, &named, AgentState::Done).await;
    assert_eq!(done.name.as_deref(), Some("helper"));
    wait_for_state(&client, &plain, AgentState::Idle).await;
    // A console can repaint late, which briefly marks a pane as running again.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let activity = (
            pane_info(&client, &plain).await.activity,
            pane_info(&client, &named).await.activity,
        );
        if activity == (PaneActivity::Idle, PaneActivity::Done) {
            break;
        }
        assert_ne!(activity.0, PaneActivity::Done, "unnamed panes never finish");
        assert!(
            Instant::now() < deadline,
            "panes did not settle: {activity:?}"
        );
    }
    assert_eq!(agent_focus(&client, "helper").await.state, AgentState::Idle);
}

async fn connect(root: &Path) -> Arc<MuxClient> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(client) = MuxClient::connect_root(root, false).await {
            return Arc::new(client);
        }
        assert!(Instant::now() < deadline, "server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn new_pane(client: &MuxClient, label: &str, spawn: SpawnRequest) -> PaneId {
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some(label.into()),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    created.pane_ids[0].clone()
}

fn stored_names(root: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(root.join("agents.json")).unwrap();
    let stored: serde_json::Value = serde_json::from_str(&text).unwrap();
    let mut names: Vec<String> = stored
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn names_survive_a_restart_only_in_panes_that_resume_their_command() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("mux");
    let server = tokio::spawn(run_server(root.clone(), 200));
    let client = connect(&root).await;
    let resumed = new_pane(
        &client,
        "resumed",
        SpawnRequest {
            resume: true,
            ..shell_spawn(temp.path())
        },
    )
    .await;
    let plain = new_shell(&client, temp.path(), "plain").await;
    rename(&client, resumed.as_str(), Some("keeper"))
        .await
        .unwrap();
    rename(&client, plain.as_str(), Some("dropped"))
        .await
        .unwrap();
    assert_eq!(stored_names(&root), ["dropped", "keeper"]);

    client.request(Request::ServerStop).await.unwrap();
    drop(client);
    server.await.unwrap().unwrap();
    assert_eq!(stored_names(&root), ["dropped", "keeper"]);

    let server = tokio::spawn(run_server(root.clone(), 200));
    let client = connect(&root).await;
    let kept = get(&client, "keeper").await.unwrap();
    assert_eq!(kept.pane, resumed);
    assert_eq!(
        pane_info(&client, &resumed).await.agent_name.as_deref(),
        Some("keeper")
    );
    let missing = get(&client, "dropped").await.unwrap_err();
    assert!(missing.starts_with("agent_not_found"), "{missing}");
    assert_eq!(agents(&client).await.len(), 1);
    assert_eq!(stored_names(&root), ["keeper"]);

    rename(&client, "keeper", None).await.unwrap();
    assert!(stored_names(&root).is_empty());
    client.request(Request::ServerStop).await.unwrap();
    drop(client);
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn clearing_a_name_keeps_the_report_target() {
    let (temp, client) = server_client().await;
    write_fake_agent(temp.path());
    let caller = new_shell(&client, temp.path(), "caller").await;
    let worker = new_shell(&client, temp.path(), "worker").await;
    start(&client, "pi", &worker, Some(20_000), Some(&caller))
        .await
        .unwrap();

    let cleared = rename(&client, "worker", None).await.unwrap();
    assert_eq!(cleared.name, None);
    assert_eq!(cleared.kind.as_deref(), Some("pi"));
    assert_eq!(cleared.report_to.as_ref(), Some(&caller));
    assert_eq!(pane_info(&client, &worker).await.agent_name, None);
    let missing = get(&client, "worker").await.unwrap_err();
    assert!(missing.starts_with("agent_not_found"), "{missing}");
    rename(&client, caller.as_str(), Some("worker"))
        .await
        .unwrap();

    prompt(
        &client,
        worker.as_str(),
        "do the work",
        true,
        vec![AgentState::Done],
    )
    .await
    .unwrap();
    let done = format!("<hl-agent from=\"\" pane=\"{worker}\" state=\"done\"/>");
    wait_for_capture(&client, &caller, "done report did not arrive", |text| {
        text.contains(&done)
    })
    .await;

    let renamed = rename(&client, worker.as_str(), Some("again"))
        .await
        .unwrap();
    assert_eq!(renamed.name.as_deref(), Some("again"));
    assert_eq!(renamed.report_to.as_ref(), Some(&caller));

    let plain = new_shell(&client, temp.path(), "plain").await;
    rename(&client, plain.as_str(), Some("temp")).await.unwrap();
    rename(&client, "temp", None).await.unwrap();
    let listed = agents(&client).await;
    assert!(listed.iter().all(|agent| agent.pane != plain), "{listed:?}");
}

async fn start_named(
    client: &MuxClient,
    name: &str,
    kind: &str,
    pane: &PaneId,
) -> Result<AgentInfo, String> {
    agent(
        client,
        AgentRequest::Start {
            name: name.into(),
            kind: kind.into(),
            pane: pane.to_string(),
            args: Vec::new(),
            timeout_ms: Some(20_000),
            report_to: None,
        },
    )
    .await
}

#[tokio::test]
async fn start_refuses_busy_panes_and_reports_a_failed_launch() {
    let (temp, client) = server_client().await;
    write_cycle_agent(temp.path());
    let caller = new_shell(&client, temp.path(), "caller").await;
    let worker = new_shell(&client, temp.path(), "worker").await;
    start(&client, "claude", &worker, Some(20_000), Some(&caller))
        .await
        .unwrap();
    rename(&client, "worker", None).await.unwrap();
    let occupied = start_named(&client, "second", "claude", &worker)
        .await
        .unwrap_err();
    assert!(occupied.starts_with("agent_pane_busy"), "{occupied}");
    assert!(occupied.contains("claude"), "{occupied}");

    let noisy = new_shell(&client, temp.path(), "noisy").await;
    let spam: &[u8] = if cfg!(windows) {
        b"for /l %i in (1,1,2000000) do @echo hl-noise\r"
    } else {
        b"while :; do echo hl-noise; done\r"
    };
    client.input(&noisy, spam).await.unwrap();
    wait_for_capture(&client, &noisy, "loop did not start", |text| {
        text.lines()
            .filter(|line| line.trim() == "hl-noise")
            .count()
            > 3
    })
    .await;
    let began = Instant::now();
    let busy = start_named(&client, "noisy", "pi", &noisy)
        .await
        .unwrap_err();
    assert!(busy.starts_with("agent_pane_busy"), "{busy}");
    assert!(began.elapsed() >= Duration::from_millis(2_500));
    assert!(get(&client, "noisy").await.is_err());
    assert!(!capture(&client, &noisy).await.contains("pi\n"));
    client.input(&noisy, b"\x03").await.unwrap();

    let empty = new_shell(&client, temp.path(), "empty").await;
    let began = Instant::now();
    let failed = start_named(&client, "ghost", "hermes", &empty)
        .await
        .unwrap_err();
    assert!(failed.starts_with("agent_not_ready"), "{failed}");
    assert!(failed.contains("hermes"), "{failed}");
    assert!(began.elapsed() < Duration::from_secs(15));
    let missing = get(&client, "ghost").await.unwrap_err();
    assert!(missing.starts_with("agent_not_found"), "{missing}");
    assert_eq!(pane_info(&client, &empty).await.agent_name, None);
}

async fn read_agent(
    client: &MuxClient,
    target: &str,
    source: ReadSource,
    lines: Option<usize>,
    ansi: bool,
) -> String {
    match client
        .request(Request::Agent(AgentRequest::Read {
            target: target.into(),
            source,
            lines,
            ansi,
        }))
        .await
        .unwrap()
    {
        Response::Agent(AgentResponse::Text(text)) => text,
        other => panic!("unexpected response: {other:?}"),
    }
}

async fn pane_helper(client: &MuxClient, request: AgentRequest) -> Result<PaneReply, String> {
    match client.request(Request::Agent(request)).await {
        Ok(Response::Agent(AgentResponse::Pane(reply))) => Ok(reply),
        Ok(other) => panic!("unexpected response: {other:?}"),
        Err(error) => Err(error.to_string()),
    }
}

fn computed_echo(prefix: &str) -> (String, String) {
    if cfg!(windows) {
        (
            format!("echo {prefix}-%OS%"),
            format!("{prefix}-{}", std::env::var("OS").unwrap()),
        )
    } else {
        (format!("echo {prefix}-$((40+2))"), format!("{prefix}-42"))
    }
}

#[tokio::test]
async fn pane_helpers_type_text_and_wait_for_output() {
    let (temp, client) = server_client().await;
    let pane = new_shell(&client, temp.path(), "helpers").await;

    let (command, printed) = computed_echo("hl-run");
    let ran = pane_helper(
        &client,
        AgentRequest::PaneRun {
            pane: pane.to_string(),
            command,
        },
    )
    .await
    .unwrap();
    assert_eq!(ran.pane, pane);
    assert_eq!(serde_json::to_value(&ran).unwrap()["pane"], pane.as_str());
    let wait = |text: &str, timeout_ms: Option<u64>| AgentRequest::PaneWaitOutput {
        pane: pane.to_string(),
        text: text.into(),
        lines: None,
        timeout_ms,
    };
    let matched = pane_helper(&client, wait(&printed, Some(20_000)))
        .await
        .unwrap();
    assert_eq!(matched.line.as_deref(), Some(printed.as_str()));
    let began = Instant::now();
    let again = pane_helper(&client, wait(&printed, None)).await.unwrap();
    assert_eq!(again, matched);
    assert!(began.elapsed() < Duration::from_secs(2));

    let (command, late) = computed_echo("hl-late");
    let waiter = {
        let client = Arc::clone(&client);
        let request = wait(&late, Some(20_000));
        tokio::spawn(async move { pane_helper(&client, request).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiter.is_finished(), "wait-output returned early");
    pane_helper(
        &client,
        AgentRequest::PaneSendText {
            pane: pane.to_string(),
            text: command.clone(),
        },
    )
    .await
    .unwrap();
    wait_for_capture(&client, &pane, "text was not typed", |text| {
        text.contains(&command)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiter.is_finished(), "send-text must not press Enter");
    enter(&client, &pane).await;
    let late_match = waiter.await.unwrap().unwrap();
    assert_eq!(late_match.line.as_deref(), Some(late.as_str()));

    let began = Instant::now();
    let timed_out = pane_helper(&client, wait("hl-never-printed", Some(400)))
        .await
        .unwrap_err();
    assert!(timed_out.starts_with("timeout"), "{timed_out}");
    assert!(began.elapsed() >= Duration::from_millis(400));
    let narrow = pane_helper(
        &client,
        AgentRequest::PaneWaitOutput {
            pane: pane.to_string(),
            text: printed.clone(),
            lines: Some(1),
            timeout_ms: Some(300),
        },
    )
    .await
    .unwrap_err();
    assert!(narrow.starts_with("timeout"), "{narrow}");
    let empty = pane_helper(&client, wait("", None)).await.unwrap_err();
    assert!(empty.starts_with("invalid_request"), "{empty}");
    let missing = pane_helper(
        &client,
        AgentRequest::PaneRun {
            pane: "no-such-pane".into(),
            command: "echo".into(),
        },
    )
    .await
    .unwrap_err();
    assert!(missing.starts_with("pane_not_found"), "{missing}");

    let closing = {
        let client = Arc::clone(&client);
        let request = wait("hl-never-printed", Some(20_000));
        tokio::spawn(async move { pane_helper(&client, request).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    client
        .request(Request::ClosePanes {
            targets: vec![pane.to_string()],
            session: None,
        })
        .await
        .unwrap();
    let ended = closing.await.unwrap().unwrap_err();
    assert!(
        ended.starts_with("agent_exited") || ended.starts_with("pane_not_found"),
        "{ended}"
    );
}

#[tokio::test]
async fn read_sources_return_text_and_do_not_mark_seen() {
    let (temp, client) = server_client().await;
    write_status_script(temp.path());
    let pane = new_shell(&client, temp.path(), "read").await;
    rename(&client, pane.as_str(), Some("reader"))
        .await
        .unwrap();
    for index in 0..20 {
        client
            .input(&pane, format!("echo hl-row-{index}\r").as_bytes())
            .await
            .unwrap();
    }
    wait_for_capture(&client, &pane, "rows were not printed", |text| {
        text.lines().any(|line| line.trim() == "hl-row-19")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let recent = read_agent(&client, "reader", ReadSource::Recent, None, false).await;
    assert!(recent.lines().count() <= 80, "{recent}");
    assert!(recent.lines().any(|line| line == "hl-row-0"), "{recent}");
    assert!(recent.lines().any(|line| line == "hl-row-19"), "{recent}");
    let tail = read_agent(
        &client,
        "reader",
        ReadSource::RecentUnwrapped,
        Some(4),
        false,
    )
    .await;
    assert_eq!(tail.lines().count(), 4, "{tail}");
    assert!(tail.contains("hl-row-19"), "{tail}");
    assert!(!tail.contains("hl-row-10"), "{tail}");

    let visible = read_agent(&client, pane.as_str(), ReadSource::Visible, None, false).await;
    assert!(visible.lines().count() <= 24, "{visible}");
    assert!(visible.contains("hl-row-19"), "{visible}");
    assert!(!visible.lines().any(|line| line == "hl-row-0"), "{visible}");
    let last = read_agent(&client, "reader", ReadSource::Visible, Some(2), false).await;
    assert_eq!(last.lines().count(), 2, "{last}");
    let styled = read_agent(&client, "reader", ReadSource::Visible, None, true).await;
    assert!(styled.contains("hl-row-19"), "{styled:?}");

    let detection = read_agent(&client, "reader", ReadSource::Detection, None, true).await;
    assert!(!detection.contains('\x1b'), "{detection:?}");
    assert!(detection.contains("hl-row-19"), "{detection}");
    assert_eq!(
        detection.lines().count(),
        explain(&client, "reader")
            .await
            .detection
            .explanation
            .snapshot_lines
    );

    report_state(&client, &pane, "working").await;
    wait_for_state(&client, &pane, AgentState::Working).await;
    report_state(&client, &pane, "done").await;
    wait_for_state(&client, &pane, AgentState::Done).await;
    for source in [
        ReadSource::Visible,
        ReadSource::Recent,
        ReadSource::RecentUnwrapped,
        ReadSource::Detection,
    ] {
        read_agent(&client, "reader", source, None, false).await;
    }
    assert_eq!(
        get(&client, "reader").await.unwrap().state,
        AgentState::Done
    );
}
