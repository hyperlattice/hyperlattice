use crate::transcript::Transcript;
use hl_core::{AgentEvent, SessionId};
use std::collections::{HashMap, HashSet};
use std::io::Write;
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextRole {
    Assistant,
    Thought,
}

impl TextRole {
    fn name(self) -> &'static str {
        match self {
            Self::Assistant => "assistant",
            Self::Thought => "thought",
        }
    }
}

pub struct JsonlExportWriter<W: Write> {
    out: W,
    open_text: Option<TextRole>,
    tools: HashSet<hl_core::ToolCallId>,
    subagents: HashSet<String>,
    plan_in_turn: bool,
}

fn write_json_string<W: Write>(out: &mut W, text: &str) -> std::io::Result<()> {
    out.write_all(b"\"")?;
    let mut copied = 0;
    for (index, character) in text.char_indices() {
        let escaped: &[u8] = match character {
            '"' => b"\\\"",
            '\\' => b"\\\\",
            '\n' => b"\\n",
            '\r' => b"\\r",
            '\t' => b"\\t",
            '\u{08}' => b"\\b",
            '\u{0c}' => b"\\f",
            c if c <= '\u{1f}' => {
                out.write_all(&text.as_bytes()[copied..index])?;
                write!(out, "\\u{:04x}", c as u32)?;
                copied = index + c.len_utf8();
                continue;
            }
            _ => continue,
        };
        out.write_all(&text.as_bytes()[copied..index])?;
        out.write_all(escaped)?;
        copied = index + character.len_utf8();
    }
    out.write_all(&text.as_bytes()[copied..])?;
    out.write_all(b"\"")
}

fn write_json_value<W: Write, T: serde::Serialize>(out: &mut W, value: &T) -> std::io::Result<()> {
    serde_json::to_writer(&mut *out, value).map_err(Into::into)
}

impl<W: Write> JsonlExportWriter<W> {
    pub fn new(out: W, title: &str, cwd: Option<&Path>) -> std::io::Result<Self> {
        let mut writer = Self {
            out,
            open_text: None,
            tools: HashSet::new(),
            subagents: HashSet::new(),
            plan_in_turn: false,
        };
        writer.out.write_all(b"{\"cwd\":")?;
        match cwd {
            Some(path) => write_json_string(&mut writer.out, &path.to_string_lossy())?,
            None => writer.out.write_all(b"null")?,
        }
        writer.out.write_all(b",\"title\":")?;
        write_json_string(&mut writer.out, title)?;
        writer.out.write_all(b",\"type\":\"session\"}\n")?;
        Ok(writer)
    }

    fn finish_text(&mut self) -> std::io::Result<()> {
        if self.open_text.take().is_some() {
            self.out.write_all(b"\"}\n")?;
        }
        Ok(())
    }

    fn break_item(&mut self) -> std::io::Result<()> {
        self.finish_text()
    }

    fn text_delta(&mut self, role: TextRole, text: &str) -> std::io::Result<()> {
        if self.open_text != Some(role) {
            self.finish_text()?;
            write!(self.out, "{{\"role\":\"{}\",\"text\":", role.name())?;
            self.out.write_all(b"\"")?;
            self.open_text = Some(role);
        }
        write_json_string_content(&mut self.out, text)
    }

    fn text_line(&mut self, role: &str, text: &str) -> std::io::Result<()> {
        self.break_item()?;
        write!(self.out, "{{\"role\":\"{role}\",\"text\":")?;
        write_json_string(&mut self.out, text)?;
        self.out.write_all(b"}\n")?;
        Ok(())
    }

    fn write_object_line(&mut self, value: &serde_json::Value) -> std::io::Result<()> {
        self.break_item()?;
        serde_json::to_writer(&mut self.out, value)?;
        self.out.write_all(b"\n")?;
        Ok(())
    }

    fn shell(
        &mut self,
        command: &str,
        output: &str,
        exit_code: Option<i32>,
        local_only: bool,
        verification: bool,
    ) -> std::io::Result<()> {
        self.break_item()?;
        self.out.write_all(b"{\"command\":")?;
        write_json_string(&mut self.out, command)?;
        self.out.write_all(b",\"exit_code\":")?;
        write_json_value(&mut self.out, &exit_code)?;
        write!(self.out, ",\"local_only\":{local_only},\"output\":")?;
        write_json_string(&mut self.out, output)?;
        write!(
            self.out,
            ",\"role\":\"shell\",\"verification\":{verification}}}"
        )?;
        self.out.write_all(b"\n")?;
        Ok(())
    }

    fn compacted(
        &mut self,
        summary: &str,
        before_tokens: Option<u64>,
        after_tokens: Option<u64>,
    ) -> std::io::Result<()> {
        self.break_item()?;
        self.out.write_all(b"{\"after_tokens\":")?;
        write_json_value(&mut self.out, &after_tokens)?;
        self.out.write_all(b",\"before_tokens\":")?;
        write_json_value(&mut self.out, &before_tokens)?;
        self.out
            .write_all(b",\"role\":\"compacted\",\"summary\":")?;
        write_json_string(&mut self.out, summary)?;
        self.out.write_all(b"}\n")?;
        Ok(())
    }

    pub fn event(&mut self, event: AgentEvent) -> std::io::Result<()> {
        match event {
            AgentEvent::UserMessage(text) => {
                self.plan_in_turn = false;
                self.text_line("user", &text)
            }
            AgentEvent::TextItemStarted => Ok(()),
            AgentEvent::TextDelta(text) => self.text_delta(TextRole::Assistant, &text),
            AgentEvent::ThoughtDelta(text) => self.text_delta(TextRole::Thought, &text),
            AgentEvent::ToolCall(call) => {
                if self.tools.insert(call.id) {
                    self.break_item()?;
                }
                Ok(())
            }
            AgentEvent::ToolUpdate(_) => Ok(()),
            AgentEvent::Diff(_) => self.break_item(),
            AgentEvent::Plan(_) => {
                if !self.plan_in_turn {
                    self.plan_in_turn = true;
                    self.break_item()?;
                }
                Ok(())
            }
            AgentEvent::PlanProposal(_) => self.break_item(),
            AgentEvent::PermissionRequest { .. } => self.break_item(),
            AgentEvent::PermissionResolved { .. } => Ok(()),
            AgentEvent::QuestionRequest { .. } => self.break_item(),
            AgentEvent::SubagentUpdate(info) => {
                if self.subagents.insert(info.id) {
                    self.break_item()?;
                }
                Ok(())
            }
            AgentEvent::ReviewResult(result) => {
                self.write_object_line(&serde_json::json!({ "role": "review", "review": result }))
            }
            AgentEvent::Compacted {
                summary,
                before_tokens,
                after_tokens,
            } => self.compacted(&summary, before_tokens, after_tokens),
            AgentEvent::ShellOutput {
                command,
                output,
                exit_code,
                local_only,
                verification,
            } => self.shell(&command, &output, exit_code, local_only, verification),
            AgentEvent::StatusNote(note) => self.text_line("note", &note),
            AgentEvent::TurnEnded(_) | AgentEvent::Error(_) => self.break_item(),
        }
    }

    pub fn finish(mut self) -> std::io::Result<()> {
        self.finish_text()?;
        self.out.flush()
    }
}

fn write_json_string_content<W: Write>(out: &mut W, text: &str) -> std::io::Result<()> {
    let mut copied = 0;
    for (index, character) in text.char_indices() {
        let escaped: &[u8] = match character {
            '"' => b"\\\"",
            '\\' => b"\\\\",
            '\n' => b"\\n",
            '\r' => b"\\r",
            '\t' => b"\\t",
            '\u{08}' => b"\\b",
            '\u{0c}' => b"\\f",
            c if c <= '\u{1f}' => {
                out.write_all(&text.as_bytes()[copied..index])?;
                write!(out, "\\u{:04x}", c as u32)?;
                copied = index + c.len_utf8();
                continue;
            }
            _ => continue,
        };
        out.write_all(&text.as_bytes()[copied..index])?;
        out.write_all(escaped)?;
        copied = index + character.len_utf8();
    }
    out.write_all(&text.as_bytes()[copied..])
}

pub enum HistoryExportWriter<'a, W: Write> {
    Jsonl(JsonlExportWriter<W>),
    Markdown(MarkdownExportWriter<'a, W>),
    Html(HtmlExportWriter<'a, W>),
}

impl<'a, W: Write> HistoryExportWriter<'a, W> {
    pub fn new(
        format: ExportFormat,
        out: W,
        title: &str,
        cwd: Option<&Path>,
        final_tools: &'a HashMap<hl_core::ToolCallId, (String, hl_core::ToolStatus)>,
    ) -> std::io::Result<Self> {
        match format {
            ExportFormat::Jsonl => Ok(Self::Jsonl(JsonlExportWriter::new(out, title, cwd)?)),
            ExportFormat::Markdown => Ok(Self::Markdown(MarkdownExportWriter::new(
                out,
                title,
                final_tools,
            )?)),
            ExportFormat::Html => Ok(Self::Html(HtmlExportWriter::new(out, title, final_tools)?)),
        }
    }

    pub fn event(&mut self, event: AgentEvent) -> std::io::Result<()> {
        match self {
            Self::Jsonl(writer) => writer.event(event),
            Self::Markdown(writer) => writer.event(&event),
            Self::Html(writer) => writer.event(&event),
        }
    }

    pub fn finish(self) -> std::io::Result<()> {
        match self {
            Self::Jsonl(writer) => writer.finish(),
            Self::Markdown(writer) => writer.finish(),
            Self::Html(writer) => writer.finish(),
        }
    }
}

pub fn write_jsonl_as_owned<W: Write>(
    events: Vec<AgentEvent>,
    title: &str,
    cwd: Option<&Path>,
    out: W,
) -> std::io::Result<()> {
    let mut writer = JsonlExportWriter::new(out, title, cwd)?;
    for event in events {
        writer.event(event)?;
    }
    writer.finish()
}

pub struct MarkdownExportWriter<'a, W: Write> {
    out: W,
    open_text: Option<TextRole>,
    tools: HashSet<hl_core::ToolCallId>,
    subagents: HashSet<String>,
    plan_in_turn: bool,
    final_tools: &'a HashMap<hl_core::ToolCallId, (String, hl_core::ToolStatus)>,
}

fn final_markdown_tools(
    events: &[AgentEvent],
) -> HashMap<hl_core::ToolCallId, (String, hl_core::ToolStatus)> {
    let mut tools = HashMap::new();
    for event in events {
        match event {
            AgentEvent::ToolCall(call) => {
                tools.insert(call.id.clone(), (call.title.clone(), call.status));
            }
            AgentEvent::ToolUpdate(update) => {
                if let Some((title, status)) = tools.get_mut(&update.id) {
                    if let Some(next) = update.status {
                        *status = next;
                    }
                    if let Some(next) = &update.title {
                        *title = next.clone();
                    }
                }
            }
            _ => {}
        }
    }
    tools
}

impl<'a, W: Write> MarkdownExportWriter<'a, W> {
    pub fn new(
        out: W,
        title: &str,
        final_tools: &'a HashMap<hl_core::ToolCallId, (String, hl_core::ToolStatus)>,
    ) -> std::io::Result<Self> {
        let mut writer = Self {
            out,
            open_text: None,
            tools: HashSet::new(),
            subagents: HashSet::new(),
            plan_in_turn: false,
            final_tools,
        };
        write!(writer.out, "# {title}\n\n")?;
        Ok(writer)
    }

    fn finish_text(&mut self) -> std::io::Result<()> {
        if self.open_text.take().is_some() {
            self.out.write_all(b"\n\n")?;
        }
        Ok(())
    }

    fn break_item(&mut self) -> std::io::Result<()> {
        self.finish_text()
    }

    fn text_delta(&mut self, role: TextRole, text: &str) -> std::io::Result<()> {
        if self.open_text != Some(role) {
            self.finish_text()?;
            match role {
                TextRole::Assistant => self.out.write_all(b"## Assistant\n\n")?,
                TextRole::Thought => self.out.write_all(b"> Thinking: ")?,
            }
            self.open_text = Some(role);
        }
        self.out.write_all(text.as_bytes())
    }

    pub fn event(&mut self, event: &AgentEvent) -> std::io::Result<()> {
        match event {
            AgentEvent::UserMessage(text) => {
                self.plan_in_turn = false;
                self.break_item()?;
                write!(self.out, "## User\n\n{text}\n\n")
            }
            AgentEvent::TextItemStarted => Ok(()),
            AgentEvent::TextDelta(text) => self.text_delta(TextRole::Assistant, text),
            AgentEvent::ThoughtDelta(text) => self.text_delta(TextRole::Thought, text),
            AgentEvent::ToolCall(call) => {
                if self.tools.insert(call.id.clone()) {
                    self.break_item()?;
                    if let Some((title, status)) = self.final_tools.get(&call.id) {
                        writeln!(self.out, "- Tool: `{title}` ({status:?})")?;
                    } else {
                        writeln!(self.out, "- Tool: `{}` ({:?})", call.title, call.status)?;
                    }
                }
                Ok(())
            }
            AgentEvent::ToolUpdate(_) => Ok(()),
            AgentEvent::Diff(diff) => {
                self.break_item()?;
                writeln!(self.out, "- Diff: `{}`", diff.path.display())
            }
            AgentEvent::Plan(_) => {
                if !self.plan_in_turn {
                    self.plan_in_turn = true;
                    self.break_item()?;
                }
                Ok(())
            }
            AgentEvent::PlanProposal(_) => self.break_item(),
            AgentEvent::PermissionRequest { .. } => self.break_item(),
            AgentEvent::PermissionResolved { .. } => Ok(()),
            AgentEvent::QuestionRequest { .. } => self.break_item(),
            AgentEvent::SubagentUpdate(info) => {
                if self.subagents.insert(info.id.clone()) {
                    self.break_item()?;
                }
                Ok(())
            }
            AgentEvent::ReviewResult(result) => {
                self.break_item()?;
                write!(
                    self.out,
                    "## Review\n\n{}\n",
                    crate::transcript::review_export_text(result)
                )
            }
            AgentEvent::Compacted { summary, .. } => {
                self.break_item()?;
                write!(self.out, "---\n*Compacted: {summary}*\n---\n\n")
            }
            AgentEvent::ShellOutput {
                command,
                output,
                exit_code,
                ..
            } => {
                self.break_item()?;
                write!(
                    self.out,
                    "```sh\n$ {command}\n{output}\n```\nExit: {exit_code:?}\n\n"
                )
            }
            AgentEvent::StatusNote(note) => {
                self.break_item()?;
                write!(self.out, "*{note}*\n\n")
            }
            AgentEvent::TurnEnded(_) => self.break_item(),
            AgentEvent::Error(error) => {
                self.break_item()?;
                write!(self.out, "**Error:** {}\n\n", error.message)
            }
        }
    }

    pub fn finish(mut self) -> std::io::Result<()> {
        self.finish_text()?;
        self.out.flush()
    }
}

pub fn write_markdown<W: Write>(events: &[AgentEvent], title: &str, out: W) -> std::io::Result<()> {
    let final_tools = final_markdown_tools(events);
    let mut writer = MarkdownExportWriter::new(out, title, &final_tools)?;
    for event in events {
        writer.event(event)?;
    }
    writer.finish()
}

fn push_html_escaped_writer<W: Write>(out: &mut W, text: &str) -> std::io::Result<()> {
    let mut copied = 0;
    for (index, character) in text.char_indices() {
        let escaped = match character {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            _ => continue,
        };
        out.write_all(&text.as_bytes()[copied..index])?;
        out.write_all(escaped.as_bytes())?;
        copied = index + character.len_utf8();
    }
    out.write_all(&text.as_bytes()[copied..])
}

pub struct HtmlExportWriter<'a, W: Write> {
    out: W,
    open_text: Option<TextRole>,
    tools: HashSet<hl_core::ToolCallId>,
    subagents: HashSet<String>,
    plan_in_turn: bool,
    final_tools: &'a HashMap<hl_core::ToolCallId, (String, hl_core::ToolStatus)>,
}

impl<'a, W: Write> HtmlExportWriter<'a, W> {
    pub fn new(
        out: W,
        title: &str,
        final_tools: &'a HashMap<hl_core::ToolCallId, (String, hl_core::ToolStatus)>,
    ) -> std::io::Result<Self> {
        let mut writer = Self {
            out,
            open_text: None,
            tools: HashSet::new(),
            subagents: HashSet::new(),
            plan_in_turn: false,
            final_tools,
        };
        let mut escaped_title = String::new();
        crate::transcript::push_html_escaped(&mut escaped_title, title);
        writeln!(
            writer.out,
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title>\
<style>body{{font-family:ui-sans-serif,system-ui,sans-serif;max-width:860px;margin:2rem auto;padding:0 1rem;background:#111;color:#eee}} \
pre{{background:#1b1b1f;padding:0.8rem;border-radius:6px;overflow:auto}} \
.user{{background:#1c2430;padding:0.8rem 1rem;border-radius:8px;margin:1rem 0}} \
.thought{{color:#9aa;font-style:italic}} .tool{{color:#aab;font-size:0.9rem}}</style></head><body><h1>{}</h1>",
            escaped_title, escaped_title,
        )?;
        Ok(writer)
    }

    fn finish_text(&mut self) -> std::io::Result<()> {
        match self.open_text.take() {
            Some(TextRole::Assistant) => self.out.write_all(b"</pre></div>\n")?,
            Some(TextRole::Thought) => self.out.write_all(b"</p>\n")?,
            None => {}
        }
        Ok(())
    }

    fn break_item(&mut self) -> std::io::Result<()> {
        self.finish_text()
    }

    fn text_delta(&mut self, role: TextRole, text: &str) -> std::io::Result<()> {
        if self.open_text != Some(role) {
            self.finish_text()?;
            match role {
                TextRole::Assistant => self.out.write_all(b"<div class=\"assistant\"><pre>")?,
                TextRole::Thought => self.out.write_all(b"<p class=\"thought\">Thinking: ")?,
            }
            self.open_text = Some(role);
        }
        push_html_escaped_writer(&mut self.out, text)
    }

    pub fn event(&mut self, event: &AgentEvent) -> std::io::Result<()> {
        match event {
            AgentEvent::UserMessage(text) => {
                self.plan_in_turn = false;
                self.break_item()?;
                self.out
                    .write_all(b"<div class=\"user\"><strong>User</strong><pre>")?;
                push_html_escaped_writer(&mut self.out, text)?;
                self.out.write_all(b"</pre></div>\n")
            }
            AgentEvent::TextItemStarted => Ok(()),
            AgentEvent::TextDelta(text) => self.text_delta(TextRole::Assistant, text),
            AgentEvent::ThoughtDelta(text) => self.text_delta(TextRole::Thought, text),
            AgentEvent::ToolCall(call) => {
                if self.tools.insert(call.id.clone()) {
                    self.break_item()?;
                    self.out.write_all(b"<p class=\"tool\">Tool: ")?;
                    if let Some((title, status)) = self.final_tools.get(&call.id) {
                        push_html_escaped_writer(&mut self.out, title)?;
                        writeln!(self.out, " ({status:?})</p>")?;
                    } else {
                        push_html_escaped_writer(&mut self.out, &call.title)?;
                        writeln!(self.out, " ({:?})</p>", call.status)?;
                    }
                }
                Ok(())
            }
            AgentEvent::ToolUpdate(_) => Ok(()),
            AgentEvent::Diff(_) => self.break_item(),
            AgentEvent::Plan(_) => {
                if !self.plan_in_turn {
                    self.plan_in_turn = true;
                    self.break_item()?;
                }
                Ok(())
            }
            AgentEvent::PlanProposal(_) => self.break_item(),
            AgentEvent::PermissionRequest { .. } => self.break_item(),
            AgentEvent::PermissionResolved { .. } => Ok(()),
            AgentEvent::QuestionRequest { .. } => self.break_item(),
            AgentEvent::SubagentUpdate(info) => {
                if self.subagents.insert(info.id.clone()) {
                    self.break_item()?;
                }
                Ok(())
            }
            AgentEvent::ReviewResult(result) => {
                self.break_item()?;
                self.out
                    .write_all(b"<div class=\"review\"><h2>Review</h2><pre>")?;
                push_html_escaped_writer(
                    &mut self.out,
                    &crate::transcript::review_export_text(result),
                )?;
                self.out.write_all(b"</pre></div>\n")
            }
            AgentEvent::Compacted { summary, .. } => {
                self.break_item()?;
                self.out.write_all(b"<hr><p><em>Compacted: ")?;
                push_html_escaped_writer(&mut self.out, summary)?;
                self.out.write_all(b"</em></p><hr>\n")
            }
            AgentEvent::ShellOutput {
                command,
                output,
                exit_code,
                local_only,
                verification,
            } => {
                self.break_item()?;
                let prefix = if *verification {
                    "verify"
                } else if *local_only {
                    "!!"
                } else {
                    "!"
                };
                write!(self.out, "<pre>{prefix} ")?;
                push_html_escaped_writer(&mut self.out, command)?;
                self.out.write_all(b"\n")?;
                push_html_escaped_writer(&mut self.out, output)?;
                write!(self.out, "\n[exit {exit_code:?}]</pre>\n")
            }
            AgentEvent::StatusNote(_) => self.break_item(),
            AgentEvent::TurnEnded(_) => self.break_item(),
            AgentEvent::Error(error) => {
                self.break_item()?;
                self.out.write_all(b"<p><strong>Error:</strong> ")?;
                push_html_escaped_writer(&mut self.out, &error.message)?;
                self.out.write_all(b"</p>\n")
            }
        }
    }

    pub fn finish(mut self) -> std::io::Result<()> {
        self.finish_text()?;
        self.out.write_all(b"</body></html>\n")?;
        self.out.flush()
    }
}

pub fn write_html<W: Write>(events: &[AgentEvent], title: &str, out: W) -> std::io::Result<()> {
    let final_tools = final_markdown_tools(events);
    let mut writer = HtmlExportWriter::new(out, title, &final_tools)?;
    for event in events {
        writer.event(event)?;
    }
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::content;
    use hl_core::{AgentEvent, SessionId};
    use std::path::Path;

    #[test]
    fn streaming_jsonl_matches_transcript_jsonl_exactly() {
        let call = hl_core::ToolCall {
            id: hl_core::ToolCallId::new("tool"),
            kind: hl_core::ToolKind::Execute,
            title: "run".into(),
            status: hl_core::ToolStatus::InProgress,
            content: Vec::new(),
        };
        let events = vec![
            AgentEvent::UserMessage("first user text with \"quotes\" and unicode é".into()),
            AgentEvent::TextDelta("assistant one".into()),
            AgentEvent::TextDelta(" continues\n".into()),
            AgentEvent::ToolCall(call.clone()),
            AgentEvent::TextDelta("assistant after tool".into()),
            AgentEvent::ToolUpdate(hl_core::ToolUpdate {
                id: call.id.clone(),
                status: Some(hl_core::ToolStatus::Completed),
                title: None,
                content: None,
            }),
            AgentEvent::TextDelta(" grouped after update".into()),
            AgentEvent::ThoughtDelta("thought".into()),
            AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
            AgentEvent::TextDelta("next turn assistant".into()),
            AgentEvent::ShellOutput {
                command: "printf hi".into(),
                output: "hi\n".into(),
                exit_code: Some(0),
                local_only: false,
                verification: false,
            },
            AgentEvent::Compacted {
                summary: "summary".into(),
                before_tokens: Some(10),
                after_tokens: None,
            },
            AgentEvent::StatusNote("note".into()),
        ];
        let expected = super::content_as_owned(
            events.clone(),
            "Demo",
            Some(Path::new("/tmp/demo")),
            super::ExportFormat::Jsonl,
        );
        let mut streamed = Vec::new();
        super::write_jsonl_as_owned(events, "Demo", Some(Path::new("/tmp/demo")), &mut streamed)
            .unwrap();
        assert_eq!(String::from_utf8(streamed).unwrap(), expected);
    }

    #[test]
    fn streaming_markdown_matches_transcript_markdown_exactly() {
        let call = hl_core::ToolCall {
            id: hl_core::ToolCallId::new("tool"),
            kind: hl_core::ToolKind::Execute,
            title: "run".into(),
            status: hl_core::ToolStatus::InProgress,
            content: Vec::new(),
        };
        let events = vec![
            AgentEvent::UserMessage("user text".into()),
            AgentEvent::TextDelta("assistant one".into()),
            AgentEvent::TextDelta(" continues\n".into()),
            AgentEvent::ToolCall(call.clone()),
            AgentEvent::TextDelta("assistant after tool".into()),
            AgentEvent::ToolUpdate(hl_core::ToolUpdate {
                id: call.id.clone(),
                status: Some(hl_core::ToolStatus::Completed),
                title: Some("finished run".into()),
                content: None,
            }),
            AgentEvent::TextDelta(" grouped after update".into()),
            AgentEvent::Diff(hl_core::FileDiff {
                path: Path::new("src/lib.rs").to_path_buf(),
                old_text: None,
                new_text: "new".into(),
            }),
            AgentEvent::ThoughtDelta("thought".into()),
            AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
            AgentEvent::ShellOutput {
                command: "printf hi".into(),
                output: "hi\n".into(),
                exit_code: Some(0),
                local_only: false,
                verification: false,
            },
            AgentEvent::Error(hl_core::ProviderError {
                message: "failed".into(),
                retryable: true,
            }),
        ];
        let expected = super::content_as_owned(
            events.clone(),
            "Demo",
            Some(Path::new("/tmp/demo")),
            super::ExportFormat::Markdown,
        );
        let mut streamed = Vec::new();
        super::write_markdown(&events, "Demo", &mut streamed).unwrap();
        assert_eq!(String::from_utf8(streamed).unwrap(), expected);
    }

    #[test]
    fn streaming_html_matches_transcript_html_exactly() {
        let call = hl_core::ToolCall {
            id: hl_core::ToolCallId::new("tool"),
            kind: hl_core::ToolKind::Execute,
            title: "run <script>".into(),
            status: hl_core::ToolStatus::InProgress,
            content: Vec::new(),
        };
        let events = vec![
            AgentEvent::UserMessage("user <text> & more".into()),
            AgentEvent::TextDelta("assistant <one>".into()),
            AgentEvent::TextDelta(" continues\n".into()),
            AgentEvent::ToolCall(call.clone()),
            AgentEvent::TextDelta("assistant after tool".into()),
            AgentEvent::ToolUpdate(hl_core::ToolUpdate {
                id: call.id.clone(),
                status: Some(hl_core::ToolStatus::Completed),
                title: Some("finished run".into()),
                content: None,
            }),
            AgentEvent::TextDelta(" grouped after update".into()),
            AgentEvent::ThoughtDelta("thought <tag>".into()),
            AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
            AgentEvent::ShellOutput {
                command: "printf '<hi>'".into(),
                output: "<hi>\n".into(),
                exit_code: Some(0),
                local_only: false,
                verification: false,
            },
            AgentEvent::Error(hl_core::ProviderError {
                message: "failed <here>".into(),
                retryable: true,
            }),
        ];
        let expected = super::content_as_owned(
            events.clone(),
            "Demo <title>",
            Some(Path::new("/tmp/demo")),
            super::ExportFormat::Html,
        );
        let mut streamed = Vec::new();
        super::write_html(&events, "Demo <title>", &mut streamed).unwrap();
        assert_eq!(String::from_utf8(streamed).unwrap(), expected);
    }

    #[test]
    fn json_string_escaping_matches_serde_json() {
        let text = "quote\" backslash\\ controls\n\r\t\u{8}\u{c}\u{1f} unicode é";
        let mut streamed = Vec::new();
        super::write_json_string(&mut streamed, text).unwrap();
        assert_eq!(
            String::from_utf8(streamed).unwrap(),
            serde_json::to_string(text).unwrap()
        );
    }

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
