use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::fs;
use std::io::{Read, Write};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const ROWS: u16 = 30;
const COLS: u16 = 120;
const PATIENCE: Duration = Duration::from_secs(30);

struct Screen {
    output: Receiver<Vec<u8>>,
    input: Box<dyn Write + Send>,
    parser: vt100::Parser,
    raw: Vec<u8>,
}

impl Screen {
    fn wait_for(&mut self, needle: &str) -> Result<(), String> {
        self.wait_until(needle, |text| text.contains(needle))
    }

    fn wait_for_prompt(&mut self, draft: &str) -> Result<(), String> {
        let prompt = format!("│ {draft}");
        let indented = format!("│  {draft}");
        self.wait_until(&prompt, |text| {
            text.contains(&prompt) || text.contains(&indented)
        })
    }

    fn wait_until(&mut self, expected: &str, matches: impl Fn(&str) -> bool) -> Result<(), String> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let text = self.parser.screen().contents();
            if matches(&text) {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!(
                    "\"{expected}\" never appeared. The screen shows:\n{text}"
                ));
            }
            let bytes = match self.output.recv_timeout(Duration::from_millis(50)) {
                Ok(bytes) => bytes,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(format!(
                        "PTY closed before {expected:?} appeared. Screen shows\n{text}"
                    ));
                }
            };
            if bytes.windows(4).any(|window| window == b"\x1b[6n") {
                self.input.write_all(b"\x1b[1;1R").unwrap();
            }
            self.parser.process(&bytes);
            self.raw.extend_from_slice(&bytes);
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.input.write_all(bytes).unwrap();
        self.input.flush().unwrap();
    }

    fn escape(&mut self) {
        #[cfg(windows)]
        self.send(b"\x1b[27;1;27;1;0;1_");
        #[cfg(not(windows))]
        self.send(b"\x1b");
    }
}

#[test]
fn the_binary_edits_prompts_resumes_sessions_runs_a_shell_and_quits() {
    let home = std::env::temp_dir().join(format!("hl-pty-smoke-{}", uuid::Uuid::new_v4()));
    let config = home.join("config");
    let data = home.join("data");
    let workspace = home.join("workspace");
    fs::create_dir_all(config.join("themes")).unwrap();
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .current_dir(&workspace)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    git(&["init", "-q"]);
    fs::write(workspace.join("draft.txt"), "index version\n").unwrap();
    git(&["add", "--", "draft.txt"]);
    fs::write(workspace.join("draft.txt"), "working copy version\n").unwrap();
    fs::write(workspace.join("notes [1].txt"), "untracked contents\n").unwrap();
    fs::write(data.join("prefs.toml"), "theme = \"smoke\"\n").unwrap();
    fs::write(
        config.join("themes/smoke.toml"),
        "\"header.title\" = \"#123abc\"\n",
    )
    .unwrap();
    fs::write(
        config.join("keybindings.toml"),
        "[[bind]]\nkey = \"ctrl+l\"\ncommand = \"sidebar.toggle\"\n",
    )
    .unwrap();
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: ROWS,
            cols: COLS,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("a pseudo terminal");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command.cwd(workspace);
    command.env_remove("NO_COLOR");
    command.env("COLORTERM", "truecolor");
    command.env("PROMPT", "HL_SHELL$G");
    command.env("PS1", "HL_SHELL>");
    #[cfg(not(windows))]
    command.env("SHELL", "/bin/sh");
    command.arg("--config-dir");
    command.arg(config);
    command.arg("--data-dir");
    command.arg(data);
    command.args(["--engine", "fake"]);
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
        raw: Vec::new(),
    };

    let checks = (|| {
        screen.wait_for("≡  Workspace")?;
        screen.wait_for("Ask Codex work anything")?;
        if ![&b"\x1b]0;Hyperlattice"[..], b"\x1b]2;Hyperlattice"]
            .iter()
            .any(|title| {
                screen
                    .raw
                    .windows(title.len())
                    .any(|window| window == *title)
            })
        {
            return Err("the window title was not set to Hyperlattice".into());
        }
        #[cfg(not(windows))]
        if screen.parser.screen().cell(0, 5).unwrap().fgcolor()
            != vt100::Color::Rgb(0x12, 0x3a, 0xbc)
        {
            return Err("the header did not use its custom RGB color".into());
        }
        screen.send(b"/diff\r");
        screen.wait_for("AM  draft.txt")?;
        screen.wait_for("??  notes [1].txt")?;
        screen.send(b"\r");
        screen.wait_for("+index version")?;
        screen.wait_for("+working copy version")?;
        screen.escape();
        screen.wait_for("??  notes [1].txt")?;
        screen.send(b"\x1b[B\r");
        screen.wait_for("+untracked contents")?;
        screen.escape();
        screen.wait_for("??  notes [1].txt")?;
        screen.escape();
        screen.wait_for_prompt("Ask Codex work")?;
        screen.send(&[0x0c]);
        screen.wait_for("Codex personal")?;
        screen.send(&[0x0c]);
        screen.wait_for("≡  Workspace")?;
        screen.send(b"from the pty\x01hello \x05");
        #[cfg(windows)]
        screen.send(b"\x1b[13;28;13;1;16;1_");
        #[cfg(not(windows))]
        screen.send(b"\x0a");
        screen.send(b"second line");
        screen.wait_for_prompt("hello from the pty")?;
        screen.send(b"\r");
        screen.wait_for("› hello from the pty")?;
        screen.wait_for("second line")?;
        screen.wait_for("Run `cargo test`?")?;
        screen.send(b"y");
        screen.wait_until("the demo turn finishes", |text| {
            text.contains("All 12 tests pass.") && !text.contains("Running")
        })?;
        screen.send(b"\x1b[A");
        screen.wait_for_prompt("hello from the pty")?;
        #[cfg(windows)]
        screen.send(b"\x1b[67;46;3;1;8;1_");
        #[cfg(not(windows))]
        screen.send(&[0x03]);
        screen.wait_for_prompt("Ask Codex work")?;
        screen.send(b"/resume\r");
        screen.wait_for("Resume a session")?;
        screen.send(b"fix-auth\r");
        screen.wait_for("Ask Claude main anything")?;
        screen.wait_for("Run `cargo test`?")?;
        screen.escape();
        screen.wait_for("I did not run the tests.")?;
        screen.send(&[0x14]);
        screen.wait_for("[1] New chat")?;
        screen.wait_for("Type to start a new chat")?;
        screen.send(&[0x14]);
        screen.wait_for_prompt("Ask Claude main")?;
        #[cfg(windows)]
        screen.send(b"\x1b[68;32;4;1;10;1_");
        #[cfg(not(windows))]
        screen.send(b"\x1b[100;7u");
        screen.wait_for("[1] New chat")?;
        screen.wait_for("] Shell 2")?;
        screen.wait_for("HL_SHELL>")?;
        #[cfg(windows)]
        screen.send(b"set /a 137+86\r");
        #[cfg(not(windows))]
        screen.send(b"echo $((137+86))\r");
        screen.wait_for("223")?;
        #[cfg(windows)]
        screen.send(b"\x1b[68;32;4;1;10;1_");
        #[cfg(not(windows))]
        screen.send(b"\x1b[100;7u");
        screen.wait_for("] Shell 3")?;
        #[cfg(not(windows))]
        {
            screen.send(b"yes x | head -c 262144; echo FLOOD_DONE\r");
            screen.wait_for("FLOOD_DONE")?;
        }
        screen.send(&[0x17]);
        screen.wait_until("the second shell closes", |text| !text.contains("Shell 3"))?;
        #[cfg(windows)]
        screen.send(b"\x1b[68;32;4;1;24;1_");
        #[cfg(not(windows))]
        screen.send(b"\x1b[100;6u");
        screen.wait_for("[3] New chat")?;
        #[cfg(windows)]
        screen.send(b"\x1b[90;44;26;1;24;1_");
        #[cfg(not(windows))]
        screen.send(b"\x1b[122;6u");
        screen.wait_for("Zoomed")?;
        screen.send(&[0x14]);
        screen.wait_for_prompt("Ask Claude main")?;
        screen.send(&[0x10]);
        screen.wait_for("Commands")?;
        screen.send(b"settings theme\r");
        screen.wait_for("smoke  ·  Active")?;
        screen.send(b"\x1b[A\r");
        screen.wait_for("nord  ·  Active")?;
        screen.send(b"\x1b[A\r");
        screen.wait_for("light  ·  Active")?;
        screen.escape();
        screen.wait_until("the settings overlay closes", |text| {
            !text.contains("smoke  ·  Active") && !text.contains("light  ·  Active")
        })?;
        screen.send(b"?");
        screen.wait_for("Keyboard shortcuts")?;
        screen.wait_for("New chat in this folder")?;
        screen.escape();
        screen.wait_until("the help overlay closes", |text| {
            !text.contains("Keyboard shortcuts")
        })?;
        screen.send(b"/quit\r");
        Ok::<(), String>(())
    })();

    if checks.is_err() {
        let _ = child.kill();
    }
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
    let prefs = fs::read_to_string(home.join("data/prefs.toml"));
    let _ = fs::remove_dir_all(&home);
    checks.unwrap();
    assert!(
        status.expect("the binary exits after /quit").success(),
        "the binary exits with success"
    );
    assert!(prefs.unwrap().contains("theme = \"light\""));
}

#[test]
fn starting_in_a_system_folder_opens_the_home_folder_instead() {
    let home = std::env::temp_dir().join(format!("hl-pty-system-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(home.join("config")).unwrap();
    fs::create_dir_all(home.join("data")).unwrap();
    let system = if cfg!(windows) {
        std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32")
    } else {
        std::path::PathBuf::from("/usr")
    };
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: ROWS,
            cols: COLS,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("a pseudo terminal");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command.cwd(&system);
    command.arg("--config-dir");
    command.arg(home.join("config"));
    command.arg("--data-dir");
    command.arg(home.join("data"));
    command.args(["--engine", "fake"]);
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
        raw: Vec::new(),
    };
    let checks = (|| {
        screen.wait_for("a system folder")?;
        screen.wait_for("  ~")?;
        screen.send(&[0x11]);
        Ok::<(), String>(())
    })();
    if checks.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    let _ = fs::remove_dir_all(&home);
    checks.unwrap();
}

#[test]
fn fake_codex_app_server() {
    if std::env::var_os("HL_FAKE_CODEX").is_none() {
        return;
    }
    let mut out = std::io::stdout();
    let mut send = |value: serde_json::Value| {
        writeln!(out, "{value}").unwrap();
        out.flush().unwrap();
    };
    for line in std::io::stdin().lines() {
        let Ok(message) = serde_json::from_str::<serde_json::Value>(&line.unwrap()) else {
            continue;
        };
        let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str()) else {
            continue;
        };
        let result = match method {
            "thread/start" => serde_json::json!({ "thread": { "id": "fake-thread" } }),
            "turn/start" => serde_json::json!({ "turn": { "id": "fake-turn" } }),
            _ => serde_json::json!({}),
        };
        send(serde_json::json!({ "id": id, "result": result }));
        if method == "turn/start" {
            let text = message["params"]["input"][0]["text"]
                .as_str()
                .unwrap_or_default();
            send(
                serde_json::json!({ "method": "item/agentMessage/delta", "params": {
                "threadId": "fake-thread", "itemId": "m", "delta": format!("FAKE CODEX heard {text}")
            } }),
            );
            if text == "draw the build pipeline" {
                for chunk in [
                    "\n\n```mermaid\nflowchart LR\nA[Compile] --> ",
                    "B[Test] --> C[Ship]\n```",
                    "\n\nVariance $\\sigma^2 = e^",
                    "{x}$ here.",
                ] {
                    send(
                        serde_json::json!({ "method": "item/agentMessage/delta", "params": {
                        "threadId": "fake-thread", "itemId": "m", "delta": chunk
                    } }),
                    );
                }
            }
            send(serde_json::json!({ "method": "turn/completed", "params": {
                "threadId": "fake-thread", "turn": { "id": "fake-turn", "status": "completed" }
            } }));
        }
    }
}

#[test]
fn sending_a_prompt_streams_the_reply_inside_hyperlattice() {
    let home = std::env::temp_dir().join(format!("hl-pty-in-app-{}", uuid::Uuid::new_v4()));
    let bin = home.join("bin");
    let workspace = home.join("workspace");
    for dir in [&bin, &workspace, &home.join("config"), &home.join("data")] {
        fs::create_dir_all(dir).unwrap();
    }
    let me = std::env::current_exe().unwrap();
    let serve = "fake_codex_app_server --exact --quiet --nocapture --test-threads=1";
    #[cfg(windows)]
    fs::write(
        bin.join("codex.cmd"),
        format!(
            "@echo off\r\nset HL_FAKE_CODEX=1\r\n\"{}\" {serve}\r\n",
            me.display()
        ),
    )
    .unwrap();
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = bin.join("codex");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nHL_FAKE_CODEX=1 exec '{}' {serve}\n",
                me.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(bin.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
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
    command.env("PATH", path);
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
        raw: Vec::new(),
    };
    let checks = (|| {
        screen.wait_for("Ask Codex Main anything")?;
        screen.send(b"draw the build pipeline\r");
        screen.wait_until("the reply next to the composer", |text| {
            text.contains("FAKE CODEX heard draw the build pipeline")
                && text.contains("│ Compile │──▶│ Test │──▶│ Ship │")
                && text.contains("Variance σ² = eˣ here.")
                && text.contains("Ask Codex Main")
        })?;
        if screen.parser.screen().alternate_screen() {
            screen.send(&[0x11]);
            Ok::<(), String>(())
        } else {
            Err("Hyperlattice left its own screen".into())
        }
    })();
    if checks.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    let _ = fs::remove_dir_all(&home);
    checks.unwrap();
}

#[test]
fn prompt_history_survives_restarting_the_binary() {
    let home = std::env::temp_dir().join(format!("hl-pty-history-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(home.join("config")).unwrap();
    fs::create_dir_all(home.join("data")).unwrap();
    fs::create_dir_all(home.join("workspace")).unwrap();
    let launch = || {
        let pty = native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("a pseudo terminal");
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_hyperlattice"));
        command.cwd(home.join("workspace"));
        command.arg("--config-dir");
        command.arg(home.join("config"));
        command.arg("--data-dir");
        command.arg(home.join("data"));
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
        let screen = Screen {
            output,
            input: pty.master.take_writer().unwrap(),
            parser: vt100::Parser::new(ROWS, COLS, 0),
            raw: Vec::new(),
        };
        (pty.master, child, screen)
    };
    let quit = |mut child: Box<dyn portable_pty::Child + Send + Sync>| {
        let deadline = Instant::now() + PATIENCE;
        loop {
            match child.try_wait().unwrap() {
                Some(status) => break Some(status),
                None if Instant::now() > deadline => {
                    let _ = child.kill();
                    break None;
                }
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    };
    let prompt = "remember this prompt across restarts";

    let (_master, child, mut screen) = launch();
    let first = (|| {
        screen.wait_for("anything")?;
        screen.send(prompt.as_bytes());
        screen.wait_for_prompt(prompt)?;
        screen.send(b"\r");
        screen.wait_until("an empty prompt", |text| {
            !text.contains(&format!("│ {prompt}"))
        })?;
        screen.send(&[0x11]);
        Ok::<(), String>(())
    })();
    let status = quit(child);
    let saved = fs::read_to_string(home.join("data/prompt-history.jsonl")).unwrap_or_default();

    let (_master, child, mut screen) = launch();
    let second = (|| {
        screen.wait_for("anything")?;
        screen.send(&[0x12]);
        screen.wait_for("Reverse search prompt history")?;
        screen.send(b"across rest");
        screen.wait_for(prompt)?;
        screen.send(b"\r");
        screen.wait_for_prompt(prompt)?;
        screen.send(&[0x11]);
        Ok::<(), String>(())
    })();
    let restarted = quit(child);
    let _ = fs::remove_dir_all(&home);
    first.unwrap();
    assert!(status.is_some_and(|status| status.success()));
    assert!(saved.contains(prompt), "saved history: {saved}");
    second.unwrap();
    assert!(restarted.is_some_and(|status| status.success()));
}

#[cfg(unix)]
#[test]
fn setup_guides_a_first_sign_in_with_the_official_cli() {
    let home = std::env::temp_dir().join(format!("hl-setup-smoke-{}", uuid::Uuid::new_v4()));
    let bin = home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    fs::write(
        &codex,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'codex 1.0.0'; exit 0; fi\nif [ \"$1\" = \"login\" ] && [ \"$2\" = \"status\" ]; then test -f \"$HOME/.codex/auth.json\"; exit $?; fi\nif [ \"$1\" = \"login\" ]; then mkdir -p \"$HOME/.codex\" && echo '{}' > \"$HOME/.codex/auth.json\"; exit 0; fi\nexit 1\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o755)).unwrap();

    let setup_rows = 48;
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: setup_rows,
            cols: COLS,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("a pseudo terminal");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command.arg("setup");
    command.env("HOME", &home);
    command.env("CODEX_HOME", home.join(".codex"));
    command.env(
        "PATH",
        format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
    );
    let mut child = pty.slave.spawn_command(command).expect("setup starts");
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
        parser: vt100::Parser::new(setup_rows, COLS, 0),
        raw: Vec::new(),
    };

    let result: Result<(), String> = (|| {
        screen.wait_for("codex 1.0.0")?;
        screen.wait_for("Choice:")?;
        screen.send(b"1\r");
        screen.wait_for("Codex is connected")?;
        if !String::from_utf8_lossy(&screen.raw).contains("Folders") {
            return Err("setup output did not include the folders section".to_owned());
        }
        Ok(())
    })();
    let _ = child.kill();
    let _ = child.wait();
    result.unwrap();
    assert!(home.join(".codex/auth.json").is_file());
}

#[test]
#[ignore = "requires local sshd and hyperlattice installed in ~/.local/bin"]
fn remote_mux_shell_streams_output_in_the_split_screen() {
    let home = std::env::temp_dir().join(format!("hl-remote-pty-{}", uuid::Uuid::new_v4()));
    let config = home.join("config");
    let data = home.join("data");
    let workspace = home.join("workspace");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    fs::write(
        config.join("hosts.json"),
        "[{\"name\":\"local\",\"endpoint\":\"ssh://localhost/127.0.0.1:7411\",\"tags\":[\"linux\"],\"repos\":[\"hyperlattice\"]}]",
    )
    .unwrap();

    let pty = native_pty_system()
        .openpty(PtySize {
            rows: ROWS,
            cols: COLS,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("a pseudo terminal");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command.cwd(workspace);
    command.env("COLORTERM", "truecolor");
    #[cfg(not(windows))]
    command.env("SHELL", "/bin/sh");
    command.arg("--config-dir");
    command.arg(config);
    command.arg("--data-dir");
    command.arg(data);
    command.args(["--engine", "fake"]);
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
        raw: Vec::new(),
    };

    let result = (|| {
        screen.wait_for("≡  Workspace")?;
        screen.send(b"/spawn --node auto --require tag:linux --require repo:hyperlattice echo REMOTE_PANE_OK\r");
        screen.wait_for("[local]")?;
        screen.wait_for("REMOTE_PANE_OK")?;
        screen.wait_until("the remote connection becomes live", |text| {
            !text.contains("connecting") && !text.contains("reconnecting")
        })?;
        screen.send(b"echo REMOTE_INPUT_OK\r");
        screen.wait_for("REMOTE_INPUT_OK")?;
        screen.send(b"printf '\\033]0;REMOTE_TITLE\\007'\r");
        screen.wait_for("REMOTE_TITLE")?;
        Ok::<(), String>(())
    })();
    let _ = child.kill();
    let _ = child.wait();
    result.unwrap();
}

#[cfg(not(windows))]
fn ssh_transport_pids() -> Vec<u32> {
    let output = Command::new("pgrep")
        .args(["-f", "--", "-W 127[.]0[.]0[.]1:7411"])
        .output()
        .expect("pgrep runs");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

#[cfg(not(windows))]
fn marker_numbers(text: &str, marker: &str) -> Vec<u32> {
    let mut numbers = Vec::new();
    let mut rest = text;
    while let Some(index) = rest.find(marker) {
        let after = &rest[index + marker.len()..];
        let digits: String = after
            .chars()
            .take_while(|character| character.is_ascii_digit())
            .collect();
        if let Ok(number) = digits.parse()
            && !digits.is_empty()
        {
            numbers.push(number);
        }
        rest = &after[digits.len().min(after.len())..];
    }
    numbers
}

#[cfg(not(windows))]
fn contiguous_tail(numbers: &[u32], count: usize) -> bool {
    numbers.len() >= count
        && numbers[numbers.len() - count..]
            .windows(2)
            .all(|pair| pair[1] == pair[0] + 1)
}

#[test]
#[ignore = "requires local sshd and hyperlattice installed in ~/.local/bin"]
#[cfg(not(windows))]
fn remote_mux_shell_recovers_contiguous_output_after_transport_reconnect() {
    let home = std::env::temp_dir().join(format!("hl-remote-reconnect-{}", uuid::Uuid::new_v4()));
    let config = home.join("config");
    let data = home.join("data");
    let workspace = home.join("workspace");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    fs::write(
        config.join("hosts.json"),
        "[{\"name\":\"local\",\"endpoint\":\"ssh://localhost/127.0.0.1:7411\"}]",
    )
    .unwrap();

    fs::write(
        home.join("loop.sh"),
        "#!/bin/sh\ni=0\nwhile [ \"$i\" -lt 500 ]; do\n  echo HLGAP$i\n  i=$((i + 1))\n  sleep 0.02\ndone\n",
    )
    .unwrap();

    let before = ssh_transport_pids();
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: ROWS,
            cols: COLS,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("a pseudo terminal");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command.cwd(workspace);
    command.env("COLORTERM", "truecolor");
    let runtime_id = uuid::Uuid::new_v4().simple().to_string();
    let runtime_dir = std::env::temp_dir().join(format!("h{}", &runtime_id[..8]));
    fs::create_dir_all(&runtime_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    command.env("XDG_RUNTIME_DIR", &runtime_dir);
    command.env("SHELL", "/bin/sh");
    command.arg("--config-dir");
    command.arg(config);
    command.arg("--data-dir");
    command.arg(data);
    command.args(["--engine", "fake"]);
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
        raw: Vec::new(),
    };

    let result = (|| {
        screen.wait_for("≡  Workspace")?;
        screen.send(
            format!(
                "/spawn --node local sh {}\r",
                home.join("loop.sh").display()
            )
            .as_bytes(),
        );
        screen.wait_for("HLGAP0")?;
        let transports: Vec<u32> = ssh_transport_pids()
            .into_iter()
            .filter(|pid| !before.contains(pid))
            .collect();
        if transports.is_empty() {
            return Err("could not identify the remote SSH transport process".into());
        }
        for pid in transports {
            let status = Command::new("kill")
                .arg(pid.to_string())
                .status()
                .expect("kill runs");
            if !status.success() {
                return Err(format!("could not kill SSH transport process {pid}"));
            }
        }
        screen.wait_until("contiguous output after SSH reconnect", |text| {
            let numbers = marker_numbers(text, "HLGAP");
            numbers.last().is_some_and(|last| *last >= 240) && contiguous_tail(&numbers, 12)
        })?;
        Ok::<(), String>(())
    })();
    let _ = child.kill();
    let _ = child.wait();
    result.unwrap();
}

#[test]
#[ignore = "requires local sshd and hyperlattice installed in ~/.local/bin"]
#[cfg(not(windows))]
fn remote_mux_shell_recovers_input_after_server_restart() {
    let home = std::env::temp_dir().join(format!("hl-remote-restart-{}", uuid::Uuid::new_v4()));
    let config = home.join("config");
    let data = home.join("data");
    let workspace = home.join("workspace");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    fs::write(
        config.join("hosts.json"),
        "[{\"name\":\"local\",\"endpoint\":\"ssh://localhost/127.0.0.1:7411\"}]",
    )
    .unwrap();

    let pty = native_pty_system()
        .openpty(PtySize {
            rows: ROWS,
            cols: COLS,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("a pseudo terminal");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_hyperlattice"));
    command.cwd(workspace);
    command.env("COLORTERM", "truecolor");
    let runtime_id = uuid::Uuid::new_v4().simple().to_string();
    let runtime_dir = std::env::temp_dir().join(format!("h{}", &runtime_id[..8]));
    fs::create_dir_all(&runtime_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    command.env("XDG_RUNTIME_DIR", &runtime_dir);
    command.env("SHELL", "/bin/sh");
    command.arg("--config-dir");
    command.arg(config);
    command.arg("--data-dir");
    command.arg(data);
    command.args(["--engine", "fake"]);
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
        raw: Vec::new(),
    };

    let result = (|| {
        screen.wait_for("≡  Workspace")?;
        screen.send(b"/spawn --node local\r");
        screen.wait_for("[local]")?;
        screen.wait_until("the remote connection becomes live", |text| {
            !text.contains("connecting") && !text.contains("reconnecting")
        })?;
        screen.send(b"echo HL_BEFORE_RESTART\r");
        screen.wait_for("HL_BEFORE_RESTART")?;
        let status = Command::new(env!("CARGO_BIN_EXE_hyperlattice"))
            .args(["mux", "server", "stop"])
            .status()
            .expect("mux server stop runs");
        if !status.success() {
            return Err("could not stop the mux server".into());
        }
        screen.send(b"echo HL_AFTER_RESTART\r");
        screen.wait_until("remote input resumes after mux server restart", |text| {
            text.contains("HL_AFTER_RESTART")
        })?;
        Ok::<(), String>(())
    })();
    let _ = child.kill();
    let _ = child.wait();
    result.unwrap();
}
