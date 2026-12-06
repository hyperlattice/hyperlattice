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
        let uncompressed = if path.extension().is_some_and(|extension| extension == "gz") {
            path.with_extension("")
        } else {
            path.to_path_buf()
        };
        match uncompressed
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

pub fn filename_compressed(
    title: &str,
    session: SessionId,
    format: ExportFormat,
    compressed: bool,
) -> String {
    let name = filename(title, session, format);
    if compressed {
        format!("{name}.gz")
    } else {
        name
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
}
