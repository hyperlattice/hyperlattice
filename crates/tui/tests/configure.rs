use serde_json::Value;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

fn hyperlattice(dir: &Path, command: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("live")
        .arg("--config-dir")
        .arg(dir.join("config"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg(command)
        .args(args)
        .output()
        .unwrap()
}

fn write_codex_rollout(dir: &Path, data: &Path) {
    let workspace = dir.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let day = data.join("accounts/codex-main/sessions/2026/11/29");
    std::fs::create_dir_all(&day).unwrap();
    let path = day.join("rollout-2026-11-29T10-00-00-native-config.jsonl");
    let mut file = std::fs::File::create(path).unwrap();
    for line in [
        serde_json::json!({
            "type": "session_meta",
            "payload": {"id": "native-config", "cwd": workspace}
        }),
        serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "remember these settings"}]
            }
        }),
        serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "done"}]
            }
        }),
    ] {
        writeln!(file, "{line}").unwrap();
    }
    std::fs::write(
        data.join("accounts/codex-main/session_index.jsonl"),
        r#"{"id":"native-config","thread_name":"Remember settings"}"#,
    )
    .unwrap();
}

fn json_row(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn configure_updates_and_reloads_live_session_settings() {
    let dir = tempfile::tempdir().unwrap();
    write_codex_rollout(dir.path(), &dir.path().join("data"));

    let sessions = hyperlattice(dir.path(), "sessions", &["--json"]);
    assert!(
        sessions.status.success(),
        "{}",
        String::from_utf8_lossy(&sessions.stderr)
    );
    let stdout = String::from_utf8(sessions.stdout).unwrap();
    let session = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|row| row["title"] == "Remember settings")
        .unwrap()["session"]
        .as_str()
        .unwrap()
        .to_owned();

    let output = hyperlattice(
        dir.path(),
        "configure",
        &[
            &session,
            "--model",
            "gpt-5.5",
            "--effort",
            "high",
            "--mode",
            "agent",
            "--permission",
            "full-access",
            "--fast",
            "--json",
        ],
    );
    let row = json_row(&output);
    assert_eq!(row["session"], session);
    assert_eq!(row["provider"], "codex");
    assert_eq!(row["model"], "gpt-5.5");
    assert_eq!(row["effort"], "high");
    assert_eq!(row["mode"], "agent");
    assert_eq!(row["permission"], "full-access");
    assert_eq!(row["fast"], true);
    assert!(dir.path().join("data/session-configs.json").is_file());

    let output = hyperlattice(dir.path(), "configure", &[&session, "--json"]);
    let row = json_row(&output);
    assert_eq!(row["model"], "gpt-5.5");
    assert_eq!(row["effort"], "high");
    assert_eq!(row["mode"], "agent");
    assert_eq!(row["permission"], "full-access");
    assert_eq!(row["fast"], true);

    let output = hyperlattice(dir.path(), "configure", &[&session]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let fields: Vec<&str> = stdout.trim_end().split('\t').collect();
    assert_eq!(fields.len(), 8, "{stdout}");
    assert_eq!(fields[0], session);
    assert_eq!(fields[2], "codex");
    assert_eq!(fields[3], "gpt-5.5");
    assert_eq!(fields[7], "true");
}

#[test]
fn configure_rejects_blank_settings_and_unknown_sessions() {
    let dir = tempfile::tempdir().unwrap();
    write_codex_rollout(dir.path(), &dir.path().join("data"));

    let output = hyperlattice(dir.path(), "configure", &["@last", "--model", " "]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("--model cannot be empty"), "{stderr}");

    let output = hyperlattice(
        dir.path(),
        "configure",
        &["00000000-0000-0000-0000-000000000001"],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no session matches"), "{stderr}");
}

struct RemoteServer {
    endpoint: String,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for RemoteServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

fn start_remote_server(data: std::path::PathBuf) -> RemoteServer {
    let (tx, rx) = std::sync::mpsc::channel();
    let (shutdown, mut shutdown_rx) = tokio::sync::oneshot::channel();
    let thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            tx.send(format!("tcp://{}", listener.local_addr().unwrap()))
                .unwrap();
            let engine = hl_engine::live::spawn(hl_engine::live::LiveOptions {
                data,
                adopt: false,
                workspace: None,
                scan_history: true,
                startup_usage: false,
                startup_spend: false,
            });
            let server = tokio::spawn(hl_engine::remote::serve_remote_engine(
                listener,
                "configure-token".into(),
                hl_core::NodeId::from_u128(44),
                "configure-test".into(),
                engine,
            ));
            let _ = (&mut shutdown_rx).await;
            server.abort();
            let _ = server.await;
        });
        runtime.shutdown_background();
    });
    RemoteServer {
        endpoint: rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        shutdown: Some(shutdown),
        thread: Some(thread),
    }
}

fn remote_configure(dir: &Path, endpoint: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--engine")
        .arg("live")
        .arg("--config-dir")
        .arg(dir.join("client-config"))
        .arg("--data-dir")
        .arg(dir.join("client-data"))
        .arg("--engine-server")
        .arg(endpoint)
        .arg("--engine-token")
        .arg("configure-token")
        .arg("configure")
        .args(args)
        .output()
        .unwrap()
}

fn remote_configure_success(dir: &Path, endpoint: &str, args: &[&str]) -> Output {
    for attempt in 0..40 {
        let output = remote_configure(dir, endpoint, args);
        if output.status.success() {
            return output;
        }
        if attempt == 39 {
            panic!(
                "remote configure did not succeed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    unreachable!()
}

#[test]
fn configure_updates_a_running_remote_engine() {
    let dir = tempfile::tempdir().unwrap();
    let server_data = dir.path().join("server-data");
    write_codex_rollout(dir.path(), &server_data);
    let server = start_remote_server(server_data.clone());
    let endpoint = server.endpoint.clone();

    let output = remote_configure_success(dir.path(), &endpoint, &["@last", "--json"]);
    let row = json_row(&output);
    let session = row["session"].as_str().unwrap().to_owned();
    assert_eq!(row["provider"], "codex");

    let output = remote_configure_success(
        dir.path(),
        &endpoint,
        &[
            &session,
            "--model",
            "remote-model",
            "--effort",
            "low",
            "--json",
        ],
    );
    let row = json_row(&output);
    assert_eq!(row["model"], "remote-model");
    assert_eq!(row["effort"], "low");
    assert!(server_data.join("session-configs.json").is_file());
    assert!(!dir.path().join("client-data/session-configs.json").exists());

    let output = remote_configure_success(dir.path(), &endpoint, &[&session, "--json"]);
    let row = json_row(&output);
    assert_eq!(row["model"], "remote-model");
    assert_eq!(row["effort"], "low");
}
