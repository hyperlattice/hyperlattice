use hl_core::{
    AccountId, AgentEvent, Attachment, EngineEvent, ModeInfo, ModelInfo, PermissionKind,
    PermissionOption, PlanDecision, ProviderError, RequestId, ReviewTarget, SessionConfig,
    SessionId, SessionSetting, SessionStatus, SlashCommand, StopReason, ToolKind,
};
use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::process::Child;
use tokio::sync::mpsc;

const STDERR_LINES: usize = 20;
const MAX_STDERR_LINE_BYTES: usize = 4096;

pub(crate) type BoxedReader = Pin<Box<dyn AsyncRead + Send>>;
pub(crate) type BoxedWriter = Pin<Box<dyn AsyncWrite + Send>>;

pub(crate) const MAX_RPC_LINE_BYTES: usize = 16 * 1024 * 1024;

pub(crate) struct RpcLines<R: AsyncRead + Unpin> {
    reader: BufReader<R>,
    pending: Vec<u8>,
}

impl<R: AsyncRead + Unpin> RpcLines<R> {
    pub(crate) fn new(reader: R) -> Self {
        Self {
            reader: BufReader::new(reader),
            pending: Vec::new(),
        }
    }

    pub(crate) async fn next_line(&mut self) -> std::io::Result<Option<String>> {
        loop {
            let (count, newline) = {
                let available = self.reader.fill_buf().await?;
                if available.is_empty() {
                    if self.pending.is_empty() {
                        return Ok(None);
                    }
                    let bytes = std::mem::take(&mut self.pending);
                    return String::from_utf8(bytes).map(Some).map_err(|error| {
                        std::io::Error::new(std::io::ErrorKind::InvalidData, error)
                    });
                }
                let newline = memchr::memchr(b'\n', available);
                let count = newline.map_or(available.len(), |index| index + 1);
                if self.pending.len() + count > MAX_RPC_LINE_BYTES + usize::from(newline.is_some())
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "agent protocol line exceeded the size limit",
                    ));
                }
                self.pending.extend_from_slice(&available[..count]);
                (count, newline.is_some())
            };
            self.reader.consume(count);
            if newline {
                let mut bytes = std::mem::take(&mut self.pending);
                if bytes.ends_with(b"\n") {
                    bytes.pop();
                    if bytes.ends_with(b"\r") {
                        bytes.pop();
                    }
                }
                return String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error));
            }
        }
    }

    async fn next_lossy_line(&mut self, limit: usize) -> std::io::Result<Option<String>> {
        loop {
            let (count, newline) = {
                let available = self.reader.fill_buf().await?;
                if available.is_empty() {
                    if self.pending.is_empty() {
                        return Ok(None);
                    }
                    let mut bytes = std::mem::take(&mut self.pending);
                    if bytes.ends_with(b"\r") {
                        bytes.pop();
                    }
                    return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
                }
                let newline = memchr::memchr(b'\n', available);
                let count = newline.map_or(available.len(), |index| index + 1);
                let content = count - usize::from(newline.is_some());
                let copy = content.min(limit.saturating_sub(self.pending.len()));
                self.pending.extend_from_slice(&available[..copy]);
                (count, newline.is_some())
            };
            self.reader.consume(count);
            if newline {
                let mut bytes = std::mem::take(&mut self.pending);
                if bytes.ends_with(b"\r") {
                    bytes.pop();
                }
                return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
            }
        }
    }
}

pub(crate) struct Transport {
    pub reader: BoxedReader,
    pub writer: BoxedWriter,
    pub stderr: Arc<Mutex<VecDeque<String>>>,
    pub _child: Option<Child>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct AgentCommand {
    pub programs: Vec<(String, Vec<String>)>,
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ForkLaunch {
    pub thread_id: String,
    pub before_turn_id: Option<String>,
}

pub(crate) struct LaunchSpec {
    pub session: SessionId,
    pub account: AccountId,
    pub label: &'static str,
    pub handshake: Duration,
    pub cwd: PathBuf,
    pub native_id: Option<String>,
    pub fork: Option<ForkLaunch>,
    pub config: SessionConfig,
    pub command: Result<AgentCommand, String>,
    pub acp_auth_method: Option<&'static str>,
    pub warm: bool,
}

pub(crate) enum SessionControl {
    Prompt {
        text: String,
        attachments: Vec<Attachment>,
    },
    Steer {
        text: String,
        attachments: Vec<Attachment>,
    },
    Compact {
        instructions: Option<String>,
    },
    Review(ReviewTarget),
    Cancel,
    RespondPermission {
        request: RequestId,
        option: String,
    },
    RespondQuestion {
        request: RequestId,
        answers: Vec<(String, String)>,
    },
    RespondPlan {
        request: RequestId,
        decision: PlanDecision,
    },
    SetSetting(SessionSetting),
    Close,
}

pub(crate) enum SessionNotice {
    Bound {
        session: SessionId,
        native_id: String,
    },
    Title {
        session: SessionId,
        title: String,
    },
    Capabilities {
        account: AccountId,
        models: Option<Vec<ModelInfo>>,
        modes: Option<Vec<ModeInfo>>,
        efforts: Option<Vec<String>>,
        slash_commands: Option<Vec<SlashCommand>>,
    },
    ModeChanged {
        session: SessionId,
        mode: String,
    },
    ModelChanged {
        session: SessionId,
        model: String,
    },
    EffortChanged {
        session: SessionId,
        effort: String,
    },
    TurnFinished {
        session: SessionId,
        account: AccountId,
    },
    StartupCancelled {
        session: SessionId,
    },
    Disconnected {
        session: SessionId,
    },
}

pub(crate) type ConnectFuture = Pin<Box<dyn Future<Output = Result<Transport, String>> + Send>>;
pub(crate) type Connector = Arc<dyn Fn(&LaunchSpec) -> ConnectFuture + Send + Sync>;

pub(crate) type AgentHandle = mpsc::UnboundedSender<SessionControl>;

pub(crate) fn process_connector() -> Connector {
    Arc::new(|spec| {
        let command = spec.command.clone();
        let cwd = spec.cwd.clone();
        let label = spec.label;
        Box::pin(async move { spawn_process(&command?, &cwd, label) })
    })
}

fn spawn_process(command: &AgentCommand, cwd: &Path, label: &str) -> Result<Transport, String> {
    let spawn = |program: &str, args: &[String]| {
        let mut process = crate::process::command(program);
        process
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if cwd.is_dir() {
            process.current_dir(cwd);
        }
        for key in &command.env_remove {
            process.env_remove(key);
        }
        process.envs(command.env.iter().map(|(key, value)| (key, value)));
        process.spawn()
    };
    let mut tried = Vec::new();
    let mut child = None;
    'programs: for (program, args) in &command.programs {
        let mut names = vec![program.clone()];
        if cfg!(windows) {
            names.extend([format!("{program}.exe"), format!("{program}.cmd")]);
        }
        for name in names {
            match spawn(&name, args) {
                Ok(spawned) => {
                    child = Some(spawned);
                    break 'programs;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("Could not start {label}: {error}")),
            }
        }
        tried.push(format!("`{program}`"));
    }
    let mut child =
        child.ok_or_else(|| format!("{label} needs {} on PATH.", tried.join(" or ")))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| format!("Could not open {label} stdin."))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("Could not open {label} stdout."))?;
    let stderr_buf = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_LINES)));
    if let Some(stderr) = child.stderr.take() {
        let capture = Arc::clone(&stderr_buf);
        tokio::spawn(async move {
            let mut lines = RpcLines::new(stderr);
            while let Ok(Some(line)) = lines.next_lossy_line(MAX_STDERR_LINE_BYTES).await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(mut guard) = capture.lock() {
                    if guard.len() >= STDERR_LINES {
                        guard.pop_front();
                    }
                    guard.push_back(trimmed.to_owned());
                }
            }
        });
    }
    Ok(Transport {
        reader: Box::pin(stdout),
        writer: Box::pin(stdin),
        stderr: stderr_buf,
        _child: Some(child),
    })
}

pub(crate) fn last_stderr(stderr: &Mutex<VecDeque<String>>, fallback: &str) -> String {
    match stderr.lock().ok().and_then(|guard| guard.back().cloned()) {
        Some(line) => format!("{fallback}: {line}"),
        None => fallback.to_owned(),
    }
}

pub(crate) fn cancel_startup(
    events: &mpsc::UnboundedSender<EngineEvent>,
    notices: &mpsc::UnboundedSender<SessionNotice>,
    session: SessionId,
) {
    let _ = events.send(EngineEvent::Agent {
        session,
        event: AgentEvent::TurnEnded(StopReason::Cancelled),
    });
    let _ = events.send(EngineEvent::SessionStatus {
        session,
        status: SessionStatus::Idle,
    });
    let _ = notices.send(SessionNotice::StartupCancelled { session });
}

pub(crate) fn startup_failed(
    events: &mpsc::UnboundedSender<EngineEvent>,
    notices: &mpsc::UnboundedSender<SessionNotice>,
    session: SessionId,
    message: String,
    quiet: bool,
) {
    if quiet {
        let _ = notices.send(SessionNotice::Disconnected { session });
    } else {
        fail_session(events, notices, session, message);
    }
}

pub(crate) fn fail_session(
    events: &mpsc::UnboundedSender<EngineEvent>,
    notices: &mpsc::UnboundedSender<SessionNotice>,
    session: SessionId,
    message: String,
) {
    let _ = events.send(EngineEvent::Agent {
        session,
        event: AgentEvent::Error(ProviderError {
            message,
            retryable: true,
        }),
    });
    let _ = events.send(EngineEvent::SessionStatus {
        session,
        status: SessionStatus::Failed,
    });
    let _ = notices.send(SessionNotice::Disconnected { session });
}

pub(crate) fn review_prompt(target: &ReviewTarget) -> String {
    match target {
        ReviewTarget::Uncommitted => "/review".into(),
        ReviewTarget::BaseBranch(branch) => format!("/review {branch}"),
        ReviewTarget::Commit(commit) => format!("/review {commit}"),
        ReviewTarget::Custom(note) => format!("/review {note}"),
    }
}

pub(crate) fn compact_prompt(instructions: Option<&str>) -> String {
    match instructions.filter(|text| !text.trim().is_empty()) {
        Some(text) => format!("/compact {text}"),
        None => "/compact".into(),
    }
}

fn skip_leading_combining_marks(text: &str, mut start: usize) -> usize {
    while let Some(character) = text.get(start..).and_then(|tail| tail.chars().next()) {
        if !unicode_normalization::char::is_combining_mark(character) {
            break;
        }
        start += character.len_utf8();
    }
    start
}

fn tail_start(text: &str, limit: usize) -> usize {
    let mut start = text.len().saturating_sub(limit);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    skip_leading_combining_marks(text, start)
}

pub(crate) fn push_tail(text: &mut String, delta: &str, limit: usize) -> bool {
    if delta.len() >= limit {
        let truncated = !text.is_empty() || delta.len() > limit;
        let start = tail_start(delta, limit);
        text.clear();
        text.push_str(&delta[start..]);
        return truncated;
    }
    let overflow = (text.len() + delta.len()).saturating_sub(limit);
    if overflow > 0 {
        let mut start = overflow;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        text.drain(..skip_leading_combining_marks(text, start));
    }
    text.push_str(delta);
    overflow > 0
}

pub(crate) fn clip_tail(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let start = tail_start(text, limit);
    format!("…{}", &text[start..])
}

pub(crate) fn auto_approval(
    permission: Option<&str>,
    kind: ToolKind,
    options: &[PermissionOption],
) -> Option<String> {
    let approves = match permission? {
        "bypass" | "full-access" => true,
        "accept-edits" => matches!(kind, ToolKind::Edit | ToolKind::Delete | ToolKind::Move),
        _ => false,
    };
    if !approves {
        return None;
    }
    [PermissionKind::AllowOnce, PermissionKind::AllowAlways]
        .iter()
        .find_map(|wanted| options.iter().find(|option| option.kind == *wanted))
        .map(|option| option.id.clone())
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use serde_json::Value;
    use tokio::io::{AsyncWriteExt, DuplexStream, Lines, ReadHalf, WriteHalf, duplex};

    pub(crate) struct Peer {
        pub(crate) lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
        writer: WriteHalf<DuplexStream>,
    }

    impl Peer {
        pub(crate) async fn read(&mut self) -> Value {
            let line = self
                .lines
                .next_line()
                .await
                .unwrap()
                .expect("a client frame");
            serde_json::from_str(&line).unwrap()
        }

        pub(crate) async fn send(&mut self, value: Value) {
            let mut bytes = serde_json::to_vec(&value).unwrap();
            bytes.push(b'\n');
            self.writer.write_all(&bytes).await.unwrap();
            self.writer.flush().await.unwrap();
        }
    }

    pub(crate) fn mock_connector<F, Fut>(stderr: Vec<String>, server: F) -> Connector
    where
        F: Fn(&LaunchSpec, Peer) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Arc::new(move |spec| {
            let (client, remote) = duplex(65536);
            let (reader, writer) = tokio::io::split(client);
            let (remote_reader, remote_writer) = tokio::io::split(remote);
            let serve = server(
                spec,
                Peer {
                    lines: BufReader::new(remote_reader).lines(),
                    writer: remote_writer,
                },
            );
            let stderr = Arc::new(Mutex::new(VecDeque::from(stderr.clone())));
            Box::pin(async move {
                tokio::spawn(serve);
                Ok(Transport {
                    reader: Box::pin(reader),
                    writer: Box::pin(writer),
                    stderr,
                    _child: None,
                })
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Vec<PermissionOption> {
        [
            ("always", PermissionKind::AllowAlways),
            ("once", PermissionKind::AllowOnce),
            ("reject", PermissionKind::RejectOnce),
        ]
        .map(|(id, kind)| PermissionOption {
            id: id.into(),
            label: id.into(),
            kind,
        })
        .to_vec()
    }

    #[test]
    fn the_permission_mode_decides_which_requests_are_approved_without_asking() {
        let pick = |mode, kind| auto_approval(mode, kind, &options());
        assert_eq!(pick(Some("bypass"), ToolKind::Execute), Some("once".into()));
        assert_eq!(
            pick(Some("full-access"), ToolKind::Fetch),
            Some("once".into())
        );
        assert_eq!(
            pick(Some("accept-edits"), ToolKind::Edit),
            Some("once".into())
        );
        assert_eq!(pick(Some("accept-edits"), ToolKind::Execute), None);
        assert_eq!(pick(Some("ask"), ToolKind::Edit), None);
        assert_eq!(pick(Some("auto"), ToolKind::Execute), None);
        assert_eq!(pick(None, ToolKind::Edit), None);
        let reject_only = &options()[2..];
        assert_eq!(
            auto_approval(Some("bypass"), ToolKind::Edit, reject_only),
            None
        );
    }

    #[test]
    fn push_tail_bounds_streamed_output_without_losing_utf8_boundaries() {
        let mut output = String::new();
        assert!(!push_tail(&mut output, "abcd", 4));
        assert_eq!(output, "abcd");
        assert!(push_tail(&mut output, "é", 4));
        assert_eq!(output, "cdé");
        assert!(push_tail(&mut output, "🙂🙂🙂", 4));
        assert_eq!(output, "🙂");
        assert!(output.len() <= 4);
        assert_eq!(tail_start("xxe\u{301}tail", 6), 5);
        let mut output = "xxe\u{301}".to_string();
        assert!(push_tail(&mut output, "tail", 6));
        assert_eq!(output, "tail");
    }

    #[tokio::test]
    async fn rpc_lines_bound_oversized_records() {
        let line = vec![b'x'; MAX_RPC_LINE_BYTES + 1];
        let mut lines = RpcLines::new(line.as_slice());
        let error = lines.next_line().await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn rpc_lines_keep_partial_records_after_cancellation() {
        use tokio::io::AsyncWriteExt as _;

        let (mut writer, reader) = tokio::io::duplex(64);
        writer.write_all(b"abc").await.unwrap();
        let mut lines = RpcLines::new(reader);
        let interrupted = tokio::time::timeout(Duration::from_millis(10), lines.next_line()).await;
        assert!(interrupted.is_err());
        writer.write_all(b"def\n").await.unwrap();
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("abcdef"));
    }

    #[tokio::test]
    async fn rpc_lines_keep_normal_and_final_records() {
        let input = b"first\r\nsecond";
        let mut lines = RpcLines::new(&input[..]);
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("first"));
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("second"));
        assert_eq!(lines.next_line().await.unwrap(), None);
    }

    #[tokio::test]
    async fn lossy_lines_truncate_oversized_records_and_continue() {
        let mut input = vec![b'x'; MAX_STDERR_LINE_BYTES + 8];
        input.extend_from_slice(b"\nnext\n");
        let mut lines = RpcLines::new(&input[..]);
        let first = lines
            .next_lossy_line(MAX_STDERR_LINE_BYTES)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.len(), MAX_STDERR_LINE_BYTES);
        assert_eq!(
            lines
                .next_lossy_line(MAX_STDERR_LINE_BYTES)
                .await
                .unwrap()
                .as_deref(),
            Some("next")
        );
    }
}
