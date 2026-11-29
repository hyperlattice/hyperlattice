use ratatui::style::{Color, Style};
use std::path::Path;

macro_rules! roles {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Role {
            $($variant),+
        }

        impl Role {
            pub const ALL: &'static [Role] = &[$(Role::$variant),+];

            pub fn name(self) -> &'static str {
                match self {
                    $(Role::$variant => $name),+
                }
            }

            pub fn from_name(name: &str) -> Option<Role> {
                match name {
                    $($name => Some(Role::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

roles! {
    Bg => "bg",
    Text => "text",
    TextMuted => "text.muted",
    TextFaint => "text.faint",
    TextInverse => "text.inverse",
    Accent => "accent",
    Border => "border",
    BorderFocus => "border.focus",
    SelectionBg => "selection.bg",
    SelectionFg => "selection.fg",
    SidebarBg => "sidebar.bg",
    SidebarHeading => "sidebar.heading",
    HeaderBg => "header.bg",
    HeaderTitle => "header.title",
    ComposerBg => "composer.bg",
    ComposerPlaceholder => "composer.placeholder",
    FooterText => "footer.text",
    OverlayBg => "overlay.bg",
    OverlayBorder => "overlay.border",
    StatusIdle => "status.idle",
    StatusRunning => "status.running",
    StatusWaiting => "status.waiting",
    StatusFailed => "status.failed",
    StatusUnread => "status.unread",
    Success => "success",
    Warning => "warning",
    Error => "error",
    Info => "info",
    BadgeCodex => "badge.codex",
    BadgeClaude => "badge.claude",
    BadgeDevin => "badge.devin",
    MessageUser => "message.user",
    MessageAssistant => "message.assistant",
    MessageThought => "message.thought",
    WorkIcon => "work.icon",
    WorkSummary => "work.summary",
    DiffAdd => "diff.add",
    DiffAddBg => "diff.add.bg",
    DiffRemove => "diff.remove",
    DiffRemoveBg => "diff.remove.bg",
    DiffHunk => "diff.hunk",
    MarkdownHeading => "markdown.heading",
    MarkdownCode => "markdown.code",
    MarkdownCodeBg => "markdown.code.bg",
    MarkdownLink => "markdown.link",
    MarkdownQuote => "markdown.quote",
    UsageLow => "usage.low",
    UsageMid => "usage.mid",
    UsageHigh => "usage.high",
    UsageTrack => "usage.track",
    TerminalBg => "terminal.bg",
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    pub name: String,
    colors: Vec<Color>,
}

impl Theme {
    pub fn dark() -> Self {
        Self {
            name: "dark".into(),
            colors: Role::ALL.iter().map(|role| dark(*role)).collect(),
        }
    }

    pub fn load(_config_dir: &Path, _name: Option<&str>) -> (Self, Vec<String>) {
        (Self::dark(), Vec::new())
    }

    pub fn available(_config_dir: &Path) -> Vec<String> {
        vec!["dark".into()]
    }

    pub fn color(&self, role: Role) -> Color {
        self.colors[role as usize]
    }

    pub fn fg(&self, role: Role) -> Style {
        Style::new().fg(self.color(role))
    }

    pub fn bg(&self, role: Role) -> Style {
        Style::new().bg(self.color(role))
    }

    pub fn pair(&self, fg: Role, bg: Role) -> Style {
        Style::new().fg(self.color(fg)).bg(self.color(bg))
    }
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn dark(role: Role) -> Color {
    match role {
        Role::Bg | Role::TerminalBg => rgb(0x14161b),
        Role::Text | Role::MessageAssistant | Role::SelectionFg => rgb(0xd7dae0),
        Role::TextMuted | Role::FooterText | Role::WorkSummary => rgb(0x8b92a1),
        Role::TextFaint | Role::ComposerPlaceholder | Role::StatusIdle => rgb(0x5c6370),
        Role::TextInverse => rgb(0x14161b),
        Role::Accent | Role::BorderFocus | Role::MarkdownLink | Role::Info => rgb(0x6cb6ff),
        Role::Border | Role::OverlayBorder | Role::UsageTrack => rgb(0x2f3440),
        Role::SelectionBg => rgb(0x2a3345),
        Role::SidebarBg | Role::HeaderBg => rgb(0x191c22),
        Role::SidebarHeading | Role::HeaderTitle | Role::MarkdownHeading => rgb(0xe6e9ef),
        Role::ComposerBg | Role::MarkdownCodeBg => rgb(0x1c2028),
        Role::OverlayBg => rgb(0x1f232c),
        Role::StatusRunning | Role::MessageUser | Role::BadgeCodex => rgb(0x56c8d8),
        Role::StatusWaiting | Role::Warning | Role::UsageMid => rgb(0xe5c07b),
        Role::StatusFailed | Role::Error | Role::DiffRemove | Role::UsageHigh => rgb(0xe06c75),
        Role::StatusUnread | Role::BadgeDevin => rgb(0xc678dd),
        Role::Success | Role::DiffAdd | Role::UsageLow => rgb(0x98c379),
        Role::BadgeClaude | Role::MarkdownCode => rgb(0xd19a66),
        Role::MessageThought | Role::MarkdownQuote | Role::DiffHunk | Role::WorkIcon => {
            rgb(0x7f8794)
        }
        Role::DiffAddBg => rgb(0x1e2b22),
        Role::DiffRemoveBg => rgb(0x2e1f22),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_names_round_trip() {
        for role in Role::ALL {
            assert_eq!(Role::from_name(role.name()), Some(*role));
        }
    }
}
