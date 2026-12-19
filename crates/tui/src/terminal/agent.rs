use crate::theme::Role;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AgentState {
    Blocked,
    Working,
    Done,
    Idle,
    #[default]
    Unknown,
}

impl AgentState {
    pub const fn from_mux_program_state(state: hl_mux::model::ProgramState) -> Self {
        match state {
            hl_mux::model::ProgramState::Blocked | hl_mux::model::ProgramState::Error => {
                Self::Blocked
            }
            hl_mux::model::ProgramState::Working => Self::Working,
            hl_mux::model::ProgramState::Done => Self::Done,
            hl_mux::model::ProgramState::Idle => Self::Idle,
        }
    }

    pub const fn priority(self) -> u8 {
        match self {
            Self::Blocked => 4,
            Self::Working => 3,
            Self::Done => 2,
            Self::Idle => 1,
            Self::Unknown => 0,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::Working => "working",
            Self::Done => "done",
            Self::Idle => "idle",
            Self::Unknown => "unknown",
        }
    }

    pub const fn role(self) -> Role {
        match self {
            Self::Blocked => Role::StatusWaiting,
            Self::Working => Role::StatusRunning,
            Self::Done => Role::Success,
            Self::Idle => Role::StatusIdle,
            Self::Unknown => Role::TextMuted,
        }
    }

    pub const fn indicator(self, distinct_symbols: bool) -> &'static str {
        if distinct_symbols {
            match self {
                Self::Blocked => "!",
                Self::Working => "◐",
                Self::Done => "✓",
                Self::Idle => "○",
                Self::Unknown => "?",
            }
        } else {
            match self {
                Self::Blocked => "●",
                Self::Working => "●",
                Self::Done => "●",
                Self::Idle => "○",
                Self::Unknown => "·",
            }
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "blocked" | "waiting" | "attention" | "needs_input" | "permission" => {
                Some(Self::Blocked)
            }
            "working" | "running" | "busy" | "thinking" | "active" => Some(Self::Working),
            "done" | "completed" | "finished" => Some(Self::Done),
            "idle" | "ready" | "standby" => Some(Self::Idle),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

pub fn rollup_state(states: impl IntoIterator<Item = AgentState>) -> Option<AgentState> {
    states.into_iter().max_by_key(|state| state.priority())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Osc7501Update {
    pub state: Option<AgentState>,
    pub app: Option<String>,
    pub label: Option<String>,
}

/// Parses the open OSC 7501 status protocol:
/// `ESC ] 7501 ; state=blocked:app=claude:label=needs approval ESC \`
pub fn parse_osc_7501(params: &[&[u8]]) -> Option<Osc7501Update> {
    let first = *params.first()?;
    if first != b"7501" {
        return None;
    }
    let mut update = Osc7501Update {
        state: None,
        app: None,
        label: None,
    };
    for raw in params.iter().skip(1) {
        let Ok(text) = std::str::from_utf8(raw) else {
            continue;
        };
        for part in text.trim().split(':') {
            let Some((key, value)) = part.split_once('=') else {
                continue;
            };
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            match key.trim().to_ascii_lowercase().as_str() {
                "state" | "status" => {
                    update.state = AgentState::parse(value);
                }
                "app" | "agent" => {
                    update.app = Some(canonical_agent_name(value));
                }
                "label" | "text" | "detail" => {
                    update.label = Some(value.chars().take(48).collect());
                }
                _ => {}
            }
        }
    }
    (update.state.is_some() || update.app.is_some() || update.label.is_some()).then_some(update)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneAgent {
    pub kind: String,
    pub display_name: String,
    pub state: AgentState,
    pub reported_label: Option<String>,
    pub from_osc: bool,
    pub seen: bool,
}

impl PaneAgent {
    pub fn apply_osc(&mut self, update: Osc7501Update, is_focused: bool) {
        if let Some(app) = update.app {
            self.kind = app.to_ascii_lowercase();
            self.display_name = display_agent_name(&app);
        }
        if let Some(label) = update.label {
            self.reported_label = Some(label);
        }
        if let Some(next_state) = update.state {
            self.transition(next_state, is_focused);
        }
        self.from_osc = true;
    }

    pub fn from_osc(update: Osc7501Update, is_focused: bool) -> Self {
        let app = update.app.unwrap_or_else(|| "agent".to_owned());
        let state = match update.state.unwrap_or(AgentState::Unknown) {
            AgentState::Done if is_focused => AgentState::Idle,
            other => other,
        };
        Self {
            kind: app.to_ascii_lowercase(),
            display_name: display_agent_name(&app),
            state,
            reported_label: update.label,
            from_osc: true,
            seen: is_focused,
        }
    }

    pub fn transition(&mut self, raw_next: AgentState, is_focused: bool) {
        let next = match (self.state, raw_next) {
            (AgentState::Working, AgentState::Idle) if !is_focused => AgentState::Done,
            (_, AgentState::Done) if is_focused => AgentState::Idle,
            (_, other) => other,
        };
        self.state = next;
        if is_focused && self.state == AgentState::Done {
            self.state = AgentState::Idle;
        }
        if self.state == AgentState::Working || self.state == AgentState::Blocked {
            self.seen = false;
        } else if is_focused {
            self.seen = true;
        }
    }

    pub fn mark_seen(&mut self) {
        self.seen = true;
        if self.state == AgentState::Done {
            self.state = AgentState::Idle;
        }
    }

    pub fn status_text(&self) -> &str {
        self.reported_label
            .as_deref()
            .unwrap_or_else(|| self.state.as_str())
    }
}

const KNOWN_AGENTS: &[(&str, &str, &[&str])] = &[
    (
        "claude",
        "Claude Code",
        &["claude", "claude code", "claude-code"],
    ),
    ("codex", "Codex", &["codex", "openai codex"]),
    ("devin", "Devin", &["devin", "devin-cli"]),
    (
        "cursor",
        "Cursor",
        &["cursor-agent", "cursor agent", "cursor"],
    ),
    ("opencode", "OpenCode", &["opencode", "open code"]),
    ("pi", "Pi", &["pi-coding-agent", "pi agent"]),
    (
        "copilot",
        "Copilot",
        &["github copilot", "copilot-cli", "copilot"],
    ),
    ("grok", "Grok", &["grok", "grok-cli"]),
    ("gemini", "Gemini", &["gemini-cli", "gemini"]),
    ("aider", "Aider", &["aider"]),
    ("kimi", "Kimi", &["kimi", "kimi-code"]),
    ("kilo", "Kilo", &["kilo", "kilo-code"]),
    ("droid", "Droid", &["droid"]),
    ("hermes", "Hermes", &["hermes"]),
    ("amp", "Amp", &["amp-cli", "amp code"]),
    ("cline", "Cline", &["cline"]),
    ("qwen", "Qwen", &["qwen-code", "qwen"]),
    ("kiro", "Kiro", &["kiro-cli", "kiro"]),
    ("letta", "Letta", &["letta-code", "letta"]),
    ("omp", "OMP", &["omp"]),
];

fn canonical_agent_name(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    for (id, _, aliases) in KNOWN_AGENTS {
        if *id == lower || aliases.iter().any(|alias| *alias == lower) {
            return (*id).to_owned();
        }
    }
    lower
}

fn display_agent_name(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    for (id, display, aliases) in KNOWN_AGENTS {
        if *id == lower || aliases.iter().any(|alias| *alias == lower) {
            return (*display).to_owned();
        }
    }
    let mut chars = raw.trim().chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => "Agent".to_owned(),
    }
}

fn match_agent_in_text(text: &str) -> Option<(&'static str, &'static str)> {
    let lower = text.to_ascii_lowercase();
    for (id, display, aliases) in KNOWN_AGENTS {
        for alias in *aliases {
            if contains_word(&lower, alias) {
                return Some((*id, *display));
            }
        }
    }
    None
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(offset) = haystack[start..].find(needle) {
        let index = start + offset;
        let before_ok = haystack[..index]
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != '_');
        let after = index + needle.len();
        let after_ok = haystack[after..]
            .chars()
            .next()
            .is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != '_');
        if before_ok && after_ok {
            return true;
        }
        start = after;
    }
    false
}

pub fn strip_leading_spinner(title: &str) -> &str {
    const SPINNERS: &[char] = &[
        '⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏', '◐', '◓', '◑', '◒', '✳', '✻', '✶', '✢',
        '·', '•', '⟳', '⏳', '⣾', '⣽', '⣻', '⢿', '⡿', '⣟', '⣯', '⣷',
    ];
    let trimmed = title.trim_start();
    if let Some(first) = trimmed.chars().next()
        && SPINNERS.contains(&first)
    {
        return trimmed[first.len_utf8()..].trim_start();
    }
    trimmed
}

fn has_spinner_glyph(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(
            ch,
            '⠋' | '⠙'
                | '⠹'
                | '⠸'
                | '⠼'
                | '⠴'
                | '⠦'
                | '⠧'
                | '⠇'
                | '⠏'
                | '◐'
                | '◓'
                | '◑'
                | '◒'
                | '⣾'
                | '⣽'
                | '⣻'
                | '⢿'
                | '⡿'
                | '⣟'
                | '⣯'
                | '⣷'
        )
    })
}

fn classify_screen_state(title: Option<&str>, screen: Option<&vt100::Screen>) -> AgentState {
    let mut lines = Vec::new();
    if let Some(screen) = screen {
        let (rows, _) = screen.size();
        let start = rows.saturating_sub(10);
        for row in start..rows {
            let line = screen.contents_between(row, 0, row, screen.size().1);
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                lines.push(trimmed.to_owned());
            }
        }
    }
    let tail = lines.join("\n");
    let lower_tail = tail.to_ascii_lowercase();

    // Blocked / approval / decision heuristics (highest priority).
    const BLOCKED_HINTS: &[&str] = &[
        "allow once",
        "allow always",
        "do you want to proceed",
        "approve this",
        "permission required",
        "needs your approval",
        "waiting for your input",
        "press enter to continue",
        "(y/n)",
        "[y/n]",
        "[yes/no]",
        "esc to cancel",
    ];
    if BLOCKED_HINTS.iter().any(|hint| lower_tail.contains(hint)) {
        return AgentState::Blocked;
    }

    // Working / active streaming heuristics.
    if title.is_some_and(has_spinner_glyph) || has_spinner_glyph(&tail) {
        return AgentState::Working;
    }
    const WORKING_HINTS: &[&str] = &[
        "esc to interrupt",
        "ctrl+c to interrupt",
        "thinking…",
        "thinking...",
        "working…",
        "working...",
        "running tool",
        "streaming",
    ];
    if WORKING_HINTS.iter().any(|hint| lower_tail.contains(hint)) {
        return AgentState::Working;
    }

    if !lines.is_empty() {
        AgentState::Idle
    } else {
        AgentState::Unknown
    }
}

/// Detects or updates an agent in a terminal pane from its label, window title,
/// and recent terminal screen content. OSC 7501 reports take precedence over
/// screen heuristics when present.
pub fn refresh_detected_agent(
    existing: &mut Option<PaneAgent>,
    label: Option<&str>,
    window_title: Option<&str>,
    screen: Option<&vt100::Screen>,
    is_focused: bool,
) {
    if existing.as_ref().is_some_and(|agent| agent.from_osc) {
        if is_focused && let Some(agent) = existing.as_mut() {
            agent.mark_seen();
        }
        return;
    }
    let detected = window_title
        .and_then(match_agent_in_text)
        .or_else(|| label.and_then(match_agent_in_text))
        .or_else(|| {
            let screen = screen?;
            let (rows, cols) = screen.size();
            let top = screen.contents_between(0, 0, rows.min(4).saturating_sub(1), cols);
            match_agent_in_text(&top)
        });

    let Some((kind, display)) = detected else {
        return;
    };
    let raw_state = classify_screen_state(window_title, screen);
    match existing {
        Some(agent) => {
            agent.kind = kind.to_owned();
            agent.display_name = display.to_owned();
            agent.transition(raw_state, is_focused);
        }
        None => {
            let state = if raw_state == AgentState::Done && is_focused {
                AgentState::Idle
            } else {
                raw_state
            };
            *existing = Some(PaneAgent {
                kind: kind.to_owned(),
                display_name: display.to_owned(),
                state,
                reported_label: None,
                from_osc: false,
                seen: is_focused,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_osc_7501_status_protocol() {
        let parsed = parse_osc_7501(&[b"7501", b"state=blocked:app=claude-code:label=Approve rm"])
            .expect("osc 7501 parses");
        assert_eq!(parsed.state, Some(AgentState::Blocked));
        assert_eq!(parsed.app.as_deref(), Some("claude"));
        assert_eq!(parsed.label.as_deref(), Some("Approve rm"));
    }

    #[test]
    fn working_to_idle_unfocused_becomes_done_and_clears_on_seen() {
        let mut agent = PaneAgent::from_osc(
            Osc7501Update {
                state: Some(AgentState::Working),
                app: Some("codex".into()),
                label: None,
            },
            false,
        );
        assert_eq!(agent.state, AgentState::Working);
        agent.transition(AgentState::Idle, false);
        assert_eq!(agent.state, AgentState::Done);
        agent.mark_seen();
        assert_eq!(agent.state, AgentState::Idle);
    }

    #[test]
    fn rollup_prefers_blocked_over_working_done_idle() {
        assert_eq!(
            rollup_state([AgentState::Idle, AgentState::Done, AgentState::Working]),
            Some(AgentState::Working)
        );
        assert_eq!(
            rollup_state([AgentState::Idle, AgentState::Blocked, AgentState::Working]),
            Some(AgentState::Blocked)
        );
    }

    #[test]
    fn detects_claude_and_spinner_state_from_title_and_screen() {
        let mut parser = vt100::Parser::new(10, 60, 0);
        parser.process(b"Claude Code\r\nDo you want to proceed? (y/n)\r\n");
        let mut agent = None;
        refresh_detected_agent(
            &mut agent,
            Some("claude"),
            Some("⠋ Claude Code"),
            Some(parser.screen()),
            false,
        );
        let agent = agent.expect("agent detected");
        assert_eq!(agent.kind, "claude");
        assert_eq!(agent.state, AgentState::Blocked);
    }
}
