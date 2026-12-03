use ratatui::buffer::CellWidth;
use std::collections::{HashMap, HashSet};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const SHAPES: [(&str, &str); 8] = [
    ("((", "))"),
    ("([", "])"),
    ("[[", "]]"),
    ("[(", ")]"),
    ("{{", "}}"),
    ("[", "]"),
    ("(", ")"),
    ("{", "}"),
];
const STYLING: [&str; 5] = ["classDef ", "class ", "style ", "linkStyle ", "click "];
pub(super) const MAX_SOURCE_LEN: usize = 32 * 1024;
const MAX_LINES: usize = 500;
const MAX_NODES: usize = 200;
const MAX_EDGES: usize = 400;

pub(super) fn render(source: &str, width: usize) -> Option<Vec<String>> {
    let kind = source
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    if kind == "sequenceDiagram" {
        sequence(source, width)
    } else if kind == "pie" || kind.starts_with("pie ") {
        pie(source, width)
    } else if kind == "mindmap" {
        mindmap(source, width)
    } else if matches!(
        kind,
        "xychart" | "xychart-beta" | "xychart horizontal" | "xychart-beta horizontal"
    ) {
        xychart(source, width)
    } else if matches!(kind, "stateDiagram" | "stateDiagram-v2") {
        state(source).and_then(|source| flowchart(&source, width))
    } else {
        flowchart(source, width)
    }
}

fn state(source: &str) -> Option<String> {
    if source.contains("__hl_start") || source.contains("__hl_end") {
        return None;
    }
    let lines: Vec<_> = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("%%"))
        .collect();
    let uses_start = lines.iter().any(|line| {
        line.split_once("-->")
            .is_some_and(|(from, _)| from.trim() == "[*]")
    });
    let uses_end = lines.iter().any(|line| {
        line.split_once("-->")
            .is_some_and(|(_, to)| to.split(':').next().is_some_and(|to| to.trim() == "[*]"))
    });
    let mut flowchart = "flowchart LR\n".to_owned();
    if uses_start {
        flowchart.push_str("__hl_start[*]\n");
    }
    if uses_end {
        flowchart.push_str("__hl_end[*]\n");
    }
    let mut transitions = 0;
    let mut descriptions = HashSet::new();
    for line in lines {
        if matches!(line, "stateDiagram" | "stateDiagram-v2") {
            continue;
        }
        if line.contains(['{', '}']) || line.contains("<<") {
            return None;
        }
        if let Some(rest) = line.strip_prefix("state ") {
            if let Some((label, id)) = rest
                .strip_prefix('"')
                .and_then(|rest| rest.split_once("\" as "))
            {
                flowchart.push_str(&format!("{}[{}]\n", id.trim(), label.trim()));
            } else if let Some((id, label)) = rest.split_once(" as ") {
                flowchart.push_str(&format!("{}[{}]\n", id.trim(), label.trim()));
            } else {
                flowchart.push_str(&format!("{}\n", rest.trim()));
            }
            continue;
        }
        let Some((from, rest)) = line.split_once("-->") else {
            if line.starts_with("accTitle:") || line.starts_with("accDescr:") {
                continue;
            }
            if let Some((id, label)) = line.split_once(':')
                && !id.trim().is_empty()
                && !label.trim().is_empty()
            {
                if !descriptions.insert(id.trim()) {
                    return None;
                }
                flowchart.push_str(&format!("{}[{}]\n", id.trim(), label.trim()));
                continue;
            }
            if line.split_whitespace().next().is_some_and(|keyword| {
                matches!(
                    keyword,
                    "direction" | "note" | "end" | "choice" | "fork" | "join"
                )
            }) {
                return None;
            }
            if line.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
                flowchart.push_str(line);
                flowchart.push('\n');
            }
            continue;
        };
        let endpoint = |endpoint: &str, start: bool| {
            let endpoint = endpoint.trim();
            if endpoint == "[*]" {
                if start { "__hl_start" } else { "__hl_end" }.to_owned()
            } else {
                endpoint.to_owned()
            }
        };
        let (to, label) = rest
            .split_once(':')
            .map_or((rest.trim(), ""), |(to, label)| (to.trim(), label.trim()));
        let from = endpoint(from, true);
        let to = endpoint(to, false);
        if label.is_empty() {
            flowchart.push_str(&format!("{from} --> {to}\n"));
        } else {
            flowchart.push_str(&format!("{from} -- {label} --> {to}\n"));
        }
        transitions += 1;
    }
    (transitions > 0).then_some(flowchart)
}

fn terminal_width(text: &str) -> usize {
    usize::from(text.cell_width())
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Cell {
    Empty,
    Char(char),
    Text(String),
    Continuation,
}

struct Canvas {
    cells: Vec<Cell>,
}

impl Canvas {
    fn new(width: usize) -> Self {
        Self {
            cells: vec![Cell::Empty; width],
        }
    }

    fn clear(&mut self, start: usize, end: usize) {
        let mut start = start.min(self.cells.len());
        let mut end = end.min(self.cells.len());
        while start > 0
            && start < self.cells.len()
            && matches!(self.cells[start], Cell::Continuation)
        {
            start -= 1;
        }
        while end < self.cells.len() && matches!(self.cells[end], Cell::Continuation) {
            end += 1;
        }
        while start < end {
            let width = match &self.cells[start] {
                Cell::Char(ch) => terminal_width(ch.encode_utf8(&mut [0; 4])).max(1),
                Cell::Text(text) => terminal_width(text).max(1),
                Cell::Empty | Cell::Continuation => 1,
            };
            for cell in &mut self.cells[start..end.min(start + width)] {
                *cell = Cell::Empty;
            }
            start += width;
        }
    }

    fn put_text(&mut self, start: usize, text: &str) {
        let mut at = start;
        for grapheme in text.graphemes(true) {
            let width = terminal_width(grapheme);
            if width == 0 {
                continue;
            }
            let end = at.saturating_add(width);
            self.clear(at, end);
            if end <= self.cells.len() {
                self.cells[at] = match grapheme.chars().next() {
                    Some(ch) if grapheme.len() == ch.len_utf8() => Cell::Char(ch),
                    _ => Cell::Text(grapheme.to_owned()),
                };
                for cell in &mut self.cells[at + 1..end] {
                    *cell = Cell::Continuation;
                }
            }
            at = end;
        }
    }

    fn render(&self) -> String {
        let mut row = String::new();
        for cell in &self.cells {
            match cell {
                Cell::Empty => row.push(' '),
                Cell::Char(ch) => row.push(*ch),
                Cell::Text(text) => row.push_str(text),
                Cell::Continuation => {}
            }
        }
        row.trim_end().to_owned()
    }
}

fn fit_text(text: &str, width: usize) -> String {
    let mut fitted = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        let cell = terminal_width(grapheme);
        if used + cell > width {
            break;
        }
        fitted.push_str(grapheme);
        used += cell;
    }
    fitted
}

fn pie(source: &str, width: usize) -> Option<Vec<String>> {
    if source.len() > MAX_SOURCE_LEN || source.lines().count() > MAX_LINES {
        return None;
    }
    let mut lines = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("%%"));
    let first = lines.next()?;
    let mut rest = first.strip_prefix("pie")?.trim_start();
    let mut show_data = false;
    if let Some(after) = rest.strip_prefix("showData")
        && (after.is_empty() || after.starts_with(char::is_whitespace))
    {
        show_data = true;
        rest = after.trim_start();
    }
    let mut title = rest
        .strip_prefix("title")
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned);
    if title
        .as_deref()
        .is_some_and(|title| title.chars().any(char::is_control))
    {
        return None;
    }
    if !rest.is_empty() && title.is_none() && !show_data {
        return None;
    }
    let mut entries = Vec::new();
    for line in lines {
        if line == "showData" {
            show_data = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("title") {
            let rest = rest.trim();
            if title.is_some() || rest.is_empty() || rest.chars().any(char::is_control) {
                return None;
            }
            title = Some(rest.to_owned());
            continue;
        }
        let (label, value) = if let Some(quoted) = line.strip_prefix('"') {
            let end = quoted.find('"')?;
            let label = &quoted[..end];
            let value = quoted[end + 1..].trim_start().strip_prefix(':')?;
            (label, value)
        } else {
            line.split_once(':')?
        };
        let label = clean(label.trim())?;
        let value = value.trim();
        let amount: f64 = value.parse().ok()?;
        if !amount.is_finite() || amount < 0.0 || entries.len() >= MAX_NODES {
            return None;
        }
        entries.push((label, value.to_owned(), amount));
    }
    let total: f64 = entries.iter().map(|(_, _, amount)| amount).sum();
    let largest = entries
        .iter()
        .map(|(_, _, amount)| *amount)
        .fold(0.0, f64::max);
    if entries.is_empty() || total <= 0.0 {
        return None;
    }
    let label_width = entries
        .iter()
        .map(|(label, _, _)| terminal_width(label))
        .max()?
        .min(24);
    let percent_width = if show_data {
        entries
            .iter()
            .map(|(_, value, amount)| value.len() + 11 + usize::from(*amount < 10.0))
            .max()?
    } else {
        6
    };
    let bar_width = width
        .saturating_sub(label_width + percent_width + 3)
        .min(40);
    if bar_width < 6 {
        return None;
    }
    let mut rows = Vec::new();
    if let Some(title) = title {
        rows.push(fit_text(&title, width));
    }
    for (label, value, amount) in entries {
        let label = fit_text(label, label_width);
        let padding = " ".repeat(label_width - terminal_width(&label));
        let filled = ((amount / largest) * bar_width as f64).round() as usize;
        let filled = if amount > 0.0 { filled.max(1) } else { 0 };
        let bar = format!("{}{}", "█".repeat(filled), "░".repeat(bar_width - filled));
        let percent = amount / total * 100.0;
        let data = if show_data {
            format!("{value} ({percent:.1}%)")
        } else {
            format!("{percent:.1}%")
        };
        rows.push(format!("{label}{padding} {bar} {data}"));
    }
    Some(rows)
}

#[derive(Clone, Debug)]
enum XAxis {
    Categories(Vec<String>),
    Range(f64, f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeriesKind {
    Bar,
    Line,
}

#[derive(Clone, Debug)]
struct Series {
    kind: SeriesKind,
    name: Option<String>,
    values: Vec<f64>,
}

fn split_list(text: &str) -> Option<Vec<&str>> {
    let inner = text.trim().strip_prefix('[')?.strip_suffix(']')?;
    let mut items = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    for (index, ch) in inner.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            ',' if !quoted => {
                items.push(inner[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    if quoted {
        return None;
    }
    items.push(inner[start..].trim());
    Some(items)
}

fn unquote(text: &str) -> Option<&str> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('"') {
        rest.strip_suffix('"')
    } else {
        Some(text)
    }
    .filter(|text| !text.is_empty() && !text.chars().any(char::is_control))
}

fn axis_title(rest: &str) -> (Option<String>, &str) {
    let rest = rest.trim_start();
    if let Some(quoted) = rest.strip_prefix('"')
        && let Some(end) = quoted.find('"')
    {
        return (
            unquote(&quoted[..end]).map(str::to_owned),
            quoted[end + 1..].trim_start(),
        );
    }
    if rest.starts_with('[')
        || rest.starts_with(['-', '+', '.'])
        || rest
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_digit())
        || rest.is_empty()
    {
        return (None, rest);
    }
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    (
        unquote(&rest[..end]).map(str::to_owned),
        rest[end..].trim_start(),
    )
}

fn number(text: &str) -> Option<f64> {
    let value: f64 = text.trim().parse().ok()?;
    value.is_finite().then_some(value)
}

fn range(text: &str) -> Option<(f64, f64)> {
    let (start, end) = text.split_once("-->")?;
    let (start, end) = (number(start)?, number(end)?);
    (start < end).then_some((start, end))
}

fn values(text: &str) -> Option<Vec<f64>> {
    split_list(text)?.into_iter().map(number).collect()
}

fn parse_series(line: &str, kind: SeriesKind) -> Option<Series> {
    let rest = line
        .strip_prefix(match kind {
            SeriesKind::Bar => "bar",
            SeriesKind::Line => "line",
        })?
        .trim_start();
    let (name, rest) = axis_title(rest);
    let values = values(rest)?;
    (!values.is_empty()).then_some(Series { kind, name, values })
}

fn compact_number(value: f64) -> String {
    if value == 0.0 {
        return "0".into();
    }
    let magnitude = value.abs();
    if magnitude >= 1_000_000.0 || magnitude < 0.01 {
        format!("{value:.1e}")
    } else if magnitude >= 100.0 {
        format!("{value:.0}")
    } else {
        let mut text = format!("{value:.2}");
        while text.contains('.') && text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
        text
    }
}

fn xychart_horizontal(
    title: Option<String>,
    axis_titles: (Option<String>, Option<String>),
    series: &[Series],
    labels: &[String],
    range: (f64, f64),
    width: usize,
) -> Option<Vec<String>> {
    let ((x_title, y_title), (y_min, y_max)) = (axis_titles, range);
    let count = labels.len();
    let bar_count = series
        .iter()
        .filter(|plot| plot.kind == SeriesKind::Bar)
        .count();
    let stride = bar_count.max(1);
    let chart_rows = count.checked_mul(stride)?;
    if chart_rows == 0 || chart_rows > 24 {
        return None;
    }
    let label_width = labels
        .iter()
        .map(|label| terminal_width(label))
        .max()?
        .clamp(1, 12);
    let axis_x = label_width + 1;
    let plot_width = width.saturating_sub(axis_x + 2);
    if plot_width < 12 {
        return None;
    }
    let plot_left = axis_x + 1;
    let plot_right = plot_left + plot_width - 1;
    let position = |value: f64| {
        let ratio = (value - y_min) / (y_max - y_min);
        plot_left as f64 + ratio * (plot_width - 1) as f64
    };
    let tick = |fraction: f64, value: f64| {
        let text = fit_text(&compact_number(value), 7);
        let text_width = terminal_width(&text);
        let center = plot_left + (fraction * (plot_width - 1) as f64).round() as usize;
        let start = if fraction == 0.0 {
            plot_left
        } else if fraction == 1.0 {
            plot_right + 1 - text_width
        } else {
            center.saturating_sub(text_width / 2)
        }
        .clamp(plot_left, plot_right + 1 - text_width.min(plot_width));
        (start, start + text_width, text)
    };
    let lower_tick = tick(0.0, y_min);
    let upper_tick = tick(1.0, y_max);
    let middle_tick = tick(0.5, (y_min + y_max) / 2.0);
    let endpoints_touch = lower_tick.1 >= upper_tick.0;
    let tick_rows = if endpoints_touch { 2 } else { 1 };
    let mut canvases: Vec<Canvas> = (0..chart_rows + 1 + tick_rows)
        .map(|_| Canvas::new(width))
        .collect();
    for canvas in canvases.iter_mut().take(chart_rows) {
        canvas.put_text(axis_x, "│");
    }
    canvases[chart_rows].put_text(axis_x, "└");
    for x in plot_left..=plot_right {
        canvases[chart_rows].put_text(x, "─");
    }
    for (index, label) in labels.iter().enumerate() {
        let fitted = fit_text(label, label_width);
        canvases[index * stride].put_text(label_width - terminal_width(&fitted), &fitted);
    }
    let mut line_markers = Vec::new();
    for series_kind in [SeriesKind::Bar, SeriesKind::Line] {
        let mut bar_ordinal = 0;
        for (series_index, plot) in series
            .iter()
            .enumerate()
            .filter(|(_, plot)| plot.kind == series_kind)
        {
            match plot.kind {
                SeriesKind::Bar => {
                    let mark = ["█", "▓", "▒", "░"][series_index % 4];
                    let zero = position(0.0)
                        .round()
                        .clamp(plot_left as f64, plot_right as f64)
                        as usize;
                    for (index, value) in plot.values.iter().enumerate() {
                        let row = index * stride + bar_ordinal;
                        let end = position(*value)
                            .round()
                            .clamp(plot_left as f64, plot_right as f64)
                            as usize;
                        for x in zero.min(end)..=zero.max(end) {
                            canvases[row].put_text(x, mark);
                        }
                    }
                    bar_ordinal += 1;
                }
                SeriesKind::Line => {
                    let mark = ["•", "○", "◆", "×"][series_index % 4];
                    let center = (stride - 1) as f64 / 2.0;
                    let points: Vec<_> = plot
                        .values
                        .iter()
                        .enumerate()
                        .map(|(index, value)| {
                            (
                                position(*value),
                                index as f64 * stride as f64 + center,
                                *value,
                            )
                        })
                        .collect();
                    for window in points.windows(2) {
                        let [(x1, y1, _), (x2, y2, _)] = window else {
                            continue;
                        };
                        let (mut dx, mut dy) = (x2 - x1, y2 - y1);
                        let (mut x1, mut y1) = (*x1, *y1);
                        let (mut start, mut end) = (0.0f64, 1.0f64);
                        if dx != 0.0 {
                            let left = (plot_left as f64 - x1) / dx;
                            let right = (plot_right as f64 - x1) / dx;
                            start = start.max(left.min(right));
                            end = end.min(left.max(right));
                        } else if !(plot_left..=plot_right).contains(&(x1.round() as usize)) {
                            continue;
                        }
                        if start > end {
                            continue;
                        }
                        x1 += dx * start;
                        y1 += dy * start;
                        dx *= end - start;
                        dy *= end - start;
                        let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as usize;
                        for step in 0..=steps {
                            let fraction = step as f64 / steps as f64;
                            let x = x1 + dx * fraction;
                            let y = y1 + dy * fraction;
                            if x >= plot_left as f64 - 1e-9
                                && x <= plot_right as f64 + 1e-9
                                && y >= -1e-9
                                && y <= (chart_rows - 1) as f64 + 1e-9
                            {
                                let x =
                                    x.clamp(plot_left as f64, plot_right as f64).round() as usize;
                                let y = y.clamp(0.0, (chart_rows - 1) as f64).round() as usize;
                                canvases[y].put_text(x, "·");
                            }
                        }
                    }
                    for (x, y, value) in points {
                        if (y_min..=y_max).contains(&value) {
                            line_markers.push((y.round() as usize, x.round() as usize, mark));
                        }
                    }
                }
            }
        }
    }
    for (row, column, mark) in line_markers {
        canvases[row].put_text(column, mark);
    }
    if endpoints_touch {
        canvases[chart_rows + 1].put_text(lower_tick.0, &lower_tick.2);
        canvases[chart_rows + 2].put_text(upper_tick.0, &upper_tick.2);
    } else {
        canvases[chart_rows + 1].put_text(lower_tick.0, &lower_tick.2);
        canvases[chart_rows + 1].put_text(upper_tick.0, &upper_tick.2);
        let separate =
            |left: (usize, usize), right: (usize, usize)| left.1 < right.0 || right.1 < left.0;
        if separate((middle_tick.0, middle_tick.1), (lower_tick.0, lower_tick.1))
            && separate((middle_tick.0, middle_tick.1), (upper_tick.0, upper_tick.1))
        {
            canvases[chart_rows + 1].put_text(middle_tick.0, &middle_tick.2);
        }
    }
    let mut rows = Vec::new();
    if let Some(title) = title {
        rows.push(fit_text(&title, width));
    }
    rows.extend(canvases.into_iter().map(|canvas| canvas.render()));
    let legend: Vec<String> = series
        .iter()
        .enumerate()
        .filter_map(|(series_index, plot)| {
            plot.name.as_ref().map(|name| {
                let mark = match plot.kind {
                    SeriesKind::Bar => ["█", "▓", "▒", "░"][series_index % 4],
                    SeriesKind::Line => ["•", "○", "◆", "×"][series_index % 4],
                };
                format!("{mark} {name}")
            })
        })
        .collect();
    if !legend.is_empty() {
        rows.push(fit_text(&legend.join("  "), width));
    }
    let axis_titles = [y_title, x_title]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" / ");
    if !axis_titles.is_empty() {
        rows.push(fit_text(&axis_titles, width));
    }
    Some(rows)
}

fn xychart(source: &str, width: usize) -> Option<Vec<String>> {
    if source.len() > MAX_SOURCE_LEN || source.lines().count() > MAX_LINES || width < 28 {
        return None;
    }
    let mut lines = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("%%"));
    let header = lines.next()?;
    let horizontal = matches!(header, "xychart horizontal" | "xychart-beta horizontal");
    if !horizontal && !matches!(header, "xychart" | "xychart-beta") {
        return None;
    }
    let mut title = None;
    let mut x_axis = None;
    let mut x_seen = false;
    let mut x_title = None;
    let mut y_seen = false;
    let mut y_title = None;
    let mut y_range = None;
    let mut series = Vec::new();
    for line in lines {
        if let Some(rest) = line.strip_prefix("title") {
            let rest = rest.trim();
            if title.is_some() || rest.is_empty() {
                return None;
            }
            title = Some(unquote(rest)?.to_owned());
        } else if let Some(rest) = line.strip_prefix("x-axis") {
            if x_seen {
                return None;
            }
            x_seen = true;
            let (axis_title_text, rest) = axis_title(rest);
            x_title = axis_title_text;
            x_axis = if rest.is_empty() {
                None
            } else if rest.starts_with('[') {
                let categories: Option<Vec<String>> = split_list(rest)?
                    .into_iter()
                    .map(unquote)
                    .map(|item| item.map(str::to_owned))
                    .collect();
                Some(XAxis::Categories(categories?))
            } else {
                let (start, end) = range(rest)?;
                Some(XAxis::Range(start, end))
            };
        } else if let Some(rest) = line.strip_prefix("y-axis") {
            if y_seen {
                return None;
            }
            y_seen = true;
            let (axis_title_text, rest) = axis_title(rest);
            y_title = axis_title_text;
            if !rest.is_empty() {
                y_range = Some(range(rest)?);
            }
        } else if line.starts_with("bar") {
            if series.len() >= 8 {
                return None;
            }
            series.push(parse_series(line, SeriesKind::Bar)?);
        } else if line.starts_with("line") {
            if series.len() >= 8 {
                return None;
            }
            series.push(parse_series(line, SeriesKind::Line)?);
        } else {
            return None;
        }
    }
    if series.is_empty() {
        return None;
    }
    let count = series.iter().map(|plot| plot.values.len()).max()?;
    if count == 0 || series.iter().any(|plot| plot.values.len() != count) {
        return None;
    }
    if let Some(XAxis::Categories(categories)) = &x_axis
        && categories.len() != count
    {
        return None;
    }
    let (data_min, data_max) = series
        .iter()
        .flat_map(|plot| plot.values.iter().copied())
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), value| {
            (min.min(value), max.max(value))
        });
    if !data_min.is_finite() || !data_max.is_finite() {
        return None;
    }
    let (y_min, y_max) = y_range.unwrap_or_else(|| {
        if data_min == data_max {
            let padding = if data_min == 0.0 {
                1.0
            } else {
                data_min.abs() / 2.0
            };
            (data_min - padding, data_max + padding)
        } else {
            (data_min, data_max)
        }
    });
    if y_min >= y_max {
        return None;
    }
    let labels: Vec<String> = match &x_axis {
        Some(XAxis::Categories(categories)) => categories.clone(),
        Some(XAxis::Range(start, end)) => (0..count)
            .map(|index| {
                let fraction = if count == 1 {
                    0.0
                } else {
                    index as f64 / (count - 1) as f64
                };
                compact_number(start + (end - start) * fraction)
            })
            .collect(),
        None => (1..=count).map(|index| index.to_string()).collect(),
    };
    if horizontal {
        return xychart_horizontal(
            title,
            (x_title, y_title),
            &series,
            &labels,
            (y_min, y_max),
            width,
        );
    }
    let height = 8;
    let tick_width = [y_min, y_max, (y_min + y_max) / 2.0]
        .into_iter()
        .map(|value| compact_number(value).len())
        .max()?
        .min(7);
    let axis_x = tick_width + 1;
    let plot_width = width.saturating_sub(axis_x + 2);
    if plot_width < 12 {
        return None;
    }
    let mut canvases: Vec<Canvas> = (0..height + 2).map(|_| Canvas::new(width)).collect();
    let level = |value: f64| {
        let ratio = (value.clamp(y_min, y_max) - y_min) / (y_max - y_min);
        (ratio * (height - 1) as f64).round() as usize
    };
    let row_position = |value: f64| {
        let ratio = (value - y_min) / (y_max - y_min);
        (height - 1) as f64 - ratio * (height - 1) as f64
    };
    let point_x = |index: usize| {
        axis_x
            + 1
            + if count == 1 {
                plot_width / 2
            } else {
                (index * (plot_width - 1)) / (count - 1)
            }
    };

    for canvas in canvases.iter_mut().take(height) {
        canvas.put_text(axis_x, "│");
    }
    for (row, value) in [
        (0, y_max),
        (height / 2, (y_min + y_max) / 2.0),
        (height - 1, y_min),
    ] {
        let tick = fit_text(&compact_number(value), tick_width);
        canvases[row].put_text(tick_width - terminal_width(&tick), &tick);
    }
    canvases[height].put_text(axis_x, "└");
    for x in axis_x + 1..=axis_x + plot_width {
        canvases[height].put_text(x, "─");
    }
    let zero_level = level(0.0);
    let bar_count = series
        .iter()
        .filter(|plot| plot.kind == SeriesKind::Bar)
        .count();
    let mut bar_ordinal = 0;
    for series_kind in [SeriesKind::Bar, SeriesKind::Line] {
        for (series_index, plot) in series
            .iter()
            .enumerate()
            .filter(|(_, plot)| plot.kind == series_kind)
        {
            match plot.kind {
                SeriesKind::Bar => {
                    let mark = ["█", "▓", "▒", "░"][series_index % 4];
                    let slot = (plot_width / count).max(1);
                    let bar_width = (slot / (bar_count + 1)).max(1);
                    let group_width = bar_width * bar_count;
                    for (index, value) in plot.values.iter().enumerate() {
                        let center = point_x(index);
                        let first_x = center
                            .saturating_sub(group_width / 2)
                            .saturating_add(bar_ordinal * bar_width)
                            .clamp(
                                axis_x + 1,
                                axis_x + plot_width + 1 - group_width.min(plot_width),
                            );
                        let value_level = level(*value);
                        let (start, end) = if value_level <= zero_level {
                            (value_level, zero_level)
                        } else {
                            (zero_level, value_level)
                        };
                        for level in start..=end {
                            for x in first_x..first_x + bar_width {
                                canvases[height - 1 - level].put_text(x, mark);
                            }
                        }
                    }
                    bar_ordinal += 1;
                }
                SeriesKind::Line => {
                    let mark = ["•", "○", "◆", "×"][series_index % 4];
                    let points: Vec<_> = plot
                        .values
                        .iter()
                        .enumerate()
                        .map(|(index, value)| {
                            (index, point_x(index) as f64, row_position(*value), *value)
                        })
                        .collect();
                    for window in points.windows(2) {
                        let [(_, x1, y1, _), (_, x2, y2, _)] = window else {
                            continue;
                        };
                        let (mut dx, mut dy) = (x2 - x1, y2 - y1);
                        let (mut x1, mut y1) = (*x1, *y1);
                        let (mut start, mut end) = (0.0f64, 1.0f64);
                        if dy != 0.0 {
                            let top = (0.0 - y1) / dy;
                            let bottom = ((height - 1) as f64 - y1) / dy;
                            start = start.max(top.min(bottom));
                            end = end.min(top.max(bottom));
                        } else if !(0.0..=(height - 1) as f64).contains(&y1) {
                            continue;
                        }
                        if start > end {
                            continue;
                        }
                        x1 += dx * start;
                        y1 += dy * start;
                        dx *= end - start;
                        dy *= end - start;
                        let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as usize;
                        for step in 0..=steps {
                            let fraction = step as f64 / steps as f64;
                            let x = x1 + dx * fraction;
                            let y = y1 + dy * fraction;
                            let visible_y = y >= -1e-9 && y <= (height - 1) as f64 + 1e-9;
                            if visible_y
                                && (axis_x + 1..=axis_x + plot_width)
                                    .contains(&(x.round() as usize))
                            {
                                let y = y.clamp(0.0, (height - 1) as f64).round() as usize;
                                canvases[y].put_text(x.round() as usize, "·");
                            }
                        }
                    }
                    if count <= plot_width {
                        for (index, _, y, value) in points {
                            if (y_min..=y_max).contains(&value) {
                                canvases[y.round() as usize].put_text(point_x(index), mark);
                            }
                        }
                    }
                }
            }
        }
    }
    let max_labels = (plot_width / 5).max(1);
    let label_stride = count.div_ceil(max_labels);
    let shown_labels = count.div_ceil(label_stride);
    let slot = (plot_width / shown_labels).max(1);
    for (index, label) in labels.iter().enumerate() {
        if index % label_stride != 0 {
            continue;
        }
        let fitted = fit_text(label, slot);
        let center = point_x(index);
        let start = center.saturating_sub(terminal_width(&fitted) / 2);
        canvases[height + 1].put_text(start, &fitted);
    }
    let mut rows = Vec::new();
    if let Some(title) = title {
        rows.push(fit_text(&title, width));
    }
    rows.extend(canvases.into_iter().map(|canvas| canvas.render()));
    let legend: Vec<String> = series
        .iter()
        .enumerate()
        .filter_map(|(series_index, plot)| {
            plot.name.as_ref().map(|name| {
                let mark = match plot.kind {
                    SeriesKind::Bar => ["█", "▓", "▒", "░"][series_index % 4],
                    SeriesKind::Line => ["•", "○", "◆", "×"][series_index % 4],
                };
                format!("{mark} {name}")
            })
        })
        .collect();
    if !legend.is_empty() {
        rows.push(fit_text(&legend.join("  "), width));
    }
    let axis_titles = [y_title, x_title]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" / ");
    if !axis_titles.is_empty() {
        rows.push(fit_text(&axis_titles, width));
    }
    Some(rows)
}

fn mindmap(source: &str, width: usize) -> Option<Vec<String>> {
    if source.len() > MAX_SOURCE_LEN || source.lines().count() > MAX_LINES {
        return None;
    }
    let header = source
        .lines()
        .position(|line| !line.trim().is_empty())
        .filter(|&line| {
            source
                .lines()
                .nth(line)
                .is_some_and(|line| line.trim() == "mindmap")
        })?;
    let mut entries = Vec::new();
    let mut indents: Vec<usize> = Vec::new();
    for line in source.lines().skip(header + 1) {
        if line.trim().is_empty() || line.trim_start().starts_with("%%") {
            continue;
        }
        if line.contains("::") || line.contains('\t') {
            return None;
        }
        let indent = line.len() - line.trim_start().len();
        let depth = indents.partition_point(|&known| known < indent);
        indents.truncate(depth);
        indents.push(indent);
        if entries
            .last()
            .is_some_and(|&(previous, _)| depth > previous + 1)
        {
            return None;
        }
        if entries.len() >= MAX_NODES {
            return None;
        }
        entries.push((depth, mindmap_label(line.trim())?));
    }
    if entries.len() < 2
        || entries.first()?.0 != 0
        || entries.iter().skip(1).any(|&(depth, _)| depth == 0)
    {
        return None;
    }
    let has_more = |index: usize, depth: usize| {
        entries[index + 1..]
            .iter()
            .take_while(|&&(later, _)| later >= depth)
            .any(|&(later, _)| later == depth)
    };
    let mut rows = Vec::new();
    for (index, &(depth, label)) in entries.iter().enumerate() {
        let mut prefix = String::new();
        for ancestor in 1..depth {
            prefix.push_str(if has_more(index, ancestor) {
                "│  "
            } else {
                "   "
            });
        }
        if depth > 0 {
            prefix.push_str(if has_more(index, depth) {
                "├─ "
            } else {
                "└─ "
            });
        }
        let available = width.saturating_sub(terminal_width(&prefix));
        if available == 0 {
            return None;
        }
        rows.push(format!("{prefix}{}", fit_text(label, available)));
    }
    Some(rows)
}

fn mindmap_label(token: &str) -> Option<&str> {
    let token = token
        .strip_prefix("root")
        .map(str::trim_start)
        .filter(|rest| rest.starts_with(['[', '(', '{']))
        .unwrap_or(token);
    let shaped = SHAPES
        .iter()
        .find_map(|(open, close)| token.strip_prefix(open)?.strip_suffix(close));
    let label = if let Some(label) = shaped {
        label
    } else if let Some(at) = token.find(['[', '(', '{']) {
        let (id, shape) = token.split_at(at);
        if !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return None;
        }
        SHAPES
            .iter()
            .find_map(|(open, close)| shape.strip_prefix(open)?.strip_suffix(close))?
    } else {
        token
    }
    .trim();
    let label = label
        .strip_prefix('"')
        .and_then(|label| label.strip_suffix('"'))
        .unwrap_or(label);
    clean(label)
}

fn sequence(source: &str, width: usize) -> Option<Vec<String>> {
    if source.len() > MAX_SOURCE_LEN || source.lines().count() > MAX_LINES {
        return None;
    }
    let mut participants: Vec<String> = Vec::new();
    let mut labels: HashMap<String, String> = HashMap::new();
    let mut messages = Vec::new();
    for line in source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if line == "sequenceDiagram" || line.starts_with("%%") {
            continue;
        }
        if line.split_whitespace().next().is_some_and(|keyword| {
            matches!(
                keyword,
                "alt"
                    | "else"
                    | "end"
                    | "loop"
                    | "opt"
                    | "par"
                    | "and"
                    | "critical"
                    | "break"
                    | "rect"
            )
        }) {
            return None;
        }
        if let Some(rest) = line
            .strip_prefix("participant ")
            .or_else(|| line.strip_prefix("actor "))
        {
            let (id, label) = rest
                .split_once(" as ")
                .map_or((rest, rest), |(id, label)| (id, label));
            let id = id.trim();
            if id.is_empty() {
                return None;
            }
            if !participants.iter().any(|known| known == id) {
                if participants.len() >= MAX_NODES {
                    return None;
                }
                participants.push(id.to_owned());
            }
            labels.insert(id.to_owned(), clean(label.trim())?.to_owned());
            continue;
        }
        let mut parsed = None;
        for arrow in ["-->>", "->>", "-->", "->"] {
            if let Some((from, rest)) = line.split_once(arrow) {
                let (to, text) = rest
                    .split_once(':')
                    .map_or((rest, ""), |(to, text)| (to, text));
                parsed = Some((from.trim(), to.trim(), text.trim(), arrow.contains("--")));
                break;
            }
        }
        let Some((from, to, text, dashed)) = parsed else {
            continue;
        };
        for id in [from, to] {
            let id = clean(id)?;
            if !participants.iter().any(|known| known == id) {
                if participants.len() >= MAX_NODES {
                    return None;
                }
                participants.push(id.to_owned());
            }
        }
        if messages.len() >= MAX_EDGES {
            return None;
        }
        messages.push((
            from.to_owned(),
            to.to_owned(),
            clean_message(text)?.to_owned(),
            dashed,
        ));
    }
    if participants.len() < 2 || messages.is_empty() {
        return None;
    }
    let lane = (width.max(participants.len()) / participants.len()).clamp(8, 24);
    if lane * participants.len() > width.max(1) {
        return None;
    }
    let total = lane * participants.len();
    let center = |index: usize| index * lane + lane / 2;
    let mut rows = Vec::new();
    let mut header = Canvas::new(total);
    for (index, id) in participants.iter().enumerate() {
        let label = labels.get(id).unwrap_or(id);
        let mut label = fit_text(label, lane.saturating_sub(1));
        if terminal_width(&label) + 1 < lane {
            let pad = (lane - terminal_width(&label)) / 2;
            if pad > 0 {
                label = format!("{}{}", " ".repeat(pad), label);
            }
        }
        header.put_text(index * lane, &label);
    }
    rows.push(header.render());
    let lifeline = |rows: &mut Vec<String>| {
        let mut line = Canvas::new(total);
        for index in 0..participants.len() {
            line.put_text(center(index), "│");
        }
        rows.push(line.render());
    };
    lifeline(&mut rows);
    for (from, to, text, dashed) in messages {
        let from_at = participants.iter().position(|id| id == &from)?;
        let to_at = participants.iter().position(|id| id == &to)?;
        let a = center(from_at);
        let b = center(to_at);
        let mut line = Canvas::new(total);
        line.put_text(a, "│");
        line.put_text(b, "│");
        let (start, end) = if a < b { (a + 1, b) } else { (b, a) };
        for at in start..end {
            line.put_text(at, if dashed { "┄" } else { "─" });
        }
        line.put_text(b, if a < b { "▶" } else { "◀" });
        if !text.is_empty() && end.saturating_sub(start) > 4 {
            let available = end.saturating_sub(start + 2);
            let label = fit_text(&text, available);
            let label_start = start + (end - start).saturating_sub(terminal_width(&label)) / 2;
            line.put_text(label_start, &label);
        }
        rows.push(line.render());
        lifeline(&mut rows);
    }
    Some(rows)
}

pub(super) fn flowchart(source: &str, width: usize) -> Option<Vec<String>> {
    if source.len() > MAX_SOURCE_LEN || source.lines().count() > MAX_LINES {
        return None;
    }
    let mut statements = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("%%"))
        .flat_map(|line| line.split(';'))
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let mut header = statements.next()?.split_whitespace();
    if !matches!(header.next(), Some("graph" | "flowchart")) {
        return None;
    }
    let horizontal = match header.next()? {
        "LR" => true,
        "TD" | "TB" => false,
        _ => return None,
    };
    if header.next().is_some() {
        return None;
    }
    let mut graph = Graph::default();
    for statement in statements {
        if !STYLING.iter().any(|prefix| statement.starts_with(prefix)) {
            graph.statement(statement)?;
        }
    }
    if graph.nodes.is_empty() {
        return None;
    }
    match graph.paths() {
        Some(paths) => graph.boxes(&paths, horizontal, width),
        None => Some(graph.outline()),
    }
}

#[derive(Default)]
struct Graph<'a> {
    nodes: Vec<&'a str>,
    labels: HashMap<&'a str, &'a str>,
    edges: Vec<(&'a str, &'a str, &'a str)>,
}

impl<'a> Graph<'a> {
    fn statement(&mut self, statement: &'a str) -> Option<()> {
        let segments: Vec<&str> = statement.split("-->").collect();
        let last = segments.len() - 1;
        let mut previous = None;
        let mut label = "";
        for (index, segment) in segments.into_iter().enumerate() {
            let mut segment = segment.trim();
            if index > 0
                && let Some(rest) = segment.strip_prefix('|')
            {
                let (text, rest) = rest.split_once('|')?;
                label = clean(text.trim())?;
                segment = rest.trim();
            }
            let mut next = "";
            if index < last
                && let Some((node, text)) = segment.split_once("--")
            {
                next = clean(text.trim())?;
                segment = node.trim();
            }
            let id = self.node(segment)?;
            if let Some(from) = previous
                && !self.edges.contains(&(from, id, label))
            {
                if self.edges.len() >= MAX_EDGES {
                    return None;
                }
                self.edges.push((from, id, label));
            }
            previous = Some(id);
            label = next;
        }
        Some(())
    }

    fn node(&mut self, token: &'a str) -> Option<&'a str> {
        let (id, label) = match token.find(['[', '(', '{']) {
            Some(at) => {
                let (id, shape) = token.split_at(at);
                let label = SHAPES
                    .iter()
                    .find_map(|(open, close)| shape.strip_prefix(open)?.strip_suffix(close))?
                    .trim();
                let label = label
                    .strip_prefix('"')
                    .and_then(|label| label.strip_suffix('"'))
                    .unwrap_or(label);
                (id.trim(), Some(clean(label)?))
            }
            None => (token, None),
        };
        if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return None;
        }
        if !self.nodes.contains(&id) {
            if self.nodes.len() >= MAX_NODES {
                return None;
            }
            self.nodes.push(id);
        }
        if let Some(label) = label {
            self.labels.insert(id, label);
        }
        Some(id)
    }

    fn name(&self, id: &'a str) -> &'a str {
        self.labels.get(id).copied().unwrap_or(id)
    }

    fn incoming(&self, id: &str) -> usize {
        self.edges.iter().filter(|(_, to, _)| *to == id).count()
    }

    fn children(&self, id: &str) -> Vec<(&'a str, &'a str)> {
        self.edges
            .iter()
            .filter(|(from, _, _)| *from == id)
            .map(|&(_, to, label)| (to, label))
            .collect()
    }

    fn paths(&self) -> Option<Vec<Vec<(&'a str, &'a str)>>> {
        if self
            .nodes
            .iter()
            .any(|id| self.incoming(id) > 1 || self.children(id).len() > 1)
        {
            return None;
        }
        let mut paths = Vec::new();
        let mut placed = 0;
        for &root in self.nodes.iter().filter(|id| self.incoming(id) == 0) {
            let mut path = vec![(root, "")];
            while let Some(&(next, label)) = self.children(path.last()?.0).first() {
                path.push((next, label));
            }
            placed += path.len();
            paths.push(path);
        }
        (placed == self.nodes.len()).then_some(paths)
    }

    fn boxes(
        &self,
        paths: &[Vec<(&'a str, &'a str)>],
        horizontal: bool,
        width: usize,
    ) -> Option<Vec<String>> {
        let mut rows = Vec::new();
        for path in paths {
            let names: Vec<_> = path.iter().map(|&(id, _)| self.name(id)).collect();
            let widest = names.iter().map(|name| name.width()).max()?;
            if widest + 4 > width {
                return None;
            }
            if !rows.is_empty() {
                rows.push(String::new());
            }
            let arrows: Vec<String> = path
                .iter()
                .skip(1)
                .map(|&(_, label)| match label {
                    "" => "──▶".to_owned(),
                    label => format!("─{label}─▶"),
                })
                .collect();
            let row_width = names.iter().map(|name| name.width() + 4).sum::<usize>()
                + arrows.iter().map(|arrow| arrow.width()).sum::<usize>();
            if horizontal && row_width <= width {
                let [mut top, mut middle, mut bottom] =
                    [String::new(), String::new(), String::new()];
                for (index, name) in names.iter().enumerate() {
                    if let Some(arrow) = index.checked_sub(1).map(|index| &arrows[index]) {
                        let gap = " ".repeat(arrow.width());
                        top.push_str(&gap);
                        middle.push_str(arrow);
                        bottom.push_str(&gap);
                    }
                    let rule = "─".repeat(name.width() + 2);
                    top.push_str(&format!("┌{rule}┐"));
                    middle.push_str(&format!("│ {name} │"));
                    bottom.push_str(&format!("└{rule}┘"));
                }
                rows.extend([top, middle, bottom]);
            } else {
                let rule = "─".repeat(widest + 2);
                for (index, name) in names.iter().enumerate() {
                    if index > 0 {
                        let label = path[index].1;
                        let arrow = format!("{}▼ {label}", " ".repeat((widest + 3) / 2));
                        rows.push(arrow.trim_end().to_owned());
                    }
                    let padding = " ".repeat(widest - name.width());
                    rows.extend([
                        format!("┌{rule}┐"),
                        format!("│ {name}{padding} │"),
                        format!("└{rule}┘"),
                    ]);
                }
            }
        }
        Some(rows)
    }

    fn outline(&self) -> Vec<String> {
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        let roots = self.nodes.iter().filter(|id| self.incoming(id) == 0);
        for &root in roots.chain(&self.nodes) {
            if !seen.contains(root) {
                self.walk(root, "", "", &mut rows, &mut seen);
            }
        }
        rows
    }

    fn walk(
        &self,
        id: &'a str,
        lead: &str,
        indent: &str,
        rows: &mut Vec<String>,
        seen: &mut HashSet<&'a str>,
    ) {
        let name = self.name(id);
        if !seen.insert(id) {
            rows.push(format!("{lead}{name} (above)"));
            return;
        }
        rows.push(format!("{lead}{name}"));
        let children = self.children(id);
        for (index, (child, label)) in children.iter().enumerate() {
            let last = index + 1 == children.len();
            let (branch, rail) = if last {
                ("└", "    ")
            } else {
                ("├", "│   ")
            };
            let arrow = match *label {
                "" => "─▶ ".to_owned(),
                label => format!("─{label}─▶ "),
            };
            let lead = format!("{indent}{branch}{arrow}");
            self.walk(child, &lead, &format!("{indent}{rail}"), rows, seen);
        }
    }
}

fn clean_message(label: &str) -> Option<&str> {
    if label.is_empty() {
        Some(label)
    } else {
        clean(label)
    }
}

fn clean(label: &str) -> Option<&str> {
    (!label.is_empty()
        && !label.contains(['[', ']', '{', '}', '"', '<', '>', '|'])
        && !label.chars().any(char::is_control))
    .then_some(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pie_charts_render_proportional_bars_and_optional_values() {
        let rows = render(
            "pie showData\n  title Pets\n  \"Dogs\" : 60\n  \"Cats\" : 30\n  \"Birds\" : 10",
            48,
        )
        .unwrap();
        assert_eq!(rows[0], "Pets");
        assert!(
            rows.iter()
                .any(|row| row.contains("Dogs") && row.contains("60 (60.0%)")),
            "{rows:?}"
        );
        assert!(rows.iter().all(|row| row.width() <= 48), "{rows:?}");
        assert!(render("pie\n\"negative\" : -1", 48).is_none());
        assert!(render("pie showData title Pets\n\"Q1: Sales\" : 20", 48).is_some());
        assert!(render("pie title bad\ttab\n\"x\" : 1", 48).is_none());
        assert!(render("pie\ntitle bad\ttab\n\"x\" : 1", 48).is_none());
    }

    #[test]
    fn xy_charts_render_bars_lines_axes_and_legends() {
        let rows = render(
            "xychart-beta\n  title \"Revenue\"\n  x-axis \"Quarter\" [Q1, Q2, Q3, Q4]\n  y-axis \"Millions\" 0 --> 100\n  bar \"Booked\" [20, 40, 60, 80]\n  line \"Forecast\" [25, 45, 65, 85]",
            64,
        )
        .unwrap();
        assert_eq!(rows[0], "Revenue");
        assert!(rows.iter().any(|row| row.contains('█')), "{rows:?}");
        assert!(rows.iter().any(|row| row.contains('○')), "{rows:?}");
        assert!(rows.iter().any(|row| row.contains("100")), "{rows:?}");
        assert!(rows.iter().any(|row| row.contains("Q1")), "{rows:?}");
        assert!(rows.iter().any(|row| row.contains("Booked")), "{rows:?}");
        assert!(rows.iter().all(|row| row.width() <= 64), "{rows:?}");
    }

    #[test]
    fn xy_chart_legends_use_the_same_marks_as_their_series() {
        let rows = render(
            "xychart\nbar \"Booked\" [1, 2]\nline \"Forecast\" [1, 2]\nline \"Actual\" [2, 3]",
            48,
        )
        .unwrap();
        let legend = rows.iter().find(|row| row.contains("Booked")).unwrap();
        assert!(legend.contains("█ Booked"), "{legend}");
        assert!(legend.contains("○ Forecast"), "{legend}");
        assert!(legend.contains("◆ Actual"), "{legend}");
    }

    #[test]
    fn grouped_xy_chart_bars_stay_inside_the_plot() {
        let rows = render(
            "xychart\ny-axis 0 --> 100\nbar \"First\" [100, 100]\nbar \"Second\" [100, 100]",
            28,
        )
        .unwrap();
        for row in &rows[1..8] {
            assert_eq!(row.chars().nth(4), Some('│'), "{row:?}");
        }
        assert!(rows.iter().all(|row| row.width() <= 28), "{rows:?}");
    }

    #[test]
    fn dense_xy_charts_render_without_merging_their_x_labels() {
        let categories: Vec<String> = (0..40).map(|index| format!("c{index}")).collect();
        let values: Vec<String> = (0..40).map(|index| index.to_string()).collect();
        let source = format!(
            "xychart\nx-axis [{}]\nline [{}]",
            categories.join(", "),
            values.join(", ")
        );
        let rows = render(&source, 32).unwrap();
        let labels = rows.last().unwrap();
        assert!(labels.contains('c'), "{labels:?}");
        assert!(labels.matches('c').count() < 20, "{labels:?}");
        assert!(rows.iter().all(|row| row.width() <= 32), "{rows:?}");
    }

    #[test]
    fn dense_xy_charts_preserve_peaks_inside_a_plot_column() {
        let mut values = vec![0; 40];
        values[1] = 100;
        let values: Vec<String> = values.into_iter().map(|value| value.to_string()).collect();
        let source = format!("xychart\ny-axis 0 --> 100\nline [{}]", values.join(", "));
        let rows = render(&source, 32).unwrap();
        assert!(rows[0].contains('·'), "{rows:?}");
    }

    #[test]
    fn xy_chart_lines_enter_axis_limits_at_the_interpolated_crossing() {
        let rows = render("xychart\ny-axis 0 --> 100\nline [-100, 50]", 48).unwrap();
        assert!(!rows[7].chars().take(20).any(|ch| ch == '·'), "{rows:?}");
        assert_eq!(
            rows.iter()
                .flat_map(|row| row.chars())
                .filter(|ch| *ch == '•')
                .count(),
            1
        );
    }

    #[test]
    fn steep_xy_chart_lines_keep_visible_crossings() {
        let mut values = vec![50; 40];
        values[1] = -100;
        values[2] = 200;
        let values: Vec<String> = values.into_iter().map(|value| value.to_string()).collect();
        let source = format!("xychart\ny-axis 0 --> 100\nline [{}]", values.join(", "));
        let rows = render(&source, 32).unwrap();
        assert!(rows[1..7].iter().any(|row| row.contains('·')), "{rows:?}");
    }

    #[test]
    fn xy_chart_lines_draw_over_bars_regardless_of_series_order() {
        let rows = render("xychart\ny-axis 0 --> 100\nline [0, 100]\nbar [0, 100]", 48).unwrap();
        assert!(rows.iter().any(|row| row.contains('•')), "{rows:?}");
    }

    #[test]
    fn horizontal_xy_charts_render_category_rows_and_value_axes() {
        let rows = render(
            "xychart horizontal\n  title \"Revenue\"\n  x-axis [Q1, Q2, Q3]\n  y-axis \"Millions\" 0 --> 100\n  bar \"Booked\" [20, 60, 90]\n  line \"Forecast\" [30, 70, 80]",
            56,
        )
        .unwrap();
        assert_eq!(rows[0], "Revenue");
        assert!(rows.iter().any(|row| row.contains("Q1")), "{rows:?}");
        assert!(rows.iter().any(|row| row.contains('█')), "{rows:?}");
        assert!(rows.iter().any(|row| row.contains('○')), "{rows:?}");
        assert!(rows.iter().any(|row| row.contains("100")), "{rows:?}");
        assert!(rows.iter().all(|row| row.width() <= 56), "{rows:?}");
        assert!(render("xychart-beta horizontal\nline [1]", 48).is_some());
    }

    #[test]
    fn horizontal_xy_chart_ticks_stay_inside_the_plot() {
        let rows = render(
            "xychart horizontal\nx-axis [v]\ny-axis 0 --> 10000\nline [10000]",
            32,
        )
        .unwrap();
        assert!(rows[2].contains("10000"), "{rows:?}");
        assert!(rows.iter().all(|row| row.width() <= 32), "{rows:?}");
    }

    #[test]
    fn horizontal_xy_chart_markers_draw_over_all_connectors() {
        let rows = render(
            "xychart horizontal\ny-axis 0 --> 100\nline [100, 0]\nline [90, 10]",
            36,
        )
        .unwrap();
        assert!(rows.iter().any(|row| row.contains('•')), "{rows:?}");
        assert!(rows.iter().any(|row| row.contains('○')), "{rows:?}");
    }

    #[test]
    fn crowded_horizontal_xy_chart_ticks_use_separate_rows() {
        let rows = render(
            "xychart horizontal\nx-axis [abcdefghijklmnop]\ny-axis -123456 --> 123456\nline [-123456]",
            28,
        )
        .unwrap();
        assert_eq!(rows[2].trim(), "-123456", "{rows:?}");
        assert_eq!(rows[3].trim(), "123456", "{rows:?}");
    }

    #[test]
    fn xy_charts_auto_scale_and_reject_inconsistent_data() {
        assert!(render("xychart\nline [+1.3, .6, 2.4, -.34]", 48).is_some());
        assert!(render("xychart\nx-axis 0 --> 10\nline [1, 2]", 48).is_some());
        assert!(render("xychart\nx-axis [a, b]\nline [1]", 48).is_none());
        assert!(render("xychart horizontal\nline [1]", 48).is_some());
    }

    #[test]
    fn mindmaps_render_indented_trees() {
        let rows = render(
            "mindmap\n  root((Research))\n    Methods\n      Experiments\n      Proofs\n    Results",
            48,
        )
        .unwrap();
        assert_eq!(rows[0], "Research");
        assert!(
            rows.iter().any(|row| row.contains("├─ Methods")),
            "{rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("└─ Results")),
            "{rows:?}"
        );
        assert!(render("mindmap\n  only", 48).is_none());
        assert_eq!(
            render("\nmindmap\n  root cause analysis\n      child", 48).unwrap()[0],
            "root cause analysis"
        );
        assert_eq!(
            render("mindmap\n  root((R))\n      four-space-child", 48).unwrap()[1].trim(),
            "└─ four-space-child"
        );
        assert_eq!(render("mindmap\n  root\n    child", 48).unwrap()[0], "root");
    }

    #[test]
    fn narrow_flowcharts_stack_nodes_and_resolve_labels_from_later_statements() {
        let source = "flowchart LR; A --> B; B[界]";
        let rows = flowchart(source, 6).unwrap();
        assert!(rows.iter().all(|row| row.width() <= 6));
        assert_eq!(rows[3].trim(), "▼");
        assert_eq!(rows[5], "│ 界 │");
        assert!(flowchart(source, 5).is_none());
    }

    #[test]
    fn edges_written_one_per_line_join_into_one_chain() {
        let source =
            "flowchart LR\n  A[Fetch] --> B[Parse]\n  B -->|ok| C(Store)\n  style A fill:#f9f";
        assert_eq!(
            flowchart(source, 80).unwrap(),
            [
                "┌───────┐   ┌───────┐     ┌───────┐",
                "│ Fetch │──▶│ Parse │─ok─▶│ Store │",
                "└───────┘   └───────┘     └───────┘",
            ]
        );
    }

    #[test]
    fn branches_and_merges_draw_each_node_once() {
        let source = "flowchart TD\n  A[Start] --> B{Check}\n  B -->|yes| C[Done]\n  B -- no --> D[Retry]\n  D --> B";
        assert_eq!(
            flowchart(source, 80).unwrap(),
            [
                "Start",
                "└─▶ Check",
                "    ├─yes─▶ Done",
                "    └─no─▶ Retry",
                "        └─▶ Check (above)",
            ]
        );
    }

    #[test]
    fn state_diagrams_draw_transitions_and_labels() {
        let source = "stateDiagram-v2\n  [*] --> Draft\n  Draft --> Review: submit\n  Review --> [*]: approve";
        let rows = render(source, 72).unwrap();
        assert!(rows.iter().any(|row| row.contains("Draft")), "{rows:?}");
        assert!(rows.iter().any(|row| row.contains("submit")), "{rows:?}");
        assert!(rows.iter().all(|row| row.width() <= 72), "{rows:?}");
    }

    #[test]
    fn unsupported_state_constructs_and_marker_collisions_fall_back() {
        assert!(render("stateDiagram-v2\nstate Working {\nA --> B\n}", 72).is_none());
        assert!(render("stateDiagram-v2\nstate Decide <<choice>>\nA --> Decide", 72).is_none());
        assert!(render("stateDiagram-v2\n[*] --> start\nstart --> [*]", 72).is_some());
        assert!(render("stateDiagram-v2\n[*] --> __hl_start", 72).is_none());
    }

    #[test]
    fn standalone_states_and_descriptions_are_preserved() {
        let rows = render(
            "stateDiagram-v2\nDraft: editing text\nDraft --> Review: submit\nArchived",
            72,
        )
        .unwrap();
        assert!(
            rows.iter().any(|row| row.contains("editing text")),
            "{rows:?}"
        );
        assert!(rows.iter().any(|row| row.contains("Archived")), "{rows:?}");
    }

    #[test]
    fn comments_metadata_and_duplicate_descriptions_do_not_create_states() {
        let rows = render(
            "stateDiagram-v2\naccTitle: workflow\n[*] --> Draft\n%% Draft --> [*]",
            72,
        )
        .unwrap();
        assert!(!rows.iter().any(|row| row.contains("workflow")), "{rows:?}");
        assert_eq!(
            rows.iter().filter(|row| row.contains("│ * │")).count(),
            1,
            "{rows:?}"
        );
        assert!(
            render(
                "stateDiagram-v2\nDraft: one\nDraft: two\nDraft --> Review",
                72
            )
            .is_none()
        );
    }

    #[test]
    fn unsupported_sequence_control_flow_falls_back() {
        let source =
            "sequenceDiagram\nA->>B: try\nalt success\nB-->>A: yes\nelse failure\nB-->>A: no\nend";
        assert!(render(source, 72).is_none());
    }

    #[test]
    fn sequence_diagrams_draw_participants_and_messages() {
        let source = "sequenceDiagram\n  participant A as Alice\n  participant B as Bob\n  A->>B: prove theorem\n  B-->>A: counterexample";
        let rows = render(source, 64).unwrap();
        assert!(rows[0].contains("Alice"), "{rows:?}");
        assert!(rows[0].contains("Bob"), "{rows:?}");
        assert!(
            rows.iter()
                .any(|row| row.contains("prove theorem") && row.contains('▶')),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("counterexample") && row.contains('◀')),
            "{rows:?}"
        );
        assert!(rows.iter().all(|row| row.width() <= 64));
        assert!(render("sequenceDiagram\nA->>B\nB-->>A", 64).is_some());
    }

    #[test]
    fn sequence_diagrams_fit_wide_unicode_labels() {
        let source = "sequenceDiagram
participant A as 界界界界界界
participant B as 世界世界世界
A->>B: 世界世界世界世界
B-->>A: 界界界界";
        for width in [32, 48, 64] {
            let rows = render(source, width).unwrap();
            assert!(
                rows.iter().all(|row| terminal_width(row) <= width),
                "width {width}: {rows:?}"
            );
        }
        let rows = render(source, 32).unwrap();
        assert!(rows[0].contains('界'), "{rows:?}");
        assert!(
            rows.iter()
                .any(|row| row.contains('世') && row.contains('▶')),
            "{rows:?}"
        );
    }

    #[test]
    fn sequence_diagrams_fit_halfwidth_kana_sound_marks() {
        let source = "sequenceDiagram
participant A as ｶﾞｶﾞｶﾞｶﾞ
participant B as ﾊﾟﾊﾟﾊﾟ
A->>B: ｶﾞｶﾞｶﾞ
B-->>A: ﾊﾟﾊﾟ";
        let rows = render(source, 32).unwrap();
        assert!(rows.iter().all(|row| terminal_width(row) <= 32), "{rows:?}");
    }

    #[test]
    fn sequence_diagrams_reject_control_characters_in_implicit_names() {
        let source = "sequenceDiagram
left\tA->>right: hello";
        assert_eq!(render(source, 48), None);
    }

    #[test]
    fn oversized_flowcharts_fall_back_to_source() {
        let mut source = "flowchart LR\n".to_owned();
        for index in 0..=MAX_NODES {
            source.push_str(&format!("  n{index} --> n{}\n", index + 1));
        }
        assert!(flowchart(&source, 80).is_none());
        assert!(flowchart(&"a".repeat(MAX_SOURCE_LEN + 1), 80).is_none());
    }

    #[test]
    fn incomplete_and_unsupported_blocks_fall_back_to_source() {
        for source in [
            "graph LR; A -->",
            "flowchart TD; A[open",
            "graph LR; A -.-> B",
            "graph LR; A & B --> C",
            "flowchart TD; subgraph one; A --> B; end",
            "sequenceDiagram",
        ] {
            assert!(flowchart(source, 80).is_none(), "{source}");
        }
    }
}
