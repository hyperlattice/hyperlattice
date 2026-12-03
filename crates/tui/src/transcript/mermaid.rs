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
