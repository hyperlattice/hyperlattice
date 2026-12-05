use crate::term::BufWrite as _;

#[derive(Clone, Debug)]
enum RowStorage {
    // A row containing only empty cells. The width is stored here so blank rows
    // do not allocate at all; they become Plain or Cells only when written.
    Fresh(u16),
    Cells(Vec<crate::Cell>),
    // One byte per terminal column for rows containing only empty cells or
    // printable ASCII cells with default attributes. Zero means an empty cell;
    // printable ASCII bytes are stored directly. This avoids the per-cell
    // memory and write amplification of the general representation.
    Plain(Vec<u8>),
    // Immutable plain-row contents shared by identical scrollback rows. Only
    // scrollback archiving creates this representation; mutating a row first
    // copies or discards it as appropriate.
    SharedPlain(std::sync::Arc<Vec<u8>>),
    // A scrollback row consisting of one repeated printable ASCII byte. This
    // representation has no backing allocation or refcount traffic.
    RepeatedPlain(u8, u16),
}

#[derive(Clone, Debug)]
pub struct Row {
    storage: RowStorage,
    wrapped: bool,
    dirty: bool,
    fresh_len: u16,
    plain: bool,
}

static EMPTY_CELL: crate::Cell = crate::Cell::empty();

fn plain_cell(byte: u8) -> &'static crate::Cell {
    static CELLS: std::sync::OnceLock<Vec<crate::Cell>> = std::sync::OnceLock::new();
    let cells = CELLS.get_or_init(|| {
        (0..=127)
            .map(|byte| {
                let mut cell = crate::Cell::new();
                if byte != 0 {
                    cell.set_ascii(byte, crate::attrs::Attrs::default());
                }
                cell
            })
            .collect()
    });
    &cells[usize::from(byte)]
}

enum CellIter<'a> {
    Cells {
        iter: std::slice::Iter<'a, crate::Cell>,
        dirty: bool,
        fresh_len: usize,
        index: usize,
    },
    Plain(std::slice::Iter<'a, u8>),
    Repeated {
        cell: &'static crate::Cell,
        remaining: usize,
    },
    Empty { remaining: usize },
}

impl<'a> Iterator for CellIter<'a> {
    type Item = &'a crate::Cell;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Cells {
                iter,
                dirty,
                fresh_len,
                index,
            } => {
                let cell = iter.next()?;
                let virtual_empty = *dirty && *index >= *fresh_len;
                *index += 1;
                if virtual_empty { Some(&EMPTY_CELL) } else { Some(cell) }
            }
            Self::Plain(iter) => iter.next().map(|byte| plain_cell(*byte)),
            Self::Repeated { cell, remaining } => {
                if *remaining == 0 {
                    None
                } else {
                    *remaining -= 1;
                    Some(*cell)
                }
            }
            Self::Empty { remaining } => {
                if *remaining == 0 {
                    None
                } else {
                    *remaining -= 1;
                    Some(&EMPTY_CELL)
                }
            }
        }
    }
}

impl Row {
    pub fn new(cols: u16) -> Self {
        Self {
            storage: RowStorage::Fresh(cols),
            wrapped: false,
            dirty: false,
            fresh_len: cols,
            plain: true,
        }
    }

    fn cols(&self) -> u16 {
        match &self.storage {
            RowStorage::Fresh(cols) => *cols,
            RowStorage::Cells(cells) => cells.len().try_into().unwrap(),
            RowStorage::Plain(bytes) => bytes.len().try_into().unwrap(),
            RowStorage::SharedPlain(bytes) => bytes.len().try_into().unwrap(),
            RowStorage::RepeatedPlain(_, cols) => *cols,
        }
    }

    fn cells_vec(&self) -> &Vec<crate::Cell> {
        match &self.storage {
            RowStorage::Cells(cells) => cells,
            RowStorage::Fresh(_) | RowStorage::Plain(_) | RowStorage::SharedPlain(_) | RowStorage::RepeatedPlain(..) => {
                unreachable!("compressed row was not materialized")
            }
        }
    }

    fn cells_vec_mut(&mut self) -> &mut Vec<crate::Cell> {
        match &mut self.storage {
            RowStorage::Cells(cells) => cells,
            RowStorage::Fresh(_) | RowStorage::Plain(_) | RowStorage::SharedPlain(_) | RowStorage::RepeatedPlain(..) => {
                unreachable!("compressed row was not materialized")
            }
        }
    }

    fn materialize(&mut self) {
        if !matches!(self.storage, RowStorage::Cells(_)) {
            let cols = self.cols();
            let mut cells = vec![crate::Cell::empty(); usize::from(cols)];
            match &self.storage {
                RowStorage::Plain(bytes) => {
                    for (cell, byte) in cells.iter_mut().zip(bytes) {
                        if *byte != 0 {
                            cell.set_ascii(*byte, crate::attrs::Attrs::default());
                        }
                    }
                }
                RowStorage::SharedPlain(bytes) => {
                    for (cell, byte) in cells.iter_mut().zip(bytes.iter()) {
                        if *byte != 0 {
                            cell.set_ascii(*byte, crate::attrs::Attrs::default());
                        }
                    }
                }
                RowStorage::RepeatedPlain(byte, _) => {
                    if *byte != 0 {
                        for cell in &mut cells {
                            cell.set_ascii(*byte, crate::attrs::Attrs::default());
                        }
                    }
                }
                RowStorage::Fresh(_) | RowStorage::Cells(_) => {}
            }
            self.storage = RowStorage::Cells(cells);
            self.dirty = false;
            self.fresh_len = cols;
            self.plain = true;
        }
        if self.dirty {
            let cols = self.cols();
            for index in usize::from(self.fresh_len)..self.cells_vec().len() {
                self.cells_vec_mut()[index].clear(crate::attrs::Attrs::default());
            }
            self.dirty = false;
            self.fresh_len = cols;
        }
    }

    fn materialize_plain(&mut self) {
        match &self.storage {
            RowStorage::Fresh(cols) => {
                self.storage = RowStorage::Plain(vec![0; usize::from(*cols)]);
            }
            RowStorage::SharedPlain(bytes) => {
                self.storage = RowStorage::Plain(bytes.as_ref().clone());
            }
            RowStorage::RepeatedPlain(byte, cols) => {
                self.storage = RowStorage::Plain(vec![*byte; usize::from(*cols)]);
            }
            RowStorage::Plain(_) | RowStorage::Cells(_) => {}
        }
    }

    fn plain_bytes(&self) -> Option<&[u8]> {
        match &self.storage {
            RowStorage::Plain(bytes) => Some(bytes),
            RowStorage::SharedPlain(bytes) => Some(bytes),
            RowStorage::Fresh(_) | RowStorage::Cells(_) | RowStorage::RepeatedPlain(..) => None,
        }
    }

    fn shared_plain_arc(&mut self) -> Option<std::sync::Arc<Vec<u8>>> {
        match &mut self.storage {
            RowStorage::SharedPlain(bytes) => Some(std::sync::Arc::clone(bytes)),
            RowStorage::Plain(bytes) => {
                let shared = std::sync::Arc::new(std::mem::take(bytes));
                self.storage = RowStorage::SharedPlain(std::sync::Arc::clone(&shared));
                Some(shared)
            }
            RowStorage::Fresh(_) | RowStorage::Cells(_) | RowStorage::RepeatedPlain(..) => None,
        }
    }

    // Archive a plain row in compressed form when possible. Uniform rows do
    // not need a backing allocation, and other identical adjacent rows share
    // one immutable allocation. The caller can reuse the returned row
    // allocation immediately, so steady-state scrolling does not introduce
    // allocation churn; it is responsible for clearing that row before drawing.
    pub(crate) fn archive_compressed(previous: &mut Self, row: Self) -> (Self, Option<Self>) {
        let repeated = match &row.storage {
            RowStorage::Plain(bytes) if !bytes.is_empty() && bytes[0] != 0 => {
                (bytes.len() == 1 || bytes[1..] == bytes[..bytes.len() - 1])
                    .then_some(bytes[0])
            }
            _ => None,
        };
        if let Some(byte) = repeated {
            let cols = row.cols();
            let wrapped = row.wrapped;
            return (
                Self {
                    storage: RowStorage::RepeatedPlain(byte, cols),
                    wrapped,
                    dirty: false,
                    fresh_len: cols,
                    plain: true,
                },
                Some(row),
            );
        }
        let matches_previous = row
            .plain_bytes()
            .is_some_and(|bytes| previous.plain_bytes() == Some(bytes));
        if !matches_previous {
            return (row, None);
        }
        let Some(shared) = previous.shared_plain_arc() else {
            return (row, None);
        };
        let cols = row.cols();
        let wrapped = row.wrapped;
        let reusable = row;
        (
            Self {
                storage: RowStorage::SharedPlain(shared),
                wrapped,
                dirty: false,
                fresh_len: cols,
                plain: true,
            },
            Some(reusable),
        )
    }

    pub fn clear(&mut self, attrs: crate::attrs::Attrs) {
        if attrs == crate::attrs::Attrs::default() {
            match &mut self.storage {
                RowStorage::Plain(bytes) => {
                    bytes.fill(0);
                    self.wrapped = false;
                    return;
                }
                RowStorage::SharedPlain(_) | RowStorage::RepeatedPlain(..) => {
                    let cols = self.cols();
                    self.storage = RowStorage::Fresh(cols);
                    self.wrapped = false;
                    return;
                }
                RowStorage::Fresh(_) | RowStorage::Cells(_) => {}
            }
            self.dirty = true;
            self.fresh_len = 0;
        } else {
            self.materialize();
            self.dirty = false;
            self.fresh_len = self.cols();
            for cell in self.cells_vec_mut() {
                cell.clear(attrs);
            }
            self.plain = true;
        }
        self.wrapped = false;
    }

    pub(crate) fn compress(&mut self) {
        if matches!(self.storage, RowStorage::Fresh(_) | RowStorage::SharedPlain(_) | RowStorage::RepeatedPlain(..)) {
            return;
        }
        if let RowStorage::Plain(bytes) = &self.storage {
            if bytes.iter().all(|byte| *byte == 0) {
                self.storage = RowStorage::Fresh(self.cols());
            }
            return;
        }
        let RowStorage::Cells(cells) = &self.storage else {
            return;
        };
        // Cells at or after fresh_len are logically empty without being
        // materialized. Scan before allocating so non-ASCII or styled rows
        // (which cannot use this representation) cost almost nothing.
        let fresh_len = if self.dirty {
            usize::from(self.fresh_len)
        } else {
            cells.len()
        };
        for cell in cells.iter().take(fresh_len) {
            if cell.compressible_ascii().is_none() {
                return;
            }
        }
        let mut bytes = vec![0; cells.len()];
        for (index, cell) in cells.iter().enumerate().take(fresh_len) {
            bytes[index] = cell.compressible_ascii().unwrap();
        }
        self.storage = RowStorage::Plain(bytes);
        self.dirty = false;
        self.fresh_len = self.cols();
        self.plain = true;
    }

    pub(crate) fn cells(&self) -> impl Iterator<Item = &crate::Cell> {
        match &self.storage {
            RowStorage::Fresh(cols) => CellIter::Empty {
                remaining: usize::from(*cols),
            },
            RowStorage::Cells(cells) => CellIter::Cells {
                iter: cells.iter(),
                dirty: self.dirty,
                fresh_len: usize::from(self.fresh_len),
                index: 0,
            },
            RowStorage::Plain(bytes) => CellIter::Plain(bytes.iter()),
            RowStorage::SharedPlain(bytes) => CellIter::Plain(bytes.iter()),
            RowStorage::RepeatedPlain(byte, cols) => CellIter::Repeated {
                cell: plain_cell(*byte),
                remaining: usize::from(*cols),
            },
        }
    }

    pub fn get(&self, col: u16) -> Option<&crate::Cell> {
        match &self.storage {
            RowStorage::Fresh(cols) => return (col < *cols).then_some(&EMPTY_CELL),
            RowStorage::Plain(bytes) => bytes
                .get(usize::from(col))
                .map(|byte| plain_cell(*byte)),
            RowStorage::SharedPlain(bytes) => bytes
                .get(usize::from(col))
                .map(|byte| plain_cell(*byte)),
            RowStorage::RepeatedPlain(byte, cols) => {
                (col < *cols).then_some(plain_cell(*byte))
            }
            RowStorage::Cells(cells) => {
                if self.dirty && col >= self.fresh_len {
                    return (col < self.cols()).then_some(&EMPTY_CELL);
                }
                cells.get(usize::from(col))
            }
        }
    }

    pub fn get_mut(&mut self, col: u16) -> Option<&mut crate::Cell> {
        self.materialize();
        self.plain = false;
        self.cells_vec_mut().get_mut(usize::from(col))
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
        // Keep the general cell representation on the same direct write path it
        // had before compressed rows were introduced. Matching and re-matching
        // RowStorage inside the hot loop measurably slows styled output.
        if let RowStorage::Cells(cells) = &mut self.storage {
            let start = usize::from(col);
            let available = bytes.len().min(cells.len() - start);
            let mut written = 0usize;
            if self.dirty && start > self.fresh_len.into() {
                for index in usize::from(self.fresh_len)..start {
                    if self.plain {
                        cells[index].clear_plain(crate::attrs::Attrs::default());
                    } else {
                        cells[index].clear(crate::attrs::Attrs::default());
                    }
                }
                self.fresh_len = col;
            }
            if self.plain {
                for (cell, &byte) in cells[start..start + available]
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
                    let cell = &cells[index];
                    if cell.is_wide() || cell.is_wide_continuation() {
                        break;
                    }
                    let byte = bytes[written];
                    cells[index].set_ascii(byte, attrs);
                    written += 1;
                }
                if written == valid {
                    while written < available {
                        let index = start + written;
                        cells[index].set_ascii(bytes[written], attrs);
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
            return written;
        }
        if attrs == crate::attrs::Attrs::default() {
            self.materialize_plain();
            if let RowStorage::Plain(row) = &mut self.storage {
                let start = usize::from(col);
                let available = bytes.len().min(row.len() - start);
                row[start..start + available].copy_from_slice(&bytes[..available]);
                return available;
            }
        }
        if !matches!(self.storage, RowStorage::Cells(_)) {
            self.materialize();
        }
        let start = usize::from(col);
        let cols = self.cells_vec().len();
        let available = bytes.len().min(cols - start);
        let mut written = 0usize;
        if self.dirty && start > self.fresh_len.into() {
            for index in usize::from(self.fresh_len)..start {
                if self.plain {
                    self.cells_vec_mut()[index].clear_plain(crate::attrs::Attrs::default());
                } else {
                    self.cells_vec_mut()[index].clear(crate::attrs::Attrs::default());
                }
            }
            self.fresh_len = col;
        }
        if self.plain {
            for (cell, &byte) in self.cells_vec_mut()[start..start + available]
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
                let cell = &self.cells_vec()[index];
                if cell.is_wide() || cell.is_wide_continuation() {
                    break;
                }
                let byte = bytes[written];
                self.cells_vec_mut()[index].set_ascii(byte, attrs);
                written += 1;
            }
            if written == valid {
                while written < available {
                    let index = start + written;
                    self.cells_vec_mut()[index].set_ascii(bytes[written], attrs);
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
        self.cells_vec_mut().insert(usize::from(i), cell);
        self.wrapped = false;
    }

    pub fn remove(&mut self, i: u16) {
        self.materialize();
        self.clear_wide(i);
        self.cells_vec_mut().remove(usize::from(i));
        self.wrapped = false;
    }

    pub fn erase(&mut self, i: u16, attrs: crate::attrs::Attrs) {
        self.materialize();
        let wide = self.cells_vec()[usize::from(i)].is_wide();
        self.clear_wide(i);
        self.cells_vec_mut()[usize::from(i)].clear(attrs);
        if i == self.cols() - if wide { 2 } else { 1 } {
            self.wrapped = false;
        }
    }

    pub fn truncate(&mut self, len: u16) {
        self.materialize();
        self.cells_vec_mut().truncate(usize::from(len));
        self.wrapped = false;
        let last_cell = &mut self.cells_vec_mut()[usize::from(len) - 1];
        if last_cell.is_wide() {
            last_cell.clear(*last_cell.attrs());
        }
    }

    pub fn resize(&mut self, len: u16, cell: crate::Cell) {
        if len == self.cols() {
            self.wrapped = false;
            return;
        }
        if let RowStorage::Plain(bytes) = &mut self.storage {
            if cell.compressible_ascii() == Some(0) {
                bytes.resize(usize::from(len), 0);
                self.wrapped = false;
                return;
            }
        }
        let repeated = match self.storage {
            RowStorage::RepeatedPlain(byte, cols) => Some((byte, cols)),
            _ => None,
        };
        if let Some((byte, cols)) = repeated {
            if len <= cols {
                self.storage = RowStorage::RepeatedPlain(byte, len);
            } else {
                let mut bytes = vec![byte; usize::from(cols)];
                bytes.resize(usize::from(len), 0);
                self.storage = RowStorage::Plain(bytes);
            }
            self.wrapped = false;
            return;
        }
        let shared_len = match &self.storage {
            RowStorage::SharedPlain(bytes) if cell.compressible_ascii() == Some(0) => {
                Some(bytes.len())
            }
            _ => None,
        };
        if let Some(shared_len) = shared_len {
            let mut resized = vec![0; usize::from(len)];
            if let RowStorage::SharedPlain(bytes) = &self.storage {
                let copy = resized.len().min(shared_len);
                resized[..copy].copy_from_slice(&bytes[..copy]);
            }
            self.storage = RowStorage::Plain(resized);
            self.wrapped = false;
            return;
        }
        self.materialize();
        if usize::from(len) > self.cells_vec().len() {
            self.plain &= cell.is_plain();
        }
        self.cells_vec_mut().resize(usize::from(len), cell);
        if len > 0 {
            let last = usize::from(len - 1);
            if self.cells_vec()[last].is_wide() {
                let attrs = *self.cells_vec()[last].attrs();
                self.cells_vec_mut()[last].clear(attrs);
            }
        }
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
        let cell = &self.cells_vec()[usize::from(col)];
        let other = if cell.is_wide() {
            &mut self.cells_vec_mut()[usize::from(col + 1)]
        } else if cell.is_wide_continuation() {
            &mut self.cells_vec_mut()[usize::from(col - 1)]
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
