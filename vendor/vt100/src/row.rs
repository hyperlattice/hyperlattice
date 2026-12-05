use crate::term::BufWrite as _;

#[derive(Clone, Debug)]
pub struct Row {
    cells: Vec<crate::Cell>,
    wrapped: bool,
    dirty: bool,
    fresh_len: u16,
    plain: bool,
}

fn write_archive_len(out: &mut Vec<u8>, mut len: usize) {
    while len >= 0x80 {
        out.push((len as u8 & 0x7f) | 0x80);
        len >>= 7;
    }
    out.push(len as u8);
}

fn read_archive_len(input: &mut &[u8]) -> Option<usize> {
    let mut len = 0usize;
    let mut shift = 0;
    loop {
        let byte = read_archive_byte(input)?;
        len |= usize::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(len);
        }
        shift += 7;
        if shift >= usize::BITS as usize {
            return None;
        }
    }
}

fn read_archive_byte(input: &mut &[u8]) -> Option<u8> {
    let (&byte, rest) = input.split_first()?;
    *input = rest;
    Some(byte)
}

fn read_archive_u16(input: &mut &[u8]) -> Option<u16> {
    if input.len() < 2 {
        return None;
    }
    let (bytes, rest) = input.split_at(2);
    *input = rest;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn write_archive_attrs(out: &mut Vec<u8>, attrs: &crate::attrs::Attrs) {
    if attrs == &crate::attrs::Attrs::default() {
        out.push(0);
        return;
    }
    let mut flags = 0u8;
    match attrs.fgcolor {
        crate::Color::Default => {}
        crate::Color::Idx(_) => flags |= 1,
        crate::Color::Rgb(_, _, _) => flags |= 2,
    }
    match attrs.bgcolor {
        crate::Color::Default => {}
        crate::Color::Idx(_) => flags |= 4,
        crate::Color::Rgb(_, _, _) => flags |= 8,
    }
    if attrs.mode != 0 {
        flags |= 16;
    }
    out.push(flags);
    if attrs.mode != 0 {
        out.push(attrs.mode);
    }
    write_archive_color(out, attrs.fgcolor);
    write_archive_color(out, attrs.bgcolor);
}

fn write_archive_color(out: &mut Vec<u8>, color: crate::Color) {
    match color {
        crate::Color::Default => {}
        crate::Color::Idx(index) => out.push(index),
        crate::Color::Rgb(red, green, blue) => out.extend_from_slice(&[red, green, blue]),
    }
}

fn read_archive_color(input: &mut &[u8], indexed: u8, rgb: u8, flags: u8) -> Option<crate::Color> {
    if flags & indexed != 0 {
        return Some(crate::Color::Idx(read_archive_byte(input)?));
    }
    if flags & rgb != 0 {
        let red = read_archive_byte(input)?;
        let green = read_archive_byte(input)?;
        let blue = read_archive_byte(input)?;
        return Some(crate::Color::Rgb(red, green, blue));
    }
    Some(crate::Color::Default)
}

fn read_archive_attrs(input: &mut &[u8]) -> Option<crate::attrs::Attrs> {
    let flags = read_archive_byte(input)?;
    if flags == 0 {
        return Some(crate::attrs::Attrs::default());
    }
    let mode = if flags & 16 != 0 {
        read_archive_byte(input)?
    } else {
        0
    };
    let fgcolor = read_archive_color(input, 1, 2, flags)?;
    let bgcolor = read_archive_color(input, 4, 8, flags)?;
    Some(crate::attrs::Attrs {
        fgcolor,
        bgcolor,
        mode,
    })
}

static EMPTY_CELL: crate::Cell = crate::Cell::empty();

impl Row {
    pub fn new(cols: u16) -> Self {
        Self {
            cells: vec![crate::Cell::new(); usize::from(cols)],
            wrapped: false,
            dirty: false,
            fresh_len: cols,
            plain: true,
        }
    }

    fn cols(&self) -> u16 {
        self.cells
            .len()
            .try_into()
            // we limit the number of cols to a u16 (see Size)
            .unwrap()
    }

    pub fn clear(&mut self, attrs: crate::attrs::Attrs) {
        if attrs == crate::attrs::Attrs::default() {
            self.dirty = true;
            self.fresh_len = 0;
        } else {
            self.dirty = false;
            self.fresh_len = self.cols();
            for cell in &mut self.cells {
                cell.clear(attrs);
            }
            self.plain = true;
        }
        self.wrapped = false;
    }

    fn materialize(&mut self) {
        if self.dirty {
            for index in usize::from(self.fresh_len)..self.cells.len() {
                self.cells[index].clear(crate::attrs::Attrs::default());
            }
            self.dirty = false;
            self.fresh_len = self.cols();
        }
    }


    pub(crate) fn archive(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.cols().to_le_bytes());
        out.extend_from_slice(&self.fresh_len.to_le_bytes());
        out.push(
            u8::from(self.wrapped) | (u8::from(self.dirty) << 1) | (u8::from(self.plain) << 2),
        );
        let mut empty = 0usize;
        for cell in self.cells() {
            if cell.archive_len() == 0 && cell.attrs() == &crate::attrs::Attrs::default() {
                empty += 1;
                continue;
            }
            if empty > 0 {
                out.push(0);
                write_archive_len(out, empty);
                empty = 0;
            }
            if cell.archive_len() == 1 && cell.attrs() == &crate::attrs::Attrs::default() {
                out.push(1);
                out.push(cell.archive_bytes()[0]);
            } else {
                out.push(2);
                out.push(cell.archive_len());
                out.extend_from_slice(cell.archive_bytes());
                write_archive_attrs(out, cell.attrs());
            }
        }
        if empty > 0 {
            out.push(0);
            write_archive_len(out, empty);
        }
    }

    pub(crate) fn restore_archive(input: &mut &[u8]) -> Option<Self> {
        let cols = read_archive_u16(input)?;
        let fresh_len = read_archive_u16(input)?;
        let flags = read_archive_byte(input)?;
        let mut cells = Vec::with_capacity(usize::from(cols));
        while cells.len() < usize::from(cols) {
            match read_archive_byte(input)? {
                0 => {
                    let count = read_archive_len(input)?;
                    if count == 0 || cells.len() + count > usize::from(cols) {
                        return None;
                    }
                    cells.resize(cells.len() + count, crate::Cell::new());
                }
                1 => {
                    let byte = read_archive_byte(input)?;
                    cells.push(crate::Cell::from_archive(
                        1,
                        &[byte],
                        crate::attrs::Attrs::default(),
                    )?);
                }
                2 => {
                    let len = read_archive_byte(input)?;
                    let content_len = usize::from(len & 0b0001_1111);
                    if input.len() < content_len {
                        return None;
                    }
                    let (bytes, rest) = input.split_at(content_len);
                    let bytes = bytes.to_vec();
                    *input = rest;
                    let attrs = read_archive_attrs(input)?;
                    cells.push(crate::Cell::from_archive(len, &bytes, attrs)?);
                }
                _ => return None,
            }
        }
        if fresh_len > cols {
            return None;
        }
        Some(Self {
            cells,
            wrapped: flags & 1 != 0,
            dirty: flags & 2 != 0,
            fresh_len,
            plain: flags & 4 != 0,
        })
    }

    pub(crate) fn cells(&self) -> impl Iterator<Item = &crate::Cell> {
        let dirty = self.dirty;
        let fresh_len = usize::from(self.fresh_len);
        self.cells.iter().enumerate().map(move |(index, cell)| {
            if dirty && index >= fresh_len {
                &EMPTY_CELL
            } else {
                cell
            }
        })
    }

    pub fn get(&self, col: u16) -> Option<&crate::Cell> {
        if self.dirty && col >= self.fresh_len {
            return (col < self.cols()).then_some(&EMPTY_CELL);
        }
        self.cells.get(usize::from(col))
    }

    pub fn get_mut(&mut self, col: u16) -> Option<&mut crate::Cell> {
        self.materialize();
        self.plain = false;
        self.cells.get_mut(usize::from(col))
    }

    pub(crate) fn write_ascii(&mut self, col: u16, c: u8, attrs: crate::attrs::Attrs) -> bool {
        self.write_ascii_run(col, &[c], attrs) == 1
    }

    pub(crate) fn write_ascii_run(
        &mut self,
        col: u16,
        bytes: &[u8],
        attrs: crate::attrs::Attrs,
    ) -> usize {
        if col >= self.cols() {
            return 0;
        }
        let start = usize::from(col);
        let available = bytes.len().min(self.cells.len() - start);
        let mut written = 0usize;
        if self.dirty && start > self.fresh_len.into() {
            for index in usize::from(self.fresh_len)..start {
                if self.plain {
                    self.cells[index].clear_plain(crate::attrs::Attrs::default());
                } else {
                    self.cells[index].clear(crate::attrs::Attrs::default());
                }
            }
            self.fresh_len = col;
        }
        if self.plain {
            for (cell, &byte) in self.cells[start..start + available]
                .iter_mut()
                .zip(&bytes[..available])
            {
                cell.set_plain_ascii(byte, attrs);
            }
            written = available;
        } else {
            let valid = if self.dirty {
                usize::from(self.fresh_len).saturating_sub(start).min(available)
            } else {
                available
            };
            while written < valid {
                let index = start + written;
                let cell = &self.cells[index];
                if cell.is_wide() || cell.is_wide_continuation() {
                    break;
                }
                let byte = bytes[written];
                self.cells[index].set_ascii(byte, attrs);
                written += 1;
            }
            if written == valid {
                while written < available {
                    let index = start + written;
                    self.cells[index].set_ascii(bytes[written], attrs);
                    written += 1;
                }
            }
        }
        if self.dirty && written > 0 {
            self.fresh_len = self.fresh_len.max((start + written) as u16);
            if self.fresh_len == self.cols() {
                self.dirty = false;
            }
        }
        written
    }

    pub fn insert(&mut self, i: u16, cell: crate::Cell) {
        self.materialize();
        self.plain &= cell.is_plain();
        self.cells.insert(usize::from(i), cell);
        self.wrapped = false;
    }

    pub fn remove(&mut self, i: u16) {
        self.materialize();
        self.clear_wide(i);
        self.cells.remove(usize::from(i));
        self.wrapped = false;
    }

    pub fn erase(&mut self, i: u16, attrs: crate::attrs::Attrs) {
        self.materialize();
        let wide = self.cells[usize::from(i)].is_wide();
        self.clear_wide(i);
        self.cells[usize::from(i)].clear(attrs);
        if i == self.cols() - if wide { 2 } else { 1 } {
            self.wrapped = false;
        }
    }

    pub fn truncate(&mut self, len: u16) {
        self.materialize();
        self.cells.truncate(usize::from(len));
        self.wrapped = false;
        let last_cell = &mut self.cells[usize::from(len) - 1];
        if last_cell.is_wide() {
            last_cell.clear(*last_cell.attrs());
        }
    }

    pub fn resize(&mut self, len: u16, cell: crate::Cell) {
        if usize::from(len) > self.cells.len() {
            self.plain &= cell.is_plain();
        }
        self.cells.resize(usize::from(len), cell);
        self.fresh_len = self.fresh_len.min(len);
        self.wrapped = false;
    }

    pub fn wrap(&mut self, wrap: bool) {
        self.wrapped = wrap;
    }

    pub fn wrapped(&self) -> bool {
        self.wrapped
    }

    pub fn clear_wide(&mut self, col: u16) {
        self.materialize();
        let cell = &self.cells[usize::from(col)];
        let other = if cell.is_wide() {
            &mut self.cells[usize::from(col + 1)]
        } else if cell.is_wide_continuation() {
            &mut self.cells[usize::from(col - 1)]
        } else {
            return;
        };
        other.clear(*other.attrs());
    }

    pub fn write_contents(&self, contents: &mut String, start: u16, width: u16, wrapping: bool) {
        let mut prev_was_wide = false;

        let mut prev_col = start;
        for (col, cell) in self
            .cells()
            .enumerate()
            .skip(usize::from(start))
            .take(usize::from(width))
        {
            if prev_was_wide {
                prev_was_wide = false;
                continue;
            }
            prev_was_wide = cell.is_wide();

            // we limit the number of cols to a u16 (see Size)
            let col: u16 = col.try_into().unwrap();
            if cell.has_contents() {
                for _ in 0..(col - prev_col) {
                    contents.push(' ');
                }
                prev_col += col - prev_col;

                contents.push_str(cell.contents());
                prev_col += if cell.is_wide() { 2 } else { 1 };
            }
        }
        if prev_col == start && wrapping {
            contents.push('\n');
        }
    }

    pub fn write_contents_formatted(
        &self,
        contents: &mut Vec<u8>,
        start: u16,
        width: u16,
        row: u16,
        wrapping: bool,
        prev_pos: Option<crate::grid::Pos>,
        prev_attrs: Option<crate::attrs::Attrs>,
    ) -> (crate::grid::Pos, crate::attrs::Attrs) {
        let mut prev_was_wide = false;
        let default_cell = crate::Cell::new();

        let mut prev_pos = prev_pos.unwrap_or_else(|| {
            if wrapping {
                crate::grid::Pos {
                    row: row - 1,
                    col: self.cols(),
                }
            } else {
                crate::grid::Pos { row, col: start }
            }
        });
        let mut prev_attrs = prev_attrs.unwrap_or_default();

        let first_cell = self.get(start).unwrap();
        if wrapping && first_cell == &default_cell {
            let default_attrs = default_cell.attrs();
            if &prev_attrs != default_attrs {
                default_attrs.write_escape_code_diff(contents, &prev_attrs);
                prev_attrs = *default_attrs;
            }
            contents.push(b' ');
            crate::term::Backspace.write_buf(contents);
            crate::term::EraseChar::new(1).write_buf(contents);
            prev_pos = crate::grid::Pos { row, col: 0 };
        }

        let mut erase: Option<(u16, &crate::attrs::Attrs)> = None;
        for (col, cell) in self
            .cells()
            .enumerate()
            .skip(usize::from(start))
            .take(usize::from(width))
        {
            if prev_was_wide {
                prev_was_wide = false;
                continue;
            }
            prev_was_wide = cell.is_wide();

            // we limit the number of cols to a u16 (see Size)
            let col: u16 = col.try_into().unwrap();
            let pos = crate::grid::Pos { row, col };

            if let Some((prev_col, attrs)) = erase {
                if cell.has_contents() || cell.attrs() != attrs {
                    let new_pos = crate::grid::Pos { row, col: prev_col };
                    if wrapping && prev_pos.row + 1 == new_pos.row && prev_pos.col >= self.cols() {
                        if new_pos.col > 0 {
                            contents.extend(" ".repeat(usize::from(new_pos.col)).as_bytes());
                        } else {
                            contents.extend(b" ");
                            crate::term::Backspace.write_buf(contents);
                        }
                    } else {
                        crate::term::MoveFromTo::new(prev_pos, new_pos).write_buf(contents);
                    }
                    prev_pos = new_pos;
                    if &prev_attrs != attrs {
                        attrs.write_escape_code_diff(contents, &prev_attrs);
                        prev_attrs = *attrs;
                    }
                    crate::term::EraseChar::new(pos.col - prev_col).write_buf(contents);
                    erase = None;
                }
            }

            if cell != &default_cell {
                let attrs = cell.attrs();
                if cell.has_contents() {
                    if pos != prev_pos {
                        if !wrapping
                            || prev_pos.row + 1 != pos.row
                            || prev_pos.col < self.cols() - u16::from(cell.is_wide())
                            || pos.col != 0
                        {
                            crate::term::MoveFromTo::new(prev_pos, pos).write_buf(contents);
                        }
                        prev_pos = pos;
                    }

                    if &prev_attrs != attrs {
                        attrs.write_escape_code_diff(contents, &prev_attrs);
                        prev_attrs = *attrs;
                    }

                    prev_pos.col += if cell.is_wide() { 2 } else { 1 };
                    let cell_contents = cell.contents();
                    contents.extend(cell_contents.as_bytes());
                } else if erase.is_none() {
                    erase = Some((pos.col, attrs));
                }
            }
        }
        if let Some((prev_col, attrs)) = erase {
            let new_pos = crate::grid::Pos { row, col: prev_col };
            if wrapping && prev_pos.row + 1 == new_pos.row && prev_pos.col >= self.cols() {
                if new_pos.col > 0 {
                    contents.extend(" ".repeat(usize::from(new_pos.col)).as_bytes());
                } else {
                    contents.extend(b" ");
                    crate::term::Backspace.write_buf(contents);
                }
            } else {
                crate::term::MoveFromTo::new(prev_pos, new_pos).write_buf(contents);
            }
            prev_pos = new_pos;
            if &prev_attrs != attrs {
                attrs.write_escape_code_diff(contents, &prev_attrs);
                prev_attrs = *attrs;
            }
            crate::term::ClearRowForward.write_buf(contents);
        }

        (prev_pos, prev_attrs)
    }

    // while it's true that most of the logic in this is identical to
    // write_contents_formatted, i can't figure out how to break out the
    // common parts without making things noticeably slower.
    pub fn write_contents_diff(
        &self,
        contents: &mut Vec<u8>,
        prev: &Self,
        start: u16,
        width: u16,
        row: u16,
        wrapping: bool,
        prev_wrapping: bool,
        mut prev_pos: crate::grid::Pos,
        mut prev_attrs: crate::attrs::Attrs,
    ) -> (crate::grid::Pos, crate::attrs::Attrs) {
        let mut prev_was_wide = false;

        let first_cell = self.get(start).unwrap();
        let prev_first_cell = prev.get(start).unwrap();
        if wrapping
            && !prev_wrapping
            && first_cell == prev_first_cell
            && prev_pos.row + 1 == row
            && prev_pos.col >= self.cols() - u16::from(prev_first_cell.is_wide())
        {
            let first_cell_attrs = first_cell.attrs();
            if &prev_attrs != first_cell_attrs {
                first_cell_attrs.write_escape_code_diff(contents, &prev_attrs);
                prev_attrs = *first_cell_attrs;
            }
            let mut cell_contents = prev_first_cell.contents();
            let need_erase = if cell_contents.is_empty() {
                cell_contents = " ";
                true
            } else {
                false
            };
            contents.extend(cell_contents.as_bytes());
            crate::term::Backspace.write_buf(contents);
            if prev_first_cell.is_wide() {
                crate::term::Backspace.write_buf(contents);
            }
            if need_erase {
                crate::term::EraseChar::new(1).write_buf(contents);
            }
            prev_pos = crate::grid::Pos { row, col: 0 };
        }

        let mut erase: Option<(u16, &crate::attrs::Attrs)> = None;
        for (col, (cell, prev_cell)) in self
            .cells()
            .zip(prev.cells())
            .enumerate()
            .skip(usize::from(start))
            .take(usize::from(width))
        {
            if prev_was_wide {
                prev_was_wide = false;
                continue;
            }
            prev_was_wide = cell.is_wide();

            // we limit the number of cols to a u16 (see Size)
            let col: u16 = col.try_into().unwrap();
            let pos = crate::grid::Pos { row, col };

            if let Some((prev_col, attrs)) = erase {
                if cell.has_contents() || cell.attrs() != attrs {
                    let new_pos = crate::grid::Pos { row, col: prev_col };
                    if wrapping && prev_pos.row + 1 == new_pos.row && prev_pos.col >= self.cols() {
                        if new_pos.col > 0 {
                            contents.extend(" ".repeat(usize::from(new_pos.col)).as_bytes());
                        } else {
                            contents.extend(b" ");
                            crate::term::Backspace.write_buf(contents);
                        }
                    } else {
                        crate::term::MoveFromTo::new(prev_pos, new_pos).write_buf(contents);
                    }
                    prev_pos = new_pos;
                    if &prev_attrs != attrs {
                        attrs.write_escape_code_diff(contents, &prev_attrs);
                        prev_attrs = *attrs;
                    }
                    crate::term::EraseChar::new(pos.col - prev_col).write_buf(contents);
                    erase = None;
                }
            }

            if cell != prev_cell {
                let attrs = cell.attrs();
                if cell.has_contents() {
                    if pos != prev_pos {
                        if !wrapping
                            || prev_pos.row + 1 != pos.row
                            || prev_pos.col < self.cols() - u16::from(cell.is_wide())
                            || pos.col != 0
                        {
                            crate::term::MoveFromTo::new(prev_pos, pos).write_buf(contents);
                        }
                        prev_pos = pos;
                    }

                    if &prev_attrs != attrs {
                        attrs.write_escape_code_diff(contents, &prev_attrs);
                        prev_attrs = *attrs;
                    }

                    prev_pos.col += if cell.is_wide() { 2 } else { 1 };
                    contents.extend(cell.contents().as_bytes());
                } else if erase.is_none() {
                    erase = Some((pos.col, attrs));
                }
            }
        }
        if let Some((prev_col, attrs)) = erase {
            let new_pos = crate::grid::Pos { row, col: prev_col };
            if wrapping && prev_pos.row + 1 == new_pos.row && prev_pos.col >= self.cols() {
                if new_pos.col > 0 {
                    contents.extend(" ".repeat(usize::from(new_pos.col)).as_bytes());
                } else {
                    contents.extend(b" ");
                    crate::term::Backspace.write_buf(contents);
                }
            } else {
                crate::term::MoveFromTo::new(prev_pos, new_pos).write_buf(contents);
            }
            prev_pos = new_pos;
            if &prev_attrs != attrs {
                attrs.write_escape_code_diff(contents, &prev_attrs);
                prev_attrs = *attrs;
            }
            crate::term::ClearRowForward.write_buf(contents);
        }

        // if this row is going from wrapped to not wrapped, we need to erase
        // and redraw the last character to break wrapping. if this row is
        // wrapped, we need to redraw the last character without erasing it to
        // position the cursor after the end of the line correctly so that
        // drawing the next line can just start writing and be wrapped.
        if (!self.wrapped && prev.wrapped) || (!prev.wrapped && self.wrapped) {
            let end_pos = if self.get(self.cols() - 1).unwrap().is_wide_continuation() {
                crate::grid::Pos {
                    row,
                    col: self.cols() - 2,
                }
            } else {
                crate::grid::Pos {
                    row,
                    col: self.cols() - 1,
                }
            };
            crate::term::MoveFromTo::new(prev_pos, end_pos).write_buf(contents);
            prev_pos = end_pos;
            if !self.wrapped {
                crate::term::EraseChar::new(1).write_buf(contents);
            }
            let end_cell = self.get(end_pos.col).unwrap();
            if end_cell.has_contents() {
                let attrs = end_cell.attrs();
                if &prev_attrs != attrs {
                    attrs.write_escape_code_diff(contents, &prev_attrs);
                    prev_attrs = *attrs;
                }
                contents.extend(end_cell.contents().as_bytes());
                prev_pos.col += if end_cell.is_wide() { 2 } else { 1 };
            }
        }

        (prev_pos, prev_attrs)
    }
}
