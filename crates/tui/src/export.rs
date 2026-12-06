use crate::transcript::Transcript;
use hl_core::{AgentEvent, SessionId};
use std::path::Path;

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum ExportFormat {
    Markdown,
    Html,
    Jsonl,
}

impl ExportFormat {
    pub fn name(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Html => "html",
            Self::Jsonl => "jsonl",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Html => "html",
            Self::Jsonl => "jsonl",
        }
    }

    pub fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("html" | "htm") => Self::Html,
            Some("jsonl" | "ndjson") => Self::Jsonl,
            _ => Self::Markdown,
        }
    }
}

pub fn filename(title: &str, session: SessionId, format: ExportFormat) -> String {
    let mut slug = String::new();
    for character in title.chars().flat_map(char::to_lowercase) {
        if character.is_alphanumeric() {
            slug.push(character);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    let mut end = 0;
    for (index, character) in slug.char_indices() {
        let next = index + character.len_utf8();
        if next > 48 {
            break;
        }
        end = next;
    }
    let slug = slug[..end].trim_end_matches('-');
    let slug = if slug.is_empty() { "session" } else { slug };
    format!("{slug}-{session}.{}", format.extension())
}

fn secret_token_regex() -> &'static regex::Regex {
    static REGEX: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    REGEX.get_or_init(|| {
        regex::Regex::new(
            r#"(?:sk-ant-[A-Za-z0-9_-]{20,}|sk-(?:proj-)?[A-Za-z0-9_-]{20,}|github_pat_[A-Za-z0-9_]{20,}|(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}|xox[baprs]-[A-Za-z0-9-]{10,}|(?:AKIA|ASIA)[0-9A-Z]{16}|eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})"#,
        )
        .expect("secret token regex compiles")
    })
}

fn bearer_token_regex() -> &'static regex::Regex {
    static REGEX: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    REGEX.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(bearer\s+)([A-Za-z0-9._~+/=-]{20,})")
            .expect("bearer token regex compiles")
    })
}

fn explicit_bearer_token_regex() -> &'static regex::Regex {
    static REGEX: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    REGEX.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)\b(authorization\\?"?\s*:\s*\\?"?\s*bearer\s+|bearer\s*[:=]\s*)([A-Za-z0-9._~+/=-]{8,})"#,
        )
        .expect("explicit bearer token regex compiles")
    })
}

fn quoted_double_secret_assignment_regex() -> &'static regex::Regex {
    static REGEX: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    REGEX.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(\b[A-Za-z0-9_-]*(?:secret[_-]?access[_-]?key|api[_-]?key|access[_-]?token|auth[_-]?token|secret(?:[_-]?key)?|password)\b\\?"?\s*[:=]\s*\\?")([^"\\]*(?:\\.[^"\\]*)*?)(\\?")(\s*[,}\s]|$)"#,
        )
        .expect("quoted secret assignment regex compiles")
    })
}

fn quoted_single_secret_assignment_regex() -> &'static regex::Regex {
    static REGEX: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    REGEX.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(\b[A-Za-z0-9_-]*(?:secret[_-]?access[_-]?key|api[_-]?key|access[_-]?token|auth[_-]?token|secret(?:[_-]?key)?|password)\b\\?'?\s*[:=]\s*\\?')([^'\\]*(?:\\.[^'\\]*)*?)(\\?')(\s*[,}\s]|$)"#,
        )
        .expect("quoted secret assignment regex compiles")
    })
}

fn unquoted_secret_assignment_regex() -> &'static regex::Regex {
    static REGEX: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    REGEX.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(\b[A-Za-z0-9_-]*(?:secret[_-]?access[_-]?key|api[_-]?key|access[_-]?token|auth[_-]?token|secret(?:[_-]?key)?|password)\b\\?["']?\s*[:=]\s*)([^\s,}\]"']{8,})"#,
        )
        .expect("unquoted secret assignment regex compiles")
    })
}

pub fn redact_secrets(content: &str) -> String {
    let content = explicit_bearer_token_regex().replace_all(content, "$1[redacted]");
    let content = bearer_token_regex().replace_all(&content, "$1[redacted]");
    let content = secret_token_regex().replace_all(&content, "[redacted]");
    let content = quoted_double_secret_assignment_regex().replace_all(&content, "$1[redacted]$3$4");
    let content = quoted_single_secret_assignment_regex().replace_all(&content, "$1[redacted]$3$4");
    unquoted_secret_assignment_regex()
        .replace_all(&content, "$1[redacted]")
        .into_owned()
}

fn redact_tool_content(content: hl_core::ToolContent) -> hl_core::ToolContent {
    use hl_core::ToolContent;
    match content {
        ToolContent::Text(text) => ToolContent::Text(redact_secrets(&text)),
        ToolContent::Diff(mut diff) => {
            diff.old_text = diff.old_text.map(|text| redact_secrets(&text));
            diff.new_text = redact_secrets(&diff.new_text);
            ToolContent::Diff(diff)
        }
        ToolContent::Terminal(mut terminal) => {
            terminal.command = redact_secrets(&terminal.command);
            terminal.output = redact_secrets(&terminal.output);
            ToolContent::Terminal(terminal)
        }
    }
}

fn redact_plan(items: Vec<hl_core::PlanItem>) -> Vec<hl_core::PlanItem> {
    items
        .into_iter()
        .map(|mut item| {
            item.content = redact_secrets(&item.content);
            item
        })
        .collect()
}

pub fn redact_events(events: Vec<AgentEvent>) -> Vec<AgentEvent> {
    let mut redacted = Vec::with_capacity(events.len());
    let mut text = String::new();
    let mut thought = String::new();
    let flush = |redacted: &mut Vec<AgentEvent>, text: &mut String, thought: &mut String| {
        if !text.is_empty() {
            redacted.push(AgentEvent::TextDelta(redact_secrets(text)));
            text.clear();
        }
        if !thought.is_empty() {
            redacted.push(AgentEvent::ThoughtDelta(redact_secrets(thought)));
            thought.clear();
        }
    };
    for event in events {
        match event {
            AgentEvent::TextDelta(delta) => {
                if !thought.is_empty() {
                    flush(&mut redacted, &mut text, &mut thought);
                }
                text.push_str(&delta);
            }
            AgentEvent::ThoughtDelta(delta) => {
                if !text.is_empty() {
                    flush(&mut redacted, &mut text, &mut thought);
                }
                thought.push_str(&delta);
            }
            event => {
                flush(&mut redacted, &mut text, &mut thought);
                let event = match event {
                    AgentEvent::UserMessage(message) => {
                        AgentEvent::UserMessage(redact_secrets(&message))
                    }
                    AgentEvent::ToolCall(mut call) => {
                        call.title = redact_secrets(&call.title);
                        call.content = call.content.into_iter().map(redact_tool_content).collect();
                        AgentEvent::ToolCall(call)
                    }
                    AgentEvent::ToolUpdate(mut update) => {
                        update.title = update.title.map(|title| redact_secrets(&title));
                        update.content = update
                            .content
                            .map(|content| content.into_iter().map(redact_tool_content).collect());
                        AgentEvent::ToolUpdate(update)
                    }
                    AgentEvent::Diff(mut diff) => {
                        diff.old_text = diff.old_text.map(|text| redact_secrets(&text));
                        diff.new_text = redact_secrets(&diff.new_text);
                        AgentEvent::Diff(diff)
                    }
                    AgentEvent::Plan(items) => AgentEvent::Plan(redact_plan(items)),
                    AgentEvent::PlanProposal(mut proposal) => {
                        proposal.title = redact_secrets(&proposal.title);
                        proposal.summary = redact_secrets(&proposal.summary);
                        proposal.steps = redact_plan(proposal.steps);
                        AgentEvent::PlanProposal(proposal)
                    }
                    AgentEvent::PermissionRequest {
                        id,
                        tool_call,
                        title,
                        options,
                    } => AgentEvent::PermissionRequest {
                        id,
                        tool_call,
                        title: redact_secrets(&title),
                        options: options
                            .into_iter()
                            .map(|mut option| {
                                option.label = redact_secrets(&option.label);
                                option
                            })
                            .collect(),
                    },
                    AgentEvent::QuestionRequest {
                        id,
                        title,
                        questions,
                    } => AgentEvent::QuestionRequest {
                        id,
                        title: redact_secrets(&title),
                        questions: questions
                            .into_iter()
                            .map(|mut question| {
                                question.header = redact_secrets(&question.header);
                                question.question = redact_secrets(&question.question);
                                question.options = question
                                    .options
                                    .into_iter()
                                    .map(|mut option| {
                                        option.label = redact_secrets(&option.label);
                                        option.description = redact_secrets(&option.description);
                                        option
                                    })
                                    .collect();
                                question
                            })
                            .collect(),
                    },
                    AgentEvent::SubagentUpdate(mut subagent) => {
                        subagent.title = redact_secrets(&subagent.title);
                        subagent.summary = redact_secrets(&subagent.summary);
                        AgentEvent::SubagentUpdate(subagent)
                    }
                    AgentEvent::ReviewResult(mut review) => {
                        review.overall_correctness = redact_secrets(&review.overall_correctness);
                        review.overall_explanation = redact_secrets(&review.overall_explanation);
                        review.findings = review
                            .findings
                            .into_iter()
                            .map(|mut finding| {
                                finding.title = redact_secrets(&finding.title);
                                finding.body = redact_secrets(&finding.body);
                                finding
                            })
                            .collect();
                        AgentEvent::ReviewResult(review)
                    }
                    AgentEvent::Compacted {
                        summary,
                        before_tokens,
                        after_tokens,
                    } => AgentEvent::Compacted {
                        summary: redact_secrets(&summary),
                        before_tokens,
                        after_tokens,
                    },
                    AgentEvent::ShellOutput {
                        command,
                        output,
                        exit_code,
                        local_only,
                        verification,
                    } => AgentEvent::ShellOutput {
                        command: redact_secrets(&command),
                        output: redact_secrets(&output),
                        exit_code,
                        local_only,
                        verification,
                    },
                    AgentEvent::StatusNote(note) => AgentEvent::StatusNote(redact_secrets(&note)),
                    AgentEvent::Error(mut error) => {
                        error.message = redact_secrets(&error.message);
                        AgentEvent::Error(error)
                    }
                    event => event,
                };
                redacted.push(event);
            }
        }
    }
    flush(&mut redacted, &mut text, &mut thought);
    redacted
}

pub(crate) fn transcript_content_as(
    transcript: &Transcript,
    title: &str,
    cwd: Option<&Path>,
    format: ExportFormat,
) -> String {
    match format {
        ExportFormat::Html => transcript.to_html(title),
        ExportFormat::Jsonl => transcript.to_jsonl_with_cwd(title, cwd),
        ExportFormat::Markdown => transcript.to_markdown(title),
    }
}

pub(crate) fn transcript_content(
    transcript: &Transcript,
    title: &str,
    cwd: Option<&Path>,
    path: &Path,
) -> String {
    transcript_content_as(transcript, title, cwd, ExportFormat::from_path(path))
}

pub fn content_as(
    events: &[AgentEvent],
    title: &str,
    cwd: Option<&Path>,
    format: ExportFormat,
) -> String {
    let mut transcript = Transcript::default();
    for event in events {
        transcript.apply(event);
    }
    transcript_content_as(&transcript, title, cwd, format)
}

pub fn content_as_owned(
    events: Vec<AgentEvent>,
    title: &str,
    cwd: Option<&Path>,
    format: ExportFormat,
) -> String {
    let mut transcript = Transcript::default();
    for event in events {
        transcript.apply_owned(event);
    }
    transcript_content_as(&transcript, title, cwd, format)
}

pub fn content(events: &[AgentEvent], title: &str, cwd: Option<&Path>, path: &Path) -> String {
    content_as(events, title, cwd, ExportFormat::from_path(path))
}

#[cfg(test)]
mod tests {
    use super::content;
    use hl_core::{AgentEvent, SessionId};
    use std::path::Path;

    #[test]
    fn export_content_follows_the_output_extension() {
        let events = [
            AgentEvent::UserMessage("hello".into()),
            AgentEvent::TextDelta("world".into()),
        ];
        let markdown = content(&events, "Demo", None, Path::new("out.md"));
        assert!(markdown.contains("world"));
        let html = content(&events, "Demo", None, Path::new("out.html"));
        assert!(html.contains("<html") || html.contains("<!doctype"));
        let jsonl = content(&events, "Demo", None, Path::new("out.jsonl"));
        assert!(jsonl.lines().all(|line| line.starts_with('{')));
    }
    #[test]
    fn export_renderers_omit_tool_payload_contents() {
        let events = [AgentEvent::ToolCall(hl_core::ToolCall {
            id: hl_core::ToolCallId::new("tool"),
            kind: hl_core::ToolKind::Execute,
            title: "command".into(),
            status: hl_core::ToolStatus::Completed,
            content: vec![hl_core::ToolContent::Text("payload".into())],
        })];
        for path in ["out.md", "out.html", "out.jsonl"] {
            let rendered = content(&events, "Demo", None, std::path::Path::new(path));
            assert!(!rendered.contains("payload"), "{path}");
        }
    }

    #[test]
    fn export_filenames_stay_within_filesystem_component_limits() {
        let session: SessionId = "00000000-0000-0000-0000-000000000c01".parse().unwrap();
        let name = super::filename(
            &"\u{4E2D}".repeat(100),
            session,
            super::ExportFormat::Markdown,
        );
        assert!(name.len() <= 100, "{name}");
        assert!(name.starts_with('\u{4E2D}'), "{name}");
        assert!(name.ends_with(".md"), "{name}");
    }
    #[test]
    fn redaction_masks_common_tokens_and_secret_assignments() {
        let input = "token=sk-ant-abcdefghijklmnopqrstuvwxyz password: \"hunter2hunter2\" AKIA1234567890ABCDEF";
        let redacted = super::redact_secrets(input);
        assert!(!redacted.contains("sk-ant-abcdefghijklmnopqrstuvwxyz"));
        assert!(!redacted.contains("hunter2hunter2"));
        assert!(!redacted.contains("AKIA1234567890ABCDEF"));
        assert_eq!(redacted.matches("[redacted]").count(), 3, "{redacted}");
    }

    #[test]
    fn redaction_masks_quoted_json_and_bearer_secrets() {
        for (input, secret) in [
            ("password: \"abc!xyz\"", "abc!xyz"),
            ("{\"password\":\"abc!xyz\"}", "abc!xyz"),
            ("password: \\\"abc!xyz\\\"", "abc!xyz"),
            (
                "Authorization: Bearer abcdef1234567890abcd",
                "abcdef1234567890abcd",
            ),
            ("Authorization: Bearer short123", "short123"),
            (r#"{\"Authorization\":\"Bearer short123\"}"#, "short123"),
            ("AWS_SECRET_ACCESS_KEY=abc123xyz", "abc123xyz"),
            ("DB_PASSWORD=abc123xyz", "abc123xyz"),
            ("AWS_SECRET_ACCESS_KEY=\"abc123xyz\"", "abc123xyz"),
        ] {
            let redacted = super::redact_secrets(input);
            assert!(!redacted.contains(secret), "{input} -> {redacted}");
            assert!(redacted.contains("[redacted]"), "{input} -> {redacted}");
        }
    }

    #[test]
    fn escaped_json_redaction_preserves_neighboring_fields() {
        let input = r#"{\"password\":\"abc12345\",\"user\":\"x\"}"#;
        let redacted = super::redact_secrets(input);
        assert!(!redacted.contains("abc12345"), "{redacted}");
        assert!(redacted.contains(r#",\"user\":\"x\"}"#), "{redacted}");
    }

    #[test]
    fn redaction_preserves_nonsecret_password_settings() {
        for input in [
            "PASSWORD_HASH_ALGORITHM=argon2id",
            "password_reset_url=https://example.com/reset",
        ] {
            assert_eq!(super::redact_secrets(input), input);
        }
    }

    #[test]
    fn redaction_preserves_ordinary_text() {
        let input = "ordinary output with short password values; use bearer authentication";
        assert_eq!(super::redact_secrets(input), input);
    }

    #[test]
    fn event_redaction_preserves_jsonl_structure_and_crosses_delta_boundaries() {
        let events = vec![
            AgentEvent::TextDelta("use sk-ant-abcdef".into()),
            AgentEvent::TextDelta("ghijklmnopqrstuvwxyz".into()),
        ];
        let rendered = content(
            &super::redact_events(events),
            "Demo",
            None,
            std::path::Path::new("out.jsonl"),
        );
        assert!(rendered.lines().all(|line| line.starts_with('{')));
        assert!(
            rendered
                .lines()
                .all(|line| serde_json::from_str::<serde_json::Value>(line).is_ok())
        );
        assert!(rendered.contains("[redacted]"), "{rendered}");
        assert!(!rendered.contains("sk-ant"), "{rendered}");
    }

    #[test]
    fn event_redaction_does_not_treat_export_syntax_as_content() {
        let events = vec![AgentEvent::TextDelta("password:".into())];
        let rendered = content(
            &super::redact_events(events),
            "Demo",
            None,
            std::path::Path::new("out.jsonl"),
        );
        assert!(
            rendered
                .lines()
                .all(|line| serde_json::from_str::<serde_json::Value>(line).is_ok())
        );
        assert!(rendered.contains("password:"), "{rendered}");
    }
}
