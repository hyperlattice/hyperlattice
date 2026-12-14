use ratatui::style::{Color, Style};
use std::fs;
use std::path::Path;
use std::sync::Arc;

const DARK: &str = include_str!("../themes/dark.toml");
const LIGHT: &str = include_str!("../themes/light.toml");
const NORD: &str = include_str!("../themes/nord.toml");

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
    BadgeCursor => "badge.cursor",
    MessageUser => "message.user",
    MessageUserBg => "message.user.bg",
    MessageAssistant => "message.assistant",
    MessageThought => "message.thought",
    WorkIcon => "work.icon",
    WorkSummary => "work.summary",
    WorkBg => "work.bg",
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
    ScrollbarThumb => "scrollbar.thumb",
}

pub fn project_color(color: crate::prefs::ProjectHue) -> Color {
    match color {
        crate::prefs::ProjectHue::Red => Color::Red,
        crate::prefs::ProjectHue::Green => Color::Green,
        crate::prefs::ProjectHue::Yellow => Color::Yellow,
        crate::prefs::ProjectHue::Blue => Color::Blue,
        crate::prefs::ProjectHue::Magenta => Color::Magenta,
        crate::prefs::ProjectHue::Cyan => Color::Cyan,
        crate::prefs::ProjectHue::Gray => Color::Gray,
        crate::prefs::ProjectHue::White => Color::White,
    }
}

fn project_color_shades(color: crate::prefs::ProjectHue) -> [Color; 2] {
    match color {
        crate::prefs::ProjectHue::Red => [Color::Red, Color::LightRed],
        crate::prefs::ProjectHue::Green => [Color::Green, Color::LightGreen],
        crate::prefs::ProjectHue::Yellow => [Color::Yellow, Color::LightYellow],
        crate::prefs::ProjectHue::Blue => [Color::Blue, Color::LightBlue],
        crate::prefs::ProjectHue::Magenta => [Color::Magenta, Color::LightMagenta],
        crate::prefs::ProjectHue::Cyan => [Color::Cyan, Color::LightCyan],
        crate::prefs::ProjectHue::Gray => [Color::Gray, Color::DarkGray],
        crate::prefs::ProjectHue::White => [Color::White, Color::Gray],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorDepth {
    TrueColor,
    Indexed,
    Basic,
}

impl ColorDepth {
    pub fn detect(
        colorterm: Option<&str>,
        term: Option<&str>,
        windows_terminal: bool,
        windows: bool,
    ) -> Self {
        let colorterm = colorterm.unwrap_or_default();
        let term = term.unwrap_or_default();
        if colorterm.eq_ignore_ascii_case("truecolor")
            || colorterm.eq_ignore_ascii_case("24bit")
            || term.ends_with("-direct")
            || windows_terminal
            || windows
        {
            Self::TrueColor
        } else if term.contains("256color") {
            Self::Indexed
        } else {
            Self::Basic
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Theme {
    pub name: Arc<str>,
    colors: Arc<Vec<Color>>,
}

impl Theme {
    pub fn dark() -> Self {
        Self::builtin("dark", DARK)
    }

    fn builtin(name: &str, text: &str) -> Self {
        let roles: toml::Table = text.parse().expect("built-in theme is valid TOML");
        let colors = Role::ALL
            .iter()
            .map(|role| {
                roles
                    .get(role.name())
                    .and_then(parse_color)
                    .expect("built-in theme has a color for every role")
            })
            .collect();
        Self {
            name: Arc::from(name),
            colors: Arc::new(colors),
        }
    }

    pub fn load(config_dir: &Path, name: Option<&str>) -> (Self, Vec<String>) {
        let mut theme = Self::dark();
        let name = match name {
            None | Some("dark") => return (theme, Vec::new()),
            Some("light") => return (Self::builtin("light", LIGHT), Vec::new()),
            Some("nord") => return (Self::builtin("nord", NORD), Vec::new()),
            Some(name) => name,
        };
        if !valid_name(name) {
            return (theme, vec![format!("Invalid theme name: {name:?}")]);
        }
        let path = config_dir.join("themes").join(format!("{name}.toml"));
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                return (
                    theme,
                    vec![format!("Could not read {}: {err}", path.display())],
                );
            }
        };
        let roles: toml::Table = match text.parse() {
            Ok(roles) => roles,
            Err(err) => {
                return (
                    theme,
                    vec![format!("Could not parse {}: {err}", path.display())],
                );
            }
        };
        let mut warnings = Vec::new();
        theme.name = Arc::from(name);
        for (key, value) in roles {
            match (Role::from_name(&key), parse_color(&value)) {
                (Some(role), Some(color)) => {
                    Arc::make_mut(&mut theme.colors)[role as usize] = color
                }
                (Some(_), None) => {
                    warnings.push(format!("Theme {name}: {key} needs a #RRGGBB color."))
                }
                (None, _) => warnings.push(format!("Theme {name}: unknown color role {key:?}.")),
            }
        }
        (theme, warnings)
    }

    pub fn available(config_dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(config_dir.join("themes"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_file())
            .filter_map(|entry| {
                let path = entry.path();
                let name = path.file_stem()?.to_str()?;
                (path.extension()?.to_str()? == "toml"
                    && valid_name(name)
                    && !matches!(name, "dark" | "light" | "nord"))
                .then(|| name.to_owned())
            })
            .collect();
        names.sort();
        names.splice(0..0, ["dark".into(), "light".into(), "nord".into()]);
        names
    }

    pub(crate) fn for_terminal(mut self, depth: ColorDepth) -> Self {
        for color in Arc::make_mut(&mut self.colors) {
            if let Color::Rgb(red, green, blue) = *color {
                *color = match depth {
                    ColorDepth::TrueColor => continue,
                    ColorDepth::Indexed => closest_indexed(red, green, blue),
                    ColorDepth::Basic => closest_ansi(red, green, blue),
                };
            }
        }
        self
    }

    pub fn project_heading_color(
        &self,
        color: crate::prefs::ProjectHue,
        background: Color,
    ) -> Color {
        let chosen = project_color(color);
        let shade = project_color_shades(color)
            .into_iter()
            .max_by(|first, second| {
                contrast_ratio(*first, background)
                    .partial_cmp(&contrast_ratio(*second, background))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap_or(chosen);
        if contrast_ratio(shade, background) >= 2.0 {
            return shade;
        }
        let fallbacks = [
            self.color(Role::SidebarHeading),
            self.color(Role::Text),
            Color::Black,
            Color::White,
        ];
        if let Some(fallback) = fallbacks
            .iter()
            .copied()
            .find(|candidate| contrast_ratio(*candidate, background) >= 2.0)
        {
            return fallback;
        }
        fallbacks
            .into_iter()
            .max_by(|first, second| {
                contrast_ratio(*first, background)
                    .partial_cmp(&contrast_ratio(*second, background))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap_or(chosen)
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

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn parse_color(value: &toml::Value) -> Option<Color> {
    let text = value.as_str()?.strip_prefix('#')?;
    if text.len() != 6 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let hex = u32::from_str_radix(text, 16).ok()?;
    Some(Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8))
}

fn color_rgb(color: Color) -> [u8; 3] {
    match color {
        Color::Black => [0, 0, 0],
        Color::Red => [128, 0, 0],
        Color::Green => [0, 128, 0],
        Color::Yellow => [128, 128, 0],
        Color::Blue => [0, 0, 128],
        Color::Magenta => [128, 0, 128],
        Color::Cyan => [0, 128, 128],
        Color::Gray => [192, 192, 192],
        Color::DarkGray => [128, 128, 128],
        Color::LightRed => [255, 0, 0],
        Color::LightGreen => [0, 255, 0],
        Color::LightYellow => [255, 255, 0],
        Color::LightBlue => [0, 0, 255],
        Color::LightMagenta => [255, 0, 255],
        Color::LightCyan => [0, 255, 255],
        Color::White => [255, 255, 255],
        Color::Rgb(red, green, blue) => [red, green, blue],
        Color::Indexed(index) => indexed_rgb(index),
        Color::Reset => [0, 0, 0],
    }
}

fn indexed_rgb(index: u8) -> [u8; 3] {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match index {
        0..=15 => color_rgb(match index {
            0 => Color::Black,
            1 => Color::Red,
            2 => Color::Green,
            3 => Color::Yellow,
            4 => Color::Blue,
            5 => Color::Magenta,
            6 => Color::Cyan,
            7 => Color::Gray,
            8 => Color::DarkGray,
            9 => Color::LightRed,
            10 => Color::LightGreen,
            11 => Color::LightYellow,
            12 => Color::LightBlue,
            13 => Color::LightMagenta,
            14 => Color::LightCyan,
            _ => Color::White,
        }),
        16..=231 => {
            let index = index - 16;
            let red = LEVELS[(index / 36) as usize];
            let green = LEVELS[((index % 36) / 6) as usize];
            let blue = LEVELS[(index % 6) as usize];
            [red, green, blue]
        }
        232..=255 => {
            let gray = 8 + 10 * (index - 232);
            [gray, gray, gray]
        }
    }
}

fn luminance(color: Color) -> f64 {
    color_rgb(color)
        .into_iter()
        .map(|channel| {
            let channel = f64::from(channel) / 255.0;
            if channel <= 0.03928 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        })
        .zip([0.2126, 0.7152, 0.0722])
        .map(|(channel, weight)| channel * weight)
        .sum()
}

fn contrast_ratio(foreground: Color, background: Color) -> f64 {
    let foreground = luminance(foreground);
    let background = luminance(background);
    let (lighter, darker) = if foreground >= background {
        (foreground, background)
    } else {
        (background, foreground)
    };
    (lighter + 0.05) / (darker + 0.05)
}

fn closest_indexed(red: u8, green: u8, blue: u8) -> Color {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let distance = |[r, g, b]: [u8; 3]| {
        [red, green, blue]
            .into_iter()
            .zip([r, g, b])
            .map(|(actual, target)| (i32::from(actual) - i32::from(target)).pow(2))
            .sum::<i32>()
    };
    let level = |channel: u8| {
        (0..LEVELS.len())
            .min_by_key(|&index| (i32::from(channel) - i32::from(LEVELS[index])).abs())
            .unwrap_or(0)
    };
    let (r, g, b) = (level(red), level(green), level(blue));
    let cube = [LEVELS[r], LEVELS[g], LEVELS[b]];
    let average = (u16::from(red) + u16::from(green) + u16::from(blue)) / 3;
    let step = (average.saturating_sub(3) / 10).min(23) as u8;
    let gray = 8 + 10 * step;
    if distance([gray; 3]) < distance(cube) {
        Color::Indexed(232 + step)
    } else {
        Color::Indexed(16 + 36 * r as u8 + 6 * g as u8 + b as u8)
    }
}

fn closest_ansi(red: u8, green: u8, blue: u8) -> Color {
    const PALETTE: [(Color, [u8; 3]); 16] = [
        (Color::Black, [0, 0, 0]),
        (Color::Red, [128, 0, 0]),
        (Color::Green, [0, 128, 0]),
        (Color::Yellow, [128, 128, 0]),
        (Color::Blue, [0, 0, 128]),
        (Color::Magenta, [128, 0, 128]),
        (Color::Cyan, [0, 128, 128]),
        (Color::Gray, [192, 192, 192]),
        (Color::DarkGray, [128, 128, 128]),
        (Color::LightRed, [255, 0, 0]),
        (Color::LightGreen, [0, 255, 0]),
        (Color::LightYellow, [255, 255, 0]),
        (Color::LightBlue, [0, 0, 255]),
        (Color::LightMagenta, [255, 0, 255]),
        (Color::LightCyan, [0, 255, 255]),
        (Color::White, [255, 255, 255]),
    ];
    PALETTE
        .iter()
        .min_by_key(|(_, channels)| {
            [red, green, blue]
                .into_iter()
                .zip(channels)
                .map(|(actual, target)| (i32::from(actual) - i32::from(*target)).pow(2))
                .sum::<i32>()
        })
        .map_or(Color::Black, |(color, _)| *color)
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

    #[test]
    fn project_heading_color_falls_back_when_the_choice_matches_the_background() {
        let light = Theme::builtin("light", LIGHT).for_terminal(ColorDepth::Basic);
        let background = light.color(Role::SidebarBg);
        assert_eq!(background, Color::White);
        assert_ne!(
            light.project_heading_color(crate::prefs::ProjectHue::White, background),
            Color::White
        );
    }

    #[test]
    fn project_heading_color_preserves_distinguishable_hues_on_dark_backgrounds() {
        let dark = Theme::dark().for_terminal(ColorDepth::Basic);
        let background = dark.color(Role::SidebarBg);
        let colors = [
            crate::prefs::ProjectHue::Red,
            crate::prefs::ProjectHue::Blue,
            crate::prefs::ProjectHue::Magenta,
        ]
        .map(|hue| dark.project_heading_color(hue, background));
        for color in colors {
            assert_ne!(color, Color::White);
            assert!(contrast_ratio(color, background) >= 2.0);
        }
        assert_ne!(colors[0], colors[1]);
        assert_ne!(colors[0], colors[2]);
        assert_ne!(colors[1], colors[2]);
    }

    #[test]
    fn bundled_themes_have_colors_for_every_role_and_support_ansi() {
        let path = Path::new("");
        for name in ["light", "dark"] {
            let (theme, warnings) = Theme::load(path, Some(name));
            assert!(warnings.is_empty());
            assert_eq!(theme.name.as_ref(), name);
            let fallback = theme.clone().for_terminal(ColorDepth::Basic);
            let indexed = theme.clone().for_terminal(ColorDepth::Indexed);
            assert_eq!(theme.clone().for_terminal(ColorDepth::TrueColor), theme);
            for &role in Role::ALL {
                assert!(matches!(theme.color(role), Color::Rgb(..)));
                assert!(!matches!(
                    fallback.color(role),
                    Color::Rgb(..) | Color::Indexed(_)
                ));
                assert!(matches!(indexed.color(role), Color::Indexed(_)));
            }
        }
        assert_ne!(
            Theme::dark().color(Role::Bg),
            Theme::load(path, Some("light")).0.color(Role::Bg)
        );
        let (nord, nord_warnings) = Theme::load(path, Some("nord"));
        assert!(nord_warnings.is_empty());
        assert_eq!(nord.name.as_ref(), "nord");
        assert_ne!(Theme::dark().color(Role::Bg), nord.color(Role::Bg));
    }

    #[test]
    fn color_depth_comes_from_the_terminal_environment() {
        let detect = ColorDepth::detect;
        assert_eq!(
            detect(Some("truecolor"), None, false, false),
            ColorDepth::TrueColor
        );
        assert_eq!(
            detect(None, Some("xterm-256color"), false, true),
            ColorDepth::TrueColor
        );
        assert_eq!(
            detect(None, Some("xterm-256color"), true, false),
            ColorDepth::TrueColor
        );
        assert_eq!(
            detect(None, Some("xterm-256color"), false, false),
            ColorDepth::Indexed
        );
        assert_eq!(detect(None, Some("xterm"), false, false), ColorDepth::Basic);
    }

    #[test]
    fn the_256_color_fallback_keeps_dark_grays_apart_from_black() {
        assert_eq!(closest_indexed(0x12, 0x12, 0x12), Color::Indexed(233));
        assert_eq!(closest_indexed(0x2e, 0x2e, 0x2e), Color::Indexed(236));
        assert_eq!(closest_indexed(0xff, 0x00, 0x00), Color::Indexed(196));
        assert_eq!(closest_indexed(0, 0, 0), Color::Indexed(16));
    }

    #[test]
    fn a_custom_theme_overrides_valid_roles_and_reports_invalid_ones() {
        let root = std::env::temp_dir().join(format!("hl-themes-{}", uuid::Uuid::new_v4()));
        let dir = root.join("themes");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("custom.toml");
        fs::write(
            &path,
            "\"header.title\" = \"#123aBc\"\n\"text.muted\" = 42\nother = \"#ff0000\"",
        )
        .unwrap();

        assert_eq!(Theme::available(&root), ["dark", "light", "nord", "custom"]);
        let (theme, warnings) = Theme::load(&root, Some("custom"));
        assert_eq!(theme.color(Role::HeaderTitle), Color::Rgb(0x12, 0x3a, 0xbc));
        assert_eq!(
            theme.color(Role::TextMuted),
            Theme::dark().color(Role::TextMuted)
        );
        assert_eq!(warnings.len(), 2);
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("text.muted"))
        );
        assert!(warnings.iter().any(|warning| warning.contains("other")));
        let (theme, warnings) = Theme::load(&root, Some("../custom"));
        assert_eq!(theme, Theme::dark());
        assert_eq!(warnings.len(), 1);
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
