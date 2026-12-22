use crate::ids::{AccountId, ProjectId, SessionId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub root: PathBuf,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: SessionId,
    pub account: AccountId,
    pub project: ProjectId,
    pub title: String,
    pub cwd: PathBuf,
    pub branch: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub archived: bool,
    #[serde(default)]
    pub worktree: bool,
    #[serde(default)]
    pub parent: Option<SessionId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SessionStatus {
    #[default]
    Idle,
    Running,
    WaitingPermission,
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionConfig {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
    pub permission: Option<String>,
    #[serde(default)]
    pub fast: bool,
    #[serde(default)]
    pub usage_resume_reset: Option<DateTime<Utc>>,
}

const MAX_SESSION_TITLE_CHARS: usize = 80;

const WRAPPER_TAGS: &[&str] = &[
    "system_info",
    "system-reminder",
    "environment_context",
    "user_instructions",
    "instructions",
    "permissions",
    "collaboration_mode",
    "ide_opened_file",
    "ide_selection",
    "local-command-caveat",
    "local-command-stdout",
    "command-name",
    "command-message",
    "command-args",
    "turn_aborted",
    "t3_code_instructions",
    "hyperlattice_instructions",
    "available_skills",
    "rules",
    "runtime_info",
    "pull_request_linking",
    "attached_files",
    "file_context",
    "workspace_context",
    "skill",
    "thinking",
];

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn parse_opening_tag(rest: &str) -> Option<(String, usize)> {
    let tail = rest.strip_prefix('<')?;
    if tail.starts_with('/') || tail.starts_with('!') || tail.starts_with('?') {
        return None;
    }
    let close_angle = tail.find('>')?;
    let header = &tail[..close_angle];
    if header.is_empty() || header.contains('<') {
        return None;
    }
    let name = header
        .split([' ', '\t', '\n', '\r', '/'])
        .next()
        .filter(|name| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
        })?;
    Some((name.to_ascii_lowercase(), close_angle + 2))
}

fn find_closing_tag(text: &str, tag_lower: &str) -> Option<usize> {
    let lower = text.to_ascii_lowercase();
    let needle = format!("</{tag_lower}");
    let mut search = 0;
    while let Some(pos) = lower[search..].find(&needle) {
        let start = search + pos;
        let after = start + needle.len();
        if let Some(rel_end) = lower[after..].find('>') {
            let between = &lower[after..after + rel_end];
            if between.chars().all(|c| {
                c.is_ascii_whitespace() || c.is_ascii_alphanumeric() || c == '_' || c == '-'
            }) {
                return Some(after + rel_end + 1);
            }
        }
        search = after;
    }
    None
}

/// What a person wrote in a message, without the blocks that tools add around it. Everything
/// else stays as it is, including other tags.
pub fn visible_message(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('<') {
        let (before, tagged) = rest.split_at(at);
        out.push_str(before);
        match parse_opening_tag(tagged) {
            Some((tag, open)) if WRAPPER_TAGS.contains(&tag.as_str()) => {
                match find_closing_tag(&tagged[open..], &tag) {
                    Some(end) => rest = &tagged[open + end..],
                    None => {
                        rest = "";
                        break;
                    }
                }
            }
            _ => {
                out.push('<');
                rest = &tagged[1..];
            }
        }
    }
    out.push_str(rest);
    strip_ansi(out.trim())
}

fn strip_wrapper_blocks(text: &str) -> String {
    let mut rest = text.trim();
    loop {
        if let Some(after_comment) = rest.strip_prefix("<!--") {
            if let Some(end) = after_comment.find("-->") {
                rest = after_comment[end + 3..].trim_start();
                continue;
            }
            return String::new();
        }
        let Some((tag, open_len)) = parse_opening_tag(rest) else {
            break;
        };
        if rest[..open_len].ends_with("/>") {
            rest = rest[open_len..].trim_start();
            continue;
        }
        if let Some(close_end) = find_closing_tag(&rest[open_len..], &tag) {
            rest = rest[open_len + close_end..].trim_start();
            continue;
        }
        if WRAPPER_TAGS.contains(&tag.as_str()) {
            return String::new();
        }
        break;
    }
    let mut out = String::with_capacity(rest.len());
    let mut slice = rest;
    while let Some(lt) = slice.find('<') {
        out.push_str(&slice[..lt]);
        let candidate = &slice[lt..];
        if let Some((tag, open_len)) = parse_opening_tag(candidate) {
            if candidate[..open_len].ends_with("/>") {
                slice = &candidate[open_len..];
                continue;
            }
            if WRAPPER_TAGS.contains(&tag.as_str()) {
                if let Some(close_end) = find_closing_tag(&candidate[open_len..], &tag) {
                    slice = &candidate[open_len + close_end..];
                    continue;
                }
                break;
            }
            slice = &candidate[open_len..];
            continue;
        }
        if let Some(after_close) = candidate.strip_prefix("</")
            && let Some(gt) = after_close.find('>')
        {
            let tag = &after_close[..gt];
            if !tag.is_empty()
                && tag
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | ' '))
            {
                slice = &after_close[gt + 1..];
                continue;
            }
        }
        out.push('<');
        slice = &candidate[1..];
    }
    out.push_str(slice);
    out
}

fn is_boilerplate_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("# agents.md instructions")
        || lower.starts_with("agents.md instructions")
        || lower.starts_with("caveat: the messages below were generated")
        || lower.starts_with("[request interrupted by user")
        || lower.starts_with("this session is being continued from a previous conversation")
        || lower == "warmup"
        || trimmed.starts_with("```")
        || trimmed.starts_with("<!--")
        || trimmed
            .chars()
            .all(|c| matches!(c, '-' | '=' | '*' | '_' | '#' | '~' | ' '))
    {
        return true;
    }
    if (trimmed.starts_with('{') && trimmed.contains("\":"))
        || (trimmed.starts_with("[{") && trimmed.contains("\":"))
    {
        return true;
    }
    false
}

fn strip_markdown_prefix(mut line: &str) -> &str {
    loop {
        let before = line;
        line = line.trim_start();
        if let Some(rest) = line.strip_prefix('#') {
            let rest = rest.trim_start_matches('#');
            if rest.starts_with(' ') || rest.starts_with('\t') {
                line = rest.trim_start();
            }
        } else if let Some(rest) = line.strip_prefix("> ") {
            line = rest;
        } else if let Some(rest) = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| line.strip_prefix("• "))
        {
            line = rest;
        }
        if line == before {
            break;
        }
    }
    line.trim()
}

fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if matches!(ch, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}') {
            continue;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

pub fn is_opaque_session_id(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains(' ') {
        return false;
    }
    if !trimmed.chars().any(char::is_alphanumeric) {
        return true;
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
    {
        return true;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() == 36
        && bytes[8] == b'-'
        && bytes[13] == b'-'
        && bytes[18] == b'-'
        && bytes[23] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| matches!(i, 8 | 13 | 18 | 23) || b.is_ascii_hexdigit())
    {
        return true;
    }
    if bytes.len() >= 16 && bytes.iter().all(u8::is_ascii_hexdigit) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("rollout-") && lower.len() >= 18 {
        return true;
    }
    for prefix in [
        "ses_", "sess_", "thread_", "conv_", "chat_", "msg_", "run_", "call_", "agent-",
    ] {
        if let Some(rest) = lower.strip_prefix(prefix)
            && rest.len() >= 8
            && rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            && rest.chars().any(|c| c.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

fn clip_title(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_owned(),
    }
}

pub fn clean_session_title(raw: &str) -> Option<String> {
    let no_ansi = strip_ansi(raw);
    let extracted = if let Some(start) = no_ansi.find("<user_request>") {
        let inner = &no_ansi[start + "<user_request>".len()..];
        inner.split("</user_request>").next().unwrap_or(inner)
    } else {
        no_ansi.as_str()
    };
    let stripped = strip_wrapper_blocks(extracted);
    for raw_line in stripped.lines() {
        if is_boilerplate_line(raw_line) {
            continue;
        }
        let cleaned = strip_markdown_prefix(raw_line);
        let collapsed = collapse_whitespace(cleaned);
        let trimmed = collapsed.trim_matches(|c| matches!(c, '`' | '*')).trim();
        if trimmed.is_empty() || is_opaque_session_id(trimmed) {
            continue;
        }
        return Some(clip_title(trimmed, MAX_SESSION_TITLE_CHARS));
    }
    None
}

pub fn display_session_title(title: &str, fallback: &str) -> String {
    clean_session_title(title).unwrap_or_else(|| fallback.to_owned())
}

/// A position in a session's immutable history event chain.
///
/// `seq` counts durable events. Presentation-only terminal events inferred at
/// the current end of history are not counted until a later user turn makes
/// them durable. `hash` is the chain hash of the event at `seq` and detects
/// rewritten prefixes before a delta is served.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryCursor {
    pub seq: u64,
    pub hash: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySearchHit {
    pub session: SessionId,
    pub title: String,
    pub updated_at: DateTime<Utc>,
    pub title_match: bool,
    pub snippet: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{clean_session_title, display_session_title, is_opaque_session_id};

    #[test]
    fn clean_session_title_strips_xml_ansi_markdown_and_boilerplate() {
        assert_eq!(
            clean_session_title(
                "<system_info>os: win</system_info>\n<user_request>\n## Fix the sidebar layout\n</user_request>"
            ),
            Some("Fix the sidebar layout".into())
        );
        assert_eq!(
            clean_session_title(
                "<permissions instructions>allow</permissions instructions>\n<environment_context><cwd>/tmp</cwd></environment_context>\n  Refactor   auth\tflow"
            ),
            Some("Refactor auth flow".into())
        );
        assert_eq!(
            clean_session_title("\x1b[32mDeploy\x1b[0m preview"),
            Some("Deploy preview".into())
        );
        assert_eq!(
            clean_session_title(
                "Caveat: The messages below were generated by the user\nActual question"
            ),
            Some("Actual question".into())
        );
        assert_eq!(
            clean_session_title("{\"type\":\"meta\",\"id\":\"123\"}\nReal prompt"),
            Some("Real prompt".into())
        );
    }

    #[test]
    fn opaque_session_ids_are_rejected_and_human_names_preserved() {
        assert!(is_opaque_session_id("550e8400-e29b-41d4-a716-446655440000"));
        assert!(is_opaque_session_id("a3f9c8d2e1b09876543210abcdef"));
        assert!(is_opaque_session_id("rollout-2026-01-01T00-00-01"));
        assert!(is_opaque_session_id("ses_0195c3a48f2b"));
        assert!(!is_opaque_session_id("pricing-table"));
        assert!(!is_opaque_session_id("tui-plan"));
        assert!(!is_opaque_session_id("ΚΟΣΜΟΣ"));
        assert_eq!(
            display_session_title("550e8400-e29b-41d4-a716-446655440000", "Untitled chat"),
            "Untitled chat"
        );
    }
}
