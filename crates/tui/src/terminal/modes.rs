use crate::layout::Direction;
use crate::theme::{Role, Theme};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyVisual {
    Char { col: u16, row: u16 },
    Line { row: u16 },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CopyState {
    pub col: u16,
    pub row: u16,
    pub visual: Option<CopyVisual>,
    pub searching: bool,
    pub query: String,
    pub last_query: Option<String>,
}

impl CopyState {
    pub fn enter(screen: &vt100::Screen) -> Self {
        let (row, col) = screen.cursor_position();
        Self {
            col,
            row,
            visual: None,
            searching: false,
            query: String::new(),
            last_query: None,
        }
    }

    pub fn contains_cell(&self, col: u16, row: u16) -> bool {
        let Some(visual) = self.visual else {
            return false;
        };
        match visual {
            CopyVisual::Line { row: anchor_row } => {
                let (r0, r1) = if anchor_row <= self.row {
                    (anchor_row, self.row)
                } else {
                    (self.row, anchor_row)
                };
                row >= r0 && row <= r1
            }
            CopyVisual::Char {
                col: anchor_col,
                row: anchor_row,
            } => {
                let ((c0, r0), (c1, r1)) = if (anchor_row, anchor_col) <= (self.row, self.col) {
                    ((anchor_col, anchor_row), (self.col, self.row))
                } else {
                    ((self.col, self.row), (anchor_col, anchor_row))
                };
                if row < r0 || row > r1 {
                    return false;
                }
                if r0 == r1 {
                    col >= c0 && col <= c1
                } else if row == r0 {
                    col >= c0
                } else if row == r1 {
                    col <= c1
                } else {
                    true
                }
            }
        }
    }

    pub fn yank_text(&self, screen: &vt100::Screen) -> String {
        let (rows, cols) = screen.size();
        if rows == 0 || cols == 0 {
            return String::new();
        }
        let Some(visual) = self.visual else {
            // Yank the current line when no visual selection is active.
            let r = self.row.min(rows - 1);
            return screen.contents_between(r, 0, r, cols).trim_end().to_owned();
        };
        match visual {
            CopyVisual::Line { row: anchor_row } => {
                let (r0, r1) = if anchor_row <= self.row {
                    (anchor_row.min(rows - 1), self.row.min(rows - 1))
                } else {
                    (self.row.min(rows - 1), anchor_row.min(rows - 1))
                };
                (r0..=r1)
                    .map(|r| screen.contents_between(r, 0, r, cols).trim_end().to_owned())
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            CopyVisual::Char {
                col: anchor_col,
                row: anchor_row,
            } => {
                let ((c0, r0), (c1, r1)) = if (anchor_row, anchor_col) <= (self.row, self.col) {
                    ((anchor_col, anchor_row), (self.col, self.row))
                } else {
                    ((self.col, self.row), (anchor_col, anchor_row))
                };
                let r0 = r0.min(rows - 1);
                let r1 = r1.min(rows - 1);
                let mut out = Vec::new();
                for r in r0..=r1 {
                    let start = if r == r0 { c0.min(cols - 1) } else { 0 };
                    let end = if r == r1 { (c1 + 1).min(cols) } else { cols };
                    out.push(
                        screen
                            .contents_between(r, start, r, end)
                            .trim_end()
                            .to_owned(),
                    );
                }
                out.join("\n")
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NavigateState {
    pub cursor: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TerminalMode {
    #[default]
    Normal,
    Prefix,
    Resize,
    Copy(CopyState),
    Navigate(NavigateState),
}

impl TerminalMode {
    pub fn is_modal(&self) -> bool {
        !matches!(self, Self::Normal)
    }

    pub fn label(&self) -> Option<&'static str> {
        match self {
            Self::Normal => None,
            Self::Prefix => Some("PREFIX"),
            Self::Resize => Some("RESIZE"),
            Self::Copy(_) => Some("COPY"),
            Self::Navigate(_) => Some("NAVIGATE"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrefixAction {
    SplitRight,
    SplitDown,
    NewTab,
    NextTab,
    PrevTab,
    SelectTab(usize),
    ClosePane,
    CloseTab,
    ZoomPane,
    Focus(Direction),
    Swap(Direction),
    ToggleRail,
    EnterResize,
    EnterCopy,
    EnterNavigate,
    OpenGoto,
    OpenMachines,
    TogglePopup,
    RenamePane,
    RenameTab,
    ToggleBroadcast,
    ToggleTabBarPosition,
    OpenHelp,
    Detach,
    SendPrefixByte,
    Cancel,
}

pub fn is_prefix_key(key: KeyEvent) -> bool {
    key.modifiers == KeyModifiers::CONTROL
        && matches!(key.code, KeyCode::Char('b') | KeyCode::Char('B'))
}

pub(crate) fn decode_prefix_key(key: KeyEvent) -> PrefixAction {
    if is_prefix_key(key) {
        return PrefixAction::SendPrefixByte;
    }
    match (key.code, key.modifiers) {
        (KeyCode::Esc, _) => PrefixAction::Cancel,
        (KeyCode::Char('v' | '%'), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
            PrefixAction::SplitRight
        }
        (KeyCode::Char('-' | '"'), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
            PrefixAction::SplitDown
        }
        (KeyCode::Char('c'), KeyModifiers::NONE) => PrefixAction::NewTab,
        (KeyCode::Char('n'), KeyModifiers::NONE) => PrefixAction::NextTab,
        (KeyCode::Char('p'), KeyModifiers::NONE) => PrefixAction::PrevTab,
        (KeyCode::Char(d @ '1'..='9'), KeyModifiers::NONE) => {
            PrefixAction::SelectTab((d as usize) - ('1' as usize) + 1)
        }
        (KeyCode::Char('x'), KeyModifiers::NONE) => PrefixAction::ClosePane,
        (KeyCode::Char('X'), KeyModifiers::SHIFT) => PrefixAction::CloseTab,
        (KeyCode::Char('z'), KeyModifiers::NONE) => PrefixAction::ZoomPane,
        (KeyCode::Char('h') | KeyCode::Left, KeyModifiers::NONE) => {
            PrefixAction::Focus(Direction::Left)
        }
        (KeyCode::Char('j') | KeyCode::Down, KeyModifiers::NONE) => {
            PrefixAction::Focus(Direction::Down)
        }
        (KeyCode::Char('k') | KeyCode::Up, KeyModifiers::NONE) => {
            PrefixAction::Focus(Direction::Up)
        }
        (KeyCode::Char('l') | KeyCode::Right, KeyModifiers::NONE) => {
            PrefixAction::Focus(Direction::Right)
        }
        (KeyCode::Char('H'), KeyModifiers::SHIFT) => PrefixAction::Swap(Direction::Left),
        (KeyCode::Char('J'), KeyModifiers::SHIFT) => PrefixAction::Swap(Direction::Down),
        (KeyCode::Char('K'), KeyModifiers::SHIFT) => PrefixAction::Swap(Direction::Up),
        (KeyCode::Char('L'), KeyModifiers::SHIFT) => PrefixAction::Swap(Direction::Right),
        (KeyCode::Char('b'), KeyModifiers::NONE) => PrefixAction::ToggleRail,
        (KeyCode::Char('r'), KeyModifiers::NONE) => PrefixAction::EnterResize,
        (KeyCode::Char('['), KeyModifiers::NONE) => PrefixAction::EnterCopy,
        (KeyCode::Char('w'), KeyModifiers::NONE) => PrefixAction::EnterNavigate,
        (KeyCode::Char('g'), KeyModifiers::NONE) => PrefixAction::OpenGoto,
        (KeyCode::Char('m'), KeyModifiers::NONE) => PrefixAction::OpenMachines,
        (KeyCode::Char('t'), KeyModifiers::NONE) => PrefixAction::TogglePopup,
        (KeyCode::Char('R'), KeyModifiers::SHIFT) => PrefixAction::RenamePane,
        (KeyCode::Char('T'), KeyModifiers::SHIFT) => PrefixAction::RenameTab,
        (KeyCode::Char('s'), KeyModifiers::NONE) => PrefixAction::ToggleBroadcast,
        (KeyCode::Char('B'), KeyModifiers::SHIFT) => PrefixAction::ToggleTabBarPosition,
        (KeyCode::Char('?'), _) => PrefixAction::OpenHelp,
        (KeyCode::Char('q' | 'd'), KeyModifiers::NONE) => PrefixAction::Detach,
        _ => PrefixAction::Cancel,
    }
}

pub enum CopyOutcome {
    Continue,
    Exit,
    Yank(String),
    Search(String),
}

pub fn handle_copy_key(
    copy: &mut CopyState,
    key: KeyEvent,
    screen: &mut vt100::Screen,
) -> CopyOutcome {
    let (rows, cols) = screen.size();
    let max_row = rows.saturating_sub(1);
    let max_col = cols.saturating_sub(1);

    if copy.searching {
        match key.code {
            KeyCode::Esc => {
                copy.searching = false;
                copy.query.clear();
            }
            KeyCode::Enter => {
                copy.searching = false;
                let query = copy.query.trim().to_owned();
                if !query.is_empty() {
                    copy.last_query = Some(query.clone());
                    return CopyOutcome::Search(query);
                }
            }
            KeyCode::Backspace => {
                copy.query.pop();
            }
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                copy.query.push(ch);
            }
            _ => {}
        }
        return CopyOutcome::Continue;
    }

    match (key.code, key.modifiers) {
        (KeyCode::Esc | KeyCode::Char('q'), _) => return CopyOutcome::Exit,
        (KeyCode::Char('h') | KeyCode::Left, KeyModifiers::NONE) => {
            copy.col = copy.col.saturating_sub(1);
        }
        (KeyCode::Char('l') | KeyCode::Right, KeyModifiers::NONE) => {
            copy.col = (copy.col + 1).min(max_col);
        }
        (KeyCode::Char('k') | KeyCode::Up, KeyModifiers::NONE) => {
            if copy.row > 0 {
                copy.row -= 1;
            } else {
                let offset = screen.scrollback();
                screen.set_scrollback(offset.saturating_add(1));
            }
        }
        (KeyCode::Char('j') | KeyCode::Down, KeyModifiers::NONE) => {
            if copy.row < max_row {
                copy.row += 1;
            } else {
                let offset = screen.scrollback();
                screen.set_scrollback(offset.saturating_sub(1));
            }
        }
        (KeyCode::Char('0') | KeyCode::Home, _) => copy.col = 0,
        (KeyCode::Char('$') | KeyCode::End, _) => copy.col = max_col,
        (KeyCode::Char('g'), KeyModifiers::NONE) => {
            screen.set_scrollback(usize::MAX);
            copy.row = 0;
            copy.col = 0;
        }
        (KeyCode::Char('G'), KeyModifiers::SHIFT) => {
            screen.set_scrollback(0);
            copy.row = max_row;
            copy.col = 0;
        }
        (KeyCode::Char('u'), KeyModifiers::CONTROL) | (KeyCode::PageUp, _) => {
            let offset = screen.scrollback();
            screen.set_scrollback(offset.saturating_add(usize::from((rows / 2).max(1))));
        }
        (KeyCode::Char('d'), KeyModifiers::CONTROL) | (KeyCode::PageDown, _) => {
            let offset = screen.scrollback();
            screen.set_scrollback(offset.saturating_sub(usize::from((rows / 2).max(1))));
        }
        (KeyCode::Char('v'), KeyModifiers::NONE) => {
            copy.visual = match copy.visual {
                Some(CopyVisual::Char { .. }) => None,
                _ => Some(CopyVisual::Char {
                    col: copy.col,
                    row: copy.row,
                }),
            };
        }
        (KeyCode::Char('V'), KeyModifiers::SHIFT) => {
            copy.visual = match copy.visual {
                Some(CopyVisual::Line { .. }) => None,
                _ => Some(CopyVisual::Line { row: copy.row }),
            };
        }
        (KeyCode::Char('/'), _) => {
            copy.searching = true;
            copy.query.clear();
        }
        (KeyCode::Char('n'), KeyModifiers::NONE) => {
            if let Some(query) = copy.last_query.clone() {
                return CopyOutcome::Search(query);
            }
        }
        (KeyCode::Char('y') | KeyCode::Enter, _) => {
            let text = copy.yank_text(screen);
            return CopyOutcome::Yank(text);
        }
        _ => {}
    }
    CopyOutcome::Continue
}

pub fn render_mode_bar(mode: &TerminalMode, theme: &Theme, area: Rect, buf: &mut Buffer) {
    if area.is_empty() {
        return;
    }
    let Some(label) = mode.label() else {
        return;
    };
    let bar_bg = theme.pair(Role::Text, Role::HeaderBg);
    buf.set_style(area, bar_bg);

    let pill_role = match mode {
        TerminalMode::Prefix => Role::Accent,
        TerminalMode::Resize => Role::Warning,
        TerminalMode::Copy(_) => Role::Info,
        TerminalMode::Navigate(_) => Role::Success,
        TerminalMode::Normal => Role::Accent,
    };
    let pill = format!(" {label} ");
    let pill_w = (pill.width() as u16).min(area.width);
    buf.set_stringn(
        area.x,
        area.y,
        &pill,
        usize::from(pill_w),
        theme
            .pair(Role::TextInverse, pill_role)
            .add_modifier(Modifier::BOLD),
    );

    let hints = match mode {
        TerminalMode::Prefix => {
            " v split-right · - split-down · c tab · g goto · m machines · t popup · r resize · [ copy · w nav · b rail · z zoom · x close · q detach"
        }
        TerminalMode::Resize => " h/j/k/l or arrows resize focused pane · Enter/Esc done",
        TerminalMode::Copy(copy) if copy.searching => {
            // Rendered below with live query.
            ""
        }
        TerminalMode::Copy(copy) => match copy.visual {
            Some(CopyVisual::Char { .. }) => {
                " VISUAL · h/j/k/l move · y/Enter copy · v/V toggle · Esc exit"
            }
            Some(CopyVisual::Line { .. }) => {
                " VISUAL LINE · j/k move · y/Enter copy · v/V toggle · Esc exit"
            }
            None => {
                " h/j/k/l move · v char · V line · / search · g/G top/bottom · y copy · Esc exit"
            }
        },
        TerminalMode::Navigate(_) => {
            " j/k or Up/Down highlight agent or machine · Enter switch · Esc cancel"
        }
        TerminalMode::Normal => "",
    };

    let text_x = area.x.saturating_add(pill_w);
    let room = usize::from(area.right().saturating_sub(text_x));
    if room == 0 {
        return;
    }
    if let TerminalMode::Copy(copy) = mode
        && copy.searching
    {
        let prompt = format!(" /{}█", copy.query);
        buf.set_stringn(
            text_x,
            area.y,
            prompt,
            room,
            theme.pair(Role::Accent, Role::HeaderBg),
        );
    } else {
        buf.set_stringn(
            text_x,
            area.y,
            hints,
            room,
            theme.pair(Role::TextMuted, Role::HeaderBg),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_terminal_prefix_keys() {
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        assert_eq!(decode_prefix_key(key('v')), PrefixAction::SplitRight);
        assert_eq!(decode_prefix_key(key('-')), PrefixAction::SplitDown);
        assert_eq!(decode_prefix_key(key('g')), PrefixAction::OpenGoto);
        assert_eq!(decode_prefix_key(key('m')), PrefixAction::OpenMachines);
        assert_eq!(decode_prefix_key(key('t')), PrefixAction::TogglePopup);
        assert_eq!(decode_prefix_key(key('[')), PrefixAction::EnterCopy);
        assert_eq!(decode_prefix_key(key('r')), PrefixAction::EnterResize);
        assert_eq!(decode_prefix_key(key('w')), PrefixAction::EnterNavigate);
        assert_eq!(decode_prefix_key(key('3')), PrefixAction::SelectTab(3));
        assert_eq!(
            decode_prefix_key(KeyEvent::new(KeyCode::Char('H'), KeyModifiers::SHIFT)),
            PrefixAction::Swap(Direction::Left)
        );
    }

    #[test]
    fn copy_mode_visual_selection_yanks_exact_text() {
        let mut parser = vt100::Parser::new(4, 30, 0);
        parser.process(b"alpha beta gamma\r\ndelta epsilon");
        let mut copy = CopyState {
            col: 6,
            row: 0,
            visual: None,
            searching: false,
            query: String::new(),
            last_query: None,
        };
        handle_copy_key(
            &mut copy,
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
            parser.screen_mut(),
        );
        for _ in 0..3 {
            handle_copy_key(
                &mut copy,
                KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
                parser.screen_mut(),
            );
        }
        let outcome = handle_copy_key(
            &mut copy,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
            parser.screen_mut(),
        );
        match outcome {
            CopyOutcome::Yank(text) => assert_eq!(text, "beta"),
            _ => panic!("expected yank"),
        }
    }
}
