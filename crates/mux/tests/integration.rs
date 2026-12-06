use hl_mux::client::MuxClient;
use hl_mux::server::{run_server, run_server_with_webhook};
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

fn shell_spawn() -> SpawnRequest {
    SpawnRequest {
        argv: vec!["/bin/bash".into()],
        cwd: None,
        keep_open: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: None,
    }
}

async fn server_client() -> (TempDir, MuxClient) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server(root.clone(), 100));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            return (temp, client);
        }
        assert!(Instant::now() < deadline, "server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn session_split_input_capture_resize_and_close() {
    let (_temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("it".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let Response::CreatedPane(split) = client
        .request(Request::CreatePane {
            session: Some(session.clone()),
            window: None,
            anchor: None,
            direction: Some(hl_mux::model::SplitDirection::Right),
            ratio: 50,
            new_window: false,
            focus: true,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let first = created.pane_ids[0].to_string();
    let second = split.pane_ids[0].to_string();
    client
        .request(Request::Input {
            pane: first.clone(),
            session: Some(session.clone()),
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"echo mux-integration-ok\n",
            ),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let capture = loop {
        let Response::Capture(capture) = client
            .request(Request::Capture {
                pane: Some(first.clone()),
                session: Some(session.clone()),
                window: None,
                format: hl_mux::model::CaptureFormat::Text,
                trim: true,
                unwrap: false,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let bytes = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            &capture.bytes_base64,
        )
        .unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("mux-integration-ok") {
            break text.into_owned();
        }
        assert!(
            Instant::now() < deadline,
            "capture did not contain shell output: {text}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(capture.contains("echo mux-integration-ok"));

    let Response::Panes(panes) = client
        .request(Request::ListPanes {
            session: Some(session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(panes.len(), 2);
    assert!(panes.iter().all(|pane| pane.cols <= 40));

    client
        .request(Request::AttachResize {
            session: session.clone(),
            rows: 30,
            cols: 100,
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Response::Panes(panes) = client
            .request(Request::ListPanes {
                session: Some(session.clone()),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        if panes.iter().all(|pane| pane.rows == 30) {
            break;
        }
        assert!(Instant::now() < deadline, "panes did not resize");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    client
        .request(Request::ClosePanes {
            targets: vec![second],
            session: Some(session.clone()),
        })
        .await
        .unwrap();
    let Response::Panes(panes) = client
        .request(Request::ListPanes {
            session: Some(session.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(panes.len(), 1);
    assert_eq!(panes[0].cols, 100);
    assert_eq!(panes[0].rows, 30);
}

#[tokio::test]
async fn wait_reports_command_exit_status() {
    let (_temp, client) = server_client().await;
    let spawn = SpawnRequest {
        argv: vec!["/bin/bash".into(), "-lc".into(), "exit 23".into()],
        cwd: None,
        keep_open: false,
        shell: None,
        shell_none: true,
        interactive: false,
        env: Vec::new(),
        label: Some("waiter".into()),
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("wait".into()),
            window_label: None,
            spawn,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let Response::Wait(result) = client
        .request(Request::Wait {
            target: "waiter".into(),
            session: Some(created.session_id.to_string()),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(result.exit_status, Some(23));
    assert!(!result.timed_out);
}

#[tokio::test]
async fn server_automation_runs_for_matching_events() {
    let (temp, client) = server_client().await;
    let output = temp.path().join("automation.out");
    let script = format!(
        "printf '%s:%s' \"$HL_MUX_EVENT_KIND\" \"$HL_MUX_SESSION\" > '{}'",
        output.display()
    );
    let Response::Automation(automation) = client
        .request(Request::AutomationAdd {
            name: "write-event".into(),
            event: "session_created".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: None,
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec!["/bin/sh".into(), "-c".into(), script],
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(automation.name, "write-event");

    client
        .request(Request::NewSession {
            label: Some("automation-target".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(text) = std::fs::read_to_string(&output)
            && text.starts_with("session_created:session:")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automation did not write its output"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Automations(automations) =
            client.request(Request::AutomationList).await.unwrap()
        else {
            panic!("unexpected response");
        };
        let automation = automations
            .iter()
            .find(|automation| automation.name == "write-event");
        if let Some(automation) = automation
            && automation.runs == 1
            && automation.last_exit_status == Some(0)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automation stats did not update: {automations:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    client
        .request(Request::AutomationRemove {
            targets: vec!["write-event".into()],
        })
        .await
        .unwrap();
    let Response::Automations(automations) = client.request(Request::AutomationList).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(automations.is_empty());
}

#[tokio::test]
async fn automations_survive_server_restart() {
    let (temp, client) = server_client().await;
    let root = temp.path().to_path_buf();
    client
        .request(Request::AutomationAdd {
            name: "persistent".into(),
            event: "pane_exited".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: None,
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec!["/bin/sh".into(), "-c".into(), ":".into()],
        })
        .await
        .unwrap();
    assert!(root.join("automations.json").is_file());
    client.request(Request::ServerStop).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while root.join("server.json").exists() {
        assert!(Instant::now() < deadline, "server did not stop");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    tokio::spawn(run_server(root.clone(), 100));
    let deadline = Instant::now() + Duration::from_secs(5);
    let restarted = loop {
        if let Ok(client) = MuxClient::connect_root(&root, false).await {
            break client;
        }
        assert!(Instant::now() < deadline, "server did not restart");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::Automations(automations) =
        restarted.request(Request::AutomationList).await.unwrap()
    else {
        panic!("unexpected response");
    };
    assert!(
        automations
            .iter()
            .any(|automation| automation.name == "persistent"
                && automation.event == "pane_exited"
                && automation.command.ends_with(&[":".into()]))
    );
}

#[tokio::test]
async fn scheduled_automation_runs_without_an_event() {
    let (temp, client) = server_client().await;
    let output = temp.path().join("scheduled-automation.out");
    let script = format!("printf run >> '{}'", output.display());
    let Response::Automation(automation) = client
        .request(Request::AutomationAdd {
            name: "scheduled".into(),
            event: "automation_scheduled".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: Some(1),
            timeout_secs: None,
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec!["/bin/sh".into(), "-c".into(), script],
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    assert_eq!(automation.every_secs, Some(1));

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if output.is_file() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "scheduled automation did not write its output"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Automations(automations) =
            client.request(Request::AutomationList).await.unwrap()
        else {
            panic!("unexpected response");
        };
        if automations.iter().any(|automation| {
            automation.name == "scheduled"
                && automation.every_secs == Some(1)
                && automation.runs > 0
                && automation.last_exit_status == Some(0)
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "scheduled automation stats did not update: {automations:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn automation_can_be_triggered_manually() {
    let (temp, client) = server_client().await;
    let output = temp.path().join("manual-automation.out");
    let script = format!(
        "printf '%s' \"$HL_MUX_EVENT_KIND\" > '{}'",
        output.display()
    );
    client
        .request(Request::AutomationAdd {
            name: "manual".into(),
            event: "never_matches".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: None,
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec!["/bin/sh".into(), "-c".into(), script],
        })
        .await
        .unwrap();
    client
        .request(Request::AutomationTrigger {
            targets: vec!["manual".into()],
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if std::fs::read_to_string(&output).ok().as_deref() == Some("automation_triggered") {
            break;
        }
        assert!(Instant::now() < deadline, "manual automation did not run");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn no_overlap_automation_skips_concurrent_runs() {
    let (temp, client) = server_client().await;
    let output = temp.path().join("no-overlap.out");
    let script = format!("echo run >> '{}'; sleep 1", output.display());
    client
        .request(Request::AutomationAdd {
            name: "exclusive".into(),
            event: "never_matches".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: true,
            every_secs: None,
            timeout_secs: None,
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec!["/bin/sh".into(), "-c".into(), script],
        })
        .await
        .unwrap();
    for _ in 0..2 {
        client
            .request(Request::AutomationTrigger {
                targets: vec!["exclusive".into()],
            })
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(1400)).await;
    let text = std::fs::read_to_string(&output).unwrap_or_default();
    assert_eq!(text.lines().count(), 1, "unexpected runs: {text}");
}

#[tokio::test]
async fn automation_timeout_stops_runaway_command() {
    let (_temp, client) = server_client().await;
    client
        .request(Request::AutomationAdd {
            name: "timeout".into(),
            event: "never_matches".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: Some(1),
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec!["sleep".into(), "30".into()],
        })
        .await
        .unwrap();
    client
        .request(Request::AutomationTrigger {
            targets: vec!["timeout".into()],
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Automations(automations) =
            client.request(Request::AutomationList).await.unwrap()
        else {
            panic!("unexpected automation list response");
        };
        let automation = automations
            .iter()
            .find(|automation| automation.name == "timeout")
            .expect("timeout automation");
        if automation
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("timed out after 1s"))
        {
            assert_eq!(automation.last_exit_status, None);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automation did not time out: {automation:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn automation_timeout_kills_process_group_children() {
    let (temp, client) = server_client().await;
    let pid_file = temp.path().join("automation-child.pid");
    let script = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());
    client
        .request(Request::AutomationAdd {
            name: "timeout-group".into(),
            event: "never_matches".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: Some(1),
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec!["/bin/sh".into(), "-c".into(), script],
        })
        .await
        .unwrap();
    client
        .request(Request::AutomationTrigger {
            targets: vec!["timeout-group".into()],
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Automations(automations) =
            client.request(Request::AutomationList).await.unwrap()
        else {
            panic!("unexpected automation list response");
        };
        if automations
            .iter()
            .any(|automation| automation.name == "timeout-group" && automation.last_error.is_some())
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "process-group automation did not time out"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pid = std::fs::read_to_string(pid_file).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let status = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", pid.trim()])
            .output()
            .unwrap();
        let state = String::from_utf8_lossy(&status.stdout);
        if !status.status.success() || state.trim().is_empty() || state.trim().starts_with('Z') {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automation child process is still alive: {state:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn automation_retries_failed_commands() {
    let (temp, client) = server_client().await;
    let attempts_file = temp.path().join("retry-attempts");
    let script = format!(
        "count=$(cat '{}' 2>/dev/null || echo 0); count=$((count + 1)); echo \"$count\" > '{}'; test \"$count\" -ge 2",
        attempts_file.display(),
        attempts_file.display()
    );
    client
        .request(Request::AutomationAdd {
            name: "retry".into(),
            event: "never_matches".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: None,
            retries: 2,
            retry_delay_secs: Some(0),
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec!["/bin/sh".into(), "-c".into(), script],
        })
        .await
        .unwrap();
    client
        .request(Request::AutomationTrigger {
            targets: vec!["retry".into()],
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Automations(automations) =
            client.request(Request::AutomationList).await.unwrap()
        else {
            panic!("unexpected automation list response");
        };
        let automation = automations
            .iter()
            .find(|automation| automation.name == "retry")
            .expect("retry automation");
        let file_attempts = std::fs::read_to_string(&attempts_file)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok());
        if file_attempts == Some(2)
            && automation.last_attempts == 2
            && automation.last_exit_status == Some(0)
            && automation.success_count == 1
            && automation.failure_count == 0
            && automation.last_duration_ms.is_some()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automation did not retry successfully: {automation:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn automation_captures_stdout_and_stderr() {
    let (_temp, client) = server_client().await;
    client
        .request(Request::AutomationAdd {
            name: "capture".into(),
            event: "never_matches".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: None,
            retries: 0,
            retry_delay_secs: None,
            capture_output: true,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf stdout; printf stderr >&2".into(),
            ],
        })
        .await
        .unwrap();
    client
        .request(Request::AutomationTrigger {
            targets: vec!["capture".into()],
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Automations(automations) =
            client.request(Request::AutomationList).await.unwrap()
        else {
            panic!("unexpected automation list response");
        };
        let automation = automations
            .iter()
            .find(|automation| automation.name == "capture")
            .expect("capture automation");
        if automation.last_exit_status == Some(0) {
            assert_eq!(automation.last_stdout, "stdout");
            assert_eq!(automation.last_stderr, "stderr");
            assert!(!automation.last_output_truncated);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automation did not capture output: {automation:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn automation_output_is_bounded_to_the_tail() {
    let (_temp, client) = server_client().await;
    client
        .request(Request::AutomationAdd {
            name: "capture-large".into(),
            event: "never_matches".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: None,
            retries: 0,
            retry_delay_secs: None,
            capture_output: true,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                "yes x | head -c 20000".into(),
            ],
        })
        .await
        .unwrap();
    client
        .request(Request::AutomationTrigger {
            targets: vec!["capture-large".into()],
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Automations(automations) =
            client.request(Request::AutomationList).await.unwrap()
        else {
            panic!("unexpected automation list response");
        };
        let automation = automations
            .iter()
            .find(|automation| automation.name == "capture-large")
            .expect("capture-large automation");
        if automation.last_exit_status == Some(0) {
            assert_eq!(automation.last_stdout.len(), 16 * 1024);
            assert!(automation.last_stdout.ends_with("x\n"));
            assert!(automation.last_output_truncated);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automation did not bound output: {automation:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn automation_uses_configured_cwd_and_environment() {
    let (temp, client) = server_client().await;
    let cwd = temp.path().join("automation-cwd");
    std::fs::create_dir(&cwd).unwrap();
    client
        .request(Request::AutomationAdd {
            name: "context".into(),
            event: "never_matches".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: None,
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: Some(cwd.display().to_string()),
            env: vec!["HL_CONTEXT_TEST=configured".into()],
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '%s' \"$HL_CONTEXT_TEST\" > relative.out".into(),
            ],
        })
        .await
        .unwrap();
    client
        .request(Request::AutomationTrigger {
            targets: vec!["context".into()],
        })
        .await
        .unwrap();
    let output = cwd.join("relative.out");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if std::fs::read_to_string(&output).ok().as_deref() == Some("configured") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automation did not use its cwd and environment"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn automation_templates_render_event_context() {
    let (temp, client) = server_client().await;
    let output = temp.path().join("template.out");
    let script = format!(
        "printf '%s|%s|%s' \"$1\" \"$2\" \"$3\" > '{}'",
        output.display()
    );
    client
        .request(Request::AutomationAdd {
            name: "template".into(),
            event: "never_matches".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: None,
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                script,
                "sh".into(),
                "{{data.automation_name}}".into(),
                "{{kind}}".into(),
                "{{missing}}".into(),
            ],
        })
        .await
        .unwrap();
    client
        .request(Request::AutomationTrigger {
            targets: vec!["template".into()],
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if std::fs::read_to_string(&output).ok().as_deref()
            == Some("template|automation_triggered|{{missing}}")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automation did not render its templates"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn automation_cooldown_skips_rapid_restarts() {
    let (temp, client) = server_client().await;
    let output = temp.path().join("cooldown.out");
    let script = format!("printf run >> '{}'", output.display());
    client
        .request(Request::AutomationAdd {
            name: "cooldown".into(),
            event: "never_matches".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: None,
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: Some(1),
            cwd: None,
            env: Vec::new(),
            command: vec!["/bin/sh".into(), "-c".into(), script],
        })
        .await
        .unwrap();
    for _ in 0..3 {
        client
            .request(Request::AutomationTrigger {
                targets: vec!["cooldown".into()],
            })
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let text = std::fs::read_to_string(&output).unwrap_or_default();
    assert_eq!(text, "run");
}

#[tokio::test]
async fn automation_completion_events_chain_automations() {
    let (temp, client) = server_client().await;
    let output = temp.path().join("automation-chain.out");
    client
        .request(Request::AutomationAdd {
            name: "first".into(),
            event: "never_matches".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: None,
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec!["/bin/sh".into(), "-c".into(), ":".into()],
        })
        .await
        .unwrap();
    let script = format!(
        "printf '%s' '{{{{event}}}}|{{{{data.automation_name}}}}' > '{}'",
        output.display()
    );
    client
        .request(Request::AutomationAdd {
            name: "chained".into(),
            event: "automation_completed".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: None,
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec!["/bin/sh".into(), "-c".into(), script],
        })
        .await
        .unwrap();
    client
        .request(Request::AutomationTrigger {
            targets: vec!["first".into()],
        })
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if std::fs::read_to_string(&output).ok().as_deref() == Some("automation_completed|first") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "completion event did not chain automation"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn automation_completion_chains_are_depth_limited() {
    let (_temp, client) = server_client().await;
    for name in ["left", "right"] {
        client
            .request(Request::AutomationAdd {
                name: name.into(),
                event: "automation_completed".into(),
                event_match: Vec::new(),
                session: None,
                once: false,
                no_overlap: false,
                every_secs: None,
                timeout_secs: None,
                retries: 0,
                retry_delay_secs: None,
                capture_output: false,
                cooldown_secs: None,
                cwd: None,
                env: Vec::new(),
                command: vec!["/bin/sh".into(), "-c".into(), ":".into()],
            })
            .await
            .unwrap();
    }
    client
        .request(Request::AutomationTrigger {
            targets: vec!["left".into()],
        })
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Automations(automations) =
            client.request(Request::AutomationList).await.unwrap()
        else {
            panic!("unexpected response");
        };
        let left = automations
            .iter()
            .find(|automation| automation.name == "left")
            .unwrap();
        let right = automations
            .iter()
            .find(|automation| automation.name == "right")
            .unwrap();
        if left.runs == 4 && right.runs == 4 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let Response::Automations(automations) =
                client.request(Request::AutomationList).await.unwrap()
            else {
                panic!("unexpected response");
            };
            assert_eq!(
                automations
                    .iter()
                    .find(|automation| automation.name == "left")
                    .unwrap()
                    .runs,
                4
            );
            assert_eq!(
                automations
                    .iter()
                    .find(|automation| automation.name == "right")
                    .unwrap()
                    .runs,
                4
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automation chain did not stop at the depth limit: {automations:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn custom_events_reach_subscribers_and_trigger_automations() {
    let (temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("custom-event-it".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let mut events = client.events();
    client
        .request(Request::SubscribeEvents {
            session: Some(session.clone()),
            all: false,
        })
        .await
        .unwrap();
    let output = temp.path().join("custom-event.out");
    client
        .request(Request::AutomationAdd {
            name: "custom-event".into(),
            event: "custom.integration_*".into(),
            event_match: Vec::new(),
            session: Some(session.clone()),
            once: true,
            no_overlap: false,
            every_secs: None,
            timeout_secs: Some(2),
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                format!("printf custom-fired > '{}'", output.display()),
            ],
        })
        .await
        .unwrap();
    let Response::Event(emitted) = client
        .request(Request::EmitEvent {
            kind: "custom.integration_test".into(),
            session: Some(session.clone()),
            pane: None,
            data: serde_json::json!({"source": "test"}),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected emit response");
    };
    assert_eq!(emitted.kind, "custom.integration_test");
    assert_eq!(
        emitted.session.as_ref().map(|id| id.to_string()),
        Some(session)
    );
    assert_eq!(emitted.data["source"], "test");

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "custom event was not broadcast");
        let event = tokio::time::timeout(remaining, events.recv())
            .await
            .unwrap()
            .unwrap();
        if event.kind == "custom.integration_test" {
            break;
        }
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while std::fs::read_to_string(&output).ok().as_deref() != Some("custom-fired") {
        assert!(
            Instant::now() < deadline,
            "custom event did not trigger automation"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn webhook_server_rejects_a_live_root() {
    let (temp, client) = server_client().await;
    let before = hl_mux::server::read_server_file(temp.path()).unwrap();
    let error = run_server_with_webhook(temp.path().to_path_buf(), 100, None)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("mux server is already running"),
        "{error}"
    );
    let after = hl_mux::server::read_server_file(temp.path()).unwrap();
    assert_eq!(after.endpoint, before.endpoint);
    assert_eq!(after.token, before.token);
    let Response::Sessions(_) = client.request(Request::ListSessions).await.unwrap() else {
        panic!("original server did not remain usable");
    };
}

#[tokio::test]
async fn automation_large_events_are_passed_by_file() {
    let (temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("large-event".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let output = temp.path().join("large-event.out");
    client
        .request(Request::AutomationAdd {
            name: "large-event".into(),
            event: "custom.large".into(),
            event_match: Vec::new(),
            session: Some(session.clone()),
            once: true,
            no_overlap: false,
            every_secs: None,
            timeout_secs: Some(2),
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                format!(
                    "test -f \"$HL_MUX_EVENT_FILE\" && grep -q large-marker \"$HL_MUX_EVENT_FILE\" && test -z \"$HL_MUX_EVENT_JSON\" && printf large-ok > '{}'",
                    output.display()
                ),
            ],
        })
        .await
        .unwrap();
    client
        .request(Request::EmitEvent {
            kind: "custom.large".into(),
            session: Some(session),
            pane: None,
            data: serde_json::json!({"report": format!("large-marker-{}", "x".repeat(200_000))}),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while std::fs::read_to_string(&output).ok().as_deref() != Some("large-ok") {
        assert!(
            Instant::now() < deadline,
            "large event did not trigger automation"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn automation_payload_filters_gate_custom_events() {
    let (temp, client) = server_client().await;
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("payload-filter-it".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let output = temp.path().join("payload-filter.out");
    client
        .request(Request::AutomationAdd {
            name: "payload-filter".into(),
            event: "custom.deploy".into(),
            event_match: vec![
                "deploy.environment=production".into(),
                "deploy.version=42".into(),
            ],
            session: Some(session.clone()),
            once: true,
            no_overlap: false,
            every_secs: None,
            timeout_secs: Some(2),
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                format!("printf payload-fired > '{}'", output.display()),
            ],
        })
        .await
        .unwrap();
    for data in [
        serde_json::json!({"deploy": {"environment": "staging", "version": 42}}),
        serde_json::json!({"deploy": {"environment": "production", "version": 41}}),
    ] {
        client
            .request(Request::EmitEvent {
                kind: "custom.deploy".into(),
                session: Some(session.clone()),
                pane: None,
                data,
            })
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!output.exists(), "nonmatching payload triggered automation");
    client
        .request(Request::EmitEvent {
            kind: "custom.deploy".into(),
            session: Some(session),
            pane: None,
            data: serde_json::json!({"deploy": {"environment": "production", "version": 42}}),
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while std::fs::read_to_string(&output).ok().as_deref() != Some("payload-fired") {
        assert!(
            Instant::now() < deadline,
            "matching payload did not trigger"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn webhook_request(
    method: &str,
    path: &str,
    address: &str,
    token: Option<&str>,
    body: &serde_json::Value,
) -> String {
    let body = if method == "GET" {
        Vec::new()
    } else {
        serde_json::to_vec(body).unwrap()
    };
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let authorization = token
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nhost: {address}\r\n{authorization}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.write_all(&body).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    String::from_utf8(response).unwrap()
}

#[tokio::test]
async fn webhooks_emit_authenticated_custom_events() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    tokio::spawn(run_server_with_webhook(
        root.clone(),
        100,
        Some("127.0.0.1:0"),
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    let (client, file) = loop {
        let file = hl_mux::server::read_server_file(&root);
        if let Some(file) = file
            && file.webhook_endpoint.is_some()
            && let Ok(client) = MuxClient::connect_root(&root, false).await
        {
            break (client, file);
        }
        assert!(Instant::now() < deadline, "webhook server did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some("webhook-it".into()),
            window_label: None,
            spawn: shell_spawn(),
        })
        .await
        .unwrap()
    else {
        panic!("unexpected response");
    };
    let session = created.session_id.to_string();
    let mut events = client.events();
    client
        .request(Request::SubscribeEvents {
            session: Some(session.clone()),
            all: false,
        })
        .await
        .unwrap();
    let address = file
        .webhook_endpoint
        .as_deref()
        .unwrap()
        .strip_prefix("http://")
        .unwrap()
        .to_owned();
    let payload = serde_json::json!({
        "kind": "custom.webhook_test",
        "session": session,
        "data": {"source": "webhook", "deploy": {"version": 42}}
    });
    let unauthorized = webhook_request("POST", "/events", &address, None, &payload).await;
    assert!(unauthorized.starts_with("HTTP/1.1 401"), "{unauthorized}");
    let authorized =
        webhook_request("POST", "/events", &address, Some(&file.token), &payload).await;
    assert!(authorized.starts_with("HTTP/1.1 200"), "{authorized}");
    assert!(authorized.contains("custom.webhook_test"), "{authorized}");
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "webhook event was not broadcast");
        let event = tokio::time::timeout(remaining, events.recv())
            .await
            .unwrap()
            .unwrap();
        if event.kind == "custom.webhook_test" {
            assert_eq!(event.data["source"], "webhook");
            break;
        }
    }

    let output = temp.path().join("webhook-trigger-output");
    let script = format!("printf webhook-triggered > '{}'", output.display());
    client
        .request(Request::AutomationAdd {
            name: "webhook-trigger".into(),
            event: "manual_never".into(),
            event_match: Vec::new(),
            session: None,
            once: false,
            no_overlap: false,
            every_secs: None,
            timeout_secs: None,
            retries: 0,
            retry_delay_secs: None,
            capture_output: false,
            cooldown_secs: None,
            cwd: None,
            env: Vec::new(),
            command: vec!["/bin/sh".into(), "-c".into(), script],
        })
        .await
        .unwrap();
    let list = webhook_request(
        "GET",
        "/automations",
        &address,
        Some(&file.token),
        &serde_json::Value::Null,
    )
    .await;
    assert!(list.starts_with("HTTP/1.1 200"), "{list}");
    assert!(list.contains("webhook-trigger"), "{list}");
    let trigger = webhook_request(
        "POST",
        "/automations/trigger",
        &address,
        Some(&file.token),
        &serde_json::json!({"targets": ["webhook-trigger"]}),
    )
    .await;
    assert!(trigger.starts_with("HTTP/1.1 200"), "{trigger}");
    assert!(trigger.contains("\"triggered\":1"), "{trigger}");
    let deadline = Instant::now() + Duration::from_secs(3);
    while std::fs::read_to_string(&output).ok().as_deref() != Some("webhook-triggered") {
        assert!(Instant::now() < deadline, "automation did not trigger");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let batch = webhook_request(
        "POST",
        "/events/batch",
        &address,
        Some(&file.token),
        &serde_json::json!({"events": [
            {"kind": "custom.batch_ok", "data": {"index": 0}},
            {"kind": "not-custom", "data": {"index": 1}}
        ]}),
    )
    .await;
    assert!(batch.starts_with("HTTP/1.1 200"), "{batch}");
    assert!(batch.contains("\"ok\":true"), "{batch}");
    assert!(batch.contains("\"ok\":false"), "{batch}");
    assert!(batch.contains("custom.batch_ok"), "{batch}");

    let unauthorized_stream = webhook_request(
        "GET",
        "/events/stream",
        &address,
        None,
        &serde_json::Value::Null,
    )
    .await;
    assert!(
        unauthorized_stream.starts_with("HTTP/1.1 401"),
        "{unauthorized_stream}"
    );
    let mut event_stream = tokio::net::TcpStream::connect(&address).await.unwrap();
    let invalid_filter = webhook_request(
        "GET",
        "/events/stream?kind=",
        &address,
        Some(&file.token),
        &serde_json::Value::Null,
    )
    .await;
    assert!(
        invalid_filter.starts_with("HTTP/1.1 400"),
        "{invalid_filter}"
    );
    let request = format!(
        "GET /events/stream?kind=custom.stream_test HTTP/1.1\r\nhost: {address}\r\nAuthorization: Bearer {}\r\nconnection: close\r\n\r\n",
        file.token
    );
    event_stream.write_all(request.as_bytes()).await.unwrap();
    let mut streamed = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !streamed.windows(4).any(|window| window == b"\r\n\r\n") {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "event stream headers did not arrive");
        let mut chunk = [0_u8; 1024];
        let read = tokio::time::timeout(remaining, event_stream.read(&mut chunk))
            .await
            .unwrap()
            .unwrap();
        assert!(read > 0, "event stream closed before headers");
        streamed.extend_from_slice(&chunk[..read]);
    }
    webhook_request(
        "POST",
        "/events",
        &address,
        Some(&file.token),
        &serde_json::json!({"kind": "custom.ignored_stream", "data": {"streamed": false}}),
    )
    .await;
    webhook_request(
        "POST",
        "/events",
        &address,
        Some(&file.token),
        &serde_json::json!({"kind": "custom.stream_test", "data": {"streamed": true}}),
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(3);
    while !String::from_utf8_lossy(&streamed).contains("custom.stream_test") {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "event was not streamed");
        let mut chunk = [0_u8; 1024];
        let read = tokio::time::timeout(remaining, event_stream.read(&mut chunk))
            .await
            .unwrap()
            .unwrap();
        assert!(read > 0, "event stream closed before event");
        streamed.extend_from_slice(&chunk[..read]);
    }
    let streamed = String::from_utf8_lossy(&streamed);
    assert!(streamed.contains("event: custom.stream_test"), "{streamed}");
    assert!(streamed.contains("\"streamed\":true"), "{streamed}");
    assert!(!streamed.contains("custom.ignored_stream"), "{streamed}");
}
