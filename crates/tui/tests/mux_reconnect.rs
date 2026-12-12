#![cfg(unix)]

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn hyperlattice(home: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command.arg("--home").arg(home);
    command
}

fn run_ok(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "command failed: {:?}\nstdout={}\nstderr={}",
        command,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn wait_until(deadline: Duration, mut ready: impl FnMut() -> bool, description: &str) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < deadline,
            "timed out waiting for {description}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn start_server(home: &std::path::Path) -> Child {
    hyperlattice(home)
        .args(["mux", "server", "run"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn server_pid(home: &std::path::Path) -> Option<u64> {
    let file = std::fs::read_to_string(home.join("mux/server.json")).ok()?;
    serde_json::from_str::<serde_json::Value>(&file).ok()?["pid"].as_u64()
}

fn wait_for_server(home: &std::path::Path) {
    wait_until(
        Duration::from_secs(5),
        || home.join("mux/server.json").exists(),
        "mux server startup",
    );
}

fn new_session(home: &std::path::Path, label: &str) {
    run_ok(hyperlattice(home).args(["mux", "new", label, "--shell-none", "/bin/sh"]));
}

fn cursor_value(path: &std::path::Path) -> Option<u64> {
    std::fs::read_to_string(path)
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

struct AttachScreen {
    output: mpsc::Receiver<Vec<u8>>,
    input: Box<dyn Write + Send>,
    master: Box<dyn portable_pty::MasterPty + Send>,
    parser: vt100::Parser,
    raw: Vec<u8>,
}

impl AttachScreen {
    fn wait_until(&mut self, expected: &str, matches: impl Fn(&str) -> bool) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let text = self.parser.screen().contents();
            if matches(&text) {
                return Ok(());
            }
            assert!(
                Instant::now() < deadline,
                "{expected} never happened. The screen shows:\n{text}\nraw tail: {:?}",
                String::from_utf8_lossy(&self.raw[self.raw.len().saturating_sub(3000)..])
            );
            if let Ok(bytes) = self.output.recv_timeout(Duration::from_millis(50)) {
                if bytes.windows(4).any(|window| window == b"\x1b[6n") {
                    self.input.write_all(b"\x1b[1;1R").unwrap();
                }
                self.parser.process(&bytes);
                self.raw.extend_from_slice(&bytes);
            }
        }
    }

    fn wait_for(&mut self, needle: &str) -> Result<(), String> {
        self.wait_until(needle, |text| text.contains(needle))
    }

    fn send(&mut self, bytes: &[u8]) {
        self.input.write_all(bytes).unwrap();
        self.input.flush().unwrap();
    }

    fn resize(&mut self, rows: u16, cols: u16) {
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        self.parser.screen_mut().set_size(rows, cols);
    }
}

fn attach_screen(
    home: &std::path::Path,
    session: &str,
) -> (AttachScreen, Box<dyn portable_pty::Child + Send + Sync>) {
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command.arg("--home");
    command.arg(home);
    command.args(["mux", "attach", session]);
    let child = pty.slave.spawn_command(command).unwrap();
    drop(pty.slave);
    let mut reader = pty.master.try_clone_reader().unwrap();
    let input = pty.master.take_writer().unwrap();
    let (sender, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0_u8; 8192];
        while let Ok(count) = reader.read(&mut buffer) {
            if count == 0 || sender.send(buffer[..count].to_vec()).is_err() {
                break;
            }
        }
    });
    (
        AttachScreen {
            output,
            input,
            master: pty.master,
            parser: vt100::Parser::new(24, 100, 0),
            raw: Vec::new(),
        },
        child,
    )
}

#[test]
fn mux_events_reconnects_without_duplicate_sequences() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let cursor = temp.path().join("events.cursor");

    let mut server = start_server(&home);
    wait_for_server(&home);
    let first_pid = server_pid(&home).unwrap();

    let mut events = hyperlattice(&home)
        .args([
            "mux",
            "events",
            "--json",
            "--kind",
            "session_created",
            "--since-seq",
            "0",
            "--cursor-file",
        ])
        .arg(&cursor)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until(
        Duration::from_secs(5),
        || cursor_value(&cursor).is_some(),
        "initial event subscription",
    );
    let initial_cursor = cursor_value(&cursor).unwrap();

    new_session(&home, "before-crash");
    wait_until(
        Duration::from_secs(5),
        || cursor_value(&cursor).is_some_and(|cursor| cursor > initial_cursor),
        "initial event cursor",
    );
    let before_cursor = cursor_value(&cursor).unwrap();

    server.kill().unwrap();
    server.wait().unwrap();
    let mut server = start_server(&home);
    wait_until(
        Duration::from_secs(5),
        || server_pid(&home).is_some_and(|pid| pid != first_pid),
        "mux server restart",
    );
    new_session(&home, "after-crash");

    wait_until(
        Duration::from_secs(8),
        || cursor_value(&cursor).is_some_and(|cursor| cursor > before_cursor),
        "post-reconnect event cursor",
    );
    events.kill().unwrap();
    let mut stdout = String::new();
    events
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    events.wait().unwrap();
    run_ok(hyperlattice(&home).args(["mux", "server", "stop"]));
    let _ = server.wait();

    assert!(
        stdout.contains("\"kind\":\"sync_reconnecting\""),
        "{stdout}"
    );
    assert!(stdout.contains("\"kind\":\"sync_reconnected\""), "{stdout}");
    assert!(stdout.contains("\"attempts\":"), "{stdout}");
    let sequences: Vec<u64> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|event| event["seq"].as_u64().filter(|seq| *seq > 0))
        .collect();
    assert!(sequences.len() >= 2, "{stdout}");
    assert!(
        sequences.windows(2).all(|pair| pair[0] < pair[1]),
        "duplicate or unordered sequences in {stdout}"
    );
}

#[test]
fn mux_attach_reconnects_and_replays_terminal_input() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let mut server = start_server(&home);
    wait_for_server(&home);
    let first_pid = server_pid(&home).unwrap();
    run_ok(hyperlattice(&home).args([
        "mux",
        "new",
        "attach-crash",
        "--resume",
        "--shell-none",
        "/bin/sh",
    ]));

    let (mut screen, mut attach) = attach_screen(&home, "attach-crash");
    let result = (|| {
        screen.wait_for("Ctrl-B d detach")?;
        screen.send(b"echo attach-$((1))before\n");
        screen.wait_for("attach-1before")?;
        server.kill().unwrap();
        server.wait().unwrap();
        screen.wait_for("mux reconnecting")?;
        screen.wait_for("try ")?;
        screen.send(b"echo attach-cleared\n");
        screen.wait_for("B typeahead")?;
        screen.send(b"\x02u");
        screen.wait_for("typeahead on")?;
        screen.send(b"echo attach-$((2))after\n");
        screen.wait_for("B typeahead")?;
        screen.resize(30, 110);

        let mut restarted = start_server(&home);
        wait_until(
            Duration::from_secs(5),
            || server_pid(&home).is_some_and(|pid| pid != first_pid),
            "mux server restart",
        );
        if let Err(error) = screen.wait_until("the reconnect overlay to clear", |text| {
            !text.contains("mux reconnecting")
        }) {
            restarted.kill().unwrap();
            restarted.wait().unwrap();
            return Err(error);
        }
        screen.send(b"stty size\n");
        if let Err(error) = screen.wait_for("29 110") {
            restarted.kill().unwrap();
            restarted.wait().unwrap();
            return Err(error);
        }
        screen.send(b"echo attach-after\n");
        if let Err(error) = screen.wait_for("attach-after") {
            restarted.kill().unwrap();
            restarted.wait().unwrap();
            return Err(error);
        }
        screen.send(b"\x02d");
        let deadline = Instant::now() + Duration::from_secs(5);
        while attach.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "mux attach did not detach");
            std::thread::sleep(Duration::from_millis(25));
        }
        restarted.kill().unwrap();
        restarted.wait().unwrap();
        Ok::<(), String>(())
    })();
    let _ = attach.kill();
    let _ = attach.wait();
    result.unwrap();
}
