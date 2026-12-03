use super::{Fold, Item, State, Transcript, math};
use crate::theme::{Role, Theme};
use hl_core::{FileDiff, PlanStatus, ToolContent, ToolKind, ToolStatus};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use similar::TextDiff;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::LazyLock;
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxSet};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Debug)]
pub(super) struct Row {
    pub line: Line<'static>,
    pub fold: Option<Fold>,
    pub user_marker: bool,
    pub copy: Option<Arc<str>>,
}

pub(super) fn assistant_rows(text: &str, theme: &Theme, width: u16) -> Vec<Rc<Row>> {
    let mut rows = Vec::new();
    for (line, copy) in markdown(text, theme, width) {
        push_copy(&mut rows, line, None, width, copy);
    }
    rows
}

pub(super) fn rows(
    state: &State,
    transcript: &Transcript,
    theme: &Theme,
    width: u16,
) -> Vec<Rc<Row>> {
    let skip = state.cleared_from.min(transcript.items.len());
    transcript.prewarm_assistant_rows(theme, width, skip);
    let mut rows = Vec::new();
    let mut items = transcript.items.iter().enumerate().skip(skip).peekable();
    while let Some((index, item)) = items.next() {
        if is_work(item) {
            let mut group = vec![(index, item)];
            while items.peek().is_some_and(|(_, item)| is_work(item)) {
                group.extend(items.next());
            }
            let surface = theme.pair(Role::WorkSummary, Role::WorkBg);
            let indent = if group.len() > 1 {
                let fold = Fold::Group(index);
                let open = state.verbose || state.expanded.contains(&fold);
                let caret = if open { "▾" } else { "▸" };
                let summary = format!("  {caret} {} work rows · {}", group.len(), work_title(item));
                push(&mut rows, Line::styled(summary, surface), Some(fold), width);
                if !open {
                    rows.push(blank());
                    continue;
                }
                "  "
            } else {
                ""
            };
            for (index, item) in group {
                let fold = Fold::Item(index);
                let open = state.verbose || state.expanded.contains(&fold);
                let caret = if open { "▾" } else { "▸" };
                let summary = format!("  {indent}{caret} {}", work_title(item));
                push(&mut rows, Line::styled(summary, surface), Some(fold), width);
                if open {
                    for mut line in work_body(item, theme) {
                        line.style = theme.bg(Role::WorkBg).patch(line.style);
                        push(&mut rows, line, None, width);
                    }
                }
            }
        } else {
            match item {
                Item::User(text) => {
                    let start = rows.len();
                    plain(
                        &mut rows,
                        &format!("› {}", text.replace('\n', "\n  ")),
                        theme.pair(Role::MessageUser, Role::MessageUserBg),
                        width,
                    );
                    if let Some(first) = rows.get_mut(start)
                        && let Some(first) = Rc::get_mut(first)
                    {
                        first.user_marker = true;
                    }
                }
                Item::Assistant(text) => {
                    let finalized = index + 1 < transcript.items.len();
                    rows.extend(
                        transcript
                            .assistant_rows(index, text, finalized, theme, width)
                            .iter()
                            .cloned(),
                    );
                }
                Item::Thought(text) => {
                    if !state.show_thinking && !state.verbose {
                        continue;
                    }
                    plain(
                        &mut rows,
                        &format!("thinking  {text}"),
                        theme
                            .fg(Role::MessageThought)
                            .add_modifier(Modifier::ITALIC),
                        width,
                    );
                }
                Item::Permission(prompt) => {
                    let text = match &prompt.answer {
                        Some(answer) => format!("  ? {}  {answer}", prompt.title),
                        None => format!("  ? {}  [y] once [a] always [n] reject", prompt.title),
                    };
                    plain(&mut rows, &text, theme.fg(Role::StatusWaiting), width);
                }
                Item::Question(prompt) => {
                    let text = match &prompt.answers {
                        Some(answers) => {
                            let joined = answers
                                .iter()
                                .map(|(header, value)| format!("{header}: {value}"))
                                .collect::<Vec<_>>()
                                .join(" · ");
                            format!("  ? {}  {joined}", prompt.title)
                        }
                        None => format!("  ? {}  [waiting for answer]", prompt.title),
                    };
                    plain(&mut rows, &text, theme.fg(Role::StatusWaiting), width);
                }
                Item::PlanProposal(item) => {
                    let status = match &item.decision {
                        Some(hl_core::PlanDecision::Approve) => "approved".to_owned(),
                        Some(hl_core::PlanDecision::ApproveAutoAccept) => {
                            "approved (auto-accept)".to_owned()
                        }
                        Some(hl_core::PlanDecision::Revise(note)) => format!("revise: {note}"),
                        None => "awaiting approval".to_owned(),
                    };
                    plain(
                        &mut rows,
                        &format!(
                            "  ◆ Plan: {} ({} steps · {status})",
                            item.proposal.title,
                            item.proposal.steps.len()
                        ),
                        theme.fg(Role::Accent),
                        width,
                    );
                }
                Item::Review(result) => {
                    let verdict = if result.overall_correctness.is_empty() {
                        "complete".to_owned()
                    } else {
                        result.overall_correctness.clone()
                    };
                    plain(
                        &mut rows,
                        &format!(
                            "  ✓ Review {verdict}: {} finding(s)  ·  /fix-review",
                            result.findings.len()
                        ),
                        theme.fg(Role::Accent),
                        width,
                    );
                    for finding in &result.findings {
                        let lines = if finding.line_start == finding.line_end {
                            finding.line_start.to_string()
                        } else {
                            format!("{}-{}", finding.line_start, finding.line_end)
                        };
                        let confidence = finding
                            .confidence_pct
                            .map_or_else(|| "?".to_owned(), |percent| percent.to_string());
                        plain(
                            &mut rows,
                            &format!(
                                "  [P{} · {}%] {}  —  {}:{}",
                                finding.priority,
                                confidence,
                                finding.title,
                                finding.path.display(),
                                lines
                            ),
                            theme.fg(Role::Text),
                            width,
                        );
                        if let Some(body) =
                            finding.body.lines().next().filter(|line| !line.is_empty())
                        {
                            plain(
                                &mut rows,
                                &format!("      {body}"),
                                theme.fg(Role::TextMuted),
                                width,
                            );
                        }
                    }
                }
                Item::Compacted {
                    summary,
                    before_tokens,
                    after_tokens,
                } => {
                    let counts = match (before_tokens, after_tokens) {
                        (Some(before), Some(after)) => format!(" ({before} → {after} tokens)"),
                        _ => String::new(),
                    };
                    plain(
                        &mut rows,
                        &format!("── Context compacted{counts}: {summary} ──"),
                        theme.fg(Role::TextMuted),
                        width,
                    );
                }
                Item::StatusNote(note) => {
                    plain(
                        &mut rows,
                        &format!("  · {note}"),
                        theme.fg(Role::TextMuted),
                        width,
                    );
                }
                Item::Error(error) => plain(
                    &mut rows,
                    &format!("error  {}", error.message),
                    theme.fg(Role::Error),
                    width,
                ),
                Item::TurnEnd(_) => continue,
                Item::Tool(_)
                | Item::Diff(_)
                | Item::Plan(_)
                | Item::Subagent(_)
                | Item::Shell { .. } => {
                    unreachable!("work items are grouped")
                }
            }
        }
        rows.push(blank());
    }
    rows
}

pub(super) fn thinking(
    state: &State,
    transcript: Option<&Transcript>,
    frame: i64,
    theme: &Theme,
    width: u16,
) -> Vec<Rc<Row>> {
    let commands: Vec<String> = transcript
        .map(|transcript| {
            let turn = transcript
                .items
                .iter()
                .rposition(|item| matches!(item, Item::User(_)))
                .map_or(0, |index| index + 1);
            transcript.items[turn..]
                .iter()
                .filter(|item| is_work(item) && !matches!(item, Item::Plan(_) | Item::Diff(_)))
                .map(work_title)
                .collect()
        })
        .unwrap_or_default();
    let open = state.verbose || state.expanded.contains(&Fold::Thinking);
    let caret = if open { "▾" } else { "▸" };
    let dots = ".".repeat(frame.rem_euclid(3) as usize + 1);
    let count = match commands.len() {
        0 => String::new(),
        1 => "  · 1 command".into(),
        n => format!("  · {n} commands"),
    };
    let mut rows = Vec::new();
    push(
        &mut rows,
        Line::from(vec![
            Span::styled(format!("  {caret} "), theme.fg(Role::TextMuted)),
            Span::styled(
                format!("thinking{dots:<3}"),
                theme.fg(Role::StatusRunning).add_modifier(Modifier::ITALIC),
            ),
            Span::styled(count, theme.fg(Role::TextMuted)),
        ]),
        Some(Fold::Thinking),
        width,
    );
    if open {
        if commands.is_empty() {
            push(
                &mut rows,
                Line::styled("      No commands yet", theme.fg(Role::TextMuted)),
                None,
                width,
            );
        }
        for command in commands {
            push(
                &mut rows,
                Line::styled(format!("      {command}"), theme.fg(Role::WorkSummary)),
                None,
                width,
            );
        }
    }
    rows.push(blank());
    rows
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Banner {
    pub facts: Vec<(&'static str, String)>,
    pub tips: Vec<String>,
}

pub(super) fn banner(banner: &Banner, theme: &Theme, width: u16) -> Vec<Rc<Row>> {
    let mut rows = vec![blank()];
    push(
        &mut rows,
        Line::styled(
            "  ◆ Hyperlattice",
            theme.fg(Role::Accent).add_modifier(Modifier::BOLD),
        ),
        None,
        width,
    );
    for (label, value) in &banner.facts {
        let mut spans = vec![Span::raw("  ")];
        if !label.is_empty() {
            spans.push(Span::styled(
                format!("{label}  "),
                theme.fg(Role::TextFaint),
            ));
        }
        spans.push(Span::styled(value.clone(), theme.fg(Role::TextMuted)));
        push(&mut rows, Line::from(spans), None, width);
    }
    if !banner.tips.is_empty() {
        rows.push(blank());
        let room = usize::from(width).saturating_sub(4).max(8);
        for tip in &banner.tips {
            let mut line = String::new();
            for word in tip.split(' ') {
                if !line.is_empty() && line.width() + 1 + word.width() > room {
                    plain(
                        &mut rows,
                        &format!("  {}", line.trim()),
                        theme.fg(Role::TextFaint),
                        width,
                    );
                    line.clear();
                } else if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
            plain(
                &mut rows,
                &format!("  {}", line.trim()),
                theme.fg(Role::TextFaint),
                width,
            );
        }
    }
    rows.push(blank());
    rows
}

fn blank() -> Rc<Row> {
    Rc::new(Row {
        line: Line::default(),
        fold: None,
        user_marker: false,
        copy: None,
    })
}

fn plain(rows: &mut Vec<Rc<Row>>, text: &str, style: Style, width: u16) {
    for line in text.split('\n') {
        push(rows, Line::styled(line.to_owned(), style), None, width);
    }
}

fn push(rows: &mut Vec<Rc<Row>>, line: Line<'static>, fold: Option<Fold>, width: u16) {
    push_copy(rows, line, fold, width, None);
}

fn push_copy(
    rows: &mut Vec<Rc<Row>>,
    line: Line<'static>,
    fold: Option<Fold>,
    width: u16,
    copy: Option<Arc<str>>,
) {
    let width = usize::from(width.max(1));
    if line.width() <= width {
        rows.push(Rc::new(Row {
            line,
            fold,
            user_marker: false,
            copy,
        }));
        return;
    }
    let cells: Vec<(char, Style)> = line
        .spans
        .iter()
        .flat_map(|span| span.content.chars().map(|c| (c, span.style)))
        .filter(|(c, _)| c.width().unwrap_or(0) <= width)
        .collect();
    let mut start = 0;
    while start < cells.len() {
        let mut used = 0;
        let mut end = start;
        while let Some((c, _)) = cells.get(end) {
            let cell = c.width().unwrap_or(0);
            if used + cell > width {
                break;
            }
            used += cell;
            end += 1;
        }
        if end < cells.len()
            && let Some(space) = cells[start..end]
                .iter()
                .rposition(|(c, _)| *c == ' ')
                .filter(|&space| space > 0)
        {
            end = start + space + 1;
        }
        let mut spans: Vec<Span<'static>> = Vec::new();
        for &(c, style) in &cells[start..end] {
            match spans.last_mut() {
                Some(span) if span.style == style => span.content.to_mut().push(c),
                _ => spans.push(Span::styled(c.to_string(), style)),
            }
        }
        rows.push(Rc::new(Row {
            line: Line::from(spans).style(line.style),
            fold,
            user_marker: false,
            copy: copy.clone(),
        }));
        start = end;
    }
}

fn is_work(item: &Item) -> bool {
    matches!(
        item,
        Item::Tool(_) | Item::Diff(_) | Item::Plan(_) | Item::Subagent(_) | Item::Shell { .. }
    )
}

fn work_title(item: &Item) -> String {
    match item {
        Item::Tool(call) => {
            let icon = match call.kind {
                ToolKind::Read => "read",
                ToolKind::Edit => "edit",
                ToolKind::Delete => "delete",
                ToolKind::Move => "move",
                ToolKind::Search => "search",
                ToolKind::Execute => "$",
                ToolKind::Think => "think",
                ToolKind::Fetch => "fetch",
                ToolKind::SwitchMode => "mode",
                ToolKind::Other => "tool",
            };
            let mark = match call.status {
                ToolStatus::Pending => "○",
                ToolStatus::InProgress => "●",
                ToolStatus::Completed => "✓",
                ToolStatus::Failed => "×",
            };
            format!(
                "{mark} {icon} {}",
                call.title.lines().next().unwrap_or_default()
            )
        }
        Item::Diff(diff) => format!("± {}", diff.path.display()),
        Item::Plan(items) => {
            let done = items
                .iter()
                .filter(|item| item.status == PlanStatus::Completed)
                .count();
            format!("Plan · {done}/{} complete", items.len())
        }
        Item::Subagent(agent) => {
            let mark = match agent.status {
                ToolStatus::Pending => "○",
                ToolStatus::InProgress => "◐",
                ToolStatus::Completed => "✓",
                ToolStatus::Failed => "×",
            };
            format!("{mark} agent [{}] {}", agent.kind, agent.title)
        }
        Item::Shell {
            command,
            exit_code,
            local_only,
            ..
        } => {
            let mark = match exit_code {
                Some(0) => "✓",
                Some(_) => "×",
                None => "●",
            };
            let prefix = if *local_only { "!! (local)" } else { "!" };
            format!("{mark} {prefix} {command}")
        }
        _ => String::new(),
    }
}

fn work_body(item: &Item, theme: &Theme) -> Vec<Line<'static>> {
    let mut body = Vec::new();
    match item {
        Item::Tool(call) => {
            for part in &call.content {
                match part {
                    ToolContent::Text(text) => body.extend(
                        text.lines()
                            .map(|line| Line::styled(format!("    {line}"), theme.fg(Role::Text))),
                    ),
                    ToolContent::Diff(diff) => body.extend(diff_lines(diff, theme)),
                    ToolContent::Terminal {
                        command,
                        output,
                        exit_code,
                    } => {
                        body.push(Line::styled(
                            format!("    $ {command}"),
                            theme.fg(Role::MarkdownCode),
                        ));
                        body.extend(
                            output.lines().map(|line| {
                                Line::styled(format!("    {line}"), theme.fg(Role::Text))
                            }),
                        );
                        if let Some(code) = exit_code {
                            body.push(Line::styled(
                                format!("    Exit code {code}"),
                                theme.fg(Role::TextMuted),
                            ));
                        }
                    }
                }
            }
        }
        Item::Diff(diff) => body.extend(diff_lines(diff, theme)),
        Item::Plan(items) => {
            body.extend(items.iter().map(|item| {
                let (mark, role) = match item.status {
                    PlanStatus::Pending => ('○', Role::TextMuted),
                    PlanStatus::InProgress => ('●', Role::Accent),
                    PlanStatus::Completed => ('✓', Role::Success),
                };
                Line::styled(format!("    {mark} {}", item.content), theme.fg(role))
            }));
        }
        Item::Subagent(agent) if !agent.summary.is_empty() => {
            body.push(Line::styled(
                format!("    {}", agent.summary),
                theme.fg(Role::Text),
            ));
        }
        Item::Shell {
            command,
            output,
            exit_code,
            ..
        } => {
            body.push(Line::styled(
                format!("    $ {command}"),
                theme.fg(Role::MarkdownCode),
            ));
            body.extend(
                output
                    .lines()
                    .map(|line| Line::styled(format!("    {line}"), theme.fg(Role::Text))),
            );
            if let Some(code) = exit_code {
                body.push(Line::styled(
                    format!("    Exit code {code}"),
                    theme.fg(Role::TextMuted),
                ));
            }
        }
        _ => {}
    }
    if body.is_empty() {
        body.push(Line::styled("    No details", theme.fg(Role::TextMuted)));
    }
    body
}

fn diff_lines(diff: &FileDiff, theme: &Theme) -> Vec<Line<'static>> {
    let changes =
        TextDiff::from_lines(diff.old_text.as_deref().unwrap_or_default(), &diff.new_text);
    changes
        .unified_diff()
        .to_string()
        .lines()
        .map(|line| {
            let style = match line.chars().next() {
                Some('+') => theme.pair(Role::DiffAdd, Role::DiffAddBg),
                Some('-') => theme.pair(Role::DiffRemove, Role::DiffRemoveBg),
                Some('@') => theme.fg(Role::DiffHunk),
                _ => theme.fg(Role::TextMuted),
            };
            Line::styled(format!("    {line}"), style)
        })
        .collect()
}

fn memoized<K: PartialEq, V: Clone>(
    cache: &RefCell<Vec<(K, V)>>,
    key: K,
    compute: impl FnOnce() -> V,
) -> V {
    if let Some((_, value)) = cache.borrow().iter().find(|(cached, _)| *cached == key) {
        return value.clone();
    }
    let value = compute();
    let mut cache = cache.borrow_mut();
    if cache.len() >= 64 {
        cache.remove(0);
    }
    cache.push((key, value.clone()));
    value
}

fn math_rows(source: &str, display: bool) -> Option<Vec<String>> {
    if source.len() > math::MAX_SOURCE_LEN {
        return None;
    }
    thread_local! {
        static CACHE: MemoCache<(String, bool)> =
            const { RefCell::new(Vec::new()) };
    }
    CACHE.with(|cache| {
        memoized(cache, (source.to_owned(), display), || {
            math::render(source, display).map(Rc::new)
        })
        .map(|rows| rows.as_ref().clone())
    })
}

fn flowchart_rows(source: &str, width: usize) -> Option<Vec<String>> {
    if source.len() > super::mermaid::MAX_SOURCE_LEN {
        return None;
    }
    thread_local! {
        static CACHE: MemoCache<(String, usize)> =
            const { RefCell::new(Vec::new()) };
    }
    CACHE.with(|cache| {
        memoized(cache, (source.to_owned(), width), || {
            super::mermaid::flowchart(source, width).map(Rc::new)
        })
        .map(|rows| rows.as_ref().clone())
    })
}

fn markdown(text: &str, theme: &Theme, width: u16) -> Vec<(Line<'static>, Option<Arc<str>>)> {
    let (text, explicit) = math::delimit(text);
    let text = text.as_ref();
    let base = theme.fg(Role::MessageAssistant);
    let mut styles = vec![base];
    let mut lines = Vec::new();
    let mut line: Vec<Span<'static>> = Vec::new();
    let mut raw: Vec<(usize, String)> = Vec::new();
    let mut code: Option<(String, String)> = None;
    let mut lists = Vec::new();
    let finish_line =
        |lines: &mut Vec<_>, line: &mut Vec<Span<'static>>, raw: &mut Vec<(usize, String)>| {
            let copy = (!raw.is_empty()).then(|| {
                let text: String = line
                    .iter()
                    .enumerate()
                    .map(|(index, span)| {
                        raw.iter()
                            .find(|(at, _)| *at == index)
                            .map_or(span.content.as_ref(), |(_, source)| source.as_str())
                    })
                    .collect();
                Arc::from(text)
            });
            raw.clear();
            lines.push((Line::from(std::mem::take(line)), copy));
        };
    let block = |rows: Vec<String>, style: Style, source: String| {
        let source: Arc<str> = Arc::from(source);
        rows.into_iter()
            .map(move |row| (Line::styled(row, style), Some(Arc::clone(&source))))
    };
    let options = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_MATH;
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        if let Some((language, content)) = &mut code {
            match event {
                Event::End(TagEnd::CodeBlock) => {
                    if language.eq_ignore_ascii_case("mermaid")
                        && let Some(diagram) = flowchart_rows(content, width.into())
                    {
                        lines.extend(block(
                            diagram,
                            theme.fg(Role::MarkdownCode),
                            format!("```mermaid\n{}```", content),
                        ));
                    } else {
                        lines.extend(
                            code_lines(content, language, theme)
                                .into_iter()
                                .map(|line| (line, None)),
                        );
                    }
                    code = None;
                }
                Event::Text(text) => content.push_str(&text),
                _ => {}
            }
            continue;
        }
        let current = *styles.last().unwrap_or(&base);
        match event {
            Event::Start(Tag::Heading { .. }) => styles.push(
                current
                    .patch(theme.fg(Role::MarkdownHeading))
                    .add_modifier(Modifier::BOLD),
            ),
            Event::Start(Tag::Strong) => styles.push(current.add_modifier(Modifier::BOLD)),
            Event::Start(Tag::Emphasis) => styles.push(current.add_modifier(Modifier::ITALIC)),
            Event::Start(Tag::Strikethrough) => {
                styles.push(current.add_modifier(Modifier::CROSSED_OUT))
            }
            Event::Start(Tag::Link { .. }) => styles.push(
                current
                    .patch(theme.fg(Role::MarkdownLink))
                    .add_modifier(Modifier::UNDERLINED),
            ),
            Event::Start(Tag::BlockQuote(_)) => {
                let quote = current.patch(theme.fg(Role::MarkdownQuote));
                line.push(Span::styled("│ ", quote));
                styles.push(quote);
            }
            Event::End(TagEnd::Heading(_)) => {
                styles.pop();
                finish_line(&mut lines, &mut line, &mut raw);
            }
            Event::End(
                TagEnd::Strong
                | TagEnd::Emphasis
                | TagEnd::Strikethrough
                | TagEnd::BlockQuote(_)
                | TagEnd::Link,
            ) => {
                styles.pop();
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                if !line.is_empty() {
                    finish_line(&mut lines, &mut line, &mut raw);
                }
                let language = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().unwrap_or("").to_owned()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                code = Some((language, String::new()));
            }
            Event::Start(Tag::List(start)) => lists.push(start),
            Event::Start(Tag::Item) => {
                let indent = "  ".repeat(lists.len().saturating_sub(1));
                let marker = if let Some(Some(index)) = lists.last_mut() {
                    let mark = format!("{index}.");
                    *index += 1;
                    mark
                } else {
                    "•".into()
                };
                line.push(Span::styled(format!("{indent}{marker} "), current));
            }
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::End(TagEnd::Paragraph | TagEnd::Item) if !line.is_empty() => {
                finish_line(&mut lines, &mut line, &mut raw);
            }
            Event::Text(text) | Event::InlineHtml(text) | Event::Html(text) => {
                for (index, part) in text.split('\n').enumerate() {
                    if index > 0 {
                        finish_line(&mut lines, &mut line, &mut raw);
                    }
                    line.push(Span::styled(part.to_owned(), current));
                }
            }
            Event::InlineMath(source) => {
                let source_text = &text[range.clone()];
                let rendered = (explicit.contains(&range.start)
                    || math::looks_like_math(&source, text[range.end..].chars().next()))
                .then(|| math_rows(&source, false))
                .flatten();
                match rendered {
                    Some(rows) => {
                        raw.push((line.len(), source_text.to_owned()));
                        line.push(Span::styled(rows.join(" "), current));
                    }
                    None => {
                        for (index, part) in source_text.split('\n').enumerate() {
                            if index > 0 {
                                finish_line(&mut lines, &mut line, &mut raw);
                            }
                            line.push(Span::styled(part.to_owned(), current));
                        }
                    }
                }
            }
            Event::DisplayMath(source) => {
                if !line.is_empty() {
                    finish_line(&mut lines, &mut line, &mut raw);
                }
                let fits =
                    |rows: &Vec<String>| rows.iter().all(|row| row.width() + 2 <= width.into());
                match math_rows(&source, true)
                    .filter(fits)
                    .or_else(|| math_rows(&source, false))
                {
                    Some(rows) => lines.extend(block(
                        rows.into_iter().map(|row| format!("  {row}")).collect(),
                        current,
                        text[range].to_owned(),
                    )),
                    None => lines.extend(
                        text[range]
                            .lines()
                            .map(|row| (Line::styled(row.to_owned(), current), None)),
                    ),
                }
            }
            Event::Code(text) => line.push(Span::styled(
                text.into_string(),
                current.patch(theme.pair(Role::MarkdownCode, Role::MarkdownCodeBg)),
            )),
            Event::SoftBreak => line.push(Span::styled(" ", current)),
            Event::HardBreak => finish_line(&mut lines, &mut line, &mut raw),
            Event::Rule => lines.push((Line::styled("────────", theme.fg(Role::Border)), None)),
            Event::TaskListMarker(done) => {
                line.push(Span::styled(if done { "☑ " } else { "☐ " }, current))
            }
            _ => {}
        }
    }
    if !line.is_empty() {
        finish_line(&mut lines, &mut line, &mut raw);
    }
    lines
}

struct CodeKey {
    content: String,
    language: String,
    theme: Theme,
}

type CodeCache = RefCell<Vec<(CodeKey, Rc<Vec<Line<'static>>>)>>;
type MemoCache<K> = RefCell<Vec<(K, Option<Rc<Vec<String>>>)>>;

fn code_lines(content: &str, language: &str, theme: &Theme) -> Vec<Line<'static>> {
    thread_local! {
        static CACHE: CodeCache = const { RefCell::new(Vec::new()) };
    }
    if let Some(lines) = CACHE.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|(key, _)| {
                key.content == content && key.language == language && key.theme == *theme
            })
            .map(|(_, lines)| Rc::clone(lines))
    }) {
        return lines.as_ref().clone();
    }
    static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
    let base = theme.pair(Role::MarkdownCode, Role::MarkdownCodeBg);
    let plain = |lines: &mut Vec<Line<'static>>| {
        lines.extend(
            content
                .lines()
                .map(|line| Line::styled(line.replace('\t', "    "), base)),
        );
    };
    let line_count = content.lines().count();
    if content.len() > 512 * 1024
        || line_count > 10_000
        || content.lines().any(|line| line.len() > 4 * 1024)
    {
        let mut lines = Vec::new();
        plain(&mut lines);
        return lines;
    }
    if language.is_empty() {
        let mut lines = Vec::new();
        plain(&mut lines);
        return lines;
    }
    let Some(syntax) = SYNTAXES.find_syntax_by_token(language) else {
        let mut lines = Vec::new();
        plain(&mut lines);
        return lines;
    };
    let mut parser = ParseState::new(syntax);
    let mut stack = ScopeStack::new();
    let lines: Vec<Line<'static>> = content
        .split_inclusive('\n')
        .map(|line| {
            let Ok(ops) = parser.parse_line(line, &SYNTAXES) else {
                return Line::styled(line.trim_end_matches('\n').replace('\t', "    "), base);
            };
            let text = line.trim_end_matches('\n');
            let mut segments = Vec::new();
            let mut start = 0;
            for (position, op) in ops {
                let end = position.min(text.len());
                if end > start {
                    segments.push(code_span(&text[start..end], &stack, theme));
                    start = end;
                }
                let _ = stack.apply(&op);
            }
            if start < text.len() {
                segments.push(code_span(&text[start..], &stack, theme));
            }
            Line::from(segments).style(base)
        })
        .collect();
    if content.len() <= 64 * 1024 {
        let lines = Rc::new(lines);
        CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() >= 64 {
                cache.remove(0);
            }
            cache.push((
                CodeKey {
                    content: content.to_owned(),
                    language: language.to_owned(),
                    theme: theme.clone(),
                },
                Rc::clone(&lines),
            ));
        });
        return lines.as_ref().clone();
    }
    lines
}

fn scope_head(scope: Scope, expected: Scope) -> bool {
    scope.atom_at(0) == expected.atom_at(0)
}

fn code_span(text: &str, stack: &ScopeStack, theme: &Theme) -> Span<'static> {
    static COMMENT: LazyLock<Scope> = LazyLock::new(|| Scope::new("comment").unwrap());
    static STRING: LazyLock<Scope> = LazyLock::new(|| Scope::new("string").unwrap());
    static KEYWORD: LazyLock<Scope> = LazyLock::new(|| Scope::new("keyword").unwrap());
    static STORAGE: LazyLock<Scope> = LazyLock::new(|| Scope::new("storage").unwrap());
    static CONSTANT: LazyLock<Scope> = LazyLock::new(|| Scope::new("constant").unwrap());
    let role = stack
        .as_slice()
        .iter()
        .rev()
        .find_map(|scope| {
            let scope = *scope;
            if scope_head(scope, *COMMENT) {
                Some(Role::TextMuted)
            } else if scope_head(scope, *STRING) {
                Some(Role::Success)
            } else if scope_head(scope, *KEYWORD) || scope_head(scope, *STORAGE) {
                Some(Role::Accent)
            } else if scope_head(scope, *CONSTANT) {
                Some(Role::Warning)
            } else {
                None
            }
        })
        .unwrap_or(Role::MarkdownCode);
    Span::styled(
        text.replace('\t', "    "),
        theme.pair(role, Role::MarkdownCodeBg),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered(text: &str, width: u16) -> Vec<String> {
        markdown(text, &Theme::dark(), width)
            .iter()
            .map(|(line, _)| line.to_string().trim_end().to_owned())
            .collect()
    }

    #[test]
    fn rendered_math_and_diagrams_copy_as_their_source() {
        let reply =
            "See $e^{x}$ here.\n\n$$\\frac{a}{b}$$\n\n```mermaid\nflowchart LR\nA --> B\n```";
        let copies: Vec<Option<String>> = markdown(reply, &Theme::dark(), 80)
            .into_iter()
            .map(|(_, copy)| copy.map(|copy| copy.to_string()))
            .collect();
        assert_eq!(copies[0].as_deref(), Some("See $e^{x}$ here."));
        assert_eq!(copies[1].as_deref(), Some("$$\\frac{a}{b}$$"));
        assert_eq!(copies[2], copies[1]);
        assert_eq!(copies[3], copies[1]);
        assert_eq!(
            copies[4].as_deref(),
            Some("```mermaid\nflowchart LR\nA --> B\n```")
        );
        assert!(markdown("plain words", &Theme::dark(), 80)[0].1.is_none());
    }

    #[test]
    fn bracket_delimited_latex_renders_like_dollar_math() {
        let reply = r"Here is one:

\[
\begin{pmatrix}
3 & -2 & 7 \\
0 & 5 & 1 \\
-4 & 6 & 2
\end{pmatrix}
\]

Inline \(e^{x}\) and \(a b\), not `\(code\)`.";
        let lines = rendered(reply, 80);
        assert_eq!(
            lines,
            [
                "Here is one:",
                "  ⎛ 3   -2  7 ⎞",
                "  ⎜ 0   5   1 ⎟",
                "  ⎝ -4  6   2 ⎠",
                r"Inline eˣ and a b, not \(code\).",
            ]
        );
    }
}
