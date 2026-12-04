use crate::transcript::Transcript;
use hl_core::AgentEvent;
use std::path::Path;

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum ExportFormat {
    Markdown,
    Html,
    Jsonl,
}

impl ExportFormat {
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

pub fn content(events: &[AgentEvent], title: &str, cwd: Option<&Path>, path: &Path) -> String {
    content_as(events, title, cwd, ExportFormat::from_path(path))
}

#[cfg(test)]
mod tests {
    use super::content;
    use hl_core::AgentEvent;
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
}
