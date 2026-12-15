use super::{Fold, Item, State, Transcript, math};
use crate::prefs::WorkVisibility;
use crate::theme::{Role, Theme};
use hashbrown::HashMap;
use hl_core::{FileDiff, PlanStatus, ToolContent, ToolKind, ToolStatus};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use rayon::prelude::*;
use similar::TextDiff;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Debug)]
pub(super) struct Row {
    pub line: Arc<Line<'static>>,
    pub fold: Option<Fold>,
    pub user_marker: bool,
    // An empty copy string marks a display-only row that transcript selection skips.
    pub copy: Option<Arc<str>>,
}

const CACHE_ENTRIES: usize = 256;
const CACHE_MEMORY_LIMIT: usize = 4 * 1024 * 1024;
const CACHE_ENTRY_MEMORY_LIMIT: usize = CACHE_MEMORY_LIMIT / 4;
const STREAMING_MARKDOWN_LAG_BYTES: usize = 2 * 1024;
const STREAMING_MARKDOWN_MIN_UPDATE: usize = 128;
const STREAMING_MARKDOWN_MAX_UPDATE: usize = 4 * 1024;

type MarkdownBlockVariant = (Theme, u16, usize, u64, Arc<Vec<Row>>);

static NEXT_CACHE_TICK: AtomicU64 = AtomicU64::new(1);

fn cache_tick() -> u64 {
    NEXT_CACHE_TICK.fetch_add(1, Ordering::Relaxed)
}

fn trim_timed_cache<K: Clone + Eq + std::hash::Hash, V>(cache: &mut HashMap<K, (usize, u64, V)>) {
    let mut total: usize = cache.values().map(|(cost, _, _)| *cost).sum();
    while cache.len() > CACHE_ENTRIES || total > CACHE_MEMORY_LIMIT {
        let Some(key) = cache
            .iter()
            .min_by_key(|(_, (_, tick, _))| *tick)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        if let Some((cost, _, _)) = cache.remove(&key) {
            total = total.saturating_sub(cost);
        }
    }
}

fn markdown_block_cost(text: &str, variants: &[MarkdownBlockVariant]) -> usize {
    text.len()
        + variants
            .iter()
            .map(|(_, _, cost, _, _)| *cost)
            .sum::<usize>()
}

fn trim_markdown_block_cache(cache: &mut HashMap<String, Vec<MarkdownBlockVariant>>) {
    let mut total: usize = cache
        .iter()
        .map(|(text, variants)| markdown_block_cost(text, variants))
        .sum();
    while cache.len() > CACHE_ENTRIES || total > CACHE_MEMORY_LIMIT {
        let Some((key, index, cost)) = cache
            .iter()
            .flat_map(|(text, variants)| {
                variants
                    .iter()
                    .enumerate()
                    .map(move |(index, variant)| (text, index, variant.2, variant.3))
            })
            .min_by_key(|(_, _, _, tick)| *tick)
            .map(|(text, index, cost, _)| (text.clone(), index, cost))
        else {
            break;
        };
        let empty = if let Some(variants) = cache.get_mut(&key) {
            variants.remove(index);
            variants.is_empty()
        } else {
            false
        };
        if empty {
            cache.remove(&key);
            total = total.saturating_sub(key.len());
        }
        total = total.saturating_sub(cost);
    }
}

fn line_cost(line: &Line<'static>) -> usize {
    line.spans
        .iter()
        .map(|span| span.content.len() + 48)
        .sum::<usize>()
        + 32
}

pub(super) fn rows_cost(rows: &[Row]) -> usize {
    rows.iter()
        .map(|row| line_cost(&row.line) + row.copy.as_ref().map_or(0, |copy| copy.len()) + 48)
        .sum()
}

fn lines_cost(lines: &[Line<'static>]) -> usize {
    lines.iter().map(line_cost).sum()
}

fn strings_cost(rows: &[String]) -> usize {
    rows.iter().map(|row| row.len() + 24).sum()
}

pub(super) fn theme_cost(theme: &Theme) -> usize {
    std::mem::size_of::<Theme>()
        + theme.name.len()
        + Role::ALL.len() * std::mem::size_of::<ratatui::style::Color>()
        + 32
}

fn cached_entry(cost: usize) -> bool {
    cost <= CACHE_ENTRY_MEMORY_LIMIT
}

fn markdown_item_rows(state: &State, text: &str, theme: &Theme, width: u16) -> Vec<Row> {
    if let Some(lines) = simple_table_lines(text, width) {
        let copy: Arc<str> = Arc::from(text);
        return lines
            .into_iter()
            .map(|line| Row {
                line: Arc::new(Line::styled(line, theme.fg(Role::MessageAssistant))),
                fold: None,
                user_marker: false,
                copy: Some(Arc::clone(&copy)),
            })
            .collect();
    }
    let mut rows = Vec::new();
    for (line, copy) in markdown(state, text, theme, width) {
        let start = rows.len();
        push(&mut rows, line, None, width);
        for row in &mut rows[start..] {
            row.copy.clone_from(&copy);
        }
    }
    rows
}

fn scan_markdown_blocks(text: &str) -> Option<(Vec<usize>, usize)> {
    let (delimited, _, edits) = math::delimit(text);
    let scan_text = delimited.as_ref();
    if scan_text.lines().any(|line| {
        let mut trimmed = line.trim_start();
        loop {
            if let Some(rest) = trimmed.strip_prefix('>') {
                trimmed = rest.trim_start();
            } else if ["- ", "+ ", "* "]
                .iter()
                .any(|marker| trimmed.starts_with(marker))
            {
                trimmed = trimmed[2..].trim_start();
            } else {
                let digits = trimmed
                    .bytes()
                    .take_while(|byte| byte.is_ascii_digit())
                    .count();
                let marker = digits > 0
                    && trimmed[digits..].starts_with(['.', ')'])
                    && trimmed[digits + 1..].starts_with(char::is_whitespace);
                if marker {
                    trimmed = trimmed[digits + 1..].trim_start();
                } else {
                    break;
                }
            }
        }
        trimmed.starts_with('[') && trimmed.contains("]:")
    }) {
        return None;
    }
    let options = Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH
        | Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES;
    let mut ends = Vec::new();
    let mut stable_len = 0;
    let mut depth = 0usize;
    let blank_line_end = |text: &str, start: usize| {
        let line = text.get(start..)?.split_inclusive('\n').next()?;
        (line.ends_with('\n') && line.trim().is_empty()).then_some(start + line.len())
    };
    let blank_after = |text: &str, mut end: usize| {
        let mut blank = false;
        while let Some(next) = blank_line_end(text, end) {
            blank = true;
            end = next;
        }
        blank.then_some(end)
    };
    let ends_in_blank = |end: usize| {
        text.get(..end)
            .and_then(|prefix| prefix.split_inclusive('\n').next_back())
            .is_some_and(|line| line.trim().is_empty())
    };
    for (event, range) in Parser::new_ext(scan_text, options).into_offset_iter() {
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let end = math::original_range(&edits, range).end.min(text.len());
                    if ends.last().copied() != Some(end) {
                        ends.push(end);
                    }
                    if let Some(extended) = blank_after(text, end) {
                        if let Some(last) = ends.last_mut() {
                            *last = extended;
                        }
                        stable_len = stable_len.max(extended);
                    } else if end < text.len() && ends_in_blank(end) {
                        stable_len = stable_len.max(end);
                    }
                }
            }
            _ => {}
        }
    }
    if ends.last().copied() != Some(text.len()) && !text.is_empty() {
        ends.push(text.len());
    }
    Some((ends, stable_len.min(text.len())))
}

#[cfg(test)]
fn safe_markdown_blocks(text: &str) -> Option<Vec<&str>> {
    let (ends, _) = scan_markdown_blocks(text)?;
    let mut start = 0;
    let mut blocks = Vec::new();
    for end in ends {
        blocks.push(&text[start..end]);
        start = end;
    }
    Some(blocks)
}

fn cached_markdown_block(state: &State, text: &str, theme: &Theme, width: u16) -> Arc<Vec<Row>> {
    if let Some(cached) = state
        .markdown_block_cache
        .borrow_mut()
        .get_mut(text)
        .and_then(|variants| {
            variants
                .iter_mut()
                .find(|(cached_theme, cached_width, _, _, _)| {
                    cached_theme == theme && *cached_width == width
                })
                .map(|(_, _, _, tick, rows)| {
                    *tick = cache_tick();
                    Arc::clone(rows)
                })
        })
    {
        return cached;
    }
    let rows = Arc::new(markdown_item_rows(state, text, theme, width));
    let cost = rows_cost(&rows) + theme_cost(theme) + 32;
    if cached_entry(text.len() + cost) {
        let mut cache = state.markdown_block_cache.borrow_mut();
        cache.entry(text.to_owned()).or_default().push((
            theme.clone(),
            width,
            cost,
            cache_tick(),
            Arc::clone(&rows),
        ));
        trim_markdown_block_cache(&mut cache);
    }
    rows
}

fn markdown_blocks_from_slices(
    state: &State,
    blocks: &[&str],
    theme: &Theme,
    width: u16,
) -> Vec<Row> {
    let mut rows = Vec::new();
    for &block in blocks {
        let mut identities: Vec<(*const u8, Arc<str>)> = Vec::new();
        for cached in cached_markdown_block(state, block, theme, width).iter() {
            let mut row = cached.clone();
            if let Some(copy) = row.copy.clone() {
                let pointer = copy.as_ptr();
                let identity = identities
                    .iter()
                    .find(|(cached_pointer, _)| *cached_pointer == pointer)
                    .map(|(_, identity)| Arc::clone(identity))
                    .unwrap_or_else(|| {
                        let identity = Arc::from(copy.as_ref());
                        identities.push((pointer, Arc::clone(&identity)));
                        identity
                    });
                row.copy = Some(identity);
            }
            rows.push(row);
        }
    }
    rows
}

#[cfg(test)]
fn markdown_block_rows(state: &State, text: &str, theme: &Theme, width: u16) -> Vec<Row> {
    let Some(blocks) = safe_markdown_blocks(text) else {
        return markdown_item_rows(state, text, theme, width);
    };
    if blocks.len() > CACHE_ENTRIES && state.markdown_block_cache.borrow().is_empty() {
        return markdown_item_rows(state, text, theme, width);
    }
    markdown_blocks_from_slices(state, &blocks, theme, width)
}

fn markdown_append_rows(
    state: &State,
    text: &str,
    theme: &Theme,
    width: u16,
    previous: Option<super::MarkdownEntry>,
    streaming: bool,
) -> (Vec<Row>, usize, usize) {
    let previous = previous.filter(|entry| text.starts_with(entry.source.as_ref()));
    if previous.is_none()
        && !streaming
        && (text.len() > 8 * 1024 || state.markdown_block_cache.borrow().is_empty())
    {
        return (markdown_item_rows(state, text, theme, width), 0, 0);
    }
    let scan_start = previous.as_ref().map_or(0, |entry| entry.stable_len);
    let suffix = &text[scan_start..];
    let Some((suffix_ends, suffix_stable_len)) = scan_markdown_blocks(suffix) else {
        return (markdown_item_rows(state, text, theme, width), 0, 0);
    };
    let stable_len = scan_start + suffix_stable_len;
    let mut stable_blocks = Vec::new();
    let mut unstable_blocks = Vec::new();
    let mut block_start = 0;
    for end in suffix_ends {
        if end <= suffix_stable_len {
            stable_blocks.push(&suffix[block_start..end]);
        } else if block_start < suffix_stable_len {
            stable_blocks.push(&suffix[block_start..suffix_stable_len]);
            unstable_blocks.push(&suffix[suffix_stable_len..end]);
        } else {
            unstable_blocks.push(&suffix[block_start..end]);
        }
        block_start = end;
    }
    let render_blocks = |blocks: &[&str], slice: &str| {
        if blocks.len() > CACHE_ENTRIES && state.markdown_block_cache.borrow().is_empty() {
            markdown_item_rows(state, slice, theme, width)
        } else {
            markdown_blocks_from_slices(state, blocks, theme, width)
        }
    };
    let mut rows = if let Some(entry) = previous {
        let previous_stable = entry.stable_len.min(stable_len);
        let stable_rows = entry.stable_rows;
        let mut rows = match Arc::try_unwrap(entry.rows) {
            Ok(mut rows) => {
                rows.truncate(stable_rows);
                rows
            }
            Err(rows) => rows.iter().take(stable_rows).cloned().collect(),
        };
        if stable_len > previous_stable {
            rows.extend(render_blocks(
                &stable_blocks,
                &text[previous_stable..stable_len],
            ));
        }
        rows
    } else if !stable_blocks.is_empty() {
        render_blocks(&stable_blocks, &text[..stable_len])
    } else {
        Vec::new()
    };
    let stable_rows = rows.len();
    if stable_len < text.len() && !unstable_blocks.is_empty() {
        rows.extend(render_blocks(&unstable_blocks, &text[stable_len..]));
    }
    (rows, stable_len, stable_rows)
}

fn markdown_rows(
    state: &State,
    transcript: &Transcript,
    index: usize,
    text: &str,
    theme: &Theme,
    width: u16,
    streaming: bool,
) -> Arc<Vec<Row>> {
    let key = (transcript.generation, index);
    if let Some(rows) = state
        .markdown_cache
        .borrow_mut()
        .lookup(key, theme, width)
        .filter(|entry| entry.source.as_ref() == text)
        .map(|entry| entry.rows)
    {
        return rows;
    }
    if streaming
        && let Some(previous) = state.markdown_cache.borrow_mut().lookup(key, theme, width)
        && text.starts_with(previous.source.as_ref())
    {
        let unstable = previous.source.len().saturating_sub(previous.stable_len);
        let appended = text.len() - previous.source.len();
        let threshold = (previous.source.len() / 8)
            .clamp(STREAMING_MARKDOWN_MIN_UPDATE, STREAMING_MARKDOWN_MAX_UPDATE);
        if unstable >= STREAMING_MARKDOWN_LAG_BYTES && appended < threshold {
            return previous.rows;
        }
    }
    let previous = state.markdown_cache.borrow_mut().take(key, theme, width);
    let (rows, stable_len, stable_rows) =
        markdown_append_rows(state, text, theme, width, previous, streaming);
    let rows = Arc::new(rows);
    let source = rows
        .iter()
        .find_map(|row| row.copy.clone())
        .filter(|copy| copy.as_ref() == text)
        .unwrap_or_else(|| Arc::from(text));
    state.markdown_cache.borrow_mut().insert(
        key,
        super::MarkdownEntry {
            theme: theme.clone(),
            width,
            source,
            rows: Arc::clone(&rows),
            stable_len,
            stable_rows,
        },
    );
    rows
}

fn cached_math(state: &State, source: &str, display: bool) -> Option<Vec<String>> {
    if source.len() > math::MAX_SOURCE_LEN {
        return None;
    }
    let key = (source.to_owned(), display);
    if let Some((_, tick, cached)) = state.math_cache.borrow_mut().get_mut(&key) {
        *tick = cache_tick();
        return cached.as_ref().map(|rows| rows.as_ref().clone());
    }
    let rendered = math::render(source, display).map(Arc::new);
    let result = rendered.as_ref().map(|rows| rows.as_ref().clone());
    let cost = source.len() + rendered.as_ref().map_or(0, |rows| strings_cost(rows));
    if cached_entry(cost) {
        let mut cache = state.math_cache.borrow_mut();
        cache.insert(key, (cost, cache_tick(), rendered));
        trim_timed_cache(&mut cache);
    }
    result
}

fn cached_mermaid(state: &State, source: &str, width: usize) -> Option<Vec<String>> {
    if source.len() > super::mermaid::MAX_SOURCE_LEN {
        return None;
    }
    let key = (source.to_owned(), width);
    if let Some((_, tick, cached)) = state.mermaid_cache.borrow_mut().get_mut(&key) {
        *tick = cache_tick();
        return cached.as_ref().map(|rows| rows.as_ref().clone());
    }
    let rendered = super::mermaid::render(source, width).map(Arc::new);
    let result = rendered.as_ref().map(|rows| rows.as_ref().clone());
    let cost = source.len() + rendered.as_ref().map_or(0, |rows| strings_cost(rows));
    if cached_entry(cost) {
        let mut cache = state.mermaid_cache.borrow_mut();
        cache.insert(key, (cost, cache_tick(), rendered));
        trim_timed_cache(&mut cache);
    }
    result
}

fn cached_code(
    state: &State,
    content: &str,
    language: &str,
    theme: &Theme,
) -> Arc<Vec<Line<'static>>> {
    let key = (content.to_owned(), language.to_owned(), theme.clone());
    if let Some((_, tick, cached)) = state.code_cache.borrow_mut().get_mut(&key) {
        *tick = cache_tick();
        return Arc::clone(cached);
    }
    let rendered = Arc::new(code_lines(content, language, theme));
    let cost = content.len() + language.len() + theme_cost(theme) + lines_cost(&rendered);
    if cached_entry(cost) {
        let mut cache = state.code_cache.borrow_mut();
        cache.insert(key, (cost, cache_tick(), Arc::clone(&rendered)));
        trim_timed_cache(&mut cache);
    }
    rendered
}

fn prewarm_assistant_rows(
    state: &State,
    transcript: &Transcript,
    theme: &Theme,
    width: u16,
    skip: usize,
    stable_items: usize,
    hidden: Option<&hashbrown::HashSet<usize>>,
) -> HashMap<usize, super::MarkdownEntry> {
    let jobs: Vec<(usize, &str)> = transcript.items[skip..]
        .iter()
        .enumerate()
        .filter_map(|(offset, item)| {
            let index = skip + offset;
            let Item::Assistant(text) = item else {
                return None;
            };
            let streaming = index + 1 == transcript.items.len() && index >= stable_items;
            if streaming || text.len() < 4 * 1024 || hidden.is_some_and(|set| set.contains(&index))
            {
                return None;
            }
            let cached = state
                .markdown_cache
                .borrow_mut()
                .lookup((transcript.generation, index), theme, width)
                .is_some_and(|entry| entry.source.as_ref() == text);
            (!cached).then_some((index, text.as_str()))
        })
        .collect();
    if jobs.len() < 2 || jobs.iter().map(|(_, text)| text.len()).sum::<usize>() < 96 * 1024 {
        return HashMap::new();
    }
    let rendered: Vec<(usize, Vec<Row>, usize, usize)> = jobs
        .par_iter()
        .map(|(index, text)| {
            let worker = State::default();
            let (rows, stable_len, stable_rows) =
                markdown_append_rows(&worker, text, theme, width, None, false);
            (*index, rows, stable_len, stable_rows)
        })
        .collect();
    rendered
        .into_iter()
        .filter_map(|(index, rows, stable_len, stable_rows)| {
            let Item::Assistant(text) = &transcript.items[index] else {
                return None;
            };
            Some((
                index,
                super::MarkdownEntry {
                    theme: theme.clone(),
                    width,
                    source: Arc::from(text.as_str()),
                    rows: Arc::new(rows),
                    stable_len,
                    stable_rows,
                },
            ))
        })
        .collect()
}

fn hidden_work(item: &Item, visibility: WorkVisibility) -> bool {
    if !is_work(item) {
        return false;
    }
    match visibility {
        WorkVisibility::ShowAll => false,
        WorkVisibility::HideAll | WorkVisibility::Zen => true,
        WorkVisibility::HideSuccessful => match item {
            Item::Tool(call) => call.status == ToolStatus::Completed,
            Item::Subagent(agent) => agent.status == ToolStatus::Completed,
            Item::Shell { exit_code, .. } => *exit_code == Some(0),
            Item::Diff(_) => true,
            Item::Plan(items) => items
                .iter()
                .all(|item| item.status == PlanStatus::Completed),
            _ => false,
        },
    }
}

fn zen_intermediate_assistants(
    transcript: &Transcript,
    start_item: usize,
) -> hashbrown::HashSet<usize> {
    // Items before `start_item` are never rendered, and hiding all but the last
    // assistant of a turn is invariant to truncating the turn's earlier items,
    // so scanning only the rendered suffix classifies visible items identically.
    let mut hidden = hashbrown::HashSet::new();
    let mut turn_assistants = Vec::new();
    let mut finish_turn = |assistants: &mut Vec<usize>| {
        if assistants.len() > 1 {
            hidden.extend(assistants[..assistants.len() - 1].iter().copied());
        }
        assistants.clear();
    };
    for (index, item) in transcript.items.iter().enumerate().skip(start_item) {
        match item {
            Item::User(_) | Item::TurnEnd(_) => finish_turn(&mut turn_assistants),
            Item::Assistant(_) => turn_assistants.push(index),
            _ => {}
        }
    }
    finish_turn(&mut turn_assistants);
    hidden
}

pub(super) fn rows(
    state: &State,
    transcript: &Transcript,
    theme: &Theme,
    width: u16,
    start_item: usize,
    mut rows: Vec<Row>,
    stable_items: usize,
) -> (Vec<Row>, usize) {
    let skip = state
        .cleared_from
        .min(transcript.items.len())
        .max(start_item);
    let zen_intermediate = (state.work_visibility == WorkVisibility::Zen)
        .then(|| zen_intermediate_assistants(transcript, skip));
    let prewarmed = prewarm_assistant_rows(
        state,
        transcript,
        theme,
        width,
        skip,
        stable_items,
        zen_intermediate.as_ref(),
    );
    let mut items = transcript.items[skip..]
        .iter()
        .enumerate()
        .map(move |(offset, item)| (skip + offset, item))
        .peekable();
    let mut stable_rows = (start_item >= stable_items).then_some(rows.len());
    while let Some((index, item)) = items.next() {
        if index >= stable_items && stable_rows.is_none() {
            stable_rows = Some(rows.len());
        }
        if hidden_work(item, state.work_visibility)
            || (matches!(item, Item::Assistant(_))
                && zen_intermediate
                    .as_ref()
                    .is_some_and(|hidden| hidden.contains(&index)))
        {
            continue;
        }
        if is_work(item) {
            let mut group = vec![(index, item)];
            while items.peek().is_some_and(|(_, item)| is_work(item)) {
                let Some((next_index, next_item)) = items.next() else {
                    break;
                };
                if !hidden_work(next_item, state.work_visibility) {
                    group.push((next_index, next_item));
                }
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
                    if let Some(first) = rows.get_mut(start) {
                        first.user_marker = true;
                    }
                }
                Item::Assistant(text) => {
                    if let Some(entry) = prewarmed.get(&index) {
                        rows.extend(entry.rows.iter().cloned());
                    } else {
                        rows.extend(
                            markdown_rows(
                                state,
                                transcript,
                                index,
                                text,
                                theme,
                                width,
                                index + 1 == transcript.items.len() && index >= stable_items,
                            )
                            .iter()
                            .cloned(),
                        );
                    }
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
                    if let Some(detail) = &prompt.detail {
                        for line in detail.split('\n') {
                            let line = escape_control_characters(line);
                            plain(
                                &mut rows,
                                &format!("    {line}"),
                                theme.fg(Role::TextMuted),
                                width,
                            );
                        }
                    }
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
    if !prewarmed.is_empty() {
        let mut cache = state.markdown_cache.borrow_mut();
        for (index, entry) in prewarmed {
            cache.insert((transcript.generation, index), entry);
        }
    }
    let stable_rows = stable_rows.unwrap_or(if stable_items >= transcript.items.len() {
        rows.len()
    } else {
        0
    });
    (rows, stable_rows)
}

pub(super) fn thinking(
    state: &State,
    transcript: Option<&Transcript>,
    frame: i64,
    theme: &Theme,
    width: u16,
) -> Vec<Row> {
    let commands: Vec<String> = transcript
        .map(|transcript| {
            let turn = transcript
                .items
                .iter()
                .rposition(|item| matches!(item, Item::User(_)))
                .map_or(0, |index| index + 1);
            transcript.items[turn..]
                .iter()
                .filter(|item| {
                    is_work(item)
                        && !matches!(item, Item::Plan(_) | Item::Diff(_))
                        && !hidden_work(item, state.work_visibility)
                })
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

pub(super) struct Banner {
    pub facts: Vec<(&'static str, String)>,
    pub tips: Vec<String>,
}

pub(super) fn banner(banner: &Banner, theme: &Theme, width: u16) -> Vec<Row> {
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

fn blank() -> Row {
    Row {
        line: Arc::new(Line::default()),
        fold: None,
        user_marker: false,
        copy: None,
    }
}

fn escape_control_characters(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for char in text.chars() {
        match char {
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            char if char.is_control() => out.push_str(&format!("\\u{:04x}", char as u32)),
            char => out.push(char),
        }
    }
    out
}

fn plain(rows: &mut Vec<Row>, text: &str, style: Style, width: u16) {
    for line in text.split('\n') {
        push(rows, Line::styled(line.to_owned(), style), None, width);
    }
}

fn push_ascii_wrapped(rows: &mut Vec<Row>, line: Line<'static>, fold: Option<Fold>, width: usize) {
    let spans = &line.spans;
    let total_spans = spans.len();
    let mut start_span = 0usize;
    let mut start_off = 0usize;
    while start_span < total_spans {
        while start_span < total_spans && start_off >= spans[start_span].content.len() {
            start_span += 1;
            start_off = 0;
        }
        if start_span >= total_spans {
            break;
        }
        let mut cur_span = start_span;
        let mut cur_off = start_off;
        let mut used = 0usize;
        let mut last_space: Option<(usize, usize)> = None;
        while cur_span < total_spans && used < width {
            let bytes = spans[cur_span].content.as_bytes();
            let take = (bytes.len() - cur_off).min(width - used);
            let slice = &bytes[cur_off..cur_off + take];
            if let Some(pos) = memchr::memrchr(b' ', slice)
                && used + pos > 0
            {
                last_space = Some((cur_span, cur_off + pos));
            }
            used += take;
            cur_off += take;
            if cur_off == bytes.len() {
                cur_span += 1;
                cur_off = 0;
            }
        }
        while cur_span < total_spans && cur_off >= spans[cur_span].content.len() {
            cur_span += 1;
            cur_off = 0;
        }
        let (end_span, end_off) = if cur_span < total_spans {
            if let Some((sp_span, sp_off)) = last_space {
                (sp_span, sp_off + 1)
            } else {
                (cur_span, cur_off)
            }
        } else {
            (cur_span, cur_off)
        };
        let mut out_spans: Vec<Span<'static>> = Vec::with_capacity(end_span - start_span + 1);
        let mut s = start_span;
        let mut o = start_off;
        while s < end_span || (s == end_span && o < end_off) {
            let content = spans[s].content.as_ref();
            let stop = if s == end_span {
                end_off
            } else {
                content.len()
            };
            if o < stop {
                let piece = &content[o..stop];
                let style = spans[s].style;
                match out_spans.last_mut() {
                    Some(prev) if prev.style == style => prev.content.to_mut().push_str(piece),
                    _ => out_spans.push(Span::styled(piece.to_owned(), style)),
                }
            }
            if s == end_span {
                break;
            }
            s += 1;
            o = 0;
        }
        rows.push(Row {
            line: Arc::new(Line::from(out_spans).style(line.style)),
            fold,
            user_marker: false,
            copy: None,
        });
        start_span = end_span;
        start_off = end_off;
    }
}

fn push(rows: &mut Vec<Row>, line: Line<'static>, fold: Option<Fold>, width: u16) {
    let width = usize::from(width.max(1));
    let printable_ascii = line
        .spans
        .iter()
        .all(|span| span.content.bytes().all(|b| (0x20..=0x7e).contains(&b)));
    if printable_ascii {
        let total: usize = line.spans.iter().map(|span| span.content.len()).sum();
        if total <= width {
            rows.push(Row {
                line: Arc::new(line),
                fold,
                user_marker: false,
                copy: None,
            });
            return;
        }
        push_ascii_wrapped(rows, line, fold, width);
        return;
    }
    if line.width() <= width {
        rows.push(Row {
            line: Arc::new(line),
            fold,
            user_marker: false,
            copy: None,
        });
        return;
    }
    let cells: Vec<(char, usize, Style)> = line
        .spans
        .iter()
        .flat_map(|span| {
            span.content
                .chars()
                .map(|c| (c, c.width().unwrap_or(0), span.style))
        })
        .filter(|&(_, w, _)| w <= width)
        .collect();
    let mut start = 0;
    while start < cells.len() {
        let mut used = 0;
        let mut end = start;
        while let Some(&(_, cell, _)) = cells.get(end) {
            if used + cell > width {
                break;
            }
            used += cell;
            end += 1;
        }
        if end < cells.len()
            && let Some(space) = cells[start..end]
                .iter()
                .rposition(|(c, _, _)| *c == ' ')
                .filter(|&space| space > 0)
        {
            end = start + space + 1;
        }
        let mut spans: Vec<Span<'static>> = Vec::new();
        for &(c, _, style) in &cells[start..end] {
            match spans.last_mut() {
                Some(span) if span.style == style => span.content.to_mut().push(c),
                _ => spans.push(Span::styled(c.to_string(), style)),
            }
        }
        rows.push(Row {
            line: Arc::new(Line::from(spans).style(line.style)),
            fold,
            user_marker: false,
            copy: None,
        });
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
            verification,
            ..
        } => {
            let mark = match exit_code {
                Some(0) => "✓",
                Some(_) => "×",
                None => "●",
            };
            let prefix = if *verification {
                "verify"
            } else if *local_only {
                "!! (local)"
            } else {
                "!"
            };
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
                    ToolContent::Terminal(terminal) => {
                        let hl_core::TerminalOutput {
                            command,
                            output,
                            exit_code,
                        } = terminal.as_ref();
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
            verification,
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
                if *verification && *code != 0 {
                    body.push(Line::styled(
                        "    /fix-verify sends this failure back for repair",
                        theme.fg(Role::TextMuted),
                    ));
                }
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

struct TableState {
    alignments: Vec<Alignment>,
    rows: Vec<Vec<String>>,
    row: Option<Vec<String>>,
    cell: Option<String>,
    source: std::ops::Range<usize>,
}

const MAX_TABLE_CELL_WIDTH: usize = 32;

fn display_width_capped(text: &str, cap: usize) -> usize {
    let bytes = text.as_bytes();
    let prefix = bytes.len().min(cap);
    if bytes[..prefix]
        .iter()
        .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
    {
        if bytes.len() < cap { prefix } else { cap }
    } else {
        text.width().min(cap)
    }
}

// Table columns are capped before clipping. A long prefix of plain ASCII
// literal bytes is enough to establish that overflow, so later cell text cannot
// affect the rendered prefix and only one extra byte is needed to trigger clipping.
fn push_table_cell_text(cell: &mut String, text: &str) {
    let prefix = MAX_TABLE_CELL_WIDTH + 1;
    let visible_ascii_prefix = |cell: &str| {
        cell.len() >= prefix
            && cell.as_bytes()[..prefix]
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'-'))
    };
    if visible_ascii_prefix(cell) {
        return;
    }
    cell.push_str(text);
    if visible_ascii_prefix(cell) {
        cell.truncate(prefix);
    }
}

fn printable_ascii_prefix(text: &str, width: usize) -> bool {
    text.len() >= width
        && text.as_bytes()[..width]
            .iter()
            .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
}

fn clip_unicode_cell(text: &str, width: usize) -> String {
    let mut clipped = String::new();
    let mut used = 0;
    for c in text.chars() {
        let cell = c.width().unwrap_or(0);
        if used + cell + 1 > width {
            break;
        }
        clipped.push(c);
        used += cell;
    }
    clipped.push('…');
    clipped
}

fn push_clipped_cell(
    line: &mut String,
    text: &str,
    width: usize,
    printable_ascii: bool,
    unicode_clipped: Option<&str>,
) {
    if printable_ascii {
        line.push_str(&text[..width - 1]);
        line.push('…');
    } else if let Some(clipped) = unicode_clipped {
        line.push_str(clipped);
    } else {
        line.push_str(&clip_unicode_cell(text, width));
    }
}

fn push_spaces(line: &mut String, count: usize) {
    line.extend(std::iter::repeat_n(' ', count));
}

fn push_padded_cell(line: &mut String, text: &str, width: usize, alignment: Alignment) {
    let text_width = display_width_capped(text, width + 1);
    let clipped = text_width > width;
    let printable_ascii = clipped && printable_ascii_prefix(text, width);
    let unicode_clipped = (clipped && !printable_ascii).then(|| clip_unicode_cell(text, width));
    let cell_width = if let Some(clipped) = &unicode_clipped {
        clipped.width()
    } else if clipped {
        width
    } else {
        text_width
    };
    let padding = width.saturating_sub(cell_width);
    let push_content = |line: &mut String| {
        if clipped {
            push_clipped_cell(
                line,
                text,
                width,
                printable_ascii,
                unicode_clipped.as_deref(),
            );
        } else {
            line.push_str(text);
        }
    };
    match alignment {
        Alignment::Right => {
            push_spaces(line, padding);
            push_content(line);
        }
        Alignment::Center => {
            let left = padding / 2;
            push_spaces(line, left);
            push_content(line);
            push_spaces(line, padding - left);
        }
        Alignment::None | Alignment::Left => {
            push_content(line);
            push_spaces(line, padding);
        }
    }
}

fn table_lines(rows: &[Vec<String>], alignments: &[Alignment], width: u16) -> Option<Vec<String>> {
    let columns = rows.iter().map(Vec::len).max()?;
    if columns == 0 {
        return None;
    }
    let mut widths = vec![1usize; columns];
    for row in rows {
        for (column, cell) in row.iter().enumerate() {
            widths[column] = widths[column]
                .max(display_width_capped(cell, MAX_TABLE_CELL_WIDTH))
                .max(1);
        }
    }
    let overhead = columns * 3 + 1;
    let available = usize::from(width).saturating_sub(overhead);
    if available < columns {
        return None;
    }
    while widths.iter().sum::<usize>() > available {
        let (_, widest) = widths
            .iter_mut()
            .enumerate()
            .filter(|(_, width)| **width > 1)
            .max_by_key(|(_, width)| **width)?;
        *widest -= 1;
    }
    if widths.iter().sum::<usize>() > available {
        return None;
    }

    let width_sum = widths.iter().sum::<usize>();
    let border_capacity = 3 * width_sum + 9 * columns + 3;
    // A clipped cell can replace one display column with the three-byte ellipsis.
    let row_capacity = width_sum + 7 * columns + 3;
    let border = |left: char, middle: char, right: char| {
        let mut line = String::with_capacity(border_capacity);
        line.push(left);
        for (index, width) in widths.iter().enumerate() {
            line.extend(std::iter::repeat_n('─', width + 2));
            line.push(if index + 1 == columns { right } else { middle });
        }
        line
    };
    let row_line = |row: &[String]| {
        let mut line = String::with_capacity(row_capacity);
        line.push('│');
        for (column, width) in widths.iter().enumerate() {
            let cell = row.get(column).map_or("", String::as_str);
            let alignment = alignments.get(column).copied().unwrap_or(Alignment::None);
            line.push(' ');
            push_padded_cell(&mut line, cell, *width, alignment);
            line.push_str(" │");
        }
        line
    };

    let mut lines = vec![border('┌', '┬', '┐')];
    let mut rows = rows.iter();
    if let Some(header) = rows.next() {
        lines.push(row_line(header));
        lines.push(border('├', '┼', '┤'));
    }
    lines.extend(rows.map(|row| row_line(row)));
    lines.push(border('└', '┴', '┘'));
    Some(lines)
}

fn filename_token(token: &str) -> bool {
    let basename = token.rsplit('/').next().unwrap_or(token);
    let mut chars = basename.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first == '@' || first == '_' || first == '.' || first.is_alphanumeric()) {
        return false;
    }
    if !token.chars().all(|char| {
        char == '@'
            || char == '_'
            || char == '/'
            || char == '.'
            || char == '-'
            || char.is_alphanumeric()
    }) {
        return false;
    }
    basename.contains('.')
        && basename.rsplit('.').next().is_some_and(|extension| {
            !extension.is_empty()
                && extension.chars().all(|char| char.is_ascii_alphanumeric())
                && (token.contains('/') || extension.chars().any(|char| char.is_ascii_alphabetic()))
        })
}

fn code_fence_tokens(info: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    for char in info.chars() {
        if let Some(closing) = quote {
            if char == closing {
                quote = None;
            } else {
                current.push(char);
            }
        } else if char.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else if char == '"' || char == '\'' {
            quote = Some(char);
        } else {
            current.push(char);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn split_code_fence_info(info: &str) -> (String, Option<String>) {
    let tokens = code_fence_tokens(info);
    let language = tokens.first().cloned().unwrap_or_default();
    let mut fallback = None;
    for token in tokens {
        let mut parts = token.splitn(2, '=');
        let key = parts.next().unwrap_or_default();
        if let Some(value) = parts.next()
            && matches!(
                key.to_ascii_lowercase().as_str(),
                "title" | "file" | "filename"
            )
        {
            let value = value.trim();
            if !value.is_empty() {
                return (language, Some(value.to_owned()));
            }
        } else if fallback.is_none() && filename_token(&token) {
            fallback = Some(token);
        }
    }
    (language, fallback)
}

fn code_title_line(title: &str, theme: &Theme) -> Line<'static> {
    Line::from(Span::styled(
        format!("── {title}"),
        theme.pair(Role::TextMuted, Role::MarkdownCodeBg),
    ))
}
fn simple_table_text(text: &str) -> bool {
    text.bytes().all(|byte| {
        (byte == b'\n' || byte == b' ' || byte.is_ascii_graphic())
            && !matches!(
                byte,
                b'\\' | b'`' | b'$' | b'&' | b'<' | b'*' | b'_' | b'[' | b']' | b'~'
            )
    })
}

fn simple_table_cell(cell: &str) -> bool {
    let bytes = cell.as_bytes();
    let visible_prefix = bytes.len().min(MAX_TABLE_CELL_WIDTH + 1);
    bytes[..visible_prefix]
        .iter()
        .all(|byte| *byte == b' ' || byte.is_ascii_graphic())
}

fn simple_table_row_cells(line: &str) -> Option<usize> {
    if !line.starts_with('|') || !line.ends_with('|') || line.len() < 2 {
        return None;
    }
    let mut count = 0;
    for cell in line[1..line.len() - 1].split('|').map(str::trim) {
        if !simple_table_cell(cell) {
            return None;
        }
        count += 1;
    }
    (count != 0).then_some(count)
}

fn simple_table_alignments(line: &str, columns: usize) -> Option<Vec<Alignment>> {
    if !line.starts_with('|') || !line.ends_with('|') || line.len() < 2 {
        return None;
    }
    let cells: Vec<_> = line[1..line.len() - 1].split('|').map(str::trim).collect();
    if cells.len() != columns {
        return None;
    }
    cells
        .into_iter()
        .map(|cell| {
            let mut core = cell;
            let left = core.starts_with(':');
            if left {
                core = &core[1..];
            }
            let right = core.ends_with(':');
            if right {
                core = &core[..core.len() - 1];
            }
            if core.len() < 3 || !core.bytes().all(|byte| byte == b'-') {
                return None;
            }
            Some(match (left, right) {
                (true, true) => Alignment::Center,
                (true, false) => Alignment::Left,
                (false, true) => Alignment::Right,
                (false, false) => Alignment::None,
            })
        })
        .collect()
}

fn measure_simple_table_row(line: &str, columns: usize, widths: &mut [usize]) -> bool {
    if !line.starts_with('|') || !line.ends_with('|') || line.len() < 2 {
        return false;
    }
    let mut count = 0;
    for (column, cell) in line[1..line.len() - 1]
        .split('|')
        .map(str::trim)
        .enumerate()
    {
        if column >= columns || !simple_table_cell(cell) {
            return false;
        }
        widths[column] = widths[column]
            .max(cell.len().min(MAX_TABLE_CELL_WIDTH))
            .max(1);
        count += 1;
    }
    count == columns
}

fn push_simple_padded_cell(line: &mut String, text: &str, width: usize, alignment: Alignment) {
    let clipped = text.len() > width;
    let padding = if clipped { 0 } else { width - text.len() };
    let push_content = |line: &mut String| {
        if clipped {
            line.push_str(&text[..width - 1]);
            line.push('…');
        } else {
            line.push_str(text);
        }
    };
    match alignment {
        Alignment::Right => {
            push_spaces(line, padding);
            push_content(line);
        }
        Alignment::Center => {
            let left = padding / 2;
            push_spaces(line, left);
            push_content(line);
            push_spaces(line, padding - left);
        }
        Alignment::None | Alignment::Left => {
            push_content(line);
            push_spaces(line, padding);
        }
    }
}

fn write_simple_table_row(
    line: &mut String,
    row: &str,
    widths: &[usize],
    alignments: &[Alignment],
) {
    line.push('│');
    let cells = row[1..row.len() - 1].split('|').map(str::trim);
    for ((column, cell), width) in cells.enumerate().zip(widths.iter()) {
        let alignment = alignments.get(column).copied().unwrap_or(Alignment::None);
        line.push(' ');
        push_simple_padded_cell(line, cell, *width, alignment);
        line.push_str(" │");
    }
}

// Large machine-generated tables are usually plain pipe tables. Rendering those
// directly avoids constructing a markdown event stream and an intermediate
// String for every cell. The input-wide byte gate excludes markdown-significant,
// non-ASCII, and control bytes because even a clipped tail can change entity
// widths or row tokenization; anything outside that literal subset uses the full
// markdown parser below. Once a long literal prefix proves the cell is clipped,
// its tail cannot affect the rendered prefix and does not need width validation.
fn simple_table_lines(text: &str, width: u16) -> Option<Vec<String>> {
    if !simple_table_text(text) {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() < 3 {
        return None;
    }
    let columns = simple_table_row_cells(lines[0])?;
    let alignments = simple_table_alignments(lines[1], columns)?;
    let mut widths = vec![1usize; columns];
    if !measure_simple_table_row(lines[0], columns, &mut widths)
        || !lines[2..]
            .iter()
            .all(|row| measure_simple_table_row(row, columns, &mut widths))
    {
        return None;
    }
    let overhead = columns * 3 + 1;
    let available = usize::from(width).saturating_sub(overhead);
    if available < columns {
        return None;
    }
    while widths.iter().sum::<usize>() > available {
        let (_, widest) = widths
            .iter_mut()
            .enumerate()
            .filter(|(_, width)| **width > 1)
            .max_by_key(|(_, width)| **width)?;
        *widest -= 1;
    }
    if widths.iter().sum::<usize>() > available {
        return None;
    }

    let width_sum = widths.iter().sum::<usize>();
    let border_capacity = 3 * width_sum + 9 * columns + 3;
    // A clipped cell can replace one display column with the three-byte ellipsis.
    let row_capacity = width_sum + 7 * columns + 3;
    let border = |left: char, middle: char, right: char| {
        let mut line = String::with_capacity(border_capacity);
        line.push(left);
        for (index, width) in widths.iter().enumerate() {
            line.extend(std::iter::repeat_n('─', width + 2));
            line.push(if index + 1 == columns { right } else { middle });
        }
        line
    };

    let mut output = Vec::with_capacity(lines.len() + 2);
    output.push(border('┌', '┬', '┐'));
    let mut header = String::with_capacity(row_capacity);
    write_simple_table_row(&mut header, lines[0], &widths, &alignments);
    output.push(header);
    output.push(border('├', '┼', '┤'));
    for row in &lines[2..] {
        let mut line = String::with_capacity(row_capacity);
        write_simple_table_row(&mut line, row, &widths, &alignments);
        output.push(line);
    }
    output.push(border('└', '┴', '┘'));
    Some(output)
}

fn markdown(
    state: &State,
    text: &str,
    theme: &Theme,
    width: u16,
) -> Vec<(Line<'static>, Option<Arc<str>>)> {
    let original = text;
    let base = theme.fg(Role::MessageAssistant);
    if let Some(rows) = simple_table_lines(original, width) {
        let source: Arc<str> = Arc::from(original);
        return rows
            .into_iter()
            .map(move |row| (Line::styled(row, base), Some(Arc::clone(&source))))
            .collect();
    }
    let (text, explicit, delimit_edits) = math::delimit(original);
    let text = text.as_ref();
    let mut styles = vec![base];
    let mut lines = Vec::new();
    let mut line: Vec<Span<'static>> = Vec::new();
    let mut raw: Vec<(usize, String)> = Vec::new();
    let mut code: Option<(String, Option<String>, String)> = None;
    let mut table_state = None::<TableState>;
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
    let options = Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH
        | Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES;
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        if let Some((language, title, content)) = &mut code {
            match event {
                Event::End(TagEnd::CodeBlock) => {
                    if let Some(title) = title.as_deref() {
                        lines.push((code_title_line(title, theme), Some(Arc::from(""))));
                    }
                    if language.eq_ignore_ascii_case("mermaid")
                        && let Some(diagram) = cached_mermaid(state, content, width.into())
                    {
                        lines.extend(block(
                            diagram,
                            theme.fg(Role::MarkdownCode),
                            format!("```mermaid\n{}```", content),
                        ));
                    } else {
                        lines.extend(
                            cached_code(state, content, language, theme)
                                .iter()
                                .cloned()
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
        if let Event::Start(Tag::Table(alignments)) = &event {
            if !line.is_empty() {
                finish_line(&mut lines, &mut line, &mut raw);
            }
            table_state = Some(TableState {
                alignments: alignments.clone(),
                rows: Vec::new(),
                row: None,
                cell: None,
                source: range.clone(),
            });
            continue;
        }
        if table_state.is_some() {
            if matches!(event, Event::End(TagEnd::Table)) {
                let table = table_state.take().expect("table state checked");
                let source =
                    original[math::original_range(&delimit_edits, table.source.clone())].to_owned();
                if let Some(rows) = table_lines(&table.rows, &table.alignments, width) {
                    lines.extend(block(rows, base, source));
                } else {
                    lines.extend(
                        source
                            .lines()
                            .map(|row| (Line::styled(row.to_owned(), base), None)),
                    );
                }
            } else {
                let table = table_state.as_mut().expect("table state checked");
                match event {
                    Event::Start(Tag::TableHead | Tag::TableRow) => table.row = Some(Vec::new()),
                    Event::Start(Tag::TableCell) => table.cell = Some(String::new()),
                    Event::Text(text) | Event::Code(text) => {
                        if let Some(cell) = &mut table.cell {
                            push_table_cell_text(cell, &text);
                        }
                    }
                    Event::FootnoteReference(label) => {
                        if let Some(cell) = &mut table.cell {
                            push_table_cell_text(cell, &format!("[^{label}]"));
                        }
                    }
                    Event::InlineMath(source) => {
                        if let Some(cell) = &mut table.cell {
                            let source_text =
                                &original[math::original_range(&delimit_edits, range.clone())];
                            let rendered = (explicit.contains(&range.start)
                                || math::looks_like_math(
                                    &source,
                                    text[range.end..].chars().next(),
                                ))
                            .then(|| cached_math(state, &source, false))
                            .flatten();
                            if let Some(rows) = rendered {
                                push_table_cell_text(cell, &rows.join(" "));
                            } else {
                                push_table_cell_text(cell, source_text);
                            }
                        }
                    }
                    Event::DisplayMath(source) => {
                        if let Some(cell) = &mut table.cell {
                            if let Some(rows) = cached_math(state, &source, false)
                                .or_else(|| cached_math(state, &source, true))
                            {
                                push_table_cell_text(cell, &rows.join(" "));
                            } else {
                                push_table_cell_text(cell, &text[range.clone()]);
                            }
                        }
                    }
                    Event::Html(html) | Event::InlineHtml(html) => {
                        if html
                            .trim_start_matches('<')
                            .trim_end_matches(['/', '>'])
                            .eq_ignore_ascii_case("br")
                            && let Some(cell) = &mut table.cell
                        {
                            push_table_cell_text(cell, " ");
                        }
                    }
                    Event::SoftBreak | Event::HardBreak => {
                        if let Some(cell) = &mut table.cell {
                            push_table_cell_text(cell, " ");
                        }
                    }
                    Event::End(TagEnd::TableCell) => {
                        if let Some(cell) = table.cell.take()
                            && let Some(row) = &mut table.row
                        {
                            row.push(cell.trim().to_owned());
                        }
                    }
                    Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                        if let Some(row) = table.row.take() {
                            table.rows.push(row);
                        }
                    }
                    _ => {}
                }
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
            Event::Start(Tag::FootnoteDefinition(label)) => {
                if !line.is_empty() {
                    finish_line(&mut lines, &mut line, &mut raw);
                }
                line.push(Span::styled(
                    format!("[{label}] "),
                    theme.fg(Role::MarkdownLink),
                ));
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
                let (language, title) = match kind {
                    CodeBlockKind::Fenced(info) => split_code_fence_info(&info),
                    CodeBlockKind::Indented => (String::new(), None),
                };
                code = Some((language, title, String::new()));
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
            Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::FootnoteDefinition)
                if !line.is_empty() =>
            {
                finish_line(&mut lines, &mut line, &mut raw);
            }
            Event::Text(text) | Event::InlineHtml(text) | Event::Html(text) => {
                if memchr::memchr(b'\n', text.as_bytes()).is_none() {
                    line.push(Span::styled(text.into_string(), current));
                } else {
                    let ends_with_newline = text.ends_with('\n');
                    let mut parts = text.split('\n').peekable();
                    let mut index = 0usize;
                    while let Some(part) = parts.next() {
                        if index > 0 {
                            finish_line(&mut lines, &mut line, &mut raw);
                        }
                        let trailing_newline =
                            parts.peek().is_none() && part.is_empty() && ends_with_newline;
                        if !trailing_newline {
                            line.push(Span::styled(part.to_owned(), current));
                        }
                        index += 1;
                    }
                }
            }
            Event::InlineMath(source) => {
                let source_text = &text[range.clone()];
                let rendered = (explicit.contains(&range.start)
                    || math::looks_like_math(&source, text[range.end..].chars().next()))
                .then(|| cached_math(state, &source, false))
                .flatten();
                match rendered {
                    Some(rows) => {
                        raw.push((line.len(), source_text.to_owned()));
                        line.push(Span::styled(rows.join(" "), current));
                    }
                    None => {
                        let parts: Vec<_> = source_text.split('\n').collect();
                        for (index, part) in parts.iter().enumerate() {
                            if index > 0 {
                                finish_line(&mut lines, &mut line, &mut raw);
                            }
                            let trailing_newline = index + 1 == parts.len()
                                && part.is_empty()
                                && source_text.ends_with('\n');
                            if !trailing_newline {
                                line.push(Span::styled((*part).to_owned(), current));
                            }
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
                match cached_math(state, &source, true)
                    .filter(fits)
                    .or_else(|| cached_math(state, &source, false))
                {
                    Some(rows) => lines.extend(block(
                        rows.into_iter().map(|row| format!("  {row}")).collect(),
                        current,
                        original[math::original_range(&delimit_edits, range.clone())].to_owned(),
                    )),
                    None => lines.extend(
                        original[math::original_range(&delimit_edits, range.clone())]
                            .lines()
                            .map(|row| (Line::styled(row.to_owned(), current), None)),
                    ),
                }
            }
            Event::FootnoteReference(label) => line.push(Span::styled(
                format!("[^{label}]"),
                theme.fg(Role::MarkdownLink),
            )),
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum CodeToken {
    Base,
    Comment,
    String,
    Keyword,
    Constant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LexerState {
    Normal,
    BlockComment,
}

struct CodeLexer {
    line_comments: &'static [&'static str],
    block_comment: Option<(&'static str, &'static str)>,
    state: LexerState,
}

impl CodeLexer {
    fn new(language: &str) -> Self {
        let normalized = language.trim_start_matches('.').to_ascii_lowercase();
        let (line_comments, block_comment) = match normalized.as_str() {
            "py" | "python" | "rb" | "ruby" | "sh" | "bash" | "zsh" | "shell" | "yaml" | "yml"
            | "toml" | "nix" | "r" | "make" | "makefile" | "dockerfile" => (&["#"][..], None),
            "sql" | "lua" | "haskell" | "hs" => (&["--"][..], Some(("/*", "*/"))),
            "html" | "xml" | "vue" | "svelte" | "markdown" | "md" => {
                (&[][..], Some(("<!--", "-->")))
            }
            _ => (&["//"][..], Some(("/*", "*/"))),
        };
        Self {
            line_comments,
            block_comment,
            state: LexerState::Normal,
        }
    }

    fn line<'a>(&mut self, text: &'a str) -> Vec<(CodeToken, &'a str)> {
        let bytes = text.as_bytes();
        let mut tokens = Vec::new();
        let mut index = 0;
        while index < bytes.len() {
            if self.state == LexerState::BlockComment
                && let Some((_, close)) = self.block_comment
            {
                let end = find_bytes(bytes, index, close.as_bytes()).unwrap_or(bytes.len());
                let token_end = if end < bytes.len() {
                    end + close.len()
                } else {
                    end
                };
                tokens.push((CodeToken::Comment, &text[index..token_end]));
                index = token_end;
                if end < bytes.len() {
                    self.state = LexerState::Normal;
                }
                continue;
            }
            if let Some((open, close)) = self.block_comment
                && bytes[index..].starts_with(open.as_bytes())
            {
                let end =
                    find_bytes(bytes, index + open.len(), close.as_bytes()).unwrap_or(bytes.len());
                let token_end = if end < bytes.len() {
                    end + close.len()
                } else {
                    end
                };
                tokens.push((CodeToken::Comment, &text[index..token_end]));
                if end == bytes.len() {
                    self.state = LexerState::BlockComment;
                }
                index = token_end;
                continue;
            }
            if self
                .line_comments
                .iter()
                .any(|prefix| bytes[index..].starts_with(prefix.as_bytes()))
            {
                tokens.push((CodeToken::Comment, &text[index..]));
                break;
            }
            if matches!(bytes[index], b'"' | b'\'') {
                let quote = bytes[index];
                let end = string_end(bytes, index + 1, quote);
                let token_end = if end < bytes.len() { end + 1 } else { end };
                tokens.push((CodeToken::String, &text[index..token_end]));
                index = token_end;
                continue;
            }
            if bytes[index].is_ascii_digit() {
                let start = index;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'.' | b'_'))
                {
                    index += 1;
                }
                tokens.push((CodeToken::Constant, &text[start..index]));
                continue;
            }
            if bytes[index].is_ascii_alphabetic() || bytes[index] == b'_' {
                let start = index;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
                {
                    index += 1;
                }
                let word = &text[start..index];
                let token = if is_keyword(word) {
                    CodeToken::Keyword
                } else if matches!(
                    word,
                    "true" | "false" | "null" | "None" | "nil" | "undefined"
                ) {
                    CodeToken::Constant
                } else {
                    CodeToken::Base
                };
                tokens.push((token, word));
                continue;
            }

            let start = index;
            index += 1;
            while index < bytes.len()
                && !bytes[index].is_ascii_alphanumeric()
                && !matches!(bytes[index], b'_' | b'"' | b'\'')
                && !self
                    .line_comments
                    .iter()
                    .any(|prefix| bytes[index..].starts_with(prefix.as_bytes()))
                && !self
                    .block_comment
                    .is_some_and(|(open, _)| bytes[index..].starts_with(open.as_bytes()))
            {
                index += 1;
            }
            tokens.push((CodeToken::Base, &text[start..index]));
        }
        tokens
    }
}

fn find_bytes(haystack: &[u8], start: usize, needle: &[u8]) -> Option<usize> {
    haystack
        .get(start..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|position| start + position)
}

fn string_end(bytes: &[u8], mut index: usize, quote: u8) -> usize {
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += 2;
        } else if bytes[index] == quote {
            return index;
        } else {
            index += 1;
        }
    }
    bytes.len()
}

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "as" | "async"
            | "await"
            | "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "def"
            | "do"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "fn"
            | "for"
            | "func"
            | "function"
            | "if"
            | "impl"
            | "import"
            | "in"
            | "interface"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "mut"
            | "new"
            | "package"
            | "pub"
            | "return"
            | "static"
            | "struct"
            | "switch"
            | "trait"
            | "try"
            | "type"
            | "use"
            | "var"
            | "where"
            | "while"
            | "yield"
    )
}

fn code_lines(content: &str, language: &str, theme: &Theme) -> Vec<Line<'static>> {
    let base = theme.pair(Role::MarkdownCode, Role::MarkdownCodeBg);
    if language.is_empty() {
        return content
            .lines()
            .map(|line| Line::styled(line.replace('\t', "    "), base))
            .collect();
    }
    let mut lexer = CodeLexer::new(language);
    content
        .lines()
        .map(|line| {
            let mut segments = Vec::new();
            for (token, text) in lexer.line(line) {
                let role = match token {
                    CodeToken::Base => Role::MarkdownCode,
                    CodeToken::Comment => Role::TextMuted,
                    CodeToken::String => Role::Success,
                    CodeToken::Keyword => Role::Accent,
                    CodeToken::Constant => Role::Warning,
                };
                segments.push(Span::styled(
                    text.replace('\t', "    "),
                    theme.pair(role, Role::MarkdownCodeBg),
                ));
            }
            Line::from(segments).style(base)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zen_scan_truncation_classifies_visible_items_identically() {
        let mut transcript = crate::transcript::Transcript::default();
        for turn in 0..4 {
            for event in [
                hl_core::AgentEvent::UserMessage(format!("prompt {turn}")),
                hl_core::AgentEvent::TextDelta(format!("first reply {turn}")),
                hl_core::AgentEvent::ToolCall(hl_core::ToolCall {
                    id: hl_core::ToolCallId::new(format!("tool {turn}")),
                    kind: hl_core::ToolKind::Execute,
                    title: format!("tool {turn}"),
                    status: hl_core::ToolStatus::Completed,
                    content: Vec::new(),
                }),
                hl_core::AgentEvent::TextDelta(format!("final reply {turn}")),
                hl_core::AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
            ] {
                transcript.apply(&event);
            }
        }
        let assistants = transcript
            .items
            .iter()
            .filter(|item| matches!(item, crate::transcript::Item::Assistant(_)))
            .count();
        assert!(assistants >= 8, "test needs multiple assistants per turn");
        let full = zen_intermediate_assistants(&transcript, 0);
        for start in [1, 3, 5, 8, 11] {
            let truncated = zen_intermediate_assistants(&transcript, start);
            for index in start..transcript.items.len() {
                assert_eq!(
                    full.contains(&index),
                    truncated.contains(&index),
                    "index {index} differs for start {start}"
                );
            }
        }
    }

    #[test]
    fn bounded_caches_evict_by_bytes() {
        let mut cache = HashMap::new();
        for index in 0..40 {
            cache.insert(index, (256 * 1024, cache_tick(), "x".repeat(256 * 1024)));
            trim_timed_cache(&mut cache);
        }
        let total: usize = cache.values().map(|(cost, _, _)| *cost).sum();
        assert!(total <= CACHE_MEMORY_LIMIT, "{total}");
        assert!(cache.len() < 40);
    }

    #[test]
    fn bounded_caches_keep_recently_used_entries() {
        let mut cache = HashMap::new();
        cache.insert("hot".to_owned(), (1, cache_tick(), ()));
        for index in 0..CACHE_ENTRIES + 16 {
            cache.get_mut("hot").unwrap().1 = cache_tick();
            cache.insert(index.to_string(), (1, cache_tick(), ()));
            trim_timed_cache(&mut cache);
        }
        assert!(cache.contains_key("hot"));
        assert!(cache.len() <= CACHE_ENTRIES);
    }

    fn rendered(text: &str, width: u16) -> Vec<String> {
        markdown(&State::default(), text, &Theme::dark(), width)
            .iter()
            .map(|(line, _)| line.to_string().trim_end().to_owned())
            .collect()
    }

    #[test]
    fn markdown_tables_render_as_grid_and_copy_their_source() {
        let reply = "| Tool | Speed | Notes |\n|:-----|------:|:------|\n| search | fast | parallel |\n| read | slow | careful |";
        let lines = rendered(reply, 80);
        assert!(lines.iter().any(|line| line.starts_with('┌')), "{lines:?}");
        assert!(
            lines
                .iter()
                .any(|line| line.contains("search") && line.contains("parallel")),
            "{lines:?}"
        );
        assert!(lines.iter().any(|line| line.starts_with('└')), "{lines:?}");
        let copies: Vec<Option<String>> = markdown(&State::default(), reply, &Theme::dark(), 80)
            .into_iter()
            .map(|(_, copy)| copy.map(|copy| copy.to_string()))
            .collect();
        assert!(
            copies.iter().any(|copy| copy.as_deref() == Some(reply)),
            "{copies:?}"
        );
    }

    #[test]
    fn markdown_tables_render_inline_math() {
        let lines = rendered("| Value |\n|---|\n| $e^x$ |", 30);
        assert!(lines.iter().any(|line| line.contains("eˣ")), "{lines:?}");
    }

    #[test]
    fn markdown_tables_keep_prices_display_math_and_breaks() {
        let lines = rendered(
            "| Price | Work |\n|---|---|\n| $5/$10 | $$x^2$$<br>done |",
            60,
        );
        assert!(
            lines.iter().any(|line| line.contains("$5/$10")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("x²") && line.contains("done")),
            "{lines:?}"
        );
    }

    #[test]
    fn markdown_tables_keep_footnote_references() {
        let lines = rendered(
            "| Value |\n|---|\n| measured[^method] |\n\n[^method]: Repeated terminal runs.",
            72,
        );
        assert!(
            lines.iter().any(|line| line.contains("measured[^method]")),
            "{lines:?}"
        );
    }

    #[test]
    fn markdown_footnote_tables_keep_their_label_first() {
        let lines = rendered(
            "Conclusion.\n\n[^data]:\n\n    | Col |\n    | --- |\n    | value |",
            72,
        );
        let label = lines
            .iter()
            .position(|line| line.contains("[data]"))
            .unwrap_or_else(|| panic!("{lines:?}"));
        let table = lines
            .iter()
            .position(|line| line.contains("value"))
            .unwrap_or_else(|| panic!("{lines:?}"));
        assert!(label < table, "{lines:?}");
    }

    #[test]
    fn markdown_footnotes_render_references_and_definitions() {
        let lines = rendered(
            "Research conclusion.[^method]\n\n[^method]: Measured against repeated terminal runs.",
            72,
        );
        assert!(
            lines.iter().any(|line| line.contains("[^method]")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("[method] Measured against repeated terminal runs.")),
            "{lines:?}"
        );
    }

    #[test]
    fn markdown_tables_keep_display_fractions_in_order() {
        let lines = rendered("| Value |\n|---|\n| $$\\frac{a+b}{c}$$ |", 60);
        assert!(
            lines.iter().any(|line| line.contains("(a+b)/c")),
            "{lines:?}"
        );
    }

    #[test]
    fn markdown_tables_copy_original_latex_delimiters() {
        let reply = "| Value |\n|---|\n| \\(α\\)";
        let copies: Vec<Option<String>> = markdown(&State::default(), reply, &Theme::dark(), 60)
            .into_iter()
            .map(|(_, copy)| copy.map(|copy| copy.to_string()))
            .collect();
        assert!(
            copies.iter().any(|copy| copy.as_deref() == Some(reply)),
            "{copies:?}"
        );
    }

    #[test]
    fn clipped_unicode_table_cells_keep_grid_padding() {
        let reply = "| Detail |
|---|
| 👨‍👩‍👧‍👦xxxxxxxxxxxxxxxxxxxx |";
        let lines = rendered(reply, 20);
        let grid: Vec<_> = lines
            .iter()
            .filter(|line| line.starts_with('┌') || line.starts_with('│') || line.starts_with('└'))
            .collect();
        assert!(grid.len() >= 3, "{lines:?}");
        assert!(
            grid.iter().all(|line| line.width() == grid[0].width()),
            "{lines:?}"
        );
    }

    #[test]
    fn long_literal_table_cell_tails_do_not_change_clipping() {
        let cell = format!("{}*é", "x".repeat(33));
        let reply = format!("| Detail |\n|---|\n| {cell} |");
        let lines = rendered(&reply, 40);
        let clipped = format!("{}…", "x".repeat(31));
        assert!(
            lines.iter().any(|line| line.contains(&clipped)),
            "{lines:?}"
        );
        let copies: Vec<_> = markdown(&State::default(), &reply, &Theme::dark(), 80)
            .into_iter()
            .map(|(_, copy)| copy.map(|copy| copy.to_string()))
            .collect();
        assert!(
            copies
                .iter()
                .any(|copy| copy.as_deref() == Some(reply.as_str())),
            "{copies:?}"
        );
    }

    #[test]
    fn table_entities_use_decoded_widths() {
        let cell = format!("{}  &nbsp;", "x".repeat(32));
        let reply = format!("| Detail | Value |\n|---|---|\n| {cell} | fits |");
        let lines = rendered(&reply, 80);
        assert!(lines.iter().any(|line| line.contains("fits")), "{lines:?}");
        assert!(!lines.iter().any(|line| line.contains('…')), "{lines:?}");
    }

    #[test]
    fn bare_carriage_returns_keep_table_rows_separate() {
        let reply = "| A | B | C |\n|---|---|---|\n| a |\r| b |";
        let lines = rendered(reply, 80);
        let rows = lines.iter().filter(|line| line.starts_with('│')).count();
        assert_eq!(rows, 3, "{lines:?}");
    }

    #[test]
    fn long_ascii_table_cells_keep_their_clipping_boundary() {
        let long = "x".repeat(100);
        let reply = format!("| Detail |\n|---|\n| {long} |");
        let lines = rendered(&reply, 40);
        let clipped = format!("{}…", "x".repeat(31));
        assert!(
            lines.iter().any(|line| line.contains(&clipped)),
            "{lines:?}"
        );
        let copies: Vec<Option<String>> = markdown(&State::default(), &reply, &Theme::dark(), 40)
            .into_iter()
            .map(|(_, copy)| copy.map(|copy| copy.to_string()))
            .collect();
        assert!(
            copies
                .iter()
                .any(|copy| copy.as_deref() == Some(reply.as_str())),
            "{copies:?}"
        );

        let exact = "x".repeat(32);
        let lines = rendered(&format!("| Detail |\n|---|\n| {exact} |"), 40);
        assert!(lines.iter().any(|line| line.contains(&exact)), "{lines:?}");
        assert!(!lines.iter().any(|line| line.contains('…')), "{lines:?}");

        let spaced = format!("{} y", "x".repeat(31));
        let lines = rendered(&format!("| Detail |\n|---|\n| {spaced} |"), 40);
        assert!(
            lines.iter().any(|line| line.contains(&clipped)),
            "{lines:?}"
        );
    }

    #[test]
    fn markdown_tables_shrink_to_narrow_panes() {
        let reply = "| Tool | Speed | Notes |\n|:-----|------:|:------|\n| search | fast | parallel across accounts |\n| read | slow | careful sequential scan |";
        let lines = rendered(reply, 30);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("search") && line.contains('…')),
            "{lines:?}"
        );
        assert!(lines.iter().all(|line| line.width() <= 30), "{lines:?}");
    }

    #[test]
    fn streamed_tables_match_full_markdown_rendering() {
        let text = "before\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\nafter";
        let state = State::default();
        let transcript = Transcript::default();
        let theme = Theme::dark();
        let rows = |rows: &[Row]| {
            rows.iter()
                .map(|row| (row.line.to_string(), row.copy.as_deref().map(str::to_owned)))
                .collect::<Vec<_>>()
        };
        for end in 1..=text.len() {
            if !text.is_char_boundary(end) {
                continue;
            }
            let prefix = &text[..end];
            assert_eq!(
                rows(&markdown_rows(
                    &state,
                    &transcript,
                    0,
                    prefix,
                    &theme,
                    80,
                    false
                )),
                rows(&markdown_item_rows(&State::default(), prefix, &theme, 80)),
                "prefix {end}"
            );
        }
    }

    #[test]
    fn streamed_rich_markdown_matches_full_rendering() {
        let text = "## Heading\n\nA paragraph with **bold** text.\n\n```rust\nfn main() {}\n```\n\n- one\n- two\n\n> quote\ncontinuation\n\nfinal paragraph";
        let state = State::default();
        let transcript = Transcript::default();
        let theme = Theme::dark();
        let rows = |rows: &[Row]| {
            rows.iter()
                .map(|row| (row.line.to_string(), row.copy.as_deref().map(str::to_owned)))
                .collect::<Vec<_>>()
        };
        for end in 1..=text.len() {
            if !text.is_char_boundary(end) {
                continue;
            }
            let prefix = &text[..end];
            assert_eq!(
                rows(&markdown_rows(
                    &state,
                    &transcript,
                    0,
                    prefix,
                    &theme,
                    80,
                    false
                )),
                rows(&markdown_item_rows(&State::default(), prefix, &theme, 80)),
                "prefix {end}"
            );
        }
    }

    #[test]
    fn streamed_inline_math_after_a_heading_matches_full_rendering() {
        let text = "## Heading\n\\(x - 1\\) continues\n\nafter";
        let state = State::default();
        let transcript = Transcript::default();
        let theme = Theme::dark();
        let rows = |rows: &[Row]| {
            rows.iter()
                .map(|row| (row.line.to_string(), row.copy.as_deref().map(str::to_owned)))
                .collect::<Vec<_>>()
        };
        for end in 1..=text.len() {
            let prefix = &text[..end];
            assert_eq!(
                rows(&markdown_rows(
                    &state,
                    &transcript,
                    0,
                    prefix,
                    &theme,
                    80,
                    false
                )),
                rows(&markdown_item_rows(&State::default(), prefix, &theme, 80)),
                "prefix {end}"
            );
        }
    }

    #[test]
    fn streamed_bracket_math_matches_full_rendering() {
        let text = "before\n\n\\[\n- x + y\n\\]\n\nafter";
        let state = State::default();
        let transcript = Transcript::default();
        let theme = Theme::dark();
        let rows = |rows: &[Row]| {
            rows.iter()
                .map(|row| (row.line.to_string(), row.copy.as_deref().map(str::to_owned)))
                .collect::<Vec<_>>()
        };
        for end in 1..=text.len() {
            let prefix = &text[..end];
            assert_eq!(
                rows(&markdown_rows(
                    &state,
                    &transcript,
                    0,
                    prefix,
                    &theme,
                    80,
                    false
                )),
                rows(&markdown_item_rows(&State::default(), prefix, &theme, 80)),
                "prefix {end}"
            );
        }
    }

    #[test]
    fn trailing_blank_lines_do_not_stabilize_open_blocks() {
        for text in ["```rust\nfn main() {}\n\n", "1. one\n\n"] {
            assert_eq!(
                scan_markdown_blocks(text).map(|(_, stable)| stable),
                Some(0)
            );
        }
    }

    #[test]
    fn html_ending_at_a_newline_does_not_leave_an_eof_blank() {
        let rows = markdown_item_rows(&State::default(), "<div>\n", &Theme::dark(), 80);
        assert_eq!(rows.len(), 1, "{rows:?}");
    }

    #[test]
    fn streamed_html_before_a_paragraph_matches_full_rendering() {
        let text = "<div>\nhtml\n</div>\n\npara";
        let state = State::default();
        let transcript = Transcript::default();
        let theme = Theme::dark();
        let rows = |rows: &[Row]| {
            rows.iter()
                .map(|row| row.line.to_string())
                .collect::<Vec<_>>()
        };
        for end in 1..=text.len() {
            let prefix = &text[..end];
            assert_eq!(
                rows(&markdown_rows(
                    &state,
                    &transcript,
                    0,
                    prefix,
                    &theme,
                    80,
                    false
                )),
                rows(&markdown_item_rows(&State::default(), prefix, &theme, 80)),
                "prefix {end}: {prefix:?}"
            );
        }
    }

    #[test]
    fn streamed_markdown_prefixes_match_full_rendering() {
        let samples = [
            "## Heading\n\npara",
            "hello world\n\nnext",
            "```rust\nfn main() {}\n```\n\nnext",
            "```mermaid\nflowchart LR\nA --> B\n```\n\nnext",
            "inline $e^{x}$ math\n\nnext",
            "$$\n\\frac{a}{b}\n$$\n\nnext",
            "- one\n- two\n\nnext",
            "> quote\n\nnext",
            "| a | b |\n|---|---|\n| 1 | 2 |\n\nnext",
            "foot[^a]\n\n[^a]: note\n\nnext",
        ];
        for text in samples {
            let state = State::default();
            let transcript = Transcript::default();
            let theme = Theme::dark();
            let rows = |rows: &[Row]| {
                rows.iter()
                    .map(|row| (row.line.to_string(), row.copy.as_deref().map(str::to_owned)))
                    .collect::<Vec<_>>()
            };
            for end in 1..=text.len() {
                if !text.is_char_boundary(end) {
                    continue;
                }
                let prefix = &text[..end];
                assert_eq!(
                    rows(&markdown_rows(
                        &state,
                        &transcript,
                        0,
                        prefix,
                        &theme,
                        80,
                        false
                    )),
                    rows(&markdown_item_rows(&State::default(), prefix, &theme, 80)),
                    "{text:?} prefix {end}: {prefix:?}"
                );
            }
        }
    }

    #[test]
    fn cached_blocks_match_full_markdown_rendering() {
        let text = "## Heading\n\nInline math: $e^{x}$.\n\n$$\\frac{a}{b}$$\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n```mermaid\nflowchart LR\nA --> B\n```\n\nfinal paragraph";
        let state = State::default();
        let theme = Theme::dark();
        let direct = markdown_item_rows(&state, text, &theme, 80);
        let blocked = markdown_block_rows(&state, text, &theme, 80);
        let rows = |rows: &[Row]| {
            rows.iter()
                .map(|row| (row.line.to_string(), row.copy.as_deref().map(str::to_owned)))
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(&blocked), rows(&direct));
    }

    #[test]
    fn html_blocks_stay_atomic() {
        assert_eq!(
            safe_markdown_blocks("<pre>\n$$a/b$$\n\nmore\n</pre>\n\nafter")
                .map(|blocks| blocks.len()),
            Some(2)
        );
    }

    #[test]
    fn reference_links_disable_block_splitting() {
        for text in [
            "[site][docs]\n\n[docs]: https://example.com\n",
            "[site][docs]\n\n> [docs]: https://example.com\n",
            "[site][docs]\n\n- [docs]: https://example.com\n",
        ] {
            assert_eq!(safe_markdown_blocks(text), None);
        }
    }

    #[test]
    fn shorter_fence_does_not_close_a_longer_fence() {
        let text = "````text\nbefore\n\n```\nstill code\n````";
        assert_eq!(
            safe_markdown_blocks(text).map(|blocks| blocks.len()),
            Some(1)
        );
    }

    #[test]
    fn repeated_cached_blocks_have_distinct_copy_identities() {
        let block = "```mermaid\nflowchart LR\nA --> B\n```";
        let text = format!("{block}\n\n{block}");
        let rows = markdown_block_rows(&State::default(), &text, &Theme::dark(), 80);
        let copies: Vec<Arc<str>> = rows.iter().filter_map(|row| row.copy.clone()).collect();
        let first = copies.first().expect("mermaid rows copy their source");
        assert!(
            copies
                .iter()
                .any(|copy| !Arc::ptr_eq(copy, first) && copy.as_ref() == first.as_ref())
        );
    }

    #[test]
    fn code_fence_info_extracts_explicit_and_filename_titles() {
        assert_eq!(
            split_code_fence_info("rust title=src/main.rs"),
            ("rust".to_owned(), Some("src/main.rs".to_owned()))
        );
        assert_eq!(
            split_code_fence_info("rust title=\"\" src/lib.rs"),
            ("rust".to_owned(), Some("src/lib.rs".to_owned()))
        );
        assert_eq!(
            split_code_fence_info("rust file='examples/demo.rs'"),
            ("rust".to_owned(), Some("examples/demo.rs".to_owned()))
        );
        assert_eq!(
            split_code_fence_info("rust title=\"src/debug output.rs\""),
            ("rust".to_owned(), Some("src/debug output.rs".to_owned()))
        );
        assert_eq!(
            split_code_fence_info("src/main.rs"),
            ("src/main.rs".to_owned(), Some("src/main.rs".to_owned()))
        );
        assert_eq!(
            split_code_fence_info("rust ./src/main.rs"),
            ("rust".to_owned(), Some("./src/main.rs".to_owned()))
        );
        assert_eq!(
            split_code_fence_info("yaml .github/workflows/ci.yml"),
            (
                "yaml".to_owned(),
                Some(".github/workflows/ci.yml".to_owned())
            )
        );
        assert_eq!(
            split_code_fence_info("text .eslintrc.json"),
            ("text".to_owned(), Some(".eslintrc.json".to_owned()))
        );
        assert_eq!(
            split_code_fence_info("text v1.2"),
            ("text".to_owned(), None)
        );
        assert_eq!(split_code_fence_info("rust"), ("rust".to_owned(), None));
    }

    #[test]
    fn fenced_code_filename_renders_a_muted_heading() {
        let rows = markdown_item_rows(
            &State::default(),
            "```rust src/main.rs\nfn main() {}\n```",
            &Theme::dark(),
            80,
        );
        let rendered: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
        assert_eq!(rendered.first().map(String::as_str), Some("── src/main.rs"));
        assert_eq!(
            rows[0].line.spans[0].style,
            Theme::dark().pair(Role::TextMuted, Role::MarkdownCodeBg)
        );
    }

    #[test]
    fn lightweight_code_highlighting_marks_common_tokens() {
        let theme = Theme::dark();
        let lines = code_lines(
            "fn main() {\n    // compute\n    let text = \"value\";\n    let count = 42;\n}",
            "rust",
            &theme,
        );
        assert_eq!(
            lines[0].spans[0].style,
            theme.pair(Role::Accent, Role::MarkdownCodeBg)
        );
        assert!(lines[1].spans.iter().any(|span| {
            span.style == theme.pair(Role::TextMuted, Role::MarkdownCodeBg)
                && span.content.contains("// compute")
        }));
        assert!(lines[2].spans.iter().any(|span| {
            span.style == theme.pair(Role::Success, Role::MarkdownCodeBg)
                && span.content.contains("\"value\"")
        }));
        assert!(lines[3].spans.iter().any(|span| {
            span.style == theme.pair(Role::Warning, Role::MarkdownCodeBg)
                && span.content.contains("42")
        }));
    }

    #[test]
    fn multiline_comments_preserve_their_closing_delimiter() {
        let lines = code_lines("/* start\nmiddle\nend */ after", "rust", &Theme::dark());
        let rendered = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        assert_eq!(rendered, ["/* start", "middle", "end */ after"]);
    }

    #[test]
    fn streamed_display_math_matches_full_markdown_rendering() {
        let text = "before\n\n$$a/b$$\n\nafter";
        let state = State::default();
        let transcript = Transcript::default();
        let theme = Theme::dark();
        let rows = |rows: &[Row]| {
            rows.iter()
                .map(|row| (row.line.to_string(), row.copy.as_deref().map(str::to_owned)))
                .collect::<Vec<_>>()
        };
        for end in 1..=text.len() {
            if !text.is_char_boundary(end) {
                continue;
            }
            let prefix = &text[..end];
            assert_eq!(
                rows(&markdown_rows(
                    &state,
                    &transcript,
                    0,
                    prefix,
                    &theme,
                    80,
                    false
                )),
                rows(&markdown_item_rows(&State::default(), prefix, &theme, 80)),
                "prefix {end}"
            );
        }
    }

    #[test]
    fn long_streaming_markdown_lags_but_finished_blocks_render_fully() {
        let state = State::default();
        let transcript = Transcript::default();
        let theme = Theme::dark();
        let text = "a".repeat(STREAMING_MARKDOWN_LAG_BYTES + 76);
        markdown_rows(&state, &transcript, 0, &text, &theme, 80, true);
        let appended = format!("{text}marker");
        let lagged = markdown_rows(&state, &transcript, 0, &appended, &theme, 80, true);
        assert!(
            !lagged
                .iter()
                .any(|row| row.line.to_string().contains("marker"))
        );
        let finished = markdown_rows(&state, &transcript, 0, &appended, &theme, 80, false);
        assert!(
            finished
                .iter()
                .any(|row| row.line.to_string().contains("marker"))
        );
    }

    #[test]
    fn partial_blank_lines_do_not_split_streamed_markdown() {
        let state = State::default();
        let transcript = Transcript::default();
        let theme = Theme::dark();
        markdown_rows(&state, &transcript, 0, "alpha\n ", &theme, 80, false);
        let text = "alpha\n beta";
        let rows = |rows: &[Row]| {
            rows.iter()
                .map(|row| row.line.to_string().trim_end().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rows(&markdown_rows(
                &state,
                &transcript,
                0,
                text,
                &theme,
                80,
                false
            )),
            rows(&markdown_item_rows(&State::default(), text, &theme, 80))
        );
    }

    #[test]
    fn markdown_cache_counts_rendered_row_memory() {
        let state = State::default();
        let transcript = Transcript::default();
        let theme = Theme::dark();
        let text = (0..100)
            .map(|index| format!("line {index} with **bold** text"))
            .collect::<Vec<_>>()
            .join("\n");
        markdown_rows(&state, &transcript, 0, &text, &theme, 80, false);

        assert!(state.markdown_cache.borrow().bytes > text.len());
    }

    #[test]
    fn markdown_cache_rejects_entries_over_the_byte_limit() {
        let mut cache = crate::transcript::MarkdownCache::default();
        cache.insert(
            (0, 0),
            crate::transcript::MarkdownEntry {
                theme: Theme::dark(),
                width: 80,
                source: Arc::from("x".repeat(5 * 1024 * 1024)),
                rows: Arc::new(Vec::new()),
                stable_len: 0,
                stable_rows: 0,
            },
        );

        assert!(cache.entries.is_empty());
        assert_eq!(cache.bytes, 0);
    }

    #[test]
    fn markdown_cache_evicts_by_source_bytes() {
        let mut cache = crate::transcript::MarkdownCache::default();
        for index in 0..20 {
            cache.insert(
                (0, index),
                crate::transcript::MarkdownEntry {
                    theme: Theme::dark(),
                    width: 80,
                    source: Arc::from("x".repeat(300_000)),
                    rows: Arc::new(Vec::new()),
                    stable_len: 0,
                    stable_rows: 0,
                },
            );
        }
        assert!(cache.bytes <= crate::transcript::MarkdownCache::BYTE_LIMIT);
        assert!(cache.entries.len() < 20);
    }

    #[test]
    fn markdown_item_cache_stays_bounded() {
        let state = State::default();
        let transcript = Transcript::default();
        let theme = Theme::dark();
        for index in 0..300 {
            markdown_rows(&state, &transcript, index, "plain reply", &theme, 80, false);
        }
        assert_eq!(state.markdown_cache.borrow().entries.len(), 256);
    }

    #[test]
    fn rendered_math_and_diagrams_copy_as_their_source() {
        let reply =
            "See $e^{x}$ here.\n\n$$\\frac{a}{b}$$\n\n```mermaid\nflowchart LR\nA --> B\n```";
        let copies: Vec<Option<String>> = markdown(&State::default(), reply, &Theme::dark(), 80)
            .into_iter()
            .map(|(_, copy)| copy.map(|copy| copy.to_string()))
            .collect();
        assert_eq!(copies[0].as_deref(), Some("See $e^{x}$ here."));
        assert_eq!(copies[1].as_deref(), Some("$$\\frac{a}{b}$$"));
        let multiline = markdown(
            &State::default(),
            "$$\n\\frac{a}{b}\n$$",
            &Theme::dark(),
            80,
        );
        assert_eq!(multiline[0].1.as_deref(), Some("$$\n\\frac{a}{b}\n$$"));
        assert_eq!(copies[2], copies[1]);
        assert_eq!(copies[3], copies[1]);
        assert_eq!(
            copies[4].as_deref(),
            Some("```mermaid\nflowchart LR\nA --> B\n```")
        );
        assert!(
            markdown(&State::default(), "plain words", &Theme::dark(), 80)[0]
                .1
                .is_none()
        );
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
