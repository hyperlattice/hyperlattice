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
        regex::Regex::new(r"(?i)\b(bearer\s+)([A-Za-z0-9._~+/=-]{8,})")
            .expect("bearer token regex compiles")
    })
}

fn quoted_double_secret_assignment_regex() -> &'static regex::Regex {
    static REGEX: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    REGEX.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(\b(?:api[_-]?key|access[_-]?token|auth[_-]?token|secret|password)\b\\?"?\s*[:=]\s*\\?")([^"\\]*(?:\\.[^"\\]*)*)(\\?")"#,
        )
        .expect("quoted secret assignment regex compiles")
    })
}

fn quoted_single_secret_assignment_regex() -> &'static regex::Regex {
    static REGEX: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    REGEX.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(\b(?:api[_-]?key|access[_-]?token|auth[_-]?token|secret|password)\b\\?'?\s*[:=]\s*\\?')([^'\\]*(?:\\.[^'\\]*)*)(\\?')"#,
        )
        .expect("quoted secret assignment regex compiles")
    })
}

fn unquoted_secret_assignment_regex() -> &'static regex::Regex {
    static REGEX: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    REGEX.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(\b(?:api[_-]?key|access[_-]?token|auth[_-]?token|secret|password)\b\\?["']?\s*[:=]\s*)([^\s,}\]"']{8,})"#,
        )
        .expect("unquoted secret assignment regex compiles")
    })
}

pub fn redact_secrets(content: &str) -> String {
    let content = bearer_token_regex().replace_all(content, "$1[redacted]");
    let content = secret_token_regex().replace_all(&content, "[redacted]");
    let content = quoted_double_secret_assignment_regex().replace_all(&content, "$1[redacted]$3");
    let content = quoted_single_secret_assignment_regex().replace_all(&content, "$1[redacted]$3");
    unquoted_secret_assignment_regex()
        .replace_all(&content, "$1[redacted]")
        .into_owned()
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
            ("Authorization: Bearer abcdef1234567890", "abcdef1234567890"),
        ] {
            let redacted = super::redact_secrets(input);
            assert!(!redacted.contains(secret), "{input} -> {redacted}");
            assert!(redacted.contains("[redacted]"), "{input} -> {redacted}");
        }
    }

    #[test]
    fn redaction_preserves_ordinary_text() {
        let input = "ordinary output with short password values";
        assert_eq!(super::redact_secrets(input), input);
    }
}
