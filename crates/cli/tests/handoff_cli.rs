use std::io::Write as _;
use std::process::{Command, Stdio};

fn git(root: &std::path::Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn hyperlattice(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--home")
        .arg(home)
        .args(args)
        .output()
        .unwrap()
}

fn hl_handoff(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_hl-handoff"))
        .arg("--home")
        .arg(home)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn create_receive_and_inspect_round_trip_a_workspace_handoff() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let root = temp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("tracked.txt"), "one\n").unwrap();
    // Keeps a global `core.autocrlf` from rewriting the restored line endings.
    std::fs::write(root.join(".gitattributes"), "* -text\n").unwrap();
    git(&root, &["add", "tracked.txt", ".gitattributes"]);
    git(
        &root,
        &[
            "-c",
            "user.email=handoff@example.com",
            "-c",
            "user.name=handoff",
            "commit",
            "-qm",
            "initial",
        ],
    );
    std::fs::write(root.join("tracked.txt"), "one\ndirty\n").unwrap();
    std::fs::write(root.join("scratch.txt"), "scratch\n").unwrap();
    let transcript = temp.path().join("transcript.jsonl");
    std::fs::write(
        &transcript,
        concat!(
            "{\"type\":\"session\",\"title\":\"round trip\",\"cwd\":\"/tmp/repo\"}\n",
            "{\"role\":\"user\",\"text\":\"continue the migration\"}\n",
            "{\"role\":\"assistant\",\"text\":\"workspace restored\"}\n"
        ),
    )
    .unwrap();
    let package = temp.path().join("round-trip.hlhandoff");
    let output = hyperlattice(
        &home,
        &[
            "handoff",
            "create",
            root.to_str().unwrap(),
            package.to_str().unwrap(),
            "--transcript",
            transcript.to_str().unwrap(),
            "--title",
            "round trip",
            "--provider",
            "claude",
            "--native-id",
            "native-1",
            "--json",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(package.is_file());

    let inspect = hyperlattice(
        &home,
        &["handoff", "inspect", package.to_str().unwrap(), "--json"],
    );
    assert!(
        inspect.status.success(),
        "{}",
        String::from_utf8_lossy(&inspect.stderr)
    );
    let inspected: serde_json::Value = serde_json::from_slice(&inspect.stdout).unwrap();
    assert_eq!(inspected["manifest"]["session"]["title"], "round trip");
    assert_eq!(inspected["manifest"]["session"]["provider"], "claude");
    assert_eq!(inspected["manifest"]["session"]["native_id"], "native-1");
    let human = hyperlattice(&home, &["handoff", "inspect", package.to_str().unwrap()]);
    assert!(
        human.status.success(),
        "{}",
        String::from_utf8_lossy(&human.stderr)
    );
    let human = String::from_utf8_lossy(&human.stdout);
    assert!(human.contains("section: tracked.patch"), "{human}");
    assert!(!human.contains(" bytes"), "{human}");

    let receiving_home = temp.path().join("receiving-home");
    let mut receive = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--home")
        .arg(&receiving_home)
        .args(["handoff", "receive", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    receive
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&std::fs::read(&package).unwrap())
        .unwrap();
    let output = receive.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let restored: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let worktree = std::path::PathBuf::from(restored["worktree"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(worktree.join("tracked.txt")).unwrap(),
        "one\ndirty\n"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("scratch.txt")).unwrap(),
        "scratch\n"
    );
    let transcript = std::path::PathBuf::from(restored["transcript"].as_str().unwrap());
    assert!(
        std::fs::read_to_string(transcript)
            .unwrap()
            .contains("continue the migration")
    );
    let inbox = receiving_home.join("handoffs/inbox");
    let record_path = std::fs::read_dir(&inbox)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(record_path).unwrap()).unwrap();
    assert_eq!(record["provider"], "claude");
    assert_eq!(record["native_id"], "native-1");
}

#[test]
fn standalone_cli_creates_and_inspects_a_handoff() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let root = temp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("tracked.txt"), "one\n").unwrap();
    git(&root, &["add", "tracked.txt"]);
    git(
        &root,
        &[
            "-c",
            "user.email=handoff@example.com",
            "-c",
            "user.name=handoff",
            "commit",
            "-qm",
            "initial",
        ],
    );
    let package = temp.path().join("standalone.hlhandoff");
    let output = hl_handoff(
        &home,
        &[
            "create",
            root.to_str().unwrap(),
            package.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let inspect = hl_handoff(&home, &["inspect", package.to_str().unwrap(), "--json"]);
    assert!(
        inspect.status.success(),
        "{}",
        String::from_utf8_lossy(&inspect.stderr)
    );
    let inspected: serde_json::Value = serde_json::from_slice(&inspect.stdout).unwrap();
    assert_eq!(inspected["manifest"]["workspace"]["branch"], "main");
}
