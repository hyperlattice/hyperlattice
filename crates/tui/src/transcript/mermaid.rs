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

fn fit_width(text: &str, width: usize) -> String {
    let mut used = 0;
    let mut fitted = String::new();
    for cluster in text.graphemes(true) {
        let cells = cluster.width();
        if used + cells > width {
            break;
        }
        used += cells;
        fitted.push_str(cluster);
    }
    fitted
}

#[derive(Clone)]
enum Cell {
    Blank,
    Text(String),
    Continuation,
}

fn put_cell(line: &mut [Cell], at: usize, text: &str) {
    let width = text.width();
    if width == 0 || at + width > line.len() {
        return;
    }
    for cell in line.iter_mut().skip(at).take(width) {
        *cell = Cell::Blank;
    }
    line[at] = Cell::Text(text.to_owned());
    for continuation in 1..width {
        line[at + continuation] = Cell::Continuation;
    }
}

fn write_cells(line: &mut [Cell], start: usize, text: &str) {
    let mut at = start;
    for cluster in text.graphemes(true) {
        let width = cluster.width();
        if width == 0 || at >= line.len() {
            continue;
        }
        put_cell(line, at, cluster);
        at += width;
    }
}

fn canvas_text(line: Vec<Cell>) -> String {
    let mut text = String::new();
    let mut continuations: usize = 0;
    for cell in line {
        match cell {
            Cell::Blank => {
                continuations = continuations.saturating_sub(1);
                text.push(' ');
            }
            Cell::Text(cluster) => {
                continuations = cluster.width().saturating_sub(1);
                text.push_str(&cluster);
            }
            Cell::Continuation => {
                if continuations == 0 {
                    text.push(' ');
                } else {
                    continuations -= 1;
                }
            }
        }
    }
    text.trim_end().to_owned()
}

pub(super) fn render(source: &str, width: usize) -> Option<Vec<String>> {
    if source
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .is_some_and(|line| line == "sequenceDiagram")
    {
        sequence(source, width)
    } else {
        flowchart(source, width)
    }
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
            if id.is_empty() {
                return None;
            }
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
    let mut header = vec![Cell::Blank; total];
    for (index, id) in participants.iter().enumerate() {
        let label = labels.get(id).unwrap_or(id);
        let mut label = fit_width(label, lane.saturating_sub(1));
        if label.width() + 1 < lane {
            let pad = (lane - label.width()) / 2;
            if pad > 0 {
                label = format!("{}{}", " ".repeat(pad), label);
            }
        }
        write_cells(&mut header, index * lane, &label);
    }
    rows.push(canvas_text(header));
    let lifeline = |rows: &mut Vec<String>| {
        let mut line = vec![Cell::Blank; total];
        for index in 0..participants.len() {
            put_cell(&mut line, center(index), "│");
        }
        rows.push(canvas_text(line));
    };
    lifeline(&mut rows);
    for (from, to, text, dashed) in messages {
        let from_at = participants.iter().position(|id| id == &from)?;
        let to_at = participants.iter().position(|id| id == &to)?;
        let a = center(from_at);
        let b = center(to_at);
        let mut line = vec![Cell::Blank; total];
        put_cell(&mut line, a, "│");
        put_cell(&mut line, b, "│");
        let (start, end) = if a < b { (a + 1, b) } else { (b, a) };
        for cell in line.iter_mut().take(end).skip(start) {
            *cell = Cell::Text(if dashed { "┄" } else { "─" }.to_owned());
        }
        if a < b {
            put_cell(&mut line, b, "▶");
        } else {
            put_cell(&mut line, b, "◀");
        }
        if !text.is_empty() && end.saturating_sub(start) > 4 {
            let available = end.saturating_sub(start + 2);
            let label = fit_width(&text, available);
            let label_start = start + (end - start).saturating_sub(label.width()) / 2;
            write_cells(&mut line, label_start, &label);
        }
        rows.push(canvas_text(line));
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
    fn wide_unicode_sequence_text_stays_within_the_requested_width() {
        let source = "sequenceDiagram\nparticipant A as 界界界\nparticipant B as Beta\nA->>B: テスト送信\nB-->>A: 完了";
        let rows = sequence(source, 24).unwrap();
        assert!(rows.iter().all(|row| row.width() <= 24));
        assert!(rows.iter().any(|row| row.contains("界界")));
        assert!(rows.iter().any(|row| row.contains("テスト")));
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
    fn unsupported_sequence_control_flow_falls_back() {
        let source =
            "sequenceDiagram\nA->>B: try\nalt success\nB-->>A: yes\nelse failure\nB-->>A: no\nend";
        assert!(render(source, 72).is_none());
    }

    #[test]
    fn sequence_labels_preserve_graphemes_without_erasing_arrowheads() {
        let accented = "Cafe\u{301}";
        let rows = render(
            &format!(
                "sequenceDiagram\nparticipant A as {accented}\nparticipant B as Bob\nA->>B: 👍🏽👍🏽👍🏽"
            ),
            24,
        )
        .unwrap();
        assert!(rows[0].contains(accented), "{rows:?}");
        assert!(
            rows.iter()
                .any(|row| row.contains("👍🏽👍🏽👍🏽") && row.contains('▶')),
            "{rows:?}"
        );
        assert!(rows.iter().all(|row| row.width() <= 24));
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
