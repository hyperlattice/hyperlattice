use pulldown_cmark::{Event, Parser as Markdown, Tag};
use std::borrow::Cow;
use std::ops::Range;
use unicode_width::UnicodeWidthStr;

const SUP_PLAIN: &str = "0123456789+-−=()abcdefghijklmnoprstuvwxyzABDEGHIJKLMNOPRTUVWαβγδεθιϕφχ∘′";
const SUP: &str = "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁻⁼⁽⁾ᵃᵇᶜᵈᵉᶠᵍʰⁱʲᵏˡᵐⁿᵒᵖʳˢᵗᵘᵛʷˣʸᶻᴬᴮᴰᴱᴳᴴᴵᴶᴷᴸᴹᴺᴼᴾᴿᵀᵁⱽᵂᵅᵝᵞᵟᵋᶿᶥᶲᶲᵡ°′";
const SUB_PLAIN: &str = "0123456789+-−=(),aehijklmnoprstuvxβγρϕφχ";
const SUB: &str = "₀₁₂₃₄₅₆₇₈₉₊₋₋₌₍₎,ₐₑₕᵢⱼₖₗₘₙₒₚᵣₛₜᵤᵥₓᵦᵧᵨᵩᵩᵪ";
pub(super) const MAX_SOURCE_LEN: usize = 4096;
const MAX_DEPTH: usize = 32;
const MAX_OUTPUT_BYTES: usize = 128 * 1024;
const MAX_MARKED_LEN: usize = 512;

pub(super) fn looks_like_math(source: &str, next: Option<char>) -> bool {
    let mut chars = source.chars();
    let single_letter = chars.next().is_some_and(char::is_alphabetic) && chars.next().is_none();
    !next.is_some_and(|c| c.is_ascii_digit())
        && (single_letter || source.contains(['\\', '^', '_', '{', '}', '=', '+', '<', '>', '(']))
}

#[derive(Clone, Debug)]
pub(super) struct DelimitEdit {
    output_start: usize,
    output_end: usize,
    input_start: usize,
    input_end: usize,
}

pub(super) fn original_range(edits: &[DelimitEdit], range: Range<usize>) -> Range<usize> {
    fn position(edits: &[DelimitEdit], at: usize, end: bool) -> usize {
        let mut shift = 0isize;
        for edit in edits {
            if at < edit.output_start {
                break;
            }
            if at == edit.output_start {
                return edit.input_start;
            }
            if at < edit.output_end {
                return if end {
                    edit.input_end
                } else {
                    edit.input_start
                };
            }
            if at == edit.output_end {
                return edit.input_end;
            }
            shift += (edit.input_end - edit.input_start) as isize
                - (edit.output_end - edit.output_start) as isize;
        }
        (at as isize + shift).max(0) as usize
    }
    position(edits, range.start, false)..position(edits, range.end, true)
}

pub(super) fn delimit(text: &str) -> (Cow<'_, str>, Vec<usize>, Vec<DelimitEdit>) {
    if memchr::memchr2(b'\\', b'$', text.as_bytes()).is_none()
        || (!text.contains("\\[") && !text.contains("\\(") && !text.contains("$$"))
    {
        return (Cow::Borrowed(text), Vec::new(), Vec::new());
    }
    let code: Vec<Range<usize>> = Markdown::new(text)
        .into_offset_iter()
        .filter(|(event, _)| matches!(event, Event::Code(_) | Event::Start(Tag::CodeBlock(_))))
        .map(|(_, range)| range)
        .collect();
    let in_code = |at: usize| code.iter().any(|range| range.contains(&at));
    let mut output = String::with_capacity(text.len());
    let mut explicit = Vec::new();
    let mut edits = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let Some(candidate) =
            memchr::memchr2(b'\\', b'$', &text.as_bytes()[at..]).map(|offset| at + offset)
        else {
            output.push_str(&text[at..]);
            break;
        };
        output.push_str(&text[at..candidate]);
        at = candidate;
        let rest = &text[at..];
        let pair = [
            ("\\[", "\\]", true),
            ("$$", "$$", true),
            ("\\(", "\\)", false),
        ]
        .into_iter()
        .find(|(open, _, _)| rest.starts_with(open));
        if let Some((open, close, display)) = pair
            && !in_code(at)
            && let Some(length) = rest[open.len()..].find(close)
        {
            let inner = &rest[open.len()..open.len() + length];
            let blank = inner.lines().skip(1).any(|line| line.trim().is_empty());
            if !blank && !inner.trim().is_empty() && !in_code(at + open.len() + length) {
                let delimiter = if display { "$$" } else { "$" };
                let output_start = output.len();
                if !display {
                    explicit.push(output_start);
                }
                output.push_str(delimiter);
                for (index, part) in inner.split_whitespace().enumerate() {
                    if index > 0 {
                        output.push(' ');
                    }
                    output.push_str(part);
                }
                output.push_str(delimiter);
                edits.push(DelimitEdit {
                    output_start,
                    output_end: output.len(),
                    input_start: at,
                    input_end: at + open.len() + length + close.len(),
                });
                at += open.len() + length + close.len();
                continue;
            }
        }
        output.push_str(&text[at..at + 1]);
        at += 1;
    }
    (Cow::Owned(output), explicit, edits)
}

pub(super) fn render(source: &str, display: bool) -> Option<Vec<String>> {
    if source.len() > MAX_SOURCE_LEN {
        return None;
    }
    let blocks = split_rows(source)
        .into_iter()
        .map(|row| match row.as_slice() {
            [cell] => parse(cell, display),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let lines: Vec<String> = if display {
        blocks.into_iter().flat_map(|block| block.lines).collect()
    } else {
        let rows: Vec<String> = blocks.iter().map(Block::flat).collect();
        vec![rows.join("; ")]
    };
    if lines.iter().map(|line| line.len() + 1).sum::<usize>() > MAX_OUTPUT_BYTES {
        return None;
    }
    Some(
        lines
            .iter()
            .map(|line| line.trim_end().to_owned())
            .collect(),
    )
}

fn parse(source: &str, display: bool) -> Option<Block> {
    parse_with_depth(source, display, 0)
}

fn parse_with_depth(source: &str, display: bool, depth: usize) -> Option<Block> {
    if source.len() > MAX_SOURCE_LEN {
        return None;
    }
    Parser {
        rest: source,
        display,
        depth,
    }
    .expr(Stop::End)
}

#[derive(Clone)]
struct Block {
    lines: Vec<String>,
    base: usize,
}

impl Block {
    fn text(text: impl Into<String>) -> Self {
        Block {
            lines: vec![text.into()],
            base: 0,
        }
    }

    fn width(&self) -> usize {
        self.lines
            .iter()
            .map(|line| line.width())
            .max()
            .unwrap_or(0)
    }

    fn height(&self) -> usize {
        self.lines.len()
    }

    fn flat(&self) -> String {
        self.lines
            .iter()
            .map(|line| line.trim())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn row(blocks: Vec<Block>) -> Block {
    let above = blocks.iter().map(|block| block.base).max().unwrap_or(0);
    let below = blocks
        .iter()
        .map(|block| block.height() - block.base - 1)
        .max()
        .unwrap_or(0);
    let mut lines = vec![String::new(); above + below + 1];
    for block in &blocks {
        let width = block.width();
        let top = above - block.base;
        for (index, line) in lines.iter_mut().enumerate() {
            let content = index
                .checked_sub(top)
                .and_then(|index| block.lines.get(index))
                .map_or("", String::as_str);
            line.push_str(content);
            line.push_str(&" ".repeat(width - content.width()));
        }
    }
    Block { lines, base: above }
}

fn centered(block: &Block, width: usize) -> Vec<String> {
    let left = (width - block.width()) / 2;
    block
        .lines
        .iter()
        .map(|line| {
            let right = width - left - line.width();
            format!("{}{line}{}", " ".repeat(left), " ".repeat(right))
        })
        .collect()
}

fn stacked(top: &Block, bottom: &Block, rule: &str) -> Block {
    let width = top.width().max(bottom.width()) + 2;
    let mut lines = centered(top, width);
    let base = lines.len();
    lines.push(rule.repeat(width));
    lines.extend(centered(bottom, width));
    Block { lines, base }
}

fn tall(delimiter: &str, height: usize, base: usize) -> Block {
    if height < 2 || delimiter.is_empty() {
        let mut lines = vec![String::new(); height.max(1)];
        lines[base.min(height.max(1) - 1)] = delimiter.to_owned();
        return Block { lines, base };
    }
    let (top, middle, bottom, center) = match delimiter {
        "(" => ("⎛", "⎜", "⎝", None),
        ")" => ("⎞", "⎟", "⎠", None),
        "[" => ("⎡", "⎢", "⎣", None),
        "]" => ("⎤", "⎥", "⎦", None),
        "⌈" => ("⎡", "⎢", "⎢", None),
        "⌉" => ("⎤", "⎥", "⎥", None),
        "⌊" => ("⎢", "⎢", "⎣", None),
        "⌋" => ("⎥", "⎥", "⎦", None),
        "{" if height == 2 => ("⎰", "", "⎱", None),
        "}" if height == 2 => ("⎱", "", "⎰", None),
        "{" => ("⎧", "⎪", "⎩", Some("⎨")),
        "}" => ("⎫", "⎪", "⎭", Some("⎬")),
        "|" => ("│", "│", "│", None),
        other => (other, other, other, None),
    };
    let lines = (0..height)
        .map(|index| match index {
            0 => top,
            index if index == height - 1 => bottom,
            index if index == height / 2 => center.unwrap_or(middle),
            _ => middle,
        })
        .map(str::to_owned)
        .collect();
    Block { lines, base }
}

fn grid(rows: &[Vec<Block>], align: impl Fn(usize) -> Align, gap: &str) -> Block {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|column| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(Block::width)
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut lines = Vec::new();
    for cells in rows {
        let mut parts = Vec::new();
        for (column, width) in widths.iter().enumerate() {
            if column > 0 {
                parts.push(Block::text(gap));
            }
            let cell = cells
                .get(column)
                .cloned()
                .unwrap_or_else(|| Block::text(""));
            let spare = width - cell.width();
            let left = match align(column) {
                Align::Left => 0,
                Align::Center => spare / 2,
                Align::Right => spare,
            };
            parts.extend([
                Block::text(" ".repeat(left)),
                cell,
                Block::text(" ".repeat(spare - left)),
            ]);
        }
        lines.extend(row(parts).lines);
    }
    let base = lines.len().saturating_sub(1) / 2;
    Block { lines, base }
}

#[derive(Clone, Copy)]
enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, PartialEq)]
enum Stop {
    End,
    Brace,
    Right,
}

struct Parser<'a> {
    rest: &'a str,
    display: bool,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.rest.chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let next = self.peek()?;
        self.rest = &self.rest[next.len_utf8()..];
        Some(next)
    }

    fn skip_space(&mut self) {
        self.rest = self.rest.trim_start();
    }

    fn name(&mut self) -> &'a str {
        let letters = self
            .rest
            .bytes()
            .take_while(u8::is_ascii_alphabetic)
            .count();
        let end = match letters {
            0 => self.peek().map_or(0, char::len_utf8),
            letters => letters,
        };
        let (name, rest) = self.rest.split_at(end);
        self.rest = rest;
        name
    }

    fn at_command(&self, name: &str) -> bool {
        self.rest
            .strip_prefix('\\')
            .and_then(|rest| rest.strip_prefix(name))
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphabetic()))
    }

    fn raw_group(&mut self) -> Option<&'a str> {
        self.skip_space();
        let body = self.rest.strip_prefix('{')?;
        let mut depth = 0;
        for (index, byte) in body.bytes().enumerate() {
            match byte {
                b'{' => depth += 1,
                b'}' if depth == 0 => {
                    self.rest = &body[index + 1..];
                    return Some(&body[..index]);
                }
                b'}' => depth -= 1,
                _ => {}
            }
        }
        None
    }

    fn expr(&mut self, stop: Stop) -> Option<Block> {
        if self.depth >= MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let result = self.expr_inner(stop);
        self.depth -= 1;
        result
    }

    fn expr_inner(&mut self, stop: Stop) -> Option<Block> {
        let mut parts = Vec::new();
        let mut space = false;
        loop {
            let Some(next) = self.peek() else {
                return (stop == Stop::End).then(|| row(parts));
            };
            match next {
                next if next.is_whitespace() => {
                    self.bump();
                    space = true;
                    continue;
                }
                '}' if stop == Stop::Brace => {
                    self.bump();
                    return Some(row(parts));
                }
                '}' => return None,
                '^' | '_' => {
                    self.bump();
                    let start = self.rest;
                    let body = self.inline_argument()?;
                    parts.push(Block::text(script(&body, next == '^')));
                    space = start[..start.len() - self.rest.len()].ends_with(char::is_whitespace);
                    continue;
                }
                _ => {}
            }
            if stop == Stop::Right && self.at_command("right") {
                return Some(row(parts));
            }
            let blocks = self.atom()?;
            if !blocks.is_empty() {
                if space
                    && parts
                        .last()
                        .is_some_and(|last: &Block| !last.lines[last.base].ends_with(' '))
                {
                    parts.push(Block::text(" "));
                }
                parts.extend(blocks);
                space = false;
            }
        }
    }

    fn argument(&mut self) -> Option<Block> {
        self.skip_space();
        match self.peek()? {
            '{' => {
                self.bump();
                self.expr(Stop::Brace)
            }
            '}' | '^' | '_' | '&' => None,
            _ => Some(row(self.atom()?)),
        }
    }

    fn inline_argument(&mut self) -> Option<String> {
        let display = std::mem::replace(&mut self.display, false);
        let argument = self.argument();
        self.display = display;
        Some(argument?.flat())
    }

    fn atom(&mut self) -> Option<Vec<Block>> {
        Some(vec![match self.bump()? {
            '{' => self.expr(Stop::Brace)?,
            '\\' => return self.command(),
            '&' | '#' | '%' | '$' => return None,
            '~' => Block::text(" "),
            '\'' => Block::text("′"),
            other => Block::text(other),
        }])
    }

    fn command(&mut self) -> Option<Vec<Block>> {
        if self.depth >= MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let result = self.command_inner();
        self.depth -= 1;
        result
    }

    fn command_inner(&mut self) -> Option<Vec<Block>> {
        let name = self.name();
        let text = |text: &str| Some(vec![Block::text(text)]);
        if let Some(symbol) = symbol(name) {
            let ordinary = symbol
                .chars()
                .all(|c| c.is_alphabetic() || "∂∇".contains(c));
            if ordinary && self.rest.trim_start().starts_with(char::is_alphanumeric) {
                self.skip_space();
            }
            return text(symbol);
        }
        if FUNCTIONS.contains(&name) {
            return text(name);
        }
        match name {
            "," | ":" | ";" | ">" | " " => text(" "),
            "quad" => text("  "),
            "qquad" => text("    "),
            "!" | "displaystyle" | "textstyle" | "scriptstyle" | "limits" | "nolimits" | "big"
            | "Big" | "bigg" | "Bigg" | "bigl" | "bigr" | "Bigl" | "Bigr" | "biggl" | "biggr"
            | "Biggl" | "Biggr" | "middle" => Some(Vec::new()),
            "{" | "}" | "%" | "$" | "&" | "#" | "_" => text(name),
            "|" => text("‖"),
            "left" => self.left(),
            "frac" | "dfrac" | "tfrac" | "cfrac" => {
                let (top, bottom) = (self.argument()?, self.argument()?);
                Some(vec![if self.display {
                    stacked(&top, &bottom, "─")
                } else {
                    Block::text(format!(
                        "{}/{}",
                        operand(&top.flat()),
                        operand(&bottom.flat())
                    ))
                }])
            }
            "binom" | "dbinom" | "tbinom" => {
                let (top, bottom) = (self.argument()?, self.argument()?);
                Some(if self.display {
                    let inner = stacked(&top, &bottom, " ");
                    let (height, base) = (inner.height(), inner.base);
                    vec![tall("(", height, base), inner, tall(")", height, base)]
                } else {
                    vec![Block::text(format!("C({}, {})", top.flat(), bottom.flat()))]
                })
            }
            "sqrt" => self.sqrt(),
            "text" | "textrm" | "textit" | "textbf" | "textsf" | "texttt" | "textnormal"
            | "mbox" | "hbox" => text(self.raw_group()?),
            "operatorname" | "mathrm" | "mathit" | "mathbf" | "mathsf" | "mathtt"
            | "mathnormal" | "boldsymbol" | "bm" | "pmb" => Some(vec![self.argument()?]),
            "mathbb" | "mathcal" | "mathscr" | "mathfrak" => {
                let letters = self.inline_argument()?;
                text(&letters.chars().map(|c| styled(name, c)).collect::<String>())
            }
            "hat" | "widehat" | "bar" | "overline" | "underline" | "tilde" | "widetilde"
            | "vec" | "overrightarrow" | "dot" | "ddot" | "check" | "acute" | "grave" | "breve" => {
                let mark = match name {
                    "hat" | "widehat" => '\u{302}',
                    "bar" => '\u{304}',
                    "overline" => '\u{305}',
                    "underline" => '\u{332}',
                    "tilde" | "widetilde" => '\u{303}',
                    "vec" | "overrightarrow" => '\u{20D7}',
                    "dot" => '\u{307}',
                    "ddot" => '\u{308}',
                    "check" => '\u{30C}',
                    "acute" => '\u{301}',
                    "grave" => '\u{300}',
                    _ => '\u{306}',
                };
                let body = self.inline_argument()?;
                if body.chars().count() > MAX_MARKED_LEN {
                    return None;
                }
                text(
                    &body
                        .chars()
                        .flat_map(|c| marked(c, mark))
                        .collect::<String>(),
                )
            }
            "not" => {
                self.skip_space();
                let next = row(self.atom()?).flat();
                text(match next.as_str() {
                    "=" => "≠",
                    "∈" => "∉",
                    "⊂" => "⊄",
                    "⊆" => "⊈",
                    "≡" => "≢",
                    "<" => "≮",
                    ">" => "≯",
                    "∃" => "∄",
                    _ => return text(&format!("{next}\u{338}")),
                })
            }
            "pmod" => text(&format!(" (mod {})", self.inline_argument()?)),
            "begin" => self.environment(),
            _ => None,
        }
    }

    fn delimiter(&mut self) -> Option<&'static str> {
        self.skip_space();
        Some(match self.bump()? {
            '.' => "",
            '(' => "(",
            ')' => ")",
            '[' => "[",
            ']' => "]",
            '|' => "|",
            '/' => "/",
            '<' => "⟨",
            '>' => "⟩",
            '\\' => match self.name() {
                "{" | "lbrace" => "{",
                "}" | "rbrace" => "}",
                "|" | "Vert" | "lVert" | "rVert" => "‖",
                name => symbol(name)?,
            },
            _ => return None,
        })
    }

    fn left(&mut self) -> Option<Vec<Block>> {
        let open = self.delimiter()?;
        let inner = self.expr(Stop::Right)?;
        self.rest = self.rest.strip_prefix("\\right")?;
        let close = self.delimiter()?;
        let (height, base) = (inner.height(), inner.base);
        Some(vec![
            tall(open, height, base),
            inner,
            tall(close, height, base),
        ])
    }

    fn sqrt(&mut self) -> Option<Vec<Block>> {
        self.skip_space();
        let index = match self.rest.strip_prefix('[') {
            Some(rest) => {
                let (index, rest) = rest.split_once(']')?;
                self.rest = rest;
                Some(parse_with_depth(index, false, self.depth)?.flat())
            }
            None => None,
        };
        let radical = match index.as_deref() {
            None => "√".to_owned(),
            Some("3") => "∛".to_owned(),
            Some("4") => "∜".to_owned(),
            Some(index) => format!("{}√", script(index, true).trim_start_matches('^')),
        };
        let body = self.argument()?;
        let height = body.height();
        if height == 1 {
            return Some(vec![Block::text(format!(
                "{radical}{}",
                operand(&body.flat())
            ))]);
        }
        let width = body.width();
        let mut lines = vec![format!("{}{}", " ".repeat(height + 1), "_".repeat(width))];
        for (row, line) in body.lines.iter().enumerate() {
            let slope = if row + 1 == height {
                format!("╲╱{}", " ".repeat(height - 1))
            } else {
                format!("{}╱{}", " ".repeat(height - row), " ".repeat(row))
            };
            lines.push(format!("{slope}{line}"));
        }
        let mut blocks = Vec::new();
        if let Some(index) = &index {
            blocks.push(Block::text(script(index, true).trim_start_matches('^')));
        }
        blocks.push(Block {
            lines,
            base: body.base + 1,
        });
        Some(blocks)
    }

    fn environment(&mut self) -> Option<Vec<Block>> {
        let name = self.raw_group()?;
        let (begin, end) = (format!("\\begin{{{name}}}"), format!("\\end{{{name}}}"));
        let mut depth = 0;
        let mut index = 0;
        let length = loop {
            let rest = &self.rest[index..];
            if rest.starts_with(&end) {
                if depth == 0 {
                    break index;
                }
                depth -= 1;
                index += end.len();
            } else if rest.starts_with(&begin) {
                depth += 1;
                index += begin.len();
            } else {
                index += rest.chars().next()?.len_utf8();
            }
        };
        let mut body = &self.rest[..length];
        self.rest = &self.rest[length + end.len()..];
        let name = name.trim_end_matches('*');
        if name == "array" {
            let mut spec = Parser {
                rest: body,
                display: false,
                depth: self.depth,
            };
            spec.raw_group()?;
            body = spec.rest;
        }
        let (open, close, gap, align): (&str, &str, &str, fn(usize) -> Align) = match name {
            "matrix" | "smallmatrix" | "array" => ("", "", "  ", |_| Align::Center),
            "pmatrix" => ("(", ")", "  ", |_| Align::Center),
            "bmatrix" => ("[", "]", "  ", |_| Align::Center),
            "Bmatrix" => ("{", "}", "  ", |_| Align::Center),
            "vmatrix" => ("|", "|", "  ", |_| Align::Center),
            "Vmatrix" => ("‖", "‖", "  ", |_| Align::Center),
            "cases" => ("{", "", "  ", |_| Align::Left),
            "aligned" | "align" | "alignat" | "split" | "eqnarray" => ("", "", " ", |column| {
                if column % 2 == 0 {
                    Align::Right
                } else {
                    Align::Left
                }
            }),
            "gathered" | "gather" | "equation" | "multline" => ("", "", " ", |_| Align::Center),
            _ => return None,
        };
        let rows = split_rows(body)
            .into_iter()
            .map(|cells| {
                cells
                    .into_iter()
                    .map(|cell| parse_with_depth(cell, self.display, self.depth))
                    .collect::<Option<Vec<_>>>()
            })
            .collect::<Option<Vec<_>>>()?;
        if !self.display {
            let rows: Vec<String> = rows
                .iter()
                .map(|cells| {
                    let cells: Vec<String> = cells.iter().map(Block::flat).collect();
                    cells.join(if gap == " " { " " } else { ", " })
                })
                .collect();
            let joined = rows.join("; ");
            return Some(vec![Block::text(if name == "cases" {
                format!("{{ {joined} }}")
            } else {
                format!("{open}{joined}{close}")
            })]);
        }
        let inner = grid(&rows, align, gap);
        let (height, base) = (inner.height(), inner.base);
        let side = |delimiter: &str| match delimiter {
            "" => None,
            delimiter => Some(tall(delimiter, height, base)),
        };
        let pad = |delimiter: &str| (!delimiter.is_empty()).then(|| Block::text(" "));
        Some(
            [side(open), pad(open), Some(inner), pad(close), side(close)]
                .into_iter()
                .flatten()
                .collect(),
        )
    }
}

fn split_rows(body: &str) -> Vec<Vec<&str>> {
    let bytes = body.as_bytes();
    let mut rows = vec![Vec::new()];
    let mut depth = 0i32;
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        let rest = &bytes[index..];
        match bytes[index] {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            b'\\' if rest.starts_with(b"\\begin") => depth += 1,
            b'\\' if rest.starts_with(b"\\end") => depth -= 1,
            b'\\' if depth == 0 && rest.starts_with(b"\\\\") => {
                rows.last_mut().unwrap().push(&body[start..index]);
                rows.push(Vec::new());
                index += 2;
                start = index;
                continue;
            }
            b'\\' => {
                index += 2;
                continue;
            }
            b'&' if depth == 0 => {
                rows.last_mut().unwrap().push(&body[start..index]);
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    rows.last_mut()
        .unwrap()
        .push(&body[start.min(body.len())..]);
    for cell in rows.iter_mut().flatten() {
        *cell = cell.trim();
        if let Some(rest) = cell.strip_prefix("\\hline") {
            *cell = rest.trim();
        }
    }
    if rows.len() > 1
        && rows
            .last()
            .is_some_and(|row| row.iter().all(|cell| cell.is_empty()))
    {
        rows.pop();
    }
    rows
}

fn operand(text: &str) -> String {
    if text.chars().count() > 1
        && text.contains([
            ' ', '+', '-', '−', '±', '∓', '=', '<', '>', '/', ',', '·', '×', '÷',
        ])
    {
        format!("({text})")
    } else {
        text.to_owned()
    }
}

fn glyph(c: char, sup: bool) -> Option<char> {
    let (plain, glyphs) = if sup {
        (SUP_PLAIN, SUP)
    } else {
        (SUB_PLAIN, SUB)
    };
    glyphs.chars().nth(plain.chars().position(|p| p == c)?)
}

fn script(body: &str, sup: bool) -> String {
    let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    if let Some(glyphs) = compact
        .chars()
        .map(|c| glyph(c, sup))
        .collect::<Option<String>>()
    {
        return glyphs;
    }
    let mark = if sup { '^' } else { '_' };
    if compact.chars().count() == 1 {
        format!("{mark}{compact}")
    } else {
        format!("{mark}({})", body.trim())
    }
}

fn marked(c: char, mark: char) -> Vec<char> {
    if c.is_whitespace() {
        vec![c]
    } else {
        vec![c, mark]
    }
}

fn styled(font: &str, c: char) -> char {
    let exception = match (font, c) {
        ("mathbb", 'C') => 'ℂ',
        ("mathbb", 'H') => 'ℍ',
        ("mathbb", 'N') => 'ℕ',
        ("mathbb", 'P') => 'ℙ',
        ("mathbb", 'Q') => 'ℚ',
        ("mathbb", 'R') => 'ℝ',
        ("mathbb", 'Z') => 'ℤ',
        ("mathcal" | "mathscr", 'B') => 'ℬ',
        ("mathcal" | "mathscr", 'E') => 'ℰ',
        ("mathcal" | "mathscr", 'F') => 'ℱ',
        ("mathcal" | "mathscr", 'H') => 'ℋ',
        ("mathcal" | "mathscr", 'I') => 'ℐ',
        ("mathcal" | "mathscr", 'L') => 'ℒ',
        ("mathcal" | "mathscr", 'M') => 'ℳ',
        ("mathcal" | "mathscr", 'R') => 'ℛ',
        ("mathcal" | "mathscr", 'e') => 'ℯ',
        ("mathcal" | "mathscr", 'g') => 'ℊ',
        ("mathcal" | "mathscr", 'o') => 'ℴ',
        ("mathfrak", 'C') => 'ℭ',
        ("mathfrak", 'H') => 'ℌ',
        ("mathfrak", 'I') => 'ℑ',
        ("mathfrak", 'R') => 'ℜ',
        ("mathfrak", 'Z') => 'ℨ',
        _ => '\0',
    };
    if exception != '\0' {
        return exception;
    }
    let (upper, lower) = match font {
        "mathbb" => (0x1D538, 0x1D552),
        "mathfrak" => (0x1D504, 0x1D51E),
        _ => (0x1D49C, 0x1D4B6),
    };
    let code = match c {
        'A'..='Z' => upper + (c as u32 - 'A' as u32),
        'a'..='z' => lower + (c as u32 - 'a' as u32),
        '0'..='9' if font == "mathbb" => 0x1D7D8 + (c as u32 - '0' as u32),
        _ => return c,
    };
    char::from_u32(code).unwrap_or(c)
}

const FUNCTIONS: &[&str] = &[
    "sin", "cos", "tan", "cot", "sec", "csc", "arcsin", "arccos", "arctan", "sinh", "cosh", "tanh",
    "coth", "log", "ln", "lg", "exp", "lim", "limsup", "liminf", "max", "min", "sup", "inf", "det",
    "dim", "ker", "deg", "gcd", "lcm", "arg", "Pr", "hom", "mod", "bmod", "argmax", "argmin", "tr",
    "rank", "sgn",
];

fn symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" | "varepsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" => "θ",
        "vartheta" => "ϑ",
        "iota" => "ι",
        "kappa" => "κ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "omicron" => "ο",
        "pi" => "π",
        "varpi" => "ϖ",
        "rho" => "ρ",
        "varrho" => "ϱ",
        "sigma" => "σ",
        "varsigma" => "ς",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" => "ϕ",
        "varphi" => "φ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Upsilon" => "Υ",
        "Phi" => "Φ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        "aleph" => "ℵ",
        "beth" => "ℶ",
        "sum" => "∑",
        "prod" => "∏",
        "coprod" => "∐",
        "int" => "∫",
        "iint" => "∬",
        "iiint" => "∭",
        "oint" => "∮",
        "bigcup" => "⋃",
        "bigcap" => "⋂",
        "bigoplus" => "⨁",
        "bigotimes" => "⨂",
        "bigvee" => "⋁",
        "bigwedge" => "⋀",
        "pm" => "±",
        "mp" => "∓",
        "times" => "×",
        "div" => "÷",
        "cdot" | "cdotp" => "·",
        "ast" => "∗",
        "star" => "⋆",
        "circ" => "∘",
        "bullet" => "•",
        "oplus" => "⊕",
        "ominus" => "⊖",
        "otimes" => "⊗",
        "odot" => "⊙",
        "cup" => "∪",
        "cap" => "∩",
        "setminus" => "∖",
        "wedge" | "land" => "∧",
        "vee" | "lor" => "∨",
        "neg" | "lnot" => "¬",
        "dagger" => "†",
        "ddagger" => "‡",
        "wr" => "≀",
        "diamond" => "⋄",
        "le" | "leq" => "≤",
        "ge" | "geq" => "≥",
        "ne" | "neq" => "≠",
        "approx" => "≈",
        "equiv" => "≡",
        "sim" => "∼",
        "simeq" => "≃",
        "cong" => "≅",
        "propto" => "∝",
        "ll" => "≪",
        "gg" => "≫",
        "prec" => "≺",
        "succ" => "≻",
        "preceq" => "⪯",
        "succeq" => "⪰",
        "in" => "∈",
        "notin" => "∉",
        "ni" => "∋",
        "subset" => "⊂",
        "supset" => "⊃",
        "subseteq" => "⊆",
        "supseteq" => "⊇",
        "subsetneq" => "⊊",
        "supsetneq" => "⊋",
        "mid" => "∣",
        "parallel" => "∥",
        "perp" => "⊥",
        "vdash" => "⊢",
        "models" => "⊨",
        "doteq" => "≐",
        "asymp" => "≍",
        "coloneqq" => "≔",
        "to" | "rightarrow" => "→",
        "gets" | "leftarrow" => "←",
        "leftrightarrow" => "↔",
        "Rightarrow" => "⇒",
        "Leftarrow" => "⇐",
        "Leftrightarrow" => "⇔",
        "implies" | "Longrightarrow" => "⟹",
        "impliedby" | "Longleftarrow" => "⟸",
        "iff" | "Longleftrightarrow" => "⟺",
        "mapsto" => "↦",
        "longmapsto" => "⟼",
        "longrightarrow" => "⟶",
        "longleftarrow" => "⟵",
        "uparrow" => "↑",
        "downarrow" => "↓",
        "Uparrow" => "⇑",
        "Downarrow" => "⇓",
        "updownarrow" => "↕",
        "hookrightarrow" => "↪",
        "hookleftarrow" => "↩",
        "rightharpoonup" => "⇀",
        "nearrow" => "↗",
        "searrow" => "↘",
        "leadsto" => "⇝",
        "infty" => "∞",
        "partial" => "∂",
        "nabla" => "∇",
        "forall" => "∀",
        "exists" => "∃",
        "nexists" => "∄",
        "emptyset" | "varnothing" => "∅",
        "hbar" => "ℏ",
        "ell" => "ℓ",
        "Re" => "ℜ",
        "Im" => "ℑ",
        "wp" => "℘",
        "angle" => "∠",
        "triangle" => "△",
        "square" | "Box" => "□",
        "blacksquare" => "■",
        "checkmark" => "✓",
        "top" => "⊤",
        "bot" => "⊥",
        "prime" => "′",
        "degree" => "°",
        "ldots" | "dots" | "dotsc" | "dotsb" => "…",
        "cdots" => "⋯",
        "vdots" => "⋮",
        "ddots" => "⋱",
        "therefore" => "∴",
        "because" => "∵",
        "langle" => "⟨",
        "rangle" => "⟩",
        "lceil" => "⌈",
        "rceil" => "⌉",
        "lfloor" => "⌊",
        "rfloor" => "⌋",
        "vert" | "lvert" | "rvert" => "|",
        "Vert" | "lVert" | "rVert" => "‖",
        "backslash" => "\\",
        "lbrace" => "{",
        "rbrace" => "}",
        "sharp" => "♯",
        "flat" => "♭",
        "natural" => "♮",
        "clubsuit" => "♣",
        "diamondsuit" => "♢",
        "heartsuit" => "♡",
        "spadesuit" => "♠",
        "surd" => "√",
        "colon" => ":",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inline(source: &str) -> Option<String> {
        render(source, false).map(|lines| lines.join("\n"))
    }

    fn display(source: &str) -> Vec<String> {
        render(source, true).unwrap()
    }

    #[test]
    fn script_tables_line_up() {
        assert_eq!(SUP_PLAIN.chars().count(), SUP.chars().count());
        assert_eq!(SUB_PLAIN.chars().count(), SUB.chars().count());
    }

    #[test]
    fn symbols_and_scripts_use_unicode() {
        for (source, expected) in [
            (r"\alpha_i^2", "αᵢ²"),
            (r"e^x", "eˣ"),
            (r"e^{-x}", "e⁻ˣ"),
            (r"\sigma^2 = \frac{1}{N}", "σ² = 1/N"),
            (r"\sum_{i=1}^{n} x_i", "∑ᵢ₌₁ⁿ xᵢ"),
            (r"A^T A^{-1}", "Aᵀ A⁻¹"),
            (r"90^\circ", "90°"),
            (r"x_{i,j}", "xᵢ,ⱼ"),
            (r"\forall x \in \mathbb{R}", "∀ x ∈ ℝ"),
            (r"\hat{y}", "y\u{302}"),
            (r"\alpha x + \partial f", "αx + ∂f"),
            (r"\Sigma \Omega \nabla \infty", "Σ Ω ∇ ∞"),
            (r"x \not= y", "x ≠ y"),
        ] {
            assert_eq!(inline(source).as_deref(), Some(expected), "{source}");
        }
    }

    #[test]
    fn scripts_without_a_unicode_glyph_stay_readable() {
        for (source, expected) in [
            (r"e^{i\pi}", "e^(iπ)"),
            (r"x^q", "x^q"),
            (r"\lim_{x \to 0} f(x)", "lim_(x → 0) f(x)"),
            (r"e^{x^2}", "e^(x²)"),
            (r"\nabla_\theta J", "∇_θ J"),
        ] {
            assert_eq!(inline(source).as_deref(), Some(expected), "{source}");
        }
    }

    #[test]
    fn inline_structures_render_on_one_line() {
        for (source, expected) in [
            (r"\frac{a+b}{2}", "(a+b)/2"),
            (r"\frac{\partial f}{\partial x}", "∂f/∂x"),
            (r"\sqrt{x}", "√x"),
            (r"\sqrt{x+1}", "√(x+1)"),
            (r"\sqrt[3]{8}", "∛8"),
            (r"\left( \frac{a}{b} \right)^2", "(a/b)²"),
            (r"\text{if } x > 0", "if x > 0"),
            (
                r"\begin{pmatrix} 1 & 0 \\ 0 & 1 \end{pmatrix}",
                "(1, 0; 0, 1)",
            ),
            (r"\binom{n}{k}", "C(n, k)"),
            (r"\operatorname{softmax}(z)", "softmax(z)"),
        ] {
            assert_eq!(inline(source).as_deref(), Some(expected), "{source}");
        }
    }

    #[test]
    fn display_math_stacks_fractions_and_matrices() {
        assert_eq!(display(r"\frac{a+b}{2}"), [" a+b", "─────", "  2"]);
        assert_eq!(
            display(r"I = \begin{bmatrix} 1 & 0 \\ 0 & 1 \end{bmatrix}"),
            ["I = ⎡ 1  0 ⎤", "    ⎣ 0  1 ⎦"]
        );
        assert_eq!(
            display(r"\left( \frac{1}{2} \right)"),
            ["⎛ 1 ⎞", "⎜───⎟", "⎝ 2 ⎠"]
        );
        assert_eq!(
            display(r"|x| = \begin{cases} x & x \ge 0 \\ -x & x < 0 \end{cases}"),
            ["|x| = ⎰ x   x ≥ 0", "      ⎱ -x  x < 0"]
        );
        assert_eq!(
            display(r"\begin{aligned} a &= b \\ cc &= d \end{aligned}"),
            [" a = b", "cc = d"]
        );
        assert_eq!(display(r"a = b \\ c = d"), ["a = b", "c = d"]);
        assert_eq!(
            display(r"\sqrt{\frac{1}{N}}"),
            ["    ___", "   ╱ 1", "  ╱ ───", "╲╱   N"]
        );
    }

    #[test]
    fn oversized_or_deeply_nested_math_falls_back() {
        let mut nested = "a".to_owned();
        for _ in 0..MAX_DEPTH {
            nested = format!(r"\frac{{{nested}}}{{b}}");
        }
        assert!(inline(&nested).is_none());
        let mut accented = "a".to_owned();
        for _ in 0..20 {
            accented = format!(r"\hat{{{accented}}}");
        }
        assert!(inline(&accented).is_none());
        let chained = format!("{}a", r"\hat ".repeat(MAX_DEPTH));
        assert!(inline(&chained).is_none());
        assert!(inline(&"x".repeat(MAX_SOURCE_LEN + 1)).is_none());
    }

    #[test]
    fn unsupported_notation_returns_none() {
        for source in [r"\unknown{x}", r"\frac{a}", r"x^{", r"a & b", r"\left( x"] {
            assert!(inline(source).is_none(), "{source}");
        }
    }

    #[test]
    fn bracket_delimiters_become_dollar_math_outside_code() {
        let delimited = |text| delimit(text).0.into_owned();
        assert_eq!(delimited("a \\(x^2\\) b"), "a $x^2$ b");
        assert_eq!(delimited("界 \\(x^2\\) 界"), "界 $x^2$ 界");
        assert_eq!(delimited("\\[\nx\n- y\n\\]"), "$$x - y$$");
        assert_eq!(delimited("$$\na \\\\\n-b\n$$"), "$$a \\\\ -b$$");
        assert_eq!(delimited("`\\(x\\)` \\(y\\)"), "`\\(x\\)` $y$");
        assert_eq!(delimited("```\n\\[x\\]\n```"), "```\n\\[x\\]\n```");
        assert_eq!(delimited("still \\[streaming"), "still \\[streaming");
        assert_eq!(delimited("\\[a\n\nb\\]"), "\\[a\n\nb\\]");
        assert_eq!(delimit("a \\(b\\) \\(c\\)").1, [2, 6]);
    }

    #[test]
    fn original_ranges_accumulate_independent_rewrite_lengths() {
        let original = "before \\(x\\) middle \\(y\\) after";
        let (delimited, _, edits) = delimit(original);
        assert_eq!(
            original_range(&edits, 0..delimited.len()),
            0..original.len()
        );
    }

    #[test]
    fn prose_with_dollar_signs_is_not_math() {
        assert!(!looks_like_math("5/", Some('1')));
        assert!(!looks_like_math("SRC/", Some('D')));
        assert!(!looks_like_math("a b", None));
        assert!(looks_like_math("x", Some('.')));
        assert!(looks_like_math(r"\alpha", None));
        assert!(looks_like_math("x^2", Some(' ')));
        assert!(!looks_like_math("x^2", Some('0')));
    }
}
