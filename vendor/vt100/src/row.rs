use crate::term::BufWrite as _;

#[derive(Clone, Copy, Debug)]
struct StyledSpan {
    start: u16,
    cells: &'static [crate::Cell; 128],
}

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
    Plain {
        bytes: Vec<u8>,
        cols: u16,
    },
    // Printable ASCII cells sharing one non-default style. The immutable cell
    // table is interned so public accessors can return shared cell references.
    StyledPlain {
        bytes: Vec<u8>,
        cols: u16,
        cells: &'static [crate::Cell; 128],
    },
    // Printable ASCII or empty cells whose attributes change over a small
    // number of contiguous spans. Bytes are one per column; spans intern the
    // immutable cell tables shared with uniform styled rows.
    SegmentedPlain {
        bytes: Vec<u8>,
        cols: u16,
        spans: &'static [StyledSpan],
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
        if let Some(cells) = cells {
            let mut local = local.borrow_mut();
            if local.len() >= MAX_INTERNED_STYLES {
                local.clear();
            }
            local.insert(attrs, Some(cells));
        }
        cells
    })
}

fn styled_spans(spans: &[(u16, crate::attrs::Attrs)]) -> Option<&'static [StyledSpan]> {
    const MAX_INTERNED_SPANS: usize = 64;
    type Key = Vec<(u16, crate::attrs::Attrs)>;
    type Table = &'static [StyledSpan];
    static INTERNER: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<Key, Table>>> =
        std::sync::OnceLock::new();
    thread_local! {
        static LAST_SPANS: std::cell::RefCell<Option<(Key, Option<Table>)>> =
            std::cell::RefCell::new(None);
        static LOCAL_CACHE: std::cell::RefCell<
            std::collections::HashMap<Key, Option<Table>>,
        > = std::cell::RefCell::new(std::collections::HashMap::new());
    }
    if let Some(cached) = LAST_SPANS.with(|last| {
        let last = last.borrow();
        if let Some((key, cached)) = last.as_ref() {
            if key == spans {
                return Some(*cached);
            }
        }
        None
    }) {
        return cached;
    }
    LOCAL_CACHE.with(|local| {
        if let Some(cached) = local.borrow().get(spans) {
            LAST_SPANS.with(|last| *last.borrow_mut() = Some((spans.to_vec(), *cached)));
            return *cached;
        }
        let interner = INTERNER.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
        let mut interner = interner.lock().unwrap();
        let interned = if let Some(interned) = interner.get(spans) {
            Some(*interned)
        } else if interner.len() >= MAX_INTERNED_SPANS {
            None
        } else {
            let mut styled = Vec::with_capacity(spans.len());
            for &(start, attrs) in spans {
                let Some(cells) = styled_cells(attrs) else {
                    return None;
                };
                styled.push(StyledSpan { start, cells });
            }
            let interned: Table = Box::leak(styled.into_boxed_slice());
            interner.insert(spans.to_vec(), interned);
            Some(interned)
        };
        if interned.is_some() {
            let mut local = local.borrow_mut();
            if local.len() >= MAX_INTERNED_SPANS {
                local.clear();
            }
            local.insert(spans.to_vec(), interned);
        }
        LAST_SPANS.with(|last| *last.borrow_mut() = Some((spans.to_vec(), interned)));
        interned
    })
}

fn styled_attrs(cells: &[crate::Cell; 128]) -> crate::attrs::Attrs {
    *cells[0].attrs()
}

fn styled_cells_equal(
    left: &'static [crate::Cell; 128],
    right: &'static [crate::Cell; 128],
) -> bool {
    std::ptr::eq(left, right) || styled_attrs(left) == styled_attrs(right)
}

fn styled_spans_equal(left: &[StyledSpan], right: &[StyledSpan]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(left, right)| {
            left.start == right.start && styled_cells_equal(left.cells, right.cells)
        })
}

fn plain_bytes_eq(left: &[u8], right: &[u8]) -> bool {
    let shared = left.len().min(right.len());
    left[..shared] == right[..shared]
        && left[shared..].iter().all(|byte| *byte == 0)
        && right[shared..].iter().all(|byte| *byte == 0)
}

fn segment_index(spans: &[StyledSpan], col: u16) -> usize {
    spans.partition_point(|span| span.start <= col) - 1
}

enum CellIter<'a> {
    Cells {
        iter: std::slice::Iter<'a, crate::Cell>,
        dirty: bool,
        fresh_len: usize,
        index: usize,
    },
    Plain {
        iter: std::slice::Iter<'a, u8>,
        padding: usize,
    },
    Styled {
        iter: std::slice::Iter<'a, u8>,
        padding: usize,
        cells: &'static [crate::Cell; 128],
        dirty: bool,
        fresh_len: usize,
        index: usize,
    },
    Segmented {
        iter: std::slice::Iter<'a, u8>,
        padding: usize,
        spans: &'a [StyledSpan],
        span: usize,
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
            Self::Plain { iter, padding } => {
                if let Some(byte) = iter.next() {
                    Some(plain_cell(*byte))
                } else if *padding > 0 {
                    *padding -= 1;
                    Some(&EMPTY_CELL)
                } else {
                    None
                }
            }
            Self::Styled {
                iter,
                padding,
                cells,
                dirty,
                fresh_len,
                index,
            } => {
                let Some(byte) = iter.next() else {
                    if *padding > 0 {
                        *padding -= 1;
                        *index += 1;
                        return Some(&EMPTY_CELL);
                    }
                    return None;
                };
                let virtual_empty = *dirty && *index >= *fresh_len;
                *index += 1;
                if virtual_empty {
                    Some(&EMPTY_CELL)
                } else {
                    Some(&cells[usize::from(*byte)])
                }
            }
            Self::Segmented {
                iter,
                padding,
                spans,
                span,
                dirty,
                fresh_len,
                index,
            } => {
                let Some(byte) = iter.next() else {
                    if *padding > 0 {
                        *padding -= 1;
                        *index += 1;
                        return Some(&EMPTY_CELL);
                    }
                    return None;
                };
                while spans
                    .get(*span + 1)
                    .is_some_and(|next| usize::from(next.start) <= *index)
                {
                    *span += 1;
                }
                let cells = spans[*span].cells;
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
            RowStorage::Plain { cols, .. } => *cols,
            RowStorage::StyledPlain { cols, .. } => *cols,
            RowStorage::SegmentedPlain { cols, .. } => *cols,
            RowStorage::RepeatedPlain(_, cols) => *cols,
        }
    }

    fn cells_vec(&self) -> &Vec<crate::Cell> {
        match &self.storage {
            RowStorage::Cells(cells) => cells,
            RowStorage::Fresh(_)
            | RowStorage::Plain { .. }
            | RowStorage::StyledPlain { .. }
            | RowStorage::SegmentedPlain { .. }
            | RowStorage::RepeatedPlain(..) => {
                unreachable!("compressed row was not materialized")
            }
        }
    }

    fn cells_vec_mut(&mut self) -> &mut Vec<crate::Cell> {
        match &mut self.storage {
            RowStorage::Cells(cells) => cells,
            RowStorage::Fresh(_)
            | RowStorage::Plain { .. }
            | RowStorage::StyledPlain { .. }
            | RowStorage::SegmentedPlain { .. }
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
                RowStorage::Plain { bytes, .. } => {
                    for (cell, byte) in cells.iter_mut().zip(bytes) {
                        if *byte != 0 {
                            cell.set_ascii(*byte, crate::attrs::Attrs::default());
                        }
                    }
                }
                RowStorage::StyledPlain { bytes, cells: styled, .. } => {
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
                RowStorage::SegmentedPlain { bytes, spans, .. } => {
                    let fresh_len = if self.dirty {
                        usize::from(self.fresh_len)
                    } else {
                        bytes.len()
                    };
                    for (index, (cell, byte)) in cells.iter_mut().zip(bytes).enumerate() {
                        if index < fresh_len {
                            let span = spans[segment_index(spans, index as u16)];
                            cell.clone_from(&span.cells[usize::from(*byte)]);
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
                self.storage = RowStorage::Plain {
                    bytes: Vec::new(),
                    cols: *cols,
                };
            }
            RowStorage::RepeatedPlain(byte, cols) => {
                self.storage = RowStorage::Plain {
                    bytes: vec![*byte; usize::from(*cols)],
                    cols: *cols,
                };
            }
            RowStorage::Plain { .. }
            | RowStorage::StyledPlain { .. }
            | RowStorage::SegmentedPlain { .. }
            | RowStorage::Cells(_) => {}
        }
    }

    pub(crate) fn repeated_plain_archive(&self) -> Option<Self> {
        let repeated = match &self.storage {
            RowStorage::Plain { bytes, cols } if bytes.len() == usize::from(*cols) && !bytes.is_empty() && bytes[0] != 0 => {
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
        row
    }

    pub(crate) fn materialize_cells(&mut self) {
        self.materialize();
    }

    #[cfg(test)]
    pub(crate) fn reuse_cells(&mut self, mut cells: Vec<crate::Cell>, cols: u16) {
        cells.resize(usize::from(cols), crate::Cell::new());
        self.storage = RowStorage::Cells(cells);
        self.wrapped = false;
        self.dirty = true;
        self.fresh_len = 0;
        self.plain = true;
        self.scrollback_run_len = 1;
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
            (
                RowStorage::Plain { bytes: left, .. },
                RowStorage::Plain { bytes: right, .. },
            ) => plain_bytes_eq(left, right),
            (
                RowStorage::StyledPlain {
                    bytes: left_bytes,
                    cells: left_cells,
                    ..
                },
                RowStorage::StyledPlain {
                    bytes: right_bytes,
                    cells: right_cells,
                    ..
                },
            ) => {
                if self.dirty || other.dirty {
                    false
                } else if left_bytes == right_bytes
                    && styled_attrs(left_cells) == styled_attrs(right_cells)
                {
                    true
                } else {
                    self.cells()
                        .zip(other.cells())
                        .all(|(left, right)| left == right)
                }
            }
            (
                RowStorage::SegmentedPlain {
                    bytes: left_bytes,
                    spans: left_spans,
                    ..
                },
                RowStorage::SegmentedPlain {
                    bytes: right_bytes,
                    spans: right_spans,
                    ..
                },
            ) => {
                if self.dirty || other.dirty {
                    false
                } else if left_bytes == right_bytes && styled_spans_equal(left_spans, right_spans) {
                    true
                } else {
                    self.cells()
                        .zip(other.cells())
                        .all(|(left, right)| left == right)
                }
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
                RowStorage::Plain { bytes, .. } => {
                    bytes.clear();
                    self.wrapped = false;
                    return;
                }
                RowStorage::RepeatedPlain(..) => {
                    let cols = self.cols();
                    self.storage = RowStorage::Fresh(cols);
                    self.wrapped = false;
                    return;
                }
                RowStorage::SegmentedPlain { .. } => {
                    let cols = self.cols();
                    self.storage = RowStorage::Fresh(cols);
                    self.wrapped = false;
                    self.dirty = false;
                    self.fresh_len = cols;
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

    pub(crate) fn compress(&mut self) -> Option<Vec<crate::Cell>> {
        if matches!(
            self.storage,
            RowStorage::Fresh(_) | RowStorage::RepeatedPlain(..)
        ) || (matches!(self.storage, RowStorage::SegmentedPlain { .. }) && !self.dirty)
            || (matches!(self.storage, RowStorage::StyledPlain { .. }) && !self.dirty)
        {
            return None;
        }
        if matches!(self.storage, RowStorage::SegmentedPlain { .. }) && self.dirty {
            let cols = self.cols();
            let fresh_len = usize::from(self.fresh_len);
            let old_storage = std::mem::replace(&mut self.storage, RowStorage::Fresh(cols));
            let RowStorage::SegmentedPlain { mut bytes, spans, .. } = old_storage else {
                unreachable!()
            };
            bytes.truncate(fresh_len);
            let mut span_attrs = spans
                .iter()
                .take_while(|span| usize::from(span.start) < fresh_len)
                .map(|span| (span.start, styled_attrs(span.cells)))
                .collect::<Vec<_>>();
            if span_attrs.is_empty() {
                span_attrs.push((0, crate::attrs::Attrs::default()));
            }
            if fresh_len < usize::from(cols)
                && span_attrs.last().is_some_and(|(_, attrs)| *attrs != crate::attrs::Attrs::default())
            {
                span_attrs.push((fresh_len as u16, crate::attrs::Attrs::default()));
            }
            if span_attrs.len() == 1 && span_attrs[0].1 == crate::attrs::Attrs::default() {
                self.storage = RowStorage::Plain {
                    bytes,
                    cols,
                };
            } else if let Some(new_spans) = styled_spans(&span_attrs) {
                self.storage = RowStorage::SegmentedPlain {
                    bytes,
                    cols,
                    spans: new_spans,
                };
            } else {
                self.storage = RowStorage::SegmentedPlain {
                    bytes,
                    cols,
                    spans,
                };
                return None;
            }
            self.dirty = false;
            self.fresh_len = cols;
            self.plain = true;
            return None;
        }
        if matches!(self.storage, RowStorage::StyledPlain { .. }) && self.dirty {
            let cols = self.cols();
            let fresh_len = usize::from(self.fresh_len);
            let old_storage = std::mem::replace(&mut self.storage, RowStorage::Fresh(cols));
            let RowStorage::StyledPlain { mut bytes, cells, .. } = old_storage else {
                unreachable!()
            };
            bytes.truncate(fresh_len);
            if fresh_len == 0 {
                self.storage = RowStorage::Plain {
                    bytes,
                    cols,
                };
            } else {
                self.storage = RowStorage::StyledPlain {
                    bytes,
                    cols,
                    cells,
                };
            }
            self.dirty = false;
            self.fresh_len = cols;
            self.plain = true;
            return None;
        }
        if let RowStorage::Plain { bytes, cols } = &mut self.storage {
            while bytes.last() == Some(&0) {
                bytes.pop();
            }
            bytes.shrink_to_fit();
            if bytes.is_empty() {
                self.storage = RowStorage::Fresh(*cols);
            }
            return None;
        }
        let RowStorage::Cells(cells) = &self.storage else {
            return None;
        };
        let fresh_len = if self.dirty {
            usize::from(self.fresh_len)
        } else {
            cells.len()
        };
        let mut bytes = Vec::with_capacity(fresh_len);
        let mut span_buf = [(0, crate::attrs::Attrs::empty()); 16];
        let mut span_len = 0usize;
        for (index, cell) in cells.iter().enumerate().take(fresh_len) {
            let Some((byte, cell_attrs)) = cell.ascii_with_attrs() else {
                return None;
            };
            if span_len == 0 || span_buf[span_len - 1].1 != cell_attrs {
                if span_len == span_buf.len() {
                    return None;
                }
                span_buf[span_len] = (index as u16, cell_attrs);
                span_len += 1;
            }
            bytes.push(byte);
        }
        if self.dirty
            && fresh_len < cells.len()
            && (span_len == 0 || span_buf[span_len - 1].1 != crate::attrs::Attrs::default())
        {
            if span_len == span_buf.len() {
                return None;
            }
            span_buf[span_len] = (fresh_len as u16, crate::attrs::Attrs::default());
            span_len += 1;
        }
        let span_attrs = &span_buf[..span_len];
        let attrs = span_attrs
            .first()
            .map(|(_, attrs)| *attrs)
            .unwrap_or_default();
        let cols = self.cols();
        let old_storage = std::mem::replace(&mut self.storage, RowStorage::Fresh(cols));
        let RowStorage::Cells(mut cell_storage) = old_storage else {
            unreachable!()
        };
        if self.dirty && !self.plain {
            for cell in &mut cell_storage[fresh_len..] {
                if !cell.is_plain() {
                    cell.clear(crate::attrs::Attrs::default());
                }
            }
        }
        if span_attrs.len() <= 1 {
            if attrs == crate::attrs::Attrs::default() {
                while bytes.last() == Some(&0) {
                    bytes.pop();
                }
                self.storage = RowStorage::Plain { bytes, cols };
            } else {
                let Some(cells) = styled_cells(attrs) else {
                    self.storage = RowStorage::Cells(cell_storage);
                    return None;
                };
                self.storage = RowStorage::StyledPlain {
                    bytes,
                    cols,
                    cells,
                };
            }
        } else {
            let Some(spans) = styled_spans(&span_attrs) else {
                self.storage = RowStorage::Cells(cell_storage);
                return None;
            };
            self.storage = RowStorage::SegmentedPlain {
                bytes,
                cols,
                spans,
            };
        }
        self.dirty = false;
        self.fresh_len = cols;
        self.plain = true;
        Some(cell_storage)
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
            RowStorage::Plain { bytes, cols } => CellIter::Plain {
                iter: bytes.iter(),
                padding: usize::from(*cols).saturating_sub(bytes.len()),
            },
            RowStorage::StyledPlain { bytes, cols, cells } => CellIter::Styled {
                iter: bytes.iter(),
                padding: usize::from(*cols).saturating_sub(bytes.len()),
                cells,
                dirty: self.dirty,
                fresh_len: usize::from(self.fresh_len),
                index: 0,
            },
            RowStorage::SegmentedPlain {
                bytes,
                cols,
                spans,
            } => CellIter::Segmented {
                iter: bytes.iter(),
                padding: usize::from(*cols).saturating_sub(bytes.len()),
                spans,
                span: 0,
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
            RowStorage::Plain { bytes, cols } => {
                if col >= *cols {
                    return None;
                }
                Some(
                    bytes
                        .get(usize::from(col))
                        .map_or(&EMPTY_CELL, |byte| plain_cell(*byte)),
                )
            }
            RowStorage::StyledPlain {
                bytes, cols, cells,
            } => {
                if col >= *cols || (self.dirty && col >= self.fresh_len) {
                    return (col < *cols).then_some(&EMPTY_CELL);
                }
                Some(
                    bytes
                        .get(usize::from(col))
                        .map_or(&EMPTY_CELL, |byte| &cells[usize::from(*byte)]),
                )
            }
            RowStorage::SegmentedPlain {
                bytes, cols, spans,
            } => {
                if col >= *cols || (self.dirty && col >= self.fresh_len) {
                    return (col < *cols).then_some(&EMPTY_CELL);
                }
                Some(bytes.get(usize::from(col)).map_or(&EMPTY_CELL, |byte| {
                    let span = spans[segment_index(spans, col)];
                    &span.cells[usize::from(*byte)]
                }))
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
        // Append-only mixed-style output can stay in byte-oriented storage.
        // This is the common terminal output shape: a style changes, then the
        // rest of the logical row is written left-to-right. Falling back to
        // Vec<Cell> here costs roughly 24 bytes per column and forces a full
        // cell scan when the row is later archived.
        if self.dirty && col == self.fresh_len && col > 0 {
            let convert = match &self.storage {
                RowStorage::Plain { .. } if attrs != crate::attrs::Attrs::default() => {
                    Some(vec![(0, crate::attrs::Attrs::default()), (col, attrs)])
                }
                RowStorage::StyledPlain { cells, .. } if styled_attrs(cells) != attrs => {
                    Some(vec![(0, styled_attrs(cells)), (col, attrs)])
                }
                _ => None,
            };
            if let Some(span_attrs) = convert {
                if let Some(spans) = styled_spans(&span_attrs) {
                    let cols = self.cols();
                    let old_storage = std::mem::replace(&mut self.storage, RowStorage::Fresh(cols));
                    match old_storage {
                        RowStorage::Plain { bytes, .. } => {
                            self.storage = RowStorage::SegmentedPlain {
                                bytes,
                                cols,
                                spans,
                            };
                        }
                        RowStorage::StyledPlain { bytes, .. } => {
                            self.storage = RowStorage::SegmentedPlain {
                                bytes,
                                cols,
                                spans,
                            };
                        }
                        _ => unreachable!(),
                    }
                }
            }
        }
        if let RowStorage::SegmentedPlain { spans, .. } = &mut self.storage {
            if self.dirty && col == self.fresh_len {
                let last_attrs = spans.last().map(|span| styled_attrs(span.cells)).unwrap_or_default();
                if last_attrs != attrs {
                    let mut span_attrs = spans
                        .iter()
                        .map(|span| (span.start, styled_attrs(span.cells)))
                        .collect::<Vec<_>>();
                    if spans.last().is_some_and(|span| span.start == col) {
                        span_attrs.pop();
                    }
                    if span_attrs.len() >= 16 {
                        self.materialize();
                    } else {
                        span_attrs.push((col, attrs));
                        if let Some(new_spans) = styled_spans(&span_attrs) {
                            *spans = new_spans;
                        } else {
                            self.materialize();
                        }
                    }
                }
            }
        }
        if let RowStorage::SegmentedPlain { bytes: row, cols, .. } = &mut self.storage {
            if self.dirty && col == self.fresh_len {
                let start = usize::from(col);
                let available = bytes.len().min(usize::from(*cols) - start);
                let end = start + available;
                if row.len() < end {
                    row.resize(end, 0);
                }
                row[start..end].copy_from_slice(&bytes[..available]);
                if available > 0 {
                    self.fresh_len = self.fresh_len.max((start + available) as u16);
                    if self.fresh_len == self.cols() {
                        self.dirty = false;
                    }
                }
                return available;
            }
        }
        if attrs != crate::attrs::Attrs::default() {
            if matches!(self.storage, RowStorage::Fresh(_)) && col == 0 {
                if let Some(cells) = styled_cells(attrs) {
                    let cols = self.cols();
                    self.storage = RowStorage::StyledPlain {
                        bytes: Vec::new(),
                        cols,
                        cells,
                    };
                    self.dirty = true;
                    self.fresh_len = 0;
                    self.plain = true;
                }
            }
            let convert_plain = matches!(&self.storage, RowStorage::Plain { bytes: row, .. } if col == 0 && row.iter().all(|byte| *byte == 0));
            if convert_plain {
                if let Some(cells) = styled_cells(attrs) {
                    let cols = self.cols();
                    let old_storage = std::mem::replace(&mut self.storage, RowStorage::Fresh(cols));
                    let RowStorage::Plain { bytes, .. } = old_storage else {
                        unreachable!()
                    };
                    self.storage = RowStorage::StyledPlain {
                        bytes,
                        cols,
                        cells,
                    };
                    self.dirty = true;
                    self.fresh_len = 0;
                    self.plain = true;
                }
            }
            if let RowStorage::StyledPlain { bytes: row, cols, cells } = &mut self.storage {
                if styled_attrs(cells) == attrs {
                    let start = usize::from(col);
                    let available = bytes.len().min(usize::from(*cols) - start);
                    if !self.dirty || start <= usize::from(self.fresh_len) {
                        let end = start + available;
                        if row.len() < end {
                            row.resize(end, 0);
                        }
                        row[start..end].copy_from_slice(&bytes[..available]);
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
            if let RowStorage::Plain { bytes: row, cols } = &mut self.storage {
                let start = usize::from(col);
                let available = bytes.len().min(usize::from(*cols) - start);
                let end = start + available;
                if row.len() < end {
                    row.resize(end, 0);
                }
                row[start..end].copy_from_slice(&bytes[..available]);
                if self.dirty && available > 0 {
                    self.fresh_len = self.fresh_len.max((start + available) as u16);
                    if self.fresh_len == self.cols() {
                        self.dirty = false;
                    }
                }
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
        self.insert_cells(i, 1, cell);
    }

    pub fn insert_cells(&mut self, i: u16, count: u16, cell: crate::Cell) {
        self.materialize();
        self.plain &= cell.is_plain();
        let index = usize::from(i);
        let count = usize::from(count).min(self.cells_vec().len().saturating_sub(index));
        self.cells_vec_mut()
            .splice(index..index, std::iter::repeat(cell).take(count));
        self.wrapped = false;
    }

    pub fn remove(&mut self, i: u16) {
        self.materialize();
        self.clear_wide(i);
        self.cells_vec_mut().remove(usize::from(i));
        self.wrapped = false;
    }

    pub fn erase(&mut self, col: u16, attrs: crate::attrs::Attrs) {
        self.erase_range(col, col.saturating_add(1), attrs);
    }

    pub fn erase_range(&mut self, start: u16, end: u16, attrs: crate::attrs::Attrs) {
        let end = end.min(self.cols());
        if start >= end {
            return;
        }
        let start_index = usize::from(start);
        let end_index = usize::from(end);
        let default_attrs = attrs == crate::attrs::Attrs::default();
        let mut compressed = false;
        match &mut self.storage {
            RowStorage::Fresh(_) if default_attrs => {
                compressed = true;
            }
            RowStorage::Plain { bytes, .. } if default_attrs => {
                let fill_end = end_index.min(bytes.len());
                if start_index < fill_end {
                    bytes[start_index..fill_end].fill(0);
                }
                compressed = true;
            }
            RowStorage::StyledPlain { bytes, cells, .. }
                if !self.dirty && styled_attrs(cells) == attrs =>
            {
                if bytes.len() < end_index {
                    bytes.resize(end_index, 0);
                }
                bytes[start_index..end_index].fill(0);
                compressed = true;
            }
            _ => {}
        }
        if compressed {
            if end == self.cols() {
                self.wrapped = false;
            }
            return;
        }
        for i in start..end {
            self.materialize();
            let wide = self.cells_vec()[usize::from(i)].is_wide();
            self.clear_wide(i);
            self.cells_vec_mut()[usize::from(i)].clear(attrs);
            if i == self.cols() - if wide { 2 } else { 1 } {
                self.wrapped = false;
            }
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
        if let RowStorage::Plain { bytes, cols } = &mut self.storage {
            if cell.compressible_ascii() == Some(0) {
                bytes.truncate(usize::from(len));
                while bytes.last() == Some(&0) {
                    bytes.pop();
                }
                *cols = len;
                self.fresh_len = self.fresh_len.min(len);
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
                self.storage = RowStorage::Plain { bytes, cols: len };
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

    pub(crate) fn write_inline_contents(&self, contents: &mut Vec<u8>, width: u16) {
        let width = usize::from(width);
        match &self.storage {
            RowStorage::Fresh(_) => {}
            RowStorage::Plain { bytes, .. } => {
                let mut end = bytes.len().min(width);
                while end > 0 && bytes[end - 1] == 0 {
                    end -= 1;
                }
                for byte in &bytes[..end] {
                    contents.push(if *byte == 0 { b' ' } else { *byte });
                }
            }
            RowStorage::StyledPlain { bytes, cells, .. } => {
                let visible_len = if self.dirty {
                    usize::from(self.fresh_len).min(bytes.len())
                } else {
                    bytes.len()
                };
                let end = visible_len.min(width);
                if end == 0 {
                    return;
                }
                let attrs = styled_attrs(cells);
                attrs.write_escape_code_diff(contents, &crate::attrs::Attrs::default());
                for byte in &bytes[..end] {
                    contents.push(if *byte == 0 { b' ' } else { *byte });
                }
            }
            RowStorage::SegmentedPlain { bytes, spans, .. } => {
                let visible_len = if self.dirty {
                    usize::from(self.fresh_len).min(bytes.len())
                } else {
                    bytes.len()
                };
                let visible_len = visible_len.min(width);
                let mut end = visible_len;
                let default_attrs = crate::attrs::Attrs::default();
                while end > 0 {
                    let index = end - 1;
                    let attrs = styled_attrs(spans[segment_index(spans, index as u16)].cells);
                    if bytes[index] != 0 || attrs != default_attrs {
                        break;
                    }
                    end -= 1;
                }
                let mut attrs = default_attrs;
                for (index, byte) in bytes[..end].iter().enumerate() {
                    let cell_attrs = styled_attrs(spans[segment_index(spans, index as u16)].cells);
                    if cell_attrs != attrs {
                        cell_attrs.write_escape_code_diff(contents, &attrs);
                        attrs = cell_attrs;
                    }
                    contents.push(if *byte == 0 { b' ' } else { *byte });
                }
            }
            RowStorage::RepeatedPlain(byte, cols) => {
                contents.resize(contents.len() + usize::from(*cols).min(width), *byte);
            }
            RowStorage::Cells(_) => {
                let mut end = 0;
                for (index, cell) in self.cells().take(width).enumerate() {
                    if cell.has_contents() || cell.attrs() != &crate::attrs::Attrs::default() {
                        end = index + 1;
                    }
                }
                let mut attrs = crate::attrs::Attrs::default();
                let mut prev_was_wide = false;
                for cell in self.cells().take(end) {
                    if prev_was_wide {
                        prev_was_wide = false;
                        continue;
                    }
                    prev_was_wide = cell.is_wide();
                    let cell_attrs = cell.attrs();
                    if cell_attrs != &attrs {
                        cell_attrs.write_escape_code_diff(contents, &attrs);
                        attrs = *cell_attrs;
                    }
                    if cell.has_contents() {
                        contents.extend_from_slice(cell.contents().as_bytes());
                    } else {
                        contents.push(b' ');
                    }
                }
            }
        }
    }

    pub fn write_contents(&self, contents: &mut String, start: u16, width: u16, wrapping: bool) {
        let compressed = match &self.storage {
            RowStorage::Plain { bytes, .. }
            | RowStorage::StyledPlain { bytes, .. }
            | RowStorage::SegmentedPlain { bytes, .. } => Some(bytes.as_slice()),
            _ => None,
        };
        if let Some(bytes) = compressed {
            let visible_len = if self.dirty {
                bytes.len().min(usize::from(self.fresh_len))
            } else {
                bytes.len()
            };
            let start = usize::from(start).min(visible_len);
            let end = (start + usize::from(width)).min(visible_len);
            let mut last = end;
            while last > start && bytes[last - 1] == 0 {
                last -= 1;
            }
            let mut prev_col = start;
            for (index, byte) in bytes[start..last].iter().enumerate() {
                if *byte == 0 {
                    continue;
                }
                let col = start + index;
                for _ in prev_col..col {
                    contents.push(' ');
                }
                contents.push(char::from(*byte));
                prev_col = col + 1;
            }
            if prev_col == start && wrapping {
                contents.push('\n');
            }
            return;
        }
        if let RowStorage::RepeatedPlain(byte, cols) = &self.storage {
            let start = usize::from(start).min(usize::from(*cols));
            let end = (start + usize::from(width)).min(usize::from(*cols));
            for _ in start..end {
                contents.push(char::from(*byte));
            }
            if start == end && wrapping {
                contents.push('\n');
            }
            return;
        }
        if matches!(self.storage, RowStorage::Fresh(_)) {
            if wrapping {
                contents.push('\n');
            }
            return;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn red_attrs() -> crate::attrs::Attrs {
        crate::attrs::Attrs {
            fgcolor: crate::Color::Idx(1),
            bgcolor: crate::Color::Default,
            mode: 0,
        }
    }

    #[test]
    fn archived_plain_rows_trim_trailing_empty_cells() {
        let mut row = Row::new(80);
        row.write_ascii_run(0, b"hi", crate::attrs::Attrs::default());
        row.compress();
        let row = Row::archive_uncompressed(row);

        let RowStorage::Plain { bytes, cols } = &row.storage else {
            panic!("plain archived row was not compressed")
        };
        assert_eq!(bytes.as_slice(), b"hi");
        assert_eq!(*cols, 80);
        assert_eq!(row.cells().count(), 80);
        assert!(row.get(1).unwrap().has_contents());
        assert!(!row.get(79).unwrap().has_contents());
    }

    #[test]
    fn compresses_mixed_plain_ascii_style_segments() {
        let mut row = Row::new(5);
        row.write_ascii_run(0, b"red", red_attrs());
        row.write_ascii_run(3, b"ok", crate::attrs::Attrs::default());
        row.compress();

        assert!(matches!(row.storage, RowStorage::SegmentedPlain { .. }));
        let cells: Vec<_> = row.cells().collect();
        assert_eq!(cells.len(), 5);
        assert_eq!(cells[0].contents(), "r");
        assert_eq!(cells[0].fgcolor(), crate::Color::Idx(1));
        assert_eq!(cells[2].fgcolor(), crate::Color::Idx(1));
        assert_eq!(cells[3].contents(), "o");
        assert_eq!(cells[3].fgcolor(), crate::Color::Default);
        assert_eq!(row.get(4).unwrap().contents(), "k");
        assert_eq!(row.get(4).unwrap().fgcolor(), crate::Color::Default);
    }

    #[test]
    fn compressed_styled_rows_hide_virtual_default_tail() {
        let mut row = Row::new(5);
        row.write_ascii_run(0, b"red", red_attrs());
        row.clear(crate::attrs::Attrs::default());
        row.write_ascii_run(0, b"red", red_attrs());
        row.compress();

        let RowStorage::StyledPlain { bytes, cols, .. } = &row.storage else {
            panic!("styled row was not compressed")
        };
        assert_eq!(bytes.as_slice(), b"red");
        assert_eq!(*cols, 5);
        assert_eq!(row.get(2).unwrap().fgcolor(), crate::Color::Idx(1));
        assert!(!row.get(4).unwrap().has_contents());
        assert_eq!(row.get(4).unwrap().contents(), "");
        assert_eq!(row.get(4).unwrap().fgcolor(), crate::Color::Default);
    }

    #[test]
    fn reused_cell_storage_is_cleared_before_writes() {
        let mut cells = vec![crate::Cell::empty(); 6];
        for (index, cell) in cells.iter_mut().enumerate() {
            cell.set_ascii(b'a' + index as u8, crate::attrs::Attrs::default());
        }
        let mut row = Row::new(6);
        row.reuse_cells(cells, 6);
        row.write_ascii_run(5, b"z", crate::attrs::Attrs::default());

        for col in 0..5 {
            assert!(!row.get(col).unwrap().has_contents(), "column {col}");
        }
        assert_eq!(row.get(5).unwrap().contents(), "z");
    }

    #[test]
    fn compression_drops_nonplain_recycled_tail_cells() {
        let mut row = Row::new(6);
        row.get_mut(5)
            .unwrap()
            .set('\u{4e16}', crate::attrs::Attrs::default());
        row.clear(crate::attrs::Attrs::default());
        row.write_ascii_run(0, b"a", crate::attrs::Attrs::default());

        let cells = row.compress().unwrap();
        assert!(cells.iter().all(crate::Cell::is_plain));
        let mut reused = Row::new(6);
        reused.reuse_cells(cells, 6);
        reused.write_ascii_run(5, b"z", crate::attrs::Attrs::default());

        for col in 0..5 {
            assert!(!reused.get(col).unwrap().has_contents(), "column {col}");
        }
        assert_eq!(reused.get(5).unwrap().contents(), "z");
    }

    #[test]
    fn segmented_rows_hide_unwritten_tail_cells() {
        let mut row = Row::new(6);
        row.write_ascii_run(0, b"re", red_attrs());
        row.write_ascii_run(2, b"o", crate::attrs::Attrs::default());
        row.write_ascii_run(3, b"d", red_attrs());

        assert!(matches!(row.storage, RowStorage::SegmentedPlain { .. }));
        assert!(!row.get(5).unwrap().has_contents());
        assert_eq!(row.get(5).unwrap().fgcolor(), crate::Color::Default);
        let cells: Vec<_> = row.cells().collect();
        assert_eq!(cells[5].fgcolor(), crate::Color::Default);
    }

    #[test]
    fn segmented_rows_compare_by_style_identity() {
        let mut left = Row::new(4);
        left.write_ascii_run(0, b"re", red_attrs());
        left.write_ascii_run(2, b"ok", crate::attrs::Attrs::default());
        left.compress();
        let mut right = Row::new(4);
        right.write_ascii_run(0, b"re", red_attrs());
        right.write_ascii_run(2, b"ok", crate::attrs::Attrs::default());
        right.compress();

        assert!(left.same_contents(&right));

        let mut different = Row::new(4);
        different.write_ascii_run(0, b"re", crate::attrs::Attrs::default());
        different.write_ascii_run(2, b"ok", red_attrs());
        different.compress();
        assert!(!left.same_contents(&different));
    }

    #[test]
    fn materializing_segmented_rows_preserves_cells() {
        let mut row = Row::new(5);
        row.write_ascii_run(0, b"red", red_attrs());
        row.write_ascii_run(3, b"ok", crate::attrs::Attrs::default());
        row.compress();

        row.get_mut(0).unwrap().set_ascii(b'x', red_attrs());
        assert_eq!(row.get(0).unwrap().contents(), "x");
        assert_eq!(row.get(1).unwrap().fgcolor(), crate::Color::Idx(1));
        assert_eq!(row.get(3).unwrap().fgcolor(), crate::Color::Default);
    }
    #[test]
    fn cleared_styled_rows_do_not_copy_stale_text() {
        let mut row = Row::new(5);
        row.write_ascii_run(0, b"red", red_attrs());
        row.clear(crate::attrs::Attrs::default());

        let mut contents = String::new();
        row.write_contents(&mut contents, 0, 5, false);
        assert_eq!(contents, "");
    }

    #[test]
    fn plain_rows_copy_text_written_after_clear() {
        let mut row = Row::new(5);
        row.clear(crate::attrs::Attrs::default());
        row.write_ascii_run(0, b"ok", crate::attrs::Attrs::default());

        let mut contents = String::new();
        row.write_contents(&mut contents, 0, 5, false);
        assert_eq!(contents, "ok");
    }

    #[test]
    fn materializing_segmented_rows_hides_unwritten_tail_cells() {
        let mut blue_attrs = red_attrs();
        blue_attrs.fgcolor = crate::Color::Idx(4);
        let mut row = Row::new(4);
        row.write_ascii_run(0, b"abcd", crate::attrs::Attrs::default());
        row.erase_range(0, 4, crate::attrs::Attrs::default());
        row.write_ascii_run(0, b"r", red_attrs());
        row.write_ascii_run(1, b"b", blue_attrs);
        assert!(matches!(row.storage, RowStorage::SegmentedPlain { .. }));
        assert!(row.dirty);

        row.materialize();
        assert_eq!(row.get(3).unwrap().fgcolor(), crate::Color::Default);
        assert!(!row.get(3).unwrap().has_contents());
    }

    #[test]
    fn segmented_rows_compare_equivalent_blank_tail_storage() {
        let spans = styled_spans(&[(0, red_attrs()), (2, crate::attrs::Attrs::default())]).unwrap();
        let left = Row {
            storage: RowStorage::SegmentedPlain {
                bytes: b"reok".to_vec(),
                cols: 6,
                spans,
            },
            wrapped: false,
            dirty: false,
            fresh_len: 6,
            plain: true,
            scrollback_run_len: 1,
        };
        let mut right = left.clone();
        let RowStorage::SegmentedPlain { bytes, .. } = &mut right.storage else {
            unreachable!()
        };
        bytes.extend_from_slice(&[0, 0]);

        assert!(left.same_contents(&right));
    }

    #[test]
    fn plain_compression_releases_excess_capacity() {
        let mut row = Row::new(3);
        row.write_ascii_run(0, b"hi", crate::attrs::Attrs::default());
        row.compress();

        let RowStorage::Plain { bytes, cols } = &row.storage else {
            panic!("plain row was not compressed")
        };
        assert!(bytes.capacity() <= usize::from(*cols));
    }

}
