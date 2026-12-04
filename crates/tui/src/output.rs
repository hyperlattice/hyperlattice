use ratatui::backend::WindowSize;
use ratatui::backend::{Backend, ClearType, IntoCrossterm};
use ratatui::buffer::Cell;
use ratatui::crossterm::cursor::{Hide, MoveTo, Show};
use ratatui::crossterm::style::{
    Attribute as CrosstermAttribute, Colors as CrosstermColors, SetAttribute, SetBackgroundColor,
    SetColors, SetForegroundColor, SetUnderlineColor,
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
            queue!(output, SetAttribute(CrosstermAttribute::NoReverse))?;
        }
        let reset_intensity = removed.contains(Modifier::BOLD) || removed.contains(Modifier::DIM);
        if reset_intensity {
            queue!(output, SetAttribute(CrosstermAttribute::NormalIntensity))?;
            if to.contains(Modifier::DIM) {
                queue!(output, SetAttribute(CrosstermAttribute::Dim))?;
            }
            if to.contains(Modifier::BOLD) {
                queue!(output, SetAttribute(CrosstermAttribute::Bold))?;
            }
        }
        if removed.contains(Modifier::ITALIC) {
            queue!(output, SetAttribute(CrosstermAttribute::NoItalic))?;
        }
        if removed.contains(Modifier::UNDERLINED) {
            queue!(output, SetAttribute(CrosstermAttribute::NoUnderline))?;
        }
        if removed.contains(Modifier::CROSSED_OUT) {
            queue!(output, SetAttribute(CrosstermAttribute::NotCrossedOut))?;
        }
        if removed.contains(Modifier::HIDDEN) {
            queue!(output, SetAttribute(CrosstermAttribute::NoHidden))?;
        }
        if removed.contains(Modifier::SLOW_BLINK) || removed.contains(Modifier::RAPID_BLINK) {
            queue!(output, SetAttribute(CrosstermAttribute::NoBlink))?;
        }

        let added = to - from;
        if added.contains(Modifier::REVERSED) {
            queue!(output, SetAttribute(CrosstermAttribute::Reverse))?;
        }
        if added.contains(Modifier::BOLD) && !reset_intensity {
            queue!(output, SetAttribute(CrosstermAttribute::Bold))?;
        }
        if added.contains(Modifier::ITALIC) {
            queue!(output, SetAttribute(CrosstermAttribute::Italic))?;
        }
        if added.contains(Modifier::UNDERLINED) {
            queue!(output, SetAttribute(CrosstermAttribute::Underlined))?;
        }
        if added.contains(Modifier::DIM) && !reset_intensity {
            queue!(output, SetAttribute(CrosstermAttribute::Dim))?;
        }
        if added.contains(Modifier::CROSSED_OUT) {
            queue!(output, SetAttribute(CrosstermAttribute::CrossedOut))?;
        }
        if added.contains(Modifier::HIDDEN) {
            queue!(output, SetAttribute(CrosstermAttribute::Hidden))?;
        }
        if added.contains(Modifier::SLOW_BLINK) {
            queue!(output, SetAttribute(CrosstermAttribute::SlowBlink))?;
        }
        if added.contains(Modifier::RAPID_BLINK) {
            queue!(output, SetAttribute(CrosstermAttribute::RapidBlink))?;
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
                queue!(output, MoveTo(x, y))?;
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
            if cell.fg != fg || cell.bg != bg {
                if !text.is_empty() {
                    output.extend_from_slice(text.as_bytes());
                    text.clear();
                }
                queue!(
                    output,
                    SetColors(CrosstermColors::new(
                        cell.fg.into_crossterm(),
                        cell.bg.into_crossterm(),
                    ))
                )?;
                fg = cell.fg;
                bg = cell.bg;
            }
            if cell.underline_color != underline_color {
                if !text.is_empty() {
                    output.extend_from_slice(text.as_bytes());
                    text.clear();
                }
                queue!(
                    output,
                    SetUnderlineColor(cell.underline_color.into_crossterm())
                )?;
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
            Style::default().fg(Color::Red),
            Style::default()
                .fg(Color::Cyan)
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
