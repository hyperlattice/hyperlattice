//! Shell panes live in the local mux daemon: quitting the TUI detaches them
//! and restarting reattaches the same shell with its scrollback intact.
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const ROWS: u16 = 30;
const COLS: u16 = 160;
const PATIENCE: Duration = Duration::from_secs(30);

struct Screen {
    output: Receiver<Vec<u8>>,
    input: Box<dyn Write + Send>,
    parser: vt100::Parser,
}

impl Screen {
    fn wait_for(&mut self, needle: &str) -> Result<(), String> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let text = self.parser.screen().contents();
            if text.contains(needle) {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!(
                    "\"{needle}\" never appeared. The screen shows:\n{text}"
                ));
            }
            if let Ok(bytes) = self.output.recv_timeout(Duration::from_millis(50)) {
                if bytes.windows(4).any(|window| window == b"\x1b[6n") {
                    self.input.write_all(b"\x1b[1;1R").unwrap();
                }
                self.parser.process(&bytes);
            }
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.input.write_all(bytes).unwrap();
        self.input.flush().unwrap();
    }
}

struct Boot {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    screen: Screen,
    master: Box<dyn portable_pty::MasterPty + Send>,
}

fn boot(home: &Path) -> Boot {
    let config = home.join("config");
    let data = home.join("data");
    let workspace = home.join("workspace");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: ROWS,
            cols: COLS,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("a pseudo terminal");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command.cwd(&workspace);
    command.env("PROMPT", "HL_SHELL$G");
    command.env("PS1", "HL_SHELL>");
    #[cfg(not(windows))]
    command.env("SHELL", "/bin/sh");
    command.arg("--config-dir");
    command.arg(config);
    command.arg("--data-dir");
    command.arg(data);
    command.args(["--engine", "fake"]);
    let child = pty.slave.spawn_command(command).expect("the binary starts");
    drop(pty.slave);
    let mut reader = pty.master.try_clone_reader().unwrap();
    let (sender, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        while let Ok(count) = reader.read(&mut buffer) {
            if count == 0 || sender.send(buffer[..count].to_vec()).is_err() {
                break;
            }
        }
    });
    let input = pty.master.take_writer().unwrap();
    Boot {
        child,
        screen: Screen {
            output,
            input,
            parser: vt100::Parser::new(ROWS, COLS, 0),
        },
        master: pty.master,
    }
}

fn quit(mut boot: Boot) {
    // Leave terminal focus so the command line receives the input.
    boot.screen.send(b"\x14");
    std::thread::sleep(Duration::from_millis(400));
    boot.screen.send(b"/quit\r");
    let deadline = Instant::now() + PATIENCE;
    loop {
        match boot.child.try_wait().unwrap() {
            Some(_) => break,
            None if Instant::now() > deadline => {
                let _ = boot.child.kill();
                panic!("the binary did not exit after /quit");
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    drop(boot.master);
}

struct TestHome {
    path: std::path::PathBuf,
}

impl TestHome {
    fn new(prefix: &str) -> (std::path::PathBuf, Self) {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        let cleanup = Self { path: path.clone() };
        (path, cleanup)
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        let _ = std::process::Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .arg("--data-dir")
            .arg(self.path.join("data"))
            .args(["mux", "server", "stop"])
            .output();
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn shell_sessions(data: &Path) -> Vec<String> {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
        .arg("--data-dir")
        .arg(data)
        .args(["mux", "ls", "--json"])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    json["sessions"]
        .as_array()
        .map(|sessions| {
            sessions
                .iter()
                .filter(|session| session["label"].as_str() == Some("hyperlattice-shell-local"))
                .map(|session| session["id"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn test_serialization_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap()
}

#[test]
fn local_shells_reattach_after_restarting_the_tui() {
    let _serial = test_serialization_lock();
    let (home, _cleanup) = TestHome::new("hl-pty-persist");
    let data = home.join("data");

    let mut first = boot(&home);
    first.screen.wait_for("Hyperlattice").unwrap();
    first.screen.send(b"\x14");
    std::thread::sleep(Duration::from_millis(500));
    first.screen.send(b"\x1b[100;7u");
    first.screen.wait_for("HL_SHELL>").unwrap();
    first.screen.send(b"echo PERSIST_$((40+2))\r");
    first.screen.wait_for("PERSIST_42").unwrap();
    quit(first);

    let before = shell_sessions(&data);
    assert_eq!(
        before.len(),
        1,
        "the shell did not survive quitting the TUI"
    );

    let mut second = boot(&home);
    second.screen.wait_for("Hyperlattice").unwrap();
    // The shell layout was persisted on quit, so the pane reopens on its
    // own and the mux reattach resyncs the running shell's scrollback.
    second
        .screen
        .wait_for("PERSIST_42")
        .expect("the shell did not restore and reattach its scrollback");
    second.screen.send(b"/pane 1\r");
    std::thread::sleep(Duration::from_millis(300));
    second.screen.send(b"echo INPUT_$((50+3))\r");
    second
        .screen
        .wait_for("INPUT_53")
        .expect("the reattached shell did not echo input at the restored cursor");
    let screen = second.screen.parser.screen();
    let echoed = marker_position(screen, "HL_SHELL>echo INPUT").unwrap();
    let output = marker_position(screen, "INPUT_53").unwrap();
    assert_eq!(
        output.0,
        echoed.0 + 1,
        "reattached shell input did not continue at the restored cursor\n{}",
        screen.contents()
    );
    quit(second);

    let after = shell_sessions(&data);
    assert_eq!(
        before, after,
        "reattaching created a new daemon session instead of reusing the old one"
    );
}

fn marker_position(screen: &vt100::Screen, marker: &str) -> Option<(usize, usize)> {
    screen
        .contents()
        .lines()
        .enumerate()
        .find_map(|(row, line)| line.find(marker).map(|col| (row, col)))
}

#[test]
fn nested_shell_splits_reattach_after_restarting_the_tui() {
    let _serial = test_serialization_lock();
    let (home, _cleanup) = TestHome::new("hl-pty-splits");
    let data = home.join("data");

    let mut first = boot(&home);
    first.screen.wait_for("Hyperlattice").unwrap();
    first.screen.send(b"\x14");
    std::thread::sleep(Duration::from_millis(500));
    first.screen.send(b"\x1b[100;7u");
    first.screen.wait_for("HL_SHELL>").unwrap();
    first.screen.send(b"\x1b[100;8u");
    first.screen.wait_for("● [3]").unwrap();
    first.screen.send(b"\x1b[100;7u");
    first.screen.wait_for("● [4]").unwrap();

    first.screen.send(b"\x1b[50;7u");
    first.screen.wait_for("● [2]").unwrap();
    first.screen.send(b"echo L$((100+1))\r");
    first.screen.wait_for("L101").unwrap();
    first.screen.send(b"\x1b[51;7u");
    first.screen.wait_for("● [3]").unwrap();
    first.screen.send(b"echo M$((200+2))\r");
    first.screen.wait_for("M202").unwrap();
    first.screen.send(b"\x1b[52;7u");
    first.screen.wait_for("● [4]").unwrap();
    first.screen.send(b"echo R$((300+3))\r");
    first.screen.wait_for("R303").unwrap();
    quit(first);

    let before = shell_sessions(&data);
    assert_eq!(
        before.len(),
        3,
        "the split shells did not survive quitting the TUI"
    );

    let mut second = boot(&home);
    second.screen.wait_for("Hyperlattice").unwrap();
    second.screen.wait_for("L101").unwrap();
    second.screen.wait_for("M202").unwrap();
    second.screen.wait_for("R303").unwrap();
    let screen = second.screen.parser.screen();
    let left = marker_position(screen, "L101").unwrap();
    let middle = marker_position(screen, "M202").unwrap();
    let right = marker_position(screen, "R303").unwrap();
    assert!(
        middle.0 > left.0 && right.1 > middle.1,
        "nested shells did not restore their two-dimensional order: left={left:?} middle={middle:?} right={right:?}\n{}",
        screen.contents()
    );
    quit(second);

    let after = shell_sessions(&data);
    assert_eq!(
        before, after,
        "reattaching split shells created replacement daemon sessions"
    );
}

#[test]
fn alternate_screen_contents_reattach_after_restarting_the_tui() {
    let _serial = test_serialization_lock();
    let (home, _cleanup) = TestHome::new("hl-pty-alt");

    let mut first = boot(&home);
    first.screen.wait_for("Hyperlattice").unwrap();
    first.screen.send(b"\x14");
    std::thread::sleep(Duration::from_millis(500));
    first.screen.send(b"\x1b[100;7u");
    first.screen.wait_for("HL_SHELL>").unwrap();
    first.screen.send(b"echo PRIMARY_$((70+2))\r");
    first.screen.wait_for("PRIMARY_72").unwrap();
    first
        .screen
        .send(b"printf '\\033[?1049h'; echo ALT_$((90+4))\r");
    first.screen.wait_for("ALT_94").unwrap();
    assert!(
        !first
            .screen
            .parser
            .screen()
            .contents()
            .contains("PRIMARY_72"),
        "the alternate screen did not replace the primary screen"
    );
    quit(first);

    let mut second = boot(&home);
    second.screen.wait_for("Hyperlattice").unwrap();
    second
        .screen
        .wait_for("ALT_94")
        .expect("the alternate screen did not restore after restart");
    second.screen.send(b"/pane 1\r");
    std::thread::sleep(Duration::from_millis(300));
    second.screen.send(b"printf '\\033[?1049l\\n'\r");
    second
        .screen
        .wait_for("PRIMARY_72")
        .expect("leaving the alternate screen did not restore the primary shell contents");
    quit(second);
}

#[test]
fn a_second_tui_spawns_its_own_shell_instead_of_stealing() {
    let _serial = test_serialization_lock();
    let (home, _cleanup) = TestHome::new("hl-pty-steal");
    let data = home.join("data");

    let mut first = boot(&home);
    first.screen.wait_for("Hyperlattice").unwrap();
    first.screen.send(b"\x14");
    std::thread::sleep(Duration::from_millis(500));
    first.screen.send(b"\x1b[100;7u");
    first.screen.wait_for("HL_SHELL>").unwrap();
    first.screen.send(b"echo FIRST_$((60+4))\r");
    first.screen.wait_for("FIRST_64").unwrap();

    // While the first TUI keeps running, a second TUI on the same project
    // must not steal its shell: the restored pane spawns a sibling instead.
    let mut second = boot(&home);
    second.screen.wait_for("Hyperlattice").unwrap();
    second.screen.wait_for("HL_SHELL>").unwrap();
    second.screen.send(b"echo SECOND_$((80+6))\r");
    second.screen.wait_for("SECOND_86").unwrap();

    assert!(
        !second
            .screen
            .parser
            .screen()
            .contents()
            .contains("FIRST_64"),
        "the second TUI stole the first TUI's shell instead of spawning its own"
    );

    quit(second);
    quit(first);

    let sessions = shell_sessions(&data);
    assert_eq!(
        sessions.len(),
        2,
        "expected one daemon session per concurrent TUI, got {sessions:?}"
    );
}
