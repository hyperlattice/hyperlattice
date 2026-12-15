use crate::ids::{RequestId, ToolCallId};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use unicode_normalization::UnicodeNormalization;

pub type QuestionAnswers = Arc<[(String, String)]>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentEvent {
    UserMessage(String),
    TextItemStarted,
    TextDelta(String),
    ThoughtDelta(String),
    ToolCall(ToolCall),
    ToolUpdate(ToolUpdate),
    Diff(FileDiff),
    Plan(Vec<PlanItem>),
    PlanProposal(PlanProposal),
    PermissionRequest {
        id: RequestId,
        tool_call: Option<ToolCallId>,
        title: String,
        #[serde(default)]
        detail: Option<String>,
        options: Vec<PermissionOption>,
    },
    PermissionResolved {
        id: RequestId,
        option: String,
    },
    QuestionRequest {
        id: RequestId,
        title: String,
        questions: Vec<AgentQuestion>,
    },
    SubagentUpdate(SubagentInfo),
    ReviewResult(ReviewResult),
    Compacted {
        summary: String,
        before_tokens: Option<u64>,
        after_tokens: Option<u64>,
    },
    ShellOutput {
        command: String,
        output: String,
        exit_code: Option<i32>,
        #[serde(default)]
        local_only: bool,
        #[serde(default)]
        verification: bool,
    },
    StatusNote(String),
    TurnEnded(StopReason),
    Error(ProviderError),
    QuestionResolved {
        id: RequestId,
        answers: QuestionAnswers,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: ToolCallId,
    pub kind: ToolKind,
    pub title: String,
    pub status: ToolStatus,
    pub content: Vec<ToolContent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolUpdate {
    pub id: ToolCallId,
    pub status: Option<ToolStatus>,
    pub title: Option<String>,
    pub content: Option<Vec<ToolContent>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolContent {
    Text(String),
    Diff(Box<FileDiff>),
    Terminal(Box<TerminalOutput>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalOutput {
    pub command: String,
    pub output: String,
    pub exit_code: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: PathBuf,
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanItem {
    pub content: String,
    pub status: PlanStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PlanStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionOption {
    pub id: String,
    pub label: String,
    pub kind: PermissionKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PermissionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    Refusal,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderError {
    pub message: String,
    pub retryable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentQuestion {
    pub header: String,
    pub question: String,
    pub options: Vec<QuestionOption>,
    #[serde(default)]
    pub multi_select: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanProposal {
    pub id: RequestId,
    pub title: String,
    pub summary: String,
    pub steps: Vec<PlanItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlanDecision {
    Approve,
    ApproveAutoAccept,
    Revise(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentInfo {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub status: ToolStatus,
    pub summary: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: Option<u64>,
    pub context_window: u64,
    pub cost_usd: Option<f64>,
}

impl TokenUsage {
    pub fn other_output_tokens(&self) -> u64 {
        self.output_tokens
            .saturating_sub(self.reasoning_tokens.unwrap_or(0).min(self.output_tokens))
    }

    pub fn context_used(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.output_tokens)
    }

    pub fn context_pct(&self) -> Option<f32> {
        (self.context_window > 0)
            .then(|| (self.context_used() as f64 / self.context_window as f64 * 100.0) as f32)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerStatus {
    pub name: String,
    pub transport: String,
    pub state: McpState,
    pub tools: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum McpState {
    Connected,
    Unverified,
    Disconnected,
    NeedsAuth,
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RevertScope {
    ConversationAndCode,
    ConversationOnly,
    CodeOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    pub title: String,
    pub body: String,
    pub priority: u8,
    pub confidence_pct: Option<u8>,
    pub path: PathBuf,
    pub line_start: u32,
    pub line_end: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewResult {
    pub findings: Vec<ReviewFinding>,
    pub overall_correctness: String,
    pub overall_explanation: String,
    pub overall_confidence_pct: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewTarget {
    Uncommitted,
    BaseBranch(String),
    Commit(String),
    Custom(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGoal {
    pub objective: String,
    #[serde(default)]
    pub paused: bool,
}

fn push_search_text(out: &mut String, text: &str) {
    out.push_str(text);
    out.push('\n');
}

fn diff_search_text(out: &mut String, diff: &FileDiff) {
    push_search_text(out, &diff.path.display().to_string());
    if let Some(old) = &diff.old_text {
        push_search_text(out, old);
    }
    push_search_text(out, &diff.new_text);
}

fn content_search_text(out: &mut String, content: &[ToolContent]) {
    for content in content {
        match content {
            ToolContent::Text(text) => push_search_text(out, text),
            ToolContent::Diff(diff) => diff_search_text(out, diff),
            ToolContent::Terminal(output) => {
                push_search_text(out, &output.command);
                push_search_text(out, &output.output);
            }
        }
    }
}

fn is_latin_search_char(c: char) -> bool {
    c.is_ascii_alphabetic()
        || matches!(
            c as u32,
            0x00C0..=0x02AF | 0x1D00..=0x1DBF | 0x1E00..=0x1EFF
        )
}

fn is_latin_combining_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F)
}

fn fold_latin_char(c: char) -> Option<&'static str> {
    Some(match c {
        'Ŀ' | 'ŀ' => "l",
        'ŉ' => "n",
        'Đ' | 'đ' | 'Ð' | 'ð' => "d",
        'ß' => "ss",
        'ẞ' => "ss",
        'Ł' | 'ł' => "l",
        'Ø' | 'ø' => "o",
        'Æ' | 'æ' => "ae",
        'Œ' | 'œ' => "oe",
        'Þ' | 'þ' => "th",
        'Ħ' | 'ħ' => "h",
        'ı' => "i",
        'ĸ' => "q",
        'Ŋ' | 'ŋ' => "n",
        'Ŧ' | 'ŧ' => "t",
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchDecomposition {
    Canonical,
    Compatibility,
}

fn push_folded_search_char(
    out: &mut String,
    folding_latin: &mut bool,
    c: char,
    fold_punctuation: bool,
    decomposition: SearchDecomposition,
) {
    if fold_punctuation && matches!(c, '\u{2018}' | '\u{2019}' | '\u{2032}') {
        *folding_latin = false;
        out.push('\'');
        return;
    }
    if fold_punctuation && matches!(c, '\u{201c}' | '\u{201d}' | '\u{2033}') {
        *folding_latin = false;
        out.push('"');
        return;
    }
    if is_latin_combining_mark(c) {
        if !*folding_latin {
            out.push(c);
        }
        return;
    }
    if !is_latin_search_char(c) {
        *folding_latin = false;
        out.push(c);
        return;
    }
    *folding_latin = true;
    if let Some(folded) = fold_latin_char(c) {
        out.push_str(folded);
        return;
    }
    match decomposition {
        SearchDecomposition::Canonical => {
            for part in c.nfd() {
                if !is_latin_combining_mark(part) {
                    out.push(part);
                }
            }
        }
        SearchDecomposition::Compatibility => {
            for part in c.nfkd() {
                if !is_latin_combining_mark(part) {
                    out.push(part);
                }
            }
        }
    }
}

fn fold_search_text_impl(
    text: &str,
    fold_punctuation: bool,
    decomposition: SearchDecomposition,
) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(text.len());
    let mut folding_latin = false;
    let mut ascii_start = 0;
    for (index, c) in text.char_indices() {
        if c.is_ascii() {
            continue;
        }
        if ascii_start < index {
            let segment = &text[ascii_start..index];
            let start = out.len();
            out.push_str(segment);
            out[start..].make_ascii_lowercase();
            folding_latin = segment
                .as_bytes()
                .last()
                .is_some_and(u8::is_ascii_alphabetic);
        }
        let next = text[index + c.len_utf8()..].chars().next();
        if matches!(c, 'Σ' | 'σ') && !next.is_some_and(char::is_alphabetic) {
            push_folded_search_char(
                &mut out,
                &mut folding_latin,
                'ς',
                fold_punctuation,
                decomposition,
            );
        } else {
            for lower in c.to_lowercase() {
                push_folded_search_char(
                    &mut out,
                    &mut folding_latin,
                    lower,
                    fold_punctuation,
                    decomposition,
                );
            }
        }
        ascii_start = index + c.len_utf8();
    }
    if ascii_start < text.len() {
        let start = out.len();
        out.push_str(&text[ascii_start..]);
        out[start..].make_ascii_lowercase();
    }
    out
}

/// Lowercases text and folds Latin diacritics while leaving other scripts intact.
pub fn fold_search_text(text: &str) -> String {
    fold_search_text_impl(text, true, SearchDecomposition::Compatibility)
}

/// Folds search text like [`fold_search_text`] without equating distinct quotation marks.
pub fn fold_search_text_preserving_punctuation(text: &str) -> String {
    fold_search_text_impl(text, false, SearchDecomposition::Canonical)
}

/// Finds folded query text and returns the matching byte range in the original text.
pub fn folded_search_range(text: &str, query: &str) -> Option<(usize, usize)> {
    if query.is_empty() {
        return Some((0, 0));
    }
    let folded = fold_search_text(text);
    let folded_at = folded.find(query)?;
    let folded_end = folded_at + query.len();
    original_span_for_folded_match(text, folded_at, folded_end)
}

/// Maps a byte range in `fold_search_text(text)` back to the original text.
pub fn original_span_for_folded_match(
    text: &str,
    folded_at: usize,
    folded_end: usize,
) -> Option<(usize, usize)> {
    let mut folding_latin = false;
    let mut scratch = String::new();
    let mut folded_pos = 0;
    let mut original_start = None;
    let mut original_end = None;
    for (byte_start, c) in text.char_indices() {
        scratch.clear();
        let segment_start = folded_pos;
        for lower in c.to_lowercase() {
            push_folded_search_char(
                &mut scratch,
                &mut folding_latin,
                lower,
                true,
                SearchDecomposition::Compatibility,
            );
        }
        folded_pos += scratch.len();
        if original_start.is_none() && folded_at < folded_pos {
            original_start = Some(byte_start);
        }
        if original_end.is_none() && folded_end > segment_start && folded_end <= folded_pos {
            original_end = Some(byte_start + c.len_utf8());
        }
        if original_start.is_some() && original_end.is_some() {
            break;
        }
    }
    Some((original_start?, original_end?))
}

pub fn event_matches_search(event: &AgentEvent, query: &str) -> bool {
    fold_search_text(&event_search_text(event)).contains(&fold_search_text(query))
}

pub fn event_search_text(event: &AgentEvent) -> String {
    let mut out = String::new();
    append_event_search_text(&mut out, event);
    out
}

pub fn append_event_search_text(out: &mut String, event: &AgentEvent) {
    match event {
        AgentEvent::UserMessage(text)
        | AgentEvent::TextDelta(text)
        | AgentEvent::ThoughtDelta(text)
        | AgentEvent::StatusNote(text) => push_search_text(out, text),
        AgentEvent::ToolCall(call) => {
            push_search_text(out, &call.title);
            content_search_text(out, &call.content);
        }
        AgentEvent::ToolUpdate(update) => {
            if let Some(title) = &update.title {
                push_search_text(out, title);
            }
            if let Some(content) = &update.content {
                content_search_text(out, content);
            }
        }
        AgentEvent::Diff(diff) => diff_search_text(out, diff),
        AgentEvent::Plan(items) => {
            for item in items {
                push_search_text(out, &item.content);
            }
        }
        AgentEvent::PlanProposal(proposal) => {
            push_search_text(out, &proposal.title);
            push_search_text(out, &proposal.summary);
            for step in &proposal.steps {
                push_search_text(out, &step.content);
            }
        }
        AgentEvent::PermissionRequest { title, options, .. } => {
            push_search_text(out, title);
            for option in options {
                push_search_text(out, &option.id);
                push_search_text(out, &option.label);
            }
        }
        AgentEvent::PermissionResolved { option, .. } => push_search_text(out, option),
        AgentEvent::QuestionResolved { answers, .. } => {
            for (header, answer) in answers.iter() {
                push_search_text(out, header);
                push_search_text(out, answer);
            }
        }
        AgentEvent::QuestionRequest {
            title, questions, ..
        } => {
            push_search_text(out, title);
            for question in questions {
                push_search_text(out, &question.header);
                push_search_text(out, &question.question);
                for option in &question.options {
                    push_search_text(out, &option.label);
                    push_search_text(out, &option.description);
                }
            }
        }
        AgentEvent::SubagentUpdate(info) => {
            push_search_text(out, &info.id);
            push_search_text(out, &info.title);
            push_search_text(out, &info.kind);
            push_search_text(out, &info.summary);
        }
        AgentEvent::ReviewResult(result) => {
            push_search_text(out, &result.overall_correctness);
            push_search_text(out, &result.overall_explanation);
            for finding in &result.findings {
                push_search_text(out, &finding.title);
                push_search_text(out, &finding.body);
                push_search_text(out, &finding.path.display().to_string());
            }
        }
        AgentEvent::Compacted { summary, .. } => push_search_text(out, summary),
        AgentEvent::ShellOutput {
            command, output, ..
        } => {
            push_search_text(out, command);
            push_search_text(out, output);
        }
        AgentEvent::Error(error) => push_search_text(out, &error.message),
        AgentEvent::TextItemStarted | AgentEvent::TurnEnded(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_folding_matches_accented_latin_text() {
        assert_eq!(
            fold_search_text("Créer une discussion"),
            "creer une discussion"
        );
        assert_eq!(fold_search_text("Cre\u{301}er"), "creer");
        assert_eq!(fold_search_text("STRASSE"), "strasse");
        assert_eq!(fold_search_text("straße"), "strasse");
        assert_eq!(fold_search_text("Æther"), "aether");
        assert!(event_matches_search(
            &AgentEvent::UserMessage("Créer le résumé".into()),
            "creer le resume"
        ));
        assert_eq!(folded_search_range("aßc", "ss"), Some((1, 3)));
        assert_eq!(folded_search_range("Créer", "creer"), Some((0, 6)));
        assert_eq!(fold_search_text("l’atelier"), "l'atelier");
        assert_eq!(fold_search_text("Ada’s “Mac”"), "ada's \"mac\"");
        assert_eq!(
            fold_search_text("Æsop œuvre Søren ß Łódź"),
            "aesop oeuvre soren ss lodz"
        );
        assert_eq!(fold_search_text("ǅak"), "dzak");
        assert_eq!(fold_search_text("x\u{1d62}"), "xi");
    }

    #[test]
    fn punctuation_preserving_search_folding_still_folds_latin_accents() {
        assert_eq!(
            fold_search_text_preserving_punctuation("Créer une discussion"),
            "creer une discussion"
        );
        assert_eq!(
            fold_search_text_preserving_punctuation("Cre\u{301}er"),
            "creer"
        );
        assert_eq!(
            fold_search_text_preserving_punctuation("l’atelier"),
            "l’atelier"
        );
        assert_eq!(
            fold_search_text_preserving_punctuation("Ada’s “Mac”"),
            "ada’s “mac”"
        );
        assert_eq!(
            fold_search_text_preserving_punctuation("x\u{1d62}"),
            "x\u{1d62}"
        );
    }

    #[test]
    fn search_folding_leaves_non_latin_scripts_intact() {
        assert_eq!(
            fold_search_text("\u{6771}\u{4eac} Café"),
            "\u{6771}\u{4eac} cafe"
        );
        assert_eq!(fold_search_text("ΟΣ"), "ος");
        assert_eq!(fold_search_text("ΟΣΑ"), "οσα");
    }
}
