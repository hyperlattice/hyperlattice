use crate::app::ViewCx;
use crate::i18n::{self, Key, Language};
use crate::model::Model;
use crate::theme::{Role, Theme};
use crate::ui;
use hl_core::{Account, TokenSpend, UsageState, UsageWindow};
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

const CARD_WIDTH: u16 = 88;
const LABEL_WIDTH: usize = 10;
const RESET_WIDTH: usize = 17;

pub(super) struct Row {
    item: Option<usize>,
    line: Line<'static>,
}

pub(super) fn accounts(model: &Model) -> Vec<&Account> {
    model.signed_in_accounts().collect()
}

fn card(area: Rect, rows: usize) -> Rect {
    let height = u16::try_from(rows).unwrap_or(u16::MAX).saturating_add(5);
    ui::centered(area, CARD_WIDTH, height)
}

fn body(inner: Rect) -> Rect {
    Rect::new(
        inner.x + 2.min(inner.width),
        inner.y + 1.min(inner.height),
        inner.width.saturating_sub(4),
        inner.height.saturating_sub(3),
    )
}

fn width(area: Rect) -> usize {
    usize::from(CARD_WIDTH.min(area.width).saturating_sub(6))
}

fn first_row(rows: &[Row], cursor: usize, height: u16) -> usize {
    let height = usize::from(height);
    let start = rows
        .iter()
        .position(|row| row.item == Some(cursor))
        .unwrap_or(0);
    let end = rows
        .iter()
        .enumerate()
        .skip(start + 1)
        .find(|(_, row)| row.item.is_some())
        .map_or(rows.len(), |(index, _)| index);
    end.saturating_sub(height)
        .min(start)
        .min(rows.len().saturating_sub(height))
}

pub(super) fn hit(
    cursor: usize,
    model: &Model,
    theme: &Theme,
    show_remaining: bool,
    area: Rect,
    column: u16,
    row: u16,
) -> Option<Option<usize>> {
    let rows = rows(model, theme, width(area), show_remaining, Language::English);
    let card = card(area, rows.len());
    if !ui::contains(card, column, row) {
        return None;
    }
    let body = body(card.inner(Margin::new(1, 1)));
    if !ui::contains(body, column, row) {
        return Some(None);
    }
    let index = first_row(&rows, cursor, body.height) + usize::from(row - body.y);
    Some(
        rows[..=index.min(rows.len().saturating_sub(1))]
            .iter()
            .rev()
            .find_map(|row| row.item)
            .filter(|_| index < rows.len()),
    )
}

fn spread(left: Vec<Span<'static>>, right: Span<'static>, width: usize) -> Line<'static> {
    let used: usize = left.iter().map(|span| span.content.width()).sum();
    let gap = width.saturating_sub(used + right.content.width()).max(2);
    let mut spans = left;
    spans.push(Span::raw(" ".repeat(gap)));
    spans.push(right);
    Line::from(spans)
}

fn status(model: &Model, account: &Account, theme: &Theme, lang: Language) -> Span<'static> {
    let ago = |minutes: i64| match minutes.max(0) {
        0 => i18n::t(lang, Key::SettingsJustNow).to_owned(),
        minutes @ 1..=59 => format!("{minutes}m ago"),
        minutes => format!("{}h ago", minutes / 60),
    };
    match model.usage.get(&account.id) {
        Some(UsageState::Stale { as_of, .. }) => Span::styled(
            format!("stale · read {}", ago((model.now - *as_of).num_minutes())),
            theme.fg(Role::Warning),
        ),
        Some(UsageState::Unavailable(reason)) => {
            Span::styled(reason.clone(), theme.fg(Role::TextFaint))
        }
        Some(UsageState::SignedOut) => Span::styled(
            i18n::t(lang, Key::SettingsSignedOut),
            theme.fg(Role::TextFaint),
        ),
        _ => {
            let read = model
                .usage_read_at
                .get(&account.id)
                .map_or(0, |at| (model.now - *at).num_minutes());
            Span::styled(format!("updated {}", ago(read)), theme.fg(Role::TextFaint))
        }
    }
}

fn window_line(
    model: &Model,
    window: &UsageWindow,
    theme: &Theme,
    width: usize,
    show_remaining: bool,
) -> Line<'static> {
    let (display_pct, suffix) = ui::usage_display(window.used_pct, show_remaining);
    let fixed = LABEL_WIDTH + 2 + 4 + 1 + suffix.len();
    let with_reset = width >= fixed + 3 + RESET_WIDTH + 12;
    let bar = width.saturating_sub(fixed + if with_reset { 3 + RESET_WIDTH } else { 0 });
    let [filled, track] = ui::meter_with_role(
        display_pct,
        u16::try_from(bar).unwrap_or(0),
        theme,
        ui::usage_role(window.used_pct),
    );
    let mut spans = vec![
        Span::styled(
            format!("{:<LABEL_WIDTH$}", ui::window_name(&window.label)),
            theme.fg(Role::TextMuted),
        ),
        filled,
        track,
        Span::styled(
            format!("  {:>3.0}% {suffix}", display_pct),
            theme.fg(ui::usage_role(window.used_pct)),
        ),
    ];
    if with_reset && let Some(at) = ui::reset_at(model.now, window) {
        spans.push(Span::styled(
            format!("   resets in {}", ui::until(model.now, at)),
            theme.fg(Role::TextFaint),
        ));
    }
    Line::from(spans)
}

fn spend_spans(spend: TokenSpend, theme: &Theme) -> Vec<Span<'static>> {
    let text = theme.fg(Role::Text);
    let muted = theme.fg(Role::TextMuted);
    vec![
        Span::styled(ui::tokens(spend.five_hours), text),
        Span::styled(" last 5h  ·  ", muted),
        Span::styled(ui::tokens(spend.week), text),
        Span::styled(" last 7 days", muted),
    ]
}

fn reasoning_spans(spend: TokenSpend, theme: &Theme) -> Vec<Span<'static>> {
    spend_spans(
        TokenSpend {
            five_hours: spend.reasoning_five_hours,
            week: spend.reasoning_week,
            reasoning_five_hours: 0,
            reasoning_week: 0,
        },
        theme,
    )
}

pub(super) fn rows(
    model: &Model,
    theme: &Theme,
    width: usize,
    show_remaining: bool,
    lang: Language,
) -> Vec<Row> {
    let row = |item, line| Row { item, line };
    let usage_mode = if show_remaining {
        "showing remaining allowance"
    } else {
        "showing consumed quota"
    };
    let mut rows = vec![
        row(
            Some(0),
            Line::from(vec![
                Span::styled("+ Add account", theme.fg(Role::Accent)),
                Span::styled(
                    "   ·   sign in to another Codex, Claude, Devin or Cursor account",
                    theme.fg(Role::TextFaint),
                ),
            ]),
        ),
        row(
            Some(1),
            Line::from(vec![
                Span::styled("Usage bars", theme.fg(Role::Accent)),
                Span::styled(format!("   ·   {usage_mode}"), theme.fg(Role::TextFaint)),
            ]),
        ),
        row(None, Line::default()),
    ];
    let label =
        |text: &str| Span::styled(format!("{text:<LABEL_WIDTH$}"), theme.fg(Role::TextMuted));
    let accounts = accounts(model);
    let reported: Vec<TokenSpend> = accounts
        .iter()
        .filter_map(|account| model.spend.get(&account.id).copied())
        .collect();
    if reported.len() > 1 {
        let total = TokenSpend {
            five_hours: reported.iter().map(|spend| spend.five_hours).sum(),
            week: reported.iter().map(|spend| spend.week).sum(),
            reasoning_five_hours: reported
                .iter()
                .map(|spend| spend.reasoning_five_hours)
                .sum(),
            reasoning_week: reported.iter().map(|spend| spend.reasoning_week).sum(),
        };
        let mut spans = vec![label("All")];
        spans.extend(spend_spans(total, theme));
        rows.push(row(None, Line::from(spans)));
        if total.reasoning_five_hours > 0 || total.reasoning_week > 0 {
            let mut spans = vec![label("Reasoning")];
            spans.extend(reasoning_spans(total, theme));
            rows.push(row(None, Line::from(spans)));
        }
        rows.push(row(None, Line::default()));
    }
    for (index, account) in accounts.into_iter().enumerate() {
        let mut name = vec![Span::styled(
            account.display_name(),
            theme.fg(Role::Text).add_modifier(Modifier::BOLD),
        )];
        if let Some(identity) = &account.identity {
            if let Some(plan) = &identity.plan {
                name.push(Span::styled(format!("  {plan}"), theme.fg(Role::TextMuted)));
            }
            name.push(Span::styled(
                format!("  ·  {}", identity.email),
                theme.fg(Role::TextFaint),
            ));
        }
        rows.push(row(
            Some(index + 2),
            spread(name, status(model, account, theme, lang), width),
        ));
        for window in model
            .usage
            .get(&account.id)
            .into_iter()
            .flat_map(UsageState::windows)
        {
            rows.push(row(
                None,
                window_line(model, window, theme, width, show_remaining),
            ));
        }
        let spend = model.spend.get(&account.id).copied();
        let mut spans = vec![label("Tokens")];
        match spend {
            Some(spend) => spans.extend(spend_spans(spend, theme)),
            None => spans.push(Span::styled("not reported", theme.fg(Role::TextFaint))),
        }
        rows.push(row(None, Line::from(spans)));
        if let Some(spend) = spend
            && (spend.reasoning_five_hours > 0 || spend.reasoning_week > 0)
        {
            let mut spans = vec![label("Reasoning")];
            spans.extend(reasoning_spans(spend, theme));
            rows.push(row(None, Line::from(spans)));
        }
        rows.push(row(None, Line::default()));
    }
    rows.pop();
    rows
}

pub(super) fn view(cursor: usize, show_remaining: bool, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let width = width(area);
    let rows = rows(cx.model, cx.theme, width, show_remaining, cx.language);
    let Some(inner) = ui::panel(
        card(area, rows.len()),
        buf,
        i18n::t(cx.language, Key::SettingsAccountsTitle),
        cx.theme,
    ) else {
        return;
    };
    let body = body(inner);
    let first = first_row(&rows, cursor, body.height);
    let selected = cx.theme.pair(Role::SelectionFg, Role::SelectionBg);
    for (y, row) in (body.y..body.bottom()).zip(rows.iter().skip(first)) {
        if row.item == Some(cursor) {
            buf.set_style(Rect::new(inner.x, y, inner.width, 1), selected);
        }
        buf.set_line(body.x, y, &row.line, body.width);
    }
    if inner.height >= 2 && body.width > 0 {
        buf.set_stringn(
            body.x,
            inner.bottom() - 1,
            i18n::t(cx.language, Key::SettingsAccountsHint),
            usize::from(body.width),
            cx.theme.fg(Role::TextFaint),
        );
    }
}
