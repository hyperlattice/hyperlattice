use std::collections::{HashMap, HashSet};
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
