use super::client::CloudError;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
}

impl CommandSpec {
    pub fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
        }
    }

    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn display_lossy(&self) -> String {
        let mut parts = vec![self.program.to_string_lossy().into_owned()];
        parts.extend(
            self.args
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned()),
        );
        parts.join(" ")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloudCliPrompt {
    Interactive,
    Inline(String),
    File(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudCliSpawnOptions {
    pub prompt: CloudCliPrompt,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    pub respect_workspace_trust: Option<bool>,
    pub cwd: Option<PathBuf>,
}

impl Default for CloudCliSpawnOptions {
    fn default() -> Self {
        Self {
            prompt: CloudCliPrompt::Interactive,
            model: None,
            permission_mode: None,
            respect_workspace_trust: None,
            cwd: None,
        }
    }
}

/// Exit metadata for an interactive handoff command. Output is inherited by
/// the terminal rather than captured, so memory use does not grow with the
/// amount of transcript or ssh output written while the user is attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InteractiveCommandOutcome {
    pub success: bool,
    pub exit_code: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevinCloudCli {
    program: OsString,
}

impl Default for DevinCloudCli {
    fn default() -> Self {
        Self::new("devin")
    }
}

impl DevinCloudCli {
    pub fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
        }
    }

    /// Builds the CLI-authenticated cloud spawn command. Inline prompts use the
    /// documented `--` positional form so prompts beginning with a dash cannot
    /// be mistaken for CLI flags.
    pub fn spawn_command(&self, options: &CloudCliSpawnOptions) -> CommandSpec {
        let mut command = CommandSpec::new(self.program.clone()).arg("--cloud");
        if let Some(model) = &options.model {
            command = command.args([OsString::from("--model"), OsString::from(model)]);
        }
        if let Some(mode) = &options.permission_mode {
            command = command.args([OsString::from("--permission-mode"), OsString::from(mode)]);
        }
        if let Some(respect) = options.respect_workspace_trust {
            command = command.args([
                OsString::from("--respect-workspace-trust"),
                OsString::from(if respect { "true" } else { "false" }),
            ]);
        }
        match &options.prompt {
            CloudCliPrompt::Interactive => {}
            CloudCliPrompt::Inline(prompt) => {
                command = command.args([
                    OsString::from("-p"),
                    OsString::from("--"),
                    OsString::from(prompt),
                ]);
            }
            CloudCliPrompt::File(path) => {
                command = command.args([
                    OsString::from("-p"),
                    OsString::from("--prompt-file"),
                    path.as_os_str().to_owned(),
                ]);
            }
        }
        if let Some(cwd) = &options.cwd {
            command = command.cwd(cwd);
        }
        command
    }

    pub fn attach_command(&self, session_id_or_url: impl AsRef<OsStr>) -> CommandSpec {
        CommandSpec::new(self.program.clone()).args([
            "--cloud".into(),
            "--resume".into(),
            session_id_or_url.as_ref().to_owned(),
        ])
    }

    pub fn ssh_command<I, S>(
        &self,
        session_id_or_url: impl AsRef<OsStr>,
        extra_args: I,
    ) -> CommandSpec
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let mut command = CommandSpec::new(self.program.clone())
            .args(["ssh".into(), session_id_or_url.as_ref().to_owned()]);
        command.args.extend(extra_args.into_iter().map(Into::into));
        command
    }

    /// Runs a CLI cloud spawn and extracts a cloud session id when the CLI
    /// prints one. API-backed spawning is preferred when available because it
    /// returns structured metadata; this fallback supports CLI-authenticated
    /// installations and never invokes a shell.
    pub async fn spawn(
        &self,
        options: &CloudCliSpawnOptions,
    ) -> Result<CliSpawnResult, CloudError> {
        let spec = self.spawn_command(options);
        let mut command = crate::process::command(&spec.program);
        command
            .args(&spec.args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        if let Some(cwd) = &spec.cwd {
            command.current_dir(cwd);
        }
        let mut child = command
            .spawn()
            .map_err(|_| CloudError::Transport("could not start the Devin CLI"))?;
        let mut child_stdout = child
            .stdout
            .take()
            .ok_or(CloudError::Transport("could not capture Devin CLI output"))?;
        let mut child_stderr = child
            .stderr
            .take()
            .ok_or(CloudError::Transport("could not capture Devin CLI output"))?;
        let stdout_task = read_bounded_pipe(&mut child_stdout);
        let stderr_task = read_bounded_pipe(&mut child_stderr);
        let (stdout_result, stderr_result) = tokio::join!(stdout_task, stderr_task);
        let stdout_pipe = stdout_result
            .map_err(|_| CloudError::Transport("could not read the Devin CLI output"))?;
        let stderr_pipe = stderr_result
            .map_err(|_| CloudError::Transport("could not read the Devin CLI output"))?;
        let status = child
            .wait()
            .await
            .map_err(|_| CloudError::Transport("could not wait for the Devin CLI"))?;
        let stdout = String::from_utf8_lossy(&stdout_pipe.bytes).into_owned();
        let stderr = String::from_utf8_lossy(&stderr_pipe.bytes).into_owned();
        if !status.success() {
            return Err(CloudError::Transport("Devin CLI cloud spawn failed"));
        }
        let url = stdout_pipe.url.clone().or(stderr_pipe.url.clone());
        let session_id = url
            .as_deref()
            .and_then(extract_session_id)
            .or(stdout_pipe.session_id)
            .or(stderr_pipe.session_id);
        let url = url.or_else(|| {
            session_id
                .as_ref()
                .map(|id| format!("https://app.devin.ai/sessions/{id}"))
        });
        Ok(CliSpawnResult {
            stdout,
            stderr,
            session_id,
            url,
        })
    }

    /// Runs an interactive command with the user's terminal attached directly.
    /// Unlike spawn output capture, this stores no stdout/stderr in memory and
    /// therefore remains bounded for long attach or ssh sessions.
    pub async fn run_interactive(
        &self,
        spec: &CommandSpec,
    ) -> Result<InteractiveCommandOutcome, CloudError> {
        let mut command = crate::process::command(&spec.program);
        command
            .args(&spec.args)
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true);
        if let Some(cwd) = &spec.cwd {
            command.current_dir(cwd);
        }
        let mut child = command
            .spawn()
            .map_err(|_| CloudError::Transport("could not start the Devin CLI"))?;
        let status = child
            .wait()
            .await
            .map_err(|_| CloudError::Transport("could not wait for the Devin CLI"))?;
        Ok(InteractiveCommandOutcome {
            success: status.success(),
            exit_code: status.code(),
        })
    }
}

const MAX_SPAWN_PIPE_BYTES: usize = 64 * 1024;
const SESSION_SCAN_WINDOW_BYTES: usize = 8 * 1024;

struct BoundedPipeOutput {
    bytes: Vec<u8>,
    session_id: Option<String>,
    url: Option<String>,
}

#[derive(Default)]
struct PipeMetadataScanner {
    scan_window: Vec<u8>,
    session_id: Option<String>,
    url: Option<String>,
}

impl PipeMetadataScanner {
    fn scan(&mut self, input: &[u8]) {
        if self.url.is_some() {
            return;
        }
        self.scan_window.extend_from_slice(input);
        self.scan_window(false);
        if self.scan_window.len() > SESSION_SCAN_WINDOW_BYTES {
            let excess = self.scan_window.len() - SESSION_SCAN_WINDOW_BYTES;
            self.scan_window.drain(..excess);
        }
    }

    fn finish(&mut self) {
        self.scan_window(true);
        if let Some(url) = &self.url {
            self.session_id = extract_session_id(url);
        }
    }

    fn scan_window(&mut self, end_of_stream: bool) {
        let scan_text = String::from_utf8_lossy(&self.scan_window);
        if self.url.is_none() {
            self.url = extract_complete_session_url(&scan_text, end_of_stream);
        }
        if self.session_id.is_none() {
            self.session_id = extract_complete_bare_session_id(&scan_text, end_of_stream);
        }
    }
}

fn extract_complete_session_url(text: &str, end_of_stream: bool) -> Option<String> {
    const PREFIX: &str = "https://app.devin.ai/sessions/";
    let mut offset = 0;
    while let Some(found) = text[offset..].find(PREFIX) {
        let start = offset + found;
        let tail = &text[start..];
        let end = tail.find(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']' | ',' | ';')
        });
        if let Some(end) = end {
            let url = tail[..end].trim_end_matches(['.', ',', ';']);
            if url.len() > PREFIX.len() {
                return Some(url.to_owned());
            }
        } else if end_of_stream {
            let url = tail.trim_end_matches(['.', ',', ';']);
            if url.len() > PREFIX.len() {
                return Some(url.to_owned());
            }
        }
        offset = start + PREFIX.len();
    }
    None
}

fn extract_complete_bare_session_id(text: &str, end_of_stream: bool) -> Option<String> {
    let bytes = text.as_bytes();
    let mut offset = 0;
    while let Some(found) = memchr::memmem::find(&bytes[offset..], b"devin-") {
        let start = offset + found;
        let mut end = start + 6;
        while end < bytes.len()
            && matches!(bytes[end], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_')
        {
            end += 1;
        }
        if (end < bytes.len() || end_of_stream) && end - start >= 12 {
            return Some(text[start..end].to_owned());
        }
        offset = end.max(start + 6);
    }
    None
}

/// Drains one child pipe without materializing unbounded output. A small
/// rolling window is scanned incrementally so session metadata is still found
/// even when verbose CLI output exceeds the retained diagnostic prefix.
async fn read_bounded_pipe(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
) -> std::io::Result<BoundedPipeOutput> {
    use tokio::io::AsyncReadExt as _;

    let mut bytes = Vec::new();
    let mut scanner = PipeMetadataScanner::default();
    let mut chunk = [0u8; 8192];
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        let input = &chunk[..read];
        let remaining = MAX_SPAWN_PIPE_BYTES.saturating_sub(bytes.len());
        bytes.extend_from_slice(&input[..input.len().min(remaining)]);
        scanner.scan(input);
    }
    scanner.finish();
    Ok(BoundedPipeOutput {
        bytes,
        session_id: scanner.session_id,
        url: scanner.url,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliSpawnResult {
    pub stdout: String,
    pub stderr: String,
    pub session_id: Option<String>,
    pub url: Option<String>,
}

pub fn extract_session_url(text: &str) -> Option<String> {
    let start = text.find("https://app.devin.ai/sessions/")?;
    let tail = &text[start..];
    let end = tail
        .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']'))
        .unwrap_or(tail.len());
    Some(tail[..end].trim_end_matches(['.', ',', ';']).to_owned())
}

pub fn extract_session_id(text: &str) -> Option<String> {
    if let Some(url) = extract_session_url(text)
        && let Some(id) = url.rsplit('/').next()
    {
        return Some(id.to_owned());
    }
    let mut offset = 0;
    while let Some(found) = memchr::memmem::find(&text.as_bytes()[offset..], b"devin-") {
        let start = offset + found;
        let bytes = text.as_bytes();
        let mut end = start + 6;
        while end < bytes.len()
            && matches!(bytes[end], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_')
        {
            end += 1;
        }
        if end - start >= 12 {
            return Some(text[start..end].to_owned());
        }
        offset = end;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn builds_non_interactive_cloud_spawn_without_shell_interpretation() {
        let cli = DevinCloudCli::default();
        let options = CloudCliSpawnOptions {
            prompt: CloudCliPrompt::Inline("--not-a-flag fix tests".to_owned()),
            model: Some("fusion".to_owned()),
            permission_mode: Some("smart".to_owned()),
            respect_workspace_trust: Some(false),
            cwd: Some(PathBuf::from("/tmp/project")),
        };
        let command = cli.spawn_command(&options);
        let args: Vec<_> = command
            .args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect();
        assert_eq!(args[0], "--cloud");
        assert!(args.windows(2).any(|pair| pair == ["-p", "--"]));
        assert!(args.iter().any(|arg| arg == "--not-a-flag fix tests"));
        assert_eq!(command.cwd.as_deref(), Some(Path::new("/tmp/project")));
    }

    #[test]
    fn builds_attach_and_ssh_handoff_commands() {
        let cli = DevinCloudCli::default();
        assert_eq!(
            cli.attach_command("devin-abc").display_lossy(),
            "devin --cloud --resume devin-abc"
        );
        assert_eq!(
            cli.ssh_command("devin-abc", ["-L", "8080:localhost:8080"])
                .display_lossy(),
            "devin ssh devin-abc -L 8080:localhost:8080"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn interactive_handoff_returns_exit_metadata_without_capturing_output() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("mock-devin");
        std::fs::write(&program, "#!/bin/sh\nexit 7\n").unwrap();
        let mut permissions = std::fs::metadata(&program).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&program, permissions).unwrap();
        let cli = DevinCloudCli::new(&program);
        let outcome = cli
            .run_interactive(&cli.attach_command("devin-one"))
            .await
            .unwrap();
        assert!(!outcome.success);
        assert_eq!(outcome.exit_code, Some(7));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_bounds_verbose_output_and_still_extracts_session_metadata() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("mock-devin");
        std::fs::write(
            &program,
            "#!/bin/sh
python3 -c 'print(\"x\" * 200000); print(\"https://app.devin.ai/sessions/devin-late123456\")'
",
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&program).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&program, permissions).unwrap();
        let cli = DevinCloudCli::new(&program);
        let result = cli.spawn(&CloudCliSpawnOptions::default()).await.unwrap();
        assert!(result.stdout.len() <= MAX_SPAWN_PIPE_BYTES);
        assert_eq!(result.session_id.as_deref(), Some("devin-late123456"));
        assert_eq!(
            result.url.as_deref(),
            Some("https://app.devin.ai/sessions/devin-late123456")
        );
    }

    #[test]
    fn pipe_scanner_waits_for_split_session_urls_to_complete() {
        let mut scanner = PipeMetadataScanner::default();
        scanner.scan(b"open https://app.devin.ai/sessions/devin-la");
        assert_eq!(scanner.url, None);
        scanner.scan(b"te123456 done");
        scanner.finish();
        assert_eq!(
            scanner.url.as_deref(),
            Some("https://app.devin.ai/sessions/devin-late123456")
        );
        assert_eq!(scanner.session_id.as_deref(), Some("devin-late123456"));
    }

    #[test]
    fn pipe_scanner_preserves_read_overlap_for_bare_session_ids() {
        let mut scanner = PipeMetadataScanner::default();
        let mut first = vec![b'x'; SESSION_SCAN_WINDOW_BYTES - 4];
        first.extend_from_slice(b"devi");
        let mut second = b"n-abcd123456 done ".to_vec();
        second.resize(SESSION_SCAN_WINDOW_BYTES, b'x');
        scanner.scan(&first);
        scanner.scan(&second);
        scanner.finish();
        assert_eq!(scanner.session_id.as_deref(), Some("devin-abcd123456"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_prefers_explicit_url_identity_over_mismatched_bare_id() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("mock-devin");
        std::fs::write(
            &program,
            "#!/bin/sh
echo devin-older123456
echo https://app.devin.ai/sessions/devin-newer456789 >&2
",
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&program).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&program, permissions).unwrap();
        let cli = DevinCloudCli::new(&program);
        let result = cli.spawn(&CloudCliSpawnOptions::default()).await.unwrap();
        assert_eq!(result.session_id.as_deref(), Some("devin-newer456789"));
        assert_eq!(
            result.url.as_deref(),
            Some("https://app.devin.ai/sessions/devin-newer456789")
        );
    }

    #[test]
    fn extracts_cloud_session_ids_and_urls_from_cli_output() {
        assert_eq!(
            extract_session_url("open https://app.devin.ai/sessions/devin-abc123, done"),
            Some("https://app.devin.ai/sessions/devin-abc123".to_owned())
        );
        assert_eq!(
            extract_session_id("session devin-0123456789abcdef started"),
            Some("devin-0123456789abcdef".to_owned())
        );
    }
}
