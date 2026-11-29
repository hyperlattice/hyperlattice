use crate::commands::Command;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::HashSet;
use std::fmt;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyCombo {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut modifiers = KeyModifiers::NONE;
        let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
        if text.trim_end().ends_with("++") {
            parts.truncate(parts.len().saturating_sub(2));
            parts.push("+");
        }
        let Some(key) = parts.pop().filter(|key| !key.is_empty()) else {
            return Err(format!("\"{text}\" names no key"));
        };
        for part in parts {
            modifiers |= match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => KeyModifiers::CONTROL,
                "alt" | "option" => KeyModifiers::ALT,
                "shift" => KeyModifiers::SHIFT,
                "super" | "cmd" | "win" => KeyModifiers::SUPER,
                other => return Err(format!("\"{other}\" is not a modifier in \"{text}\"")),
            };
        }
        let lower = key.to_ascii_lowercase();
        let code = match lower.as_str() {
            "enter" | "return" => KeyCode::Enter,
            "esc" | "escape" => KeyCode::Esc,
            "tab" => KeyCode::Tab,
            "space" => KeyCode::Char(' '),
            "backspace" => KeyCode::Backspace,
            "delete" | "del" => KeyCode::Delete,
            "insert" => KeyCode::Insert,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" => KeyCode::PageUp,
            "pagedown" => KeyCode::PageDown,
            _ => match lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                Some(number @ 1..=24) => KeyCode::F(number),
                _ => {
                    let mut chars = lower.chars();
                    match (chars.next(), chars.next()) {
                        (Some(c), None) => KeyCode::Char(c),
                        _ => return Err(format!("\"{key}\" is not a key in \"{text}\"")),
                    }
                }
            },
        };
        Ok(Self { code, modifiers }.normalized())
    }

    pub fn from_event(event: &KeyEvent) -> Self {
        Self {
            code: event.code,
            modifiers: event.modifiers,
        }
        .normalized()
    }

    fn normalized(self) -> Self {
        let keep =
            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::SUPER;
        let mut modifiers = self.modifiers & keep;
        let code = match self.code {
            KeyCode::BackTab => {
                modifiers |= KeyModifiers::SHIFT;
                KeyCode::Tab
            }
            KeyCode::Char(c) if c.is_alphabetic() => {
                if c.is_uppercase() {
                    modifiers |= KeyModifiers::SHIFT;
                }
                KeyCode::Char(c.to_lowercase().next().unwrap_or(c))
            }
            KeyCode::Char(c) => {
                if c != ' ' {
                    modifiers -= KeyModifiers::SHIFT;
                }
                KeyCode::Char(c)
            }
            other => other,
        };
        Self { code, modifiers }
    }
}

impl fmt::Display for KeyCombo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (modifier, name) in [
            (KeyModifiers::CONTROL, "Ctrl"),
            (KeyModifiers::ALT, "Alt"),
            (KeyModifiers::SHIFT, "Shift"),
            (KeyModifiers::SUPER, "Super"),
        ] {
            if self.modifiers.contains(modifier) {
                write!(f, "{name}+")?;
            }
        }
        match self.code {
            KeyCode::Char(' ') => write!(f, "Space"),
            KeyCode::Char(c) => write!(f, "{}", c.to_uppercase()),
            KeyCode::F(number) => write!(f, "F{number}"),
            KeyCode::Esc => write!(f, "Esc"),
            other => write!(f, "{other:?}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum When {
    Key(String),
    Not(Box<When>),
    And(Box<When>, Box<When>),
    Or(Box<When>, Box<When>),
}

impl When {
    pub fn parse(text: &str) -> Result<Self, String> {
        let tokens = tokenize(text)?;
        let mut parser = WhenParser { tokens, at: 0 };
        let expression = parser.or()?;
        match parser.tokens.get(parser.at) {
            None => Ok(expression),
            Some(token) => Err(format!("unexpected {token:?} in \"{text}\"")),
        }
    }

    pub fn eval(&self, context: &WhenContext) -> bool {
        match self {
            When::Key(key) => context.get(key),
            When::Not(inner) => !inner.eval(context),
            When::And(left, right) => left.eval(context) && right.eval(context),
            When::Or(left, right) => left.eval(context) || right.eval(context),
        }
    }
}

impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            When::Key(key) => write!(f, "{key}"),
            When::Not(inner) if matches!(**inner, When::Key(_)) => write!(f, "!{inner}"),
            When::Not(inner) => write!(f, "!({inner})"),
            When::And(left, right) => {
                let side = |f: &mut fmt::Formatter<'_>, side: &When| match side {
                    When::Or(..) => write!(f, "({side})"),
                    _ => write!(f, "{side}"),
                };
                side(f, left)?;
                write!(f, " && ")?;
                side(f, right)
            }
            When::Or(left, right) => write!(f, "{left} || {right}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Key(String),
    Not,
    And,
    Or,
    Open,
    Close,
}

fn tokenize(text: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {}
            '!' => tokens.push(Token::Not),
            '(' => tokens.push(Token::Open),
            ')' => tokens.push(Token::Close),
            '&' | '|' => {
                if chars.next() != Some(c) {
                    return Err(format!("expected \"{c}{c}\" in \"{text}\""));
                }
                tokens.push(if c == '&' { Token::And } else { Token::Or });
            }
            c if c.is_alphanumeric() || c == '_' || c == '.' => {
                let mut key = String::from(c);
                while let Some(next) = chars.peek().copied() {
                    if next.is_alphanumeric() || next == '_' || next == '.' {
                        key.push(next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                tokens.push(Token::Key(key));
            }
            other => return Err(format!("unexpected \"{other}\" in \"{text}\"")),
        }
    }
    Ok(tokens)
}

struct WhenParser {
    tokens: Vec<Token>,
    at: usize,
}

impl WhenParser {
    fn eat(&mut self, token: &Token) -> bool {
        let found = self.tokens.get(self.at) == Some(token);
        if found {
            self.at += 1;
        }
        found
    }

    fn or(&mut self) -> Result<When, String> {
        let mut left = self.and()?;
        while self.eat(&Token::Or) {
            left = When::Or(Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<When, String> {
        let mut left = self.unary()?;
        while self.eat(&Token::And) {
            left = When::And(Box::new(left), Box::new(self.unary()?));
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<When, String> {
        if self.eat(&Token::Not) {
            return Ok(When::Not(Box::new(self.unary()?)));
        }
        if self.eat(&Token::Open) {
            let inner = self.or()?;
            return if self.eat(&Token::Close) {
                Ok(inner)
            } else {
                Err("missing \")\"".into())
            };
        }
        match self.tokens.get(self.at) {
            Some(Token::Key(key)) => {
                let key = key.clone();
                self.at += 1;
                Ok(When::Key(key))
            }
            Some(token) => Err(format!("unexpected {token:?}")),
            None => Err("the expression ends early".into()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WhenContext {
    on: HashSet<&'static str>,
}

impl WhenContext {
    pub const KEYS: [&'static str; 8] = [
        "terminalFocus",
        "terminalOpen",
        "composerFocus",
        "sidebarFocus",
        "transcriptFocus",
        "turnRunning",
        "permissionPending",
        "composerEmpty",
    ];

    pub fn set(&mut self, key: &'static str, on: bool) {
        if on {
            self.on.insert(key);
        } else {
            self.on.remove(key);
        }
    }

    pub fn with(mut self, key: &'static str) -> Self {
        self.set(key, true);
        self
    }

    pub fn get(&self, key: &str) -> bool {
        self.on.contains(key)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub key: KeyCombo,
    pub command: Command,
    pub when: Option<When>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keymap {
    bindings: Vec<Binding>,
}

const DEFAULTS: &[(&str, &str, Option<&str>, Option<&str>)] = &[
    ("ctrl+q", "app.quit", None, None),
    ("ctrl+b", "sidebar.toggle", None, None),
    ("ctrl+n", "session.new", None, Some("!terminalFocus")),
    ("ctrl+n", "terminal.new", None, Some("terminalFocus")),
    ("ctrl+shift+n", "project.add", None, None),
    ("ctrl+tab", "session.next", None, None),
    ("ctrl+shift+tab", "session.prev", None, None),
    ("alt+1", "session.select", Some("1"), None),
    ("alt+2", "session.select", Some("2"), None),
    ("alt+3", "session.select", Some("3"), None),
    ("alt+4", "session.select", Some("4"), None),
    ("alt+5", "session.select", Some("5"), None),
    ("alt+6", "session.select", Some("6"), None),
    ("alt+7", "session.select", Some("7"), None),
    ("alt+8", "session.select", Some("8"), None),
    ("alt+9", "session.select", Some("9"), None),
    ("ctrl+k", "palette.open", None, None),
    ("ctrl+j", "terminal.toggle", None, None),
    ("ctrl+d", "terminal.split", None, Some("terminalFocus")),
    ("ctrl+w", "terminal.close", None, Some("terminalFocus")),
    ("ctrl+o", "project.openInEditor", None, None),
    ("ctrl+u", "usage.open", None, None),
    ("ctrl+a", "accounts.open", None, None),
    ("ctrl+,", "settings.open", None, None),
    (
        "esc",
        "turn.cancel",
        None,
        Some("turnRunning && !terminalFocus"),
    ),
    ("f6", "focus.next", None, None),
    ("shift+f6", "focus.prev", None, None),
    (
        "y",
        "permission.allowOnce",
        None,
        Some("permissionPending && transcriptFocus"),
    ),
    (
        "a",
        "permission.allowAlways",
        None,
        Some("permissionPending && transcriptFocus"),
    ),
    (
        "n",
        "permission.reject",
        None,
        Some("permissionPending && transcriptFocus"),
    ),
];

impl Keymap {
    pub fn defaults() -> Self {
        let bindings = DEFAULTS
            .iter()
            .map(|(key, command, arg, when)| Binding {
                key: KeyCombo::parse(key).expect("default key parses"),
                command: Command {
                    id: (*command).into(),
                    arg: arg.map(Into::into),
                },
                when: when.map(|when| When::parse(when).expect("default when parses")),
            })
            .collect();
        Self { bindings }
    }

    pub fn load(_path: &Path) -> (Self, Vec<String>) {
        (Self::defaults(), Vec::new())
    }

    pub fn push(&mut self, binding: Binding) {
        self.bindings.push(binding);
    }

    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }

    pub fn resolve(&self, event: &KeyEvent, context: &WhenContext) -> Option<&Command> {
        let pressed = KeyCombo::from_event(event);
        self.bindings
            .iter()
            .rev()
            .find(|binding| {
                binding.key == pressed
                    && binding.when.as_ref().is_none_or(|when| when.eval(context))
            })
            .map(|binding| &binding.command)
    }

    pub fn key_for(&self, command_id: &str) -> Option<KeyCombo> {
        self.bindings
            .iter()
            .rev()
            .find(|binding| binding.command.id == command_id)
            .map(|binding| binding.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(text: &str) -> KeyEvent {
        let combo = KeyCombo::parse(text).unwrap();
        KeyEvent::new(combo.code, combo.modifiers)
    }

    #[test]
    fn shifted_letters_match_either_spelling_a_terminal_sends() {
        let combo = KeyCombo::parse("ctrl+shift+n").unwrap();
        let upper = KeyEvent::new(
            KeyCode::Char('N'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        );
        let lower = KeyEvent::new(
            KeyCode::Char('n'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        );
        assert_eq!(KeyCombo::from_event(&upper), combo);
        assert_eq!(KeyCombo::from_event(&lower), combo);
        assert_eq!(
            KeyCombo::from_event(&KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
            KeyCombo::parse("shift+tab").unwrap()
        );
    }

    #[test]
    fn when_supports_not_and_or_and_parentheses() {
        let when = When::parse("!terminalFocus && (composerFocus || sidebarFocus)").unwrap();
        assert!(when.eval(&WhenContext::default().with("sidebarFocus")));
        assert!(
            !when.eval(
                &WhenContext::default()
                    .with("sidebarFocus")
                    .with("terminalFocus")
            )
        );
        assert!(!when.eval(&WhenContext::default()));
        assert!(When::parse("a &&").is_err());
        assert!(When::parse("(a").is_err());
        assert!(When::parse("a & b").is_err());
    }

    #[test]
    fn a_when_expression_prints_as_text_that_parses_to_itself() {
        for text in [
            "terminalFocus",
            "!terminalFocus",
            "a && b || c",
            "a && (b || c)",
            "!(a || b) && c",
            "(a || b) && (c || !d)",
        ] {
            let when = When::parse(text).unwrap();
            assert_eq!(When::parse(&when.to_string()).unwrap(), when, "{text}");
        }
        assert_eq!(
            When::parse("a&&(b||c)").unwrap().to_string(),
            "a && (b || c)"
        );
    }

    #[test]
    fn an_unknown_context_key_is_false() {
        assert!(
            !When::parse("noSuchKey")
                .unwrap()
                .eval(&WhenContext::default())
        );
        assert!(
            When::parse("!noSuchKey")
                .unwrap()
                .eval(&WhenContext::default())
        );
    }

    #[test]
    fn the_last_matching_rule_wins() {
        let keymap = Keymap::defaults();
        let in_terminal = WhenContext::default().with("terminalFocus");
        assert_eq!(
            keymap
                .resolve(&press("ctrl+n"), &in_terminal)
                .map(|c| c.id.as_str()),
            Some("terminal.new")
        );
        assert_eq!(
            keymap
                .resolve(&press("ctrl+n"), &WhenContext::default())
                .map(|c| c.id.as_str()),
            Some("session.new")
        );
        assert_eq!(
            keymap.resolve(&press("ctrl+d"), &WhenContext::default()),
            None
        );
    }
}
