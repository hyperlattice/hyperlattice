use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const ROWS: u16 = 30;
const COLS: u16 = 120;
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

#[test]
fn the_binary_shows_the_fake_sessions_takes_keys_and_quits() {
    let home = std::env::temp_dir().join(format!("hl-pty-smoke-{}", std::process::id()));
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: ROWS,
            cols: COLS,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("a pseudo terminal");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command.arg("--config-dir");
    command.arg(home.join("config"));
    command.arg("--data-dir");
    command.arg(home.join("data"));
    let mut child = pty.slave.spawn_command(command).expect("the binary starts");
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
    let mut screen = Screen {
        output,
        input: pty.master.take_writer().unwrap(),
        parser: vt100::Parser::new(ROWS, COLS, 0),
    };

    let checks = (|| {
        screen.wait_for("fix-auth-bug")?;
        screen.wait_for("Run `cargo test`?")?;
        screen.wait_for("Codex personal")?;
        screen.send(b"y");
        screen.wait_for("All 12 tests pass.")?;
        screen.send(b"hello from the pty\r");
        screen.wait_for("you  hello from the pty")?;
        screen.send(&[0x11]);
        Ok::<(), String>(())
    })();

    let deadline = Instant::now() + PATIENCE;
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break Some(status),
            None if Instant::now() > deadline => break None,
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    if status.is_none() {
        child.kill().unwrap();
    }
    let _ = std::fs::remove_dir_all(&home);
    checks.unwrap();
    assert!(
        status.expect("the binary exits after Ctrl+Q").success(),
        "the binary exits with success"
    );
}
