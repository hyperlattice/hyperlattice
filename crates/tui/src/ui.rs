use crate::keymap::Keymap;
use crate::theme::{Role, Theme};
use chrono::{DateTime, Utc};
use hl_core::UsageWindow;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::Span;
use ratatui::widgets::{Block, BorderType, Clear, Widget};

pub fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

pub fn panel(area: Rect, buf: &mut Buffer, title: &str, theme: &Theme) -> Option<Rect> {
    Clear.render(area, buf);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(format!(" {title} "))
        .border_style(theme.fg(Role::OverlayBorder))
        .style(theme.pair(Role::Text, Role::OverlayBg));
    let inner = block.inner(area);
    block.render(area, buf);
    (!inner.is_empty()).then_some(inner)
}

pub fn contains(area: Rect, column: u16, row: u16) -> bool {
    area.contains(Position::new(column, row))
}

pub fn key_label(keymap: &Keymap, command: &str) -> Option<String> {
    let combo = keymap
        .bindings()
        .iter()
        .rev()
        .filter(|binding| binding.command.id == command && binding.command.arg.is_none())
        .map(|binding| {
            let when = binding
                .when
                .as_ref()
                .map_or(0, |when| when.to_string().len());
            (binding.key.to_string(), when)
        })
        .min_by_key(|(key, when)| (key.to_lowercase().contains("shift"), *when))?
        .0;
    Some(
        combo
            .split('+')
            .map(|part| {
                let mut chars = part.chars();
                match (chars.next(), chars.as_str()) {
                    (Some(first), rest) => format!("{}{rest}", first.to_ascii_uppercase()),
                    (None, _) => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join("+"),
    )
}

pub fn usage_role(pct: f32) -> Role {
    if pct >= 85.0 {
        Role::UsageHigh
    } else if pct >= 60.0 {
        Role::UsageMid
    } else {
        Role::UsageLow
    }
}

pub fn usage_display(used_pct: f32, show_remaining: bool) -> (f32, &'static str) {
    if show_remaining {
        ((100.0 - used_pct).clamp(0.0, 100.0), "left")
    } else {
        (used_pct.clamp(0.0, 100.0), "used")
    }
}

pub fn meter_with_role(pct: f32, width: u16, theme: &Theme, role: Role) -> [Span<'static>; 2] {
    let width = usize::from(width);
    let filled = (pct.clamp(0.0, 100.0) / 100.0 * width as f32).round() as usize;
    let filled = filled.max(usize::from(pct > 0.0)).min(width);
    [
        Span::styled("━".repeat(filled), theme.fg(role)),
        Span::styled("─".repeat(width - filled), theme.fg(Role::UsageTrack)),
    ]
}

pub fn tokens(count: u64) -> String {
    let scaled = |unit: f64, suffix: &str| {
        let value = count as f64 / unit;
        if value < 10.0 {
            format!("{value:.1}{suffix}")
        } else {
            format!("{value:.0}{suffix}")
        }
    };
    match count {
        0..=999 => count.to_string(),
        1_000..=999_499 => scaled(1e3, "K"),
        999_500..=999_499_999 => scaled(1e6, "M"),
        _ => scaled(1e9, "B"),
    }
}

pub fn until(now: DateTime<Utc>, at: DateTime<Utc>) -> String {
    let minutes = (at - now).num_minutes();
    match minutes {
        ..=0 => "now".into(),
        1..=59 => format!("{minutes}m"),
        60..=1439 => format!("{}h {}m", minutes / 60, minutes % 60),
        _ => format!("{}d {}h", minutes / 1440, minutes % 1440 / 60),
    }
}

pub fn reset_at(now: DateTime<Utc>, window: &UsageWindow) -> Option<DateTime<Utc>> {
    window
        .resets_at
        .filter(|at| window.used_pct > 0.0 && *at > now)
}

pub fn age(now: DateTime<Utc>, time: DateTime<Utc>) -> String {
    let elapsed = (now - time).num_minutes().max(0);
    match elapsed {
        0..=59 => format!("{elapsed}m"),
        60..=1439 => format!("{}h", elapsed / 60),
        _ => format!("{}d", elapsed / 1440),
    }
}

pub fn until_short(now: DateTime<Utc>, at: DateTime<Utc>) -> String {
    let minutes = (at - now).num_minutes().max(1);
    match minutes {
        ..=59 => format!("{minutes}m"),
        60..=1439 => format!("{}h", ((minutes + 30) / 60).min(23)),
        _ => format!("{}d", (minutes + 720) / 1440),
    }
}

pub fn window_name(label: &str) -> &str {
    match label {
        "7d" | "wk" => "Week",
        "1d" => "Day",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn tokens_and_reset_times_read_at_a_glance() {
        assert_eq!(tokens(950), "950");
        assert_eq!(tokens(1_200), "1.2K");
        assert_eq!(tokens(612_000), "612K");
        assert_eq!(tokens(1_840_000), "1.8M");
        assert_eq!(tokens(38_900_000), "39M");
        assert_eq!(tokens(2_400_000_000), "2.4B");
        let now = crate::testing::now();
        assert_eq!(until(now, now + Duration::minutes(130)), "2h 10m");
        assert_eq!(until(now, now + Duration::hours(97)), "4d 1h");
        assert_eq!(until(now, now - Duration::hours(1)), "now");
        assert_eq!(window_name("7d"), "Week");
        assert_eq!(until_short(now, now + Duration::minutes(816)), "14h");
        assert_eq!(until_short(now, now + Duration::minutes(1584)), "1d");
        assert_eq!(until_short(now, now + Duration::minutes(5800)), "4d");
        assert_eq!(until_short(now, now + Duration::minutes(20)), "20m");
        let window = |used_pct, resets_at| UsageWindow {
            label: "7d".into(),
            used_pct,
            resets_at,
        };
        let later = now + Duration::hours(14);
        assert_eq!(reset_at(now, &window(33.0, Some(later))), Some(later));
        assert_eq!(reset_at(now, &window(0.0, Some(later))), None);
        assert_eq!(
            reset_at(now, &window(33.0, Some(now - Duration::hours(1)))),
            None
        );
        assert_eq!(reset_at(now, &window(33.0, None)), None);
        assert_eq!(window_name("5h"), "5h");
    }
}
