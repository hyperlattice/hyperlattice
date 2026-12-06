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
    // An immutable archived plain row with trailing empty cells omitted. The
    // omitted suffix is logically zero bytes; `cols` preserves the row width.
    TrimmedPlain {
        bytes: Box<[u8]>,
        cols: u16,
    },
    // Printable ASCII cells sharing one non-default style. The immutable cell
    // table is interned so public accessors can return shared cell references.
    StyledPlain {
        bytes: Box<[u8]>,
        cells: &'static [crate::Cell; 128],
    },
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
    // Used only when this row is the representative of a scrollback run.
    scrollback_run_len: u16,
}

static EMPTY_CELL: crate::Cell = crate::Cell::empty();

fn non_empty_prefix_len(bytes: &[u8]) -> usize {
    let mut end = bytes.len();
    while end >= 8 {
        let word = u64::from_ne_bytes(bytes[end - 8..end].try_into().unwrap());
        if word != 0 {
            break;
        }
        end -= 8;
    }
    while end > 0 && bytes[end - 1] == 0 {
        end -= 1;
    }
    end
}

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

fn styled_cells(attrs: crate::attrs::Attrs) -> Option<&'static [crate::Cell; 128]> {
    // Interned tables are immutable and intentionally live for process exit;
    // the cache is bounded so attribute-heavy or adversarial output cannot grow
    // it without limit. Parser threads also keep a local
    // lookup cache: taking one global mutex for every scrolled row measurably
    // serializes concurrent panes.
    const MAX_INTERNED_STYLES: usize = 32;
    type Table = &'static [crate::Cell; 128];
    static INTERNER: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<crate::attrs::Attrs, Table>>,
    > = std::sync::OnceLock::new();
    thread_local! {
        static LOCAL_CACHE: std::cell::RefCell<
            std::collections::HashMap<crate::attrs::Attrs, Option<Table>>,
        > = std::cell::RefCell::new(std::collections::HashMap::new());
    }
    LOCAL_CACHE.with(|local| {
        if let Some(cached) = local.borrow().get(&attrs) {
            return *cached;
        }
        let interner = INTERNER.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
        let mut interner = interner.lock().unwrap();
        let cells = if let Some(cells) = interner.get(&attrs) {
            Some(*cells)
        } else if interner.len() >= MAX_INTERNED_STYLES {
            None
        } else {
            let cells: Table = Box::leak(Box::new(std::array::from_fn(|byte| {
                let mut cell = crate::Cell::new();
                if byte == 0 {
                    cell.clear(attrs);
                } else {
                    cell.set_ascii(u8::try_from(byte).unwrap(), attrs);
                }
                cell
            })));
            interner.insert(attrs, cells);
            Some(cells)
        };
        local.borrow_mut().insert(attrs, cells);
        cells
    })
}

fn styled_attrs(cells: &[crate::Cell; 128]) -> crate::attrs::Attrs {
    *cells[0].attrs()
}

enum CellIter<'a> {
    Cells {
        iter: std::slice::Iter<'a, crate::Cell>,
        dirty: bool,
        fresh_len: usize,
        index: usize,
    },
    Plain(std::slice::Iter<'a, u8>),
    TrimmedPlain {
        iter: std::slice::Iter<'a, u8>,
        remaining_padding: usize,
    },
    Styled {
        iter: std::slice::Iter<'a, u8>,
        cells: &'static [crate::Cell; 128],
        dirty: bool,
        fresh_len: usize,
        index: usize,
    },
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
            Self::TrimmedPlain {
                iter,
                remaining_padding,
            } => {
                if let Some(byte) = iter.next() {
                    return Some(plain_cell(*byte));
                }
                if *remaining_padding == 0 {
                    None
                } else {
                    *remaining_padding -= 1;
                    Some(plain_cell(0))
                }
            }
            Self::Styled {
                iter,
                cells,
                dirty,
                fresh_len,
                index,
            } => {
                let byte = iter.next()?;
                let virtual_empty = *dirty && *index >= *fresh_len;
                *index += 1;
                if virtual_empty {
                    Some(&EMPTY_CELL)
                } else {
                    Some(&cells[usize::from(*byte)])
                }
            }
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
            scrollback_run_len: 1,
        }
    }

    fn cols(&self) -> u16 {
        match &self.storage {
            RowStorage::Fresh(cols) => *cols,
            RowStorage::Cells(cells) => cells.len().try_into().unwrap(),
            RowStorage::Plain(bytes) => bytes.len().try_into().unwrap(),
            RowStorage::TrimmedPlain { cols, .. } => *cols,
            RowStorage::StyledPlain { bytes, .. } => bytes.len().try_into().unwrap(),
            RowStorage::RepeatedPlain(_, cols) => *cols,
        }
    }

    fn cells_vec(&self) -> &Vec<crate::Cell> {
        match &self.storage {
            RowStorage::Cells(cells) => cells,
            RowStorage::Fresh(_)
            | RowStorage::Plain(_)
            | RowStorage::TrimmedPlain { .. }
            | RowStorage::StyledPlain { .. }
            | RowStorage::RepeatedPlain(..) => {
                unreachable!("compressed row was not materialized")
            }
        }
    }

    fn cells_vec_mut(&mut self) -> &mut Vec<crate::Cell> {
        match &mut self.storage {
            RowStorage::Cells(cells) => cells,
            RowStorage::Fresh(_)
            | RowStorage::Plain(_)
            | RowStorage::TrimmedPlain { .. }
            | RowStorage::StyledPlain { .. }
            | RowStorage::RepeatedPlain(..) => {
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
                RowStorage::TrimmedPlain { bytes, .. } => {
                    for (cell, byte) in cells.iter_mut().zip(bytes.iter()) {
                        if *byte != 0 {
                            cell.set_ascii(*byte, crate::attrs::Attrs::default());
                        }
                    }
                }
                RowStorage::StyledPlain { bytes, cells: styled } => {
                    let fresh_len = if self.dirty {
                        usize::from(self.fresh_len)
                    } else {
                        bytes.len()
                    };
                    for (index, (cell, byte)) in cells.iter_mut().zip(bytes).enumerate() {
                        if index < fresh_len {
                            cell.clone_from(&styled[usize::from(*byte)]);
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
            RowStorage::RepeatedPlain(byte, cols) => {
                self.storage = RowStorage::Plain(vec![*byte; usize::from(*cols)]);
            }
            RowStorage::TrimmedPlain { bytes, cols } => {
                let mut expanded = vec![0; usize::from(*cols)];
                expanded[..bytes.len()].copy_from_slice(bytes);
                self.storage = RowStorage::Plain(expanded);
            }
            RowStorage::Plain(_) | RowStorage::StyledPlain { .. } | RowStorage::Cells(_) => {}
        }
    }

    pub(crate) fn repeated_plain_archive(&self) -> Option<Self> {
        let repeated = match &self.storage {
            RowStorage::Plain(bytes) if !bytes.is_empty() && bytes[0] != 0 => {
                (bytes.len() == 1 || bytes[1..] == bytes[..bytes.len() - 1])
                    .then_some(bytes[0])
            }
            _ => None,
        }?;
        let cols = self.cols();
        Some(Self {
            storage: RowStorage::RepeatedPlain(repeated, cols),
            wrapped: self.wrapped,
            dirty: false,
            fresh_len: cols,
            plain: true,
            scrollback_run_len: 1,
        })
    }

    pub(crate) fn archive_uncompressed(mut row: Self) -> Self {
        row.scrollback_run_len = 1;
        let RowStorage::Plain(bytes) = &row.storage else {
            return row;
        };
        let len = non_empty_prefix_len(bytes);
        // Copying a mostly full row would cost about as much parser work as the
        // few trailing bytes it saves. Trim only when at least half of the row
        // allocation is reclaimed.
        if len * 2 > bytes.len() {
            return row;
        }
        let cols = row.cols();
        if len == 0 {
            row.storage = RowStorage::Fresh(cols);
        } else {
            let RowStorage::Plain(mut bytes) =
                std::mem::replace(&mut row.storage, RowStorage::Fresh(cols))
            else {
                unreachable!()
            };
            bytes.truncate(len);
            row.storage = RowStorage::TrimmedPlain {
                bytes: bytes.into_boxed_slice(),
                cols,
            };
        }
        row.dirty = false;
        row.fresh_len = cols;
        row
    }

    pub(crate) fn scrollback_run_len(&self) -> usize {
        usize::from(self.scrollback_run_len)
    }

    pub(crate) fn extend_scrollback_run(&mut self) {
        self.scrollback_run_len += 1;
    }

    pub(crate) fn shrink_scrollback_run(&mut self) {
        self.scrollback_run_len -= 1;
    }

    pub(crate) fn same_contents(&self, other: &Self) -> bool {
        if self.cols() != other.cols() || self.wrapped != other.wrapped {
            return false;
        }
        match (&self.storage, &other.storage) {
            (RowStorage::Plain(left), RowStorage::Plain(right)) => left == right,
            (
                RowStorage::TrimmedPlain {
                    bytes: left_bytes, ..
                },
                RowStorage::TrimmedPlain {
                    bytes: right_bytes, ..
                },
            ) => left_bytes == right_bytes,
            (
                RowStorage::StyledPlain {
                    bytes: left_bytes,
                    cells: left_cells,
                },
                RowStorage::StyledPlain {
                    bytes: right_bytes,
                    cells: right_cells,
                },
            ) => {
                !self.dirty
                    && !other.dirty
                    && left_bytes == right_bytes
                    && styled_attrs(left_cells) == styled_attrs(right_cells)
            }
            (
                RowStorage::RepeatedPlain(left_byte, _),
                RowStorage::RepeatedPlain(right_byte, _),
            ) => left_byte == right_byte,
            // Exact comparison of non-plain rows costs more than the dedupe it
            // usually finds; wide/unicode output otherwise loses a large share
            // of parser throughput. Plain rows remain eligible because their
            // comparison is cheaper and they only reach this representation
            // when uniform-row compression did not apply.
            (RowStorage::Cells(_), RowStorage::Cells(_)) if !self.plain || !other.plain => false,
            _ => self
                .cells()
                .zip(other.cells())
                .all(|(left, right)| left == right),
        }
    }

    pub fn clear(&mut self, attrs: crate::attrs::Attrs) {
        if attrs == crate::attrs::Attrs::default() {
            if matches!(self.storage, RowStorage::StyledPlain { .. }) {
                self.dirty = true;
                self.fresh_len = 0;
                self.wrapped = false;
                return;
            }
            match &mut self.storage {
                RowStorage::Plain(bytes) => {
                    bytes.fill(0);
                    self.wrapped = false;
                    return;
                }
                RowStorage::RepeatedPlain(..) | RowStorage::TrimmedPlain { .. } => {
                    let cols = self.cols();
                    self.storage = RowStorage::Fresh(cols);
                    self.wrapped = false;
                    return;
                }
                RowStorage::Fresh(_) | RowStorage::Cells(_) => {}
                RowStorage::StyledPlain { .. } => unreachable!(),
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
        if matches!(
            self.storage,
            RowStorage::Fresh(_)
                | RowStorage::TrimmedPlain { .. }
                | RowStorage::StyledPlain { .. }
                | RowStorage::RepeatedPlain(..)
        ) {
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
        let fresh_len = if self.dirty {
            usize::from(self.fresh_len)
        } else {
            cells.len()
        };
        let mut bytes = vec![0; cells.len()];
        let mut attrs = None;
        for (index, cell) in cells.iter().enumerate().take(fresh_len) {
            let Some((byte, cell_attrs)) = cell.ascii_with_attrs() else {
                return;
            };
            if let Some(attrs) = attrs {
                if attrs != cell_attrs {
                    return;
                }
            } else {
                attrs = Some(cell_attrs);
            }
            bytes[index] = byte;
        }
        let attrs = attrs.unwrap_or_default();
        let cols = self.cols();
        let old_storage = std::mem::replace(&mut self.storage, RowStorage::Fresh(cols));
        let RowStorage::Cells(cell_storage) = old_storage else {
            unreachable!()
        };
        if attrs == crate::attrs::Attrs::default() {
            self.storage = RowStorage::Plain(bytes);
        } else {
            // Dirty cells beyond fresh_len are virtual default cells. A uniform
            // non-default representation cannot describe that mixed state.
            if self.dirty && fresh_len < cell_storage.len() {
                self.storage = RowStorage::Cells(cell_storage);
                return;
            }
            let Some(cells) = styled_cells(attrs) else {
                self.storage = RowStorage::Cells(cell_storage);
                return;
            };
            self.storage = RowStorage::StyledPlain {
                bytes: bytes.into_boxed_slice(),
                cells,
            };
        }
        self.dirty = false;
        self.fresh_len = cols;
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
            RowStorage::TrimmedPlain { bytes, cols } => CellIter::TrimmedPlain {
                iter: bytes.iter(),
                remaining_padding: usize::from(*cols).saturating_sub(bytes.len()),
            },
            RowStorage::StyledPlain { bytes, cells } => CellIter::Styled {
                iter: bytes.iter(),
                cells,
                dirty: self.dirty,
                fresh_len: usize::from(self.fresh_len),
                index: 0,
            },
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
            RowStorage::TrimmedPlain { bytes, cols } => {
                if col >= *cols {
                    return None;
                }
                Some(bytes.get(usize::from(col)).map_or_else(
                    || plain_cell(0),
                    |byte| plain_cell(*byte),
                ))
            }
            RowStorage::StyledPlain { bytes, cells } => {
                if self.dirty && col >= self.fresh_len {
                    return (col < self.cols()).then_some(&EMPTY_CELL);
                }
                bytes.get(usize::from(col))
                    .map(|byte| &cells[usize::from(*byte)])
            }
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
        if attrs != crate::attrs::Attrs::default() {
            if matches!(self.storage, RowStorage::Fresh(_)) && col == 0 {
                if let Some(cells) = styled_cells(attrs) {
                    let cols = self.cols();
                    self.storage = RowStorage::StyledPlain {
                        bytes: vec![0; usize::from(cols)].into_boxed_slice(),
                        cells,
                    };
                    self.dirty = true;
                    self.fresh_len = 0;
                    self.plain = true;
                }
            }
            let convert_plain = matches!(&self.storage, RowStorage::Plain(row) if col == 0 && row.iter().all(|byte| *byte == 0));
            if convert_plain {
                if let Some(cells) = styled_cells(attrs) {
                    let cols = self.cols();
                    let old_storage = std::mem::replace(&mut self.storage, RowStorage::Fresh(cols));
                    let RowStorage::Plain(bytes) = old_storage else {
                        unreachable!()
                    };
                    self.storage = RowStorage::StyledPlain {
                        bytes: bytes.into_boxed_slice(),
                        cells,
                    };
                    self.dirty = true;
                    self.fresh_len = 0;
                    self.plain = true;
                }
            }
            if let RowStorage::StyledPlain { bytes: row, cells } = &mut self.storage {
                if styled_attrs(cells) == attrs {
                    let start = usize::from(col);
                    let available = bytes.len().min(row.len() - start);
                    if !self.dirty || start <= usize::from(self.fresh_len) {
                        row[start..start + available].copy_from_slice(&bytes[..available]);
                        if self.dirty && available > 0 {
                            self.fresh_len = self.fresh_len.max((start + available) as u16);
                            if self.fresh_len == self.cols() {
                                self.dirty = false;
                            }
                        }
                        return available;
                    }
                }
            }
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
        if matches!(self.storage, RowStorage::Fresh(_)) && cell.compressible_ascii() == Some(0) {
            self.storage = RowStorage::Fresh(len);
            self.fresh_len = len;
            self.wrapped = false;
            return;
        }
        if matches!(self.storage, RowStorage::TrimmedPlain { .. }) {
            self.materialize_plain();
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
