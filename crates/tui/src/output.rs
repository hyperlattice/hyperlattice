use ratatui::backend::WindowSize;
use ratatui::backend::{Backend, ClearType, IntoCrossterm};
use ratatui::buffer::Cell;
use ratatui::crossterm::cursor::{Hide, MoveTo, Show};
use ratatui::crossterm::style::{
    Attribute as CrosstermAttribute, Color as CrosstermColor, Colored, SetAttribute,
    SetBackgroundColor, SetForegroundColor, SetUnderlineColor,
};
use ratatui::crossterm::terminal::{self, Clear};
use ratatui::crossterm::{execute, queue};
use ratatui::layout::{Position, Size};
use ratatui::style::Modifier;
use std::io::{self, Write};

pub struct BatchBackend<W> {
    writer: W,
    output: Vec<u8>,
    text: String,
}

fn push_u16(output: &mut Vec<u8>, value: u16) {
    let mut digits = [0_u8; 5];
    let mut index = digits.len();
    let mut value = value;
    loop {
        index -= 1;
        digits[index] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    output.extend_from_slice(&digits[index..]);
}

fn push_color_body(output: &mut Vec<u8>, color: CrosstermColor) {
    match color {
        CrosstermColor::Black => output.extend_from_slice(b"5;0"),
        CrosstermColor::DarkGrey => output.extend_from_slice(b"5;8"),
        CrosstermColor::Red => output.extend_from_slice(b"5;9"),
        CrosstermColor::DarkRed => output.extend_from_slice(b"5;1"),
        CrosstermColor::Green => output.extend_from_slice(b"5;10"),
        CrosstermColor::DarkGreen => output.extend_from_slice(b"5;2"),
        CrosstermColor::Yellow => output.extend_from_slice(b"5;11"),
        CrosstermColor::DarkYellow => output.extend_from_slice(b"5;3"),
        CrosstermColor::Blue => output.extend_from_slice(b"5;12"),
        CrosstermColor::DarkBlue => output.extend_from_slice(b"5;4"),
        CrosstermColor::Magenta => output.extend_from_slice(b"5;13"),
        CrosstermColor::DarkMagenta => output.extend_from_slice(b"5;5"),
        CrosstermColor::Cyan => output.extend_from_slice(b"5;14"),
        CrosstermColor::DarkCyan => output.extend_from_slice(b"5;6"),
        CrosstermColor::White => output.extend_from_slice(b"5;15"),
        CrosstermColor::Grey => output.extend_from_slice(b"5;7"),
        CrosstermColor::Rgb { r, g, b } => {
            output.extend_from_slice(b"2;");
            push_u16(output, u16::from(r));
            output.push(b';');
            push_u16(output, u16::from(g));
            output.push(b';');
            push_u16(output, u16::from(b));
        }
        CrosstermColor::AnsiValue(value) => {
            output.extend_from_slice(b"5;");
            push_u16(output, u16::from(value));
        }
        _ => {}
    }
}

fn push_colored(
    output: &mut Vec<u8>,
    prefix: &'static [u8],
    reset: &'static [u8],
    color: CrosstermColor,
) {
    if Colored::ansi_color_disabled_memoized() {
        return;
    }
    if color == CrosstermColor::Reset {
        output.extend_from_slice(reset);
    } else {
        output.extend_from_slice(prefix);
        push_color_body(output, color);
    }
}

fn push_colors(output: &mut Vec<u8>, fg: CrosstermColor, bg: CrosstermColor) {
    output.extend_from_slice(b"\x1b[");
    push_colored(output, b"38;", b"39", fg);
    output.push(b';');
    push_colored(output, b"48;", b"49", bg);
    output.push(b'm');
}

fn push_color(
    output: &mut Vec<u8>,
    prefix: &'static [u8],
    reset: &'static [u8],
    color: CrosstermColor,
) {
    output.extend_from_slice(b"\x1b[");
    push_colored(output, prefix, reset, color);
    output.push(b'm');
}

fn push_underline_color(output: &mut Vec<u8>, color: CrosstermColor) {
    output.extend_from_slice(b"\x1b[");
    push_colored(output, b"58;", b"59", color);
    output.push(b'm');
}

fn push_move_to(output: &mut Vec<u8>, x: u16, y: u16) {
    output.extend_from_slice(b"\x1b[");
    push_u16(output, y + 1);
    output.push(b';');
    push_u16(output, x + 1);
    output.push(b'H');
}

fn push_attribute(output: &mut Vec<u8>, attribute: CrosstermAttribute) {
    let code: &[u8] = match attribute {
        CrosstermAttribute::Reset => b"0",
        CrosstermAttribute::Bold => b"1",
        CrosstermAttribute::Dim => b"2",
        CrosstermAttribute::Italic => b"3",
        CrosstermAttribute::Underlined => b"4",
        CrosstermAttribute::SlowBlink => b"5",
        CrosstermAttribute::RapidBlink => b"6",
        CrosstermAttribute::Reverse => b"7",
        CrosstermAttribute::Hidden => b"8",
        CrosstermAttribute::CrossedOut => b"9",
        CrosstermAttribute::NoBold => b"21",
        CrosstermAttribute::NormalIntensity => b"22",
        CrosstermAttribute::NoItalic => b"23",
        CrosstermAttribute::NoUnderline => b"24",
        CrosstermAttribute::NoBlink => b"25",
        CrosstermAttribute::NoReverse => b"27",
        CrosstermAttribute::NoHidden => b"28",
        CrosstermAttribute::NotCrossedOut => b"29",
        _ => return,
    };
    output.extend_from_slice(b"\x1b[");
    output.extend_from_slice(code);
    output.push(b'm');
}

impl<W: Write> BatchBackend<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            output: Vec::new(),
            text: String::new(),
        }
    }

    fn queue_modifier_diff(output: &mut Vec<u8>, from: Modifier, to: Modifier) -> io::Result<()> {
        let removed = from - to;
        if removed.contains(Modifier::REVERSED) {
            push_attribute(output, CrosstermAttribute::NoReverse);
        }
        let reset_intensity = removed.contains(Modifier::BOLD) || removed.contains(Modifier::DIM);
        if reset_intensity {
            push_attribute(output, CrosstermAttribute::NormalIntensity);
            if to.contains(Modifier::DIM) {
                push_attribute(output, CrosstermAttribute::Dim);
            }
            if to.contains(Modifier::BOLD) {
                push_attribute(output, CrosstermAttribute::Bold);
            }
        }
        if removed.contains(Modifier::ITALIC) {
            push_attribute(output, CrosstermAttribute::NoItalic);
        }
        if removed.contains(Modifier::UNDERLINED) {
            push_attribute(output, CrosstermAttribute::NoUnderline);
        }
        if removed.contains(Modifier::CROSSED_OUT) {
            push_attribute(output, CrosstermAttribute::NotCrossedOut);
        }
        if removed.contains(Modifier::HIDDEN) {
            push_attribute(output, CrosstermAttribute::NoHidden);
        }
        if removed.contains(Modifier::SLOW_BLINK) || removed.contains(Modifier::RAPID_BLINK) {
            push_attribute(output, CrosstermAttribute::NoBlink);
        }

        let added = to - from;
        if added.contains(Modifier::REVERSED) {
            push_attribute(output, CrosstermAttribute::Reverse);
        }
        if added.contains(Modifier::BOLD) && !reset_intensity {
            push_attribute(output, CrosstermAttribute::Bold);
        }
        if added.contains(Modifier::ITALIC) {
            push_attribute(output, CrosstermAttribute::Italic);
        }
        if added.contains(Modifier::UNDERLINED) {
            push_attribute(output, CrosstermAttribute::Underlined);
        }
        if added.contains(Modifier::DIM) && !reset_intensity {
            push_attribute(output, CrosstermAttribute::Dim);
        }
        if added.contains(Modifier::CROSSED_OUT) {
            push_attribute(output, CrosstermAttribute::CrossedOut);
        }
        if added.contains(Modifier::HIDDEN) {
            push_attribute(output, CrosstermAttribute::Hidden);
        }
        if added.contains(Modifier::SLOW_BLINK) {
            push_attribute(output, CrosstermAttribute::SlowBlink);
        }
        if added.contains(Modifier::RAPID_BLINK) {
            push_attribute(output, CrosstermAttribute::RapidBlink);
        }
        Ok(())
    }
}

impl<W: Write> Backend for BatchBackend<W> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.output.clear();
        self.text.clear();
        let output = &mut self.output;
        let text = &mut self.text;
        let mut fg = ratatui::style::Color::Reset;
        let mut bg = ratatui::style::Color::Reset;
        let mut underline_color = ratatui::style::Color::Reset;
        let mut modifier = Modifier::empty();
        let mut last_pos: Option<Position> = None;
        for (x, y, cell) in content {
            if !matches!(last_pos, Some(p) if x == p.x + 1 && y == p.y) {
                if !text.is_empty() {
                    output.extend_from_slice(text.as_bytes());
                    text.clear();
                }
                push_move_to(output, x, y);
            }
            last_pos = Some(Position { x, y });
            if cell.modifier != modifier {
                if !text.is_empty() {
                    output.extend_from_slice(text.as_bytes());
                    text.clear();
                }
                Self::queue_modifier_diff(output, modifier, cell.modifier)?;
                modifier = cell.modifier;
            }
            let fg_changed = cell.fg != fg;
            let bg_changed = cell.bg != bg;
            if fg_changed && bg_changed {
                if !text.is_empty() {
                    output.extend_from_slice(text.as_bytes());
                    text.clear();
                }
                push_colors(output, cell.fg.into_crossterm(), cell.bg.into_crossterm());
                fg = cell.fg;
                bg = cell.bg;
            } else if fg_changed {
                if !text.is_empty() {
                    output.extend_from_slice(text.as_bytes());
                    text.clear();
                }
                push_color(output, b"38;", b"39", cell.fg.into_crossterm());
                fg = cell.fg;
            } else if bg_changed {
                if !text.is_empty() {
                    output.extend_from_slice(text.as_bytes());
                    text.clear();
                }
                push_color(output, b"48;", b"49", cell.bg.into_crossterm());
                bg = cell.bg;
            }
            if cell.underline_color != underline_color {
                if !text.is_empty() {
                    output.extend_from_slice(text.as_bytes());
                    text.clear();
                }
                push_underline_color(output, cell.underline_color.into_crossterm());
                underline_color = cell.underline_color;
            }
            text.push_str(cell.symbol());
        }
        if !text.is_empty() {
            output.extend_from_slice(text.as_bytes());
        }
        queue!(
            output,
            SetForegroundColor(ratatui::crossterm::style::Color::Reset),
            SetBackgroundColor(ratatui::crossterm::style::Color::Reset),
            SetUnderlineColor(ratatui::crossterm::style::Color::Reset),
            SetAttribute(CrosstermAttribute::Reset),
        )?;
        self.writer.write_all(&self.output)
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        for _ in 0..n {
            queue!(self.writer, ratatui::crossterm::style::Print("\n"))?;
        }
        self.writer.flush()
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        execute!(self.writer, Hide)
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        execute!(self.writer, Show)
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        ratatui::crossterm::cursor::position()
            .map(|(x, y)| Position { x, y })
            .map_err(io::Error::other)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        let Position { x, y } = position.into();
        execute!(self.writer, MoveTo(x, y))
    }

    fn clear(&mut self) -> io::Result<()> {
        self.clear_region(ClearType::All)
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        execute!(
            self.writer,
            Clear(match clear_type {
                ClearType::All => terminal::ClearType::All,
                ClearType::AfterCursor => terminal::ClearType::FromCursorDown,
                ClearType::BeforeCursor => terminal::ClearType::FromCursorUp,
                ClearType::CurrentLine => terminal::ClearType::CurrentLine,
                ClearType::UntilNewLine => terminal::ClearType::UntilNewLine,
            })
        )
    }

    fn size(&self) -> io::Result<Size> {
        let (width, height) = terminal::size()?;
        Ok(Size { width, height })
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        let terminal::WindowSize {
            columns,
            rows,
            width,
            height,
        } = terminal::window_size()?;
        Ok(WindowSize {
            columns_rows: Size {
                width: columns,
                height: rows,
            },
            pixels: Size { width, height },
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::{Color, Style};

    struct CountingWriter {
        writes: usize,
        bytes: Vec<u8>,
    }

    impl Write for CountingWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[derive(Clone, Default)]
    struct SharedWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl Write for SharedWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn draw_matches_crossterm_output_bytes() {
        let styles = [
            Style::default(),
            Style::default().fg(Color::Red).bg(Color::Black),
            Style::default()
                .fg(Color::Cyan)
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        ];
        let mut cells = Vec::new();
        for y in 0..3_u16 {
            for x in 0..12_u16 {
                let mut cell = Cell::default();
                cell.set_symbol(if (x + y) % 5 == 0 { "" } else { "x" });
                cell.set_style(styles[((x + y) % 3) as usize]);
                cells.push((x, y, cell));
            }
        }
        let content = || cells.iter().map(|(x, y, cell)| (*x, *y, cell));

        let crossterm_writer = SharedWriter::default();
        let mut crossterm = ratatui::backend::CrosstermBackend::new(crossterm_writer.clone());
        crossterm.draw(content()).unwrap();

        let batch_writer = SharedWriter::default();
        let mut batch = BatchBackend::new(batch_writer.clone());
        batch.draw(content()).unwrap();

        assert_eq!(
            batch_writer.0.lock().unwrap().as_slice(),
            crossterm_writer.0.lock().unwrap().as_slice()
        );
    }

    #[test]
    fn unchanged_color_channels_are_not_reemitted() {
        let writer = SharedWriter::default();
        let mut backend = BatchBackend::new(writer.clone());
        let mut first = Cell::default();
        first.set_symbol("a");
        first.set_style(Style::default().fg(Color::Red));
        let mut second = Cell::default();
        second.set_symbol("b");
        second.set_style(Style::default().fg(Color::Cyan));
        let cells = [first, second];
        backend
            .draw(
                cells
                    .iter()
                    .enumerate()
                    .map(|(x, cell)| (x as u16, 0, cell)),
            )
            .unwrap();
        let bytes = writer.0.lock().unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("\x1b[38;5;1m"));
        assert!(text.contains("\x1b[38;5;6m"));
        let first_color = text.find("\x1b[38;5;1m").unwrap();
        let first_reset = text.find("\x1b[39m").unwrap();
        assert!(!text[first_color..first_reset].contains("49"));
    }

    #[test]
    fn draw_batches_adjacent_cells_into_one_write() {
        let writer = CountingWriter {
            writes: 0,
            bytes: Vec::new(),
        };
        let mut backend = BatchBackend::new(writer);
        let style = Style::default().fg(Color::Red);
        let mut cells = Vec::new();
        for index in 0..4 {
            let mut cell = Cell::default();
            cell.set_symbol("x");
            cell.set_style(style);
            cells.push((index, 0, cell));
        }
        backend
            .draw(cells.iter().map(|(x, y, cell)| (*x, *y, cell)))
            .unwrap();
        let writer = backend.writer;
        assert_eq!(writer.writes, 1);
        assert!(writer.bytes.windows(4).any(|bytes| bytes == b"xxxx"));
    }
}
