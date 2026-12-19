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
    // Printable ASCII cells sharing one non-default style. The immutable cell
    // table is interned so public accessors can return shared cell references.
    StyledPlain {
        bytes: Box<[u8]>,
        cells: &'static [crate::Cell; 128],
    },
    // Printable ASCII cells with one contiguous non-default styled span. All
    // cells outside that span have default attributes. This covers common
    // terminal output such as one colored token in an otherwise plain row
    // without paying for a full Cell object per column.
    SpannedPlain {
        bytes: Box<[u8]>,
        cells: &'static [crate::Cell; 128],
        start: u16,
        end: u16,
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

fn plain_logical_len(bytes: &[u8], dirty: bool, fresh_len: u16) -> usize {
    if dirty {
        usize::from(fresh_len).min(bytes.len())
    } else {
        bytes.len()
    }
}

fn plain_logical_eq(
    left: &[u8],
    left_dirty: bool,
    left_fresh_len: u16,
    right: &[u8],
    right_dirty: bool,
    right_fresh_len: u16,
) -> bool {
    let left_len = plain_logical_len(left, left_dirty, left_fresh_len);
    let right_len = plain_logical_len(right, right_dirty, right_fresh_len);
    if left_dirty == right_dirty && left_len == right_len {
        return left[..left_len] == right[..right_len];
    }
    let compare_len = left_len.max(right_len);
    for index in 0..compare_len {
        let left_byte = if index < left_len { left[index] } else { 0 };
        let right_byte = if index < right_len { right[index] } else { 0 };
        if left_byte != right_byte {
            return false;
        }
    }
    true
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

type InternedStyleTable = &'static [crate::Cell; 128];

thread_local! {
    static LOCAL_STYLE_CACHE: std::cell::RefCell<
        std::collections::HashMap<crate::attrs::Attrs, InternedStyleTable>,
    > = std::cell::RefCell::new(std::collections::HashMap::new());
}

fn cache_style_lookup(
    cache: &mut std::collections::HashMap<crate::attrs::Attrs, InternedStyleTable>,
    attrs: crate::attrs::Attrs,
    cells: Option<InternedStyleTable>,
) -> Option<InternedStyleTable> {
    if let Some(cells) = cells {
        cache.insert(attrs, cells);
    }
    cells
}

fn styled_cells(attrs: crate::attrs::Attrs) -> Option<InternedStyleTable> {
    // Interned tables are immutable and intentionally live for process exit;
    // the cache is bounded so attribute-heavy or adversarial output cannot grow
    // it without limit. Parser threads also keep a local
    // lookup cache: taking one global mutex for every scrolled row measurably
    // serializes concurrent panes.
    const MAX_INTERNED_STYLES: usize = 32;
    type Table = InternedStyleTable;
    static INTERNER: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<crate::attrs::Attrs, Table>>,
    > = std::sync::OnceLock::new();
    LOCAL_STYLE_CACHE.with(|local| {
        if let Some(cached) = local.borrow().get(&attrs) {
            return Some(*cached);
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
        // Negative results are deliberately not cached. Once the bounded global
        // interner is full, caching every rejected attribute combination would
        // reintroduce unbounded per-thread memory growth for color-heavy output.
        cache_style_lookup(&mut local.borrow_mut(), attrs, cells)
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
    Plain {
        iter: std::slice::Iter<'a, u8>,
        dirty: bool,
        fresh_len: usize,
        index: usize,
    },
    Styled {
        iter: std::slice::Iter<'a, u8>,
        cells: &'static [crate::Cell; 128],
        dirty: bool,
        fresh_len: usize,
        index: usize,
    },
    Spanned {
        iter: std::slice::Iter<'a, u8>,
        cells: &'static [crate::Cell; 128],
        start: usize,
        end: usize,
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
            Self::Plain {
                iter,
                dirty,
                fresh_len,
                index,
            } => {
                let byte = iter.next()?;
                let virtual_empty = *dirty && *index >= *fresh_len;
                *index += 1;
                if virtual_empty {
                    Some(plain_cell(0))
                } else {
                    Some(plain_cell(*byte))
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
            Self::Spanned {
                iter,
                cells,
                start,
                end,
                index,
            } => {
                let byte = iter.next()?;
                let styled = *index >= *start && *index < *end;
                *index += 1;
                if styled {
                    Some(&cells[usize::from(*byte)])
                } else {
                    Some(plain_cell(*byte))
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

fn write_default_attrs_escape(contents: &mut Vec<u8>, attrs: &crate::attrs::Attrs) {
    if attrs == &crate::attrs::Attrs::default() {
        return;
    }
    if attrs.hyperlink().is_some() {
        contents.extend_from_slice(b"\x1b]8;;\x1b\\");
    }
    contents.extend_from_slice(b"\x1b[0m");
}

fn write_cells_iter_contents<'a>(
    contents: &mut Vec<u8>,
    cells: impl Iterator<Item = &'a crate::Cell>,
    reset: bool,
) {
    let start_len = contents.len();
    let mut end_len = start_len;
    let mut end_attrs = crate::attrs::Attrs::default();
    let mut attrs = crate::attrs::Attrs::default();
    let mut prev_was_wide = false;
    for cell in cells {
        if prev_was_wide {
            prev_was_wide = false;
            continue;
        }
        prev_was_wide = cell.is_wide();
        let cell_attrs = cell.attrs();
        if cell_attrs != &attrs {
            if cell_attrs == &crate::attrs::Attrs::default() {
                write_default_attrs_escape(contents, &attrs);
            } else {
                cell_attrs.write_escape_code_diff(contents, &attrs);
            }
            attrs = *cell_attrs;
        }
        let bytes = cell.bytes();
        if bytes.is_empty() {
            contents.push(b' ');
        } else {
            contents.extend_from_slice(bytes);
        }
        if !bytes.is_empty() || cell_attrs != &crate::attrs::Attrs::default() {
            end_len = contents.len();
            end_attrs = *cell_attrs;
        }
    }
    contents.truncate(end_len);
    if reset {
        write_default_attrs_escape(contents, &end_attrs);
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
            RowStorage::StyledPlain { bytes, .. } => bytes.len().try_into().unwrap(),
            RowStorage::SpannedPlain { bytes, .. } => bytes.len().try_into().unwrap(),
            RowStorage::RepeatedPlain(_, cols) => *cols,
        }
    }

    fn cells_vec(&self) -> &Vec<crate::Cell> {
        match &self.storage {
            RowStorage::Cells(cells) => cells,
            RowStorage::Fresh(_)
            | RowStorage::Plain(_)
            | RowStorage::StyledPlain { .. }
            | RowStorage::SpannedPlain { .. }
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
            | RowStorage::StyledPlain { .. }
            | RowStorage::SpannedPlain { .. }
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
                    let fresh_len = if self.dirty {
                        usize::from(self.fresh_len)
                    } else {
                        bytes.len()
                    };
                    for (index, (cell, byte)) in cells.iter_mut().zip(bytes).enumerate() {
                        if index < fresh_len && *byte != 0 {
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
                RowStorage::SpannedPlain {
                    bytes,
                    cells: styled,
                    start,
                    end,
                } => {
                    for (index, (cell, byte)) in cells.iter_mut().zip(bytes).enumerate() {
                        if index >= usize::from(*start) && index < usize::from(*end) {
                            cell.clone_from(&styled[usize::from(*byte)]);
                        } else if *byte != 0 {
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
            RowStorage::RepeatedPlain(byte, cols) => {
                self.storage = RowStorage::Plain(vec![*byte; usize::from(*cols)]);
            }
            RowStorage::Plain(_)
            | RowStorage::StyledPlain { .. }
            | RowStorage::SpannedPlain { .. }
            | RowStorage::Cells(_) => {}
        }
    }

    pub(crate) fn repeated_plain_archive(&self) -> Option<Self> {
        let repeated = match &self.storage {
            RowStorage::Plain(bytes) if !self.dirty && !bytes.is_empty() && bytes[0] != 0 => {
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

    pub(crate) fn scrollback_run_len(&self) -> usize {
        usize::from(self.scrollback_run_len)
    }

    pub(crate) fn extend_scrollback_run(&mut self) {
        self.scrollback_run_len += 1;
    }

    pub(crate) fn shrink_scrollback_run(&mut self) {
        self.scrollback_run_len -= 1;
    }

    pub(crate) fn shrink_scrollback_run_by(&mut self, count: usize) {
        let count = u16::try_from(count).unwrap_or(self.scrollback_run_len);
        self.scrollback_run_len = self.scrollback_run_len.saturating_sub(count);
    }

    pub(crate) fn encode_scrollback(&self, out: &mut Vec<u8>, prev_cols: &mut u16) {
        const KIND_FRESH: u8 = 0;
        const KIND_REPEATED: u8 = 1;
        const KIND_PLAIN: u8 = 2;
        const KIND_STYLED: u8 = 3;
        const KIND_SPANNED: u8 = 4;
        const KIND_CELLS: u8 = 5;
        const FLAG_WRAPPED: u8 = 1 << 3;
        const FLAG_RUN_LEN: u8 = 1 << 4;
        const FLAG_DIRTY: u8 = 1 << 5;
        const FLAG_SAME_COLS: u8 = 1 << 6;

        let cols = self.cols();
        let kind = match &self.storage {
            RowStorage::Fresh(_) => KIND_FRESH,
            RowStorage::RepeatedPlain(..) => KIND_REPEATED,
            RowStorage::Plain(_) => KIND_PLAIN,
            RowStorage::StyledPlain { .. } => KIND_STYLED,
            RowStorage::SpannedPlain { .. } => KIND_SPANNED,
            RowStorage::Cells(_) => KIND_CELLS,
        };
        let same_cols = cols == *prev_cols;
        let has_run_len = self.scrollback_run_len != 1;
        let dirty_flag = kind == KIND_STYLED && self.dirty;
        let mut header = kind;
        if self.wrapped {
            header |= FLAG_WRAPPED;
        }
        if has_run_len {
            header |= FLAG_RUN_LEN;
        }
        if dirty_flag {
            header |= FLAG_DIRTY;
        }
        if same_cols {
            header |= FLAG_SAME_COLS;
        }
        out.push(header);
        if !same_cols {
            out.extend_from_slice(&cols.to_le_bytes());
            *prev_cols = cols;
        }
        if has_run_len {
            out.extend_from_slice(&self.scrollback_run_len.to_le_bytes());
        }
        match &self.storage {
            RowStorage::Fresh(_) => {}
            RowStorage::RepeatedPlain(byte, _) => {
                out.push(*byte);
            }
            RowStorage::Plain(bytes) => {
                let logical_len = plain_logical_len(bytes, self.dirty, self.fresh_len);
                let trimmed = bytes[..logical_len]
                    .iter()
                    .rposition(|&b| b != 0)
                    .map_or(0, |pos| pos + 1);
                out.extend_from_slice(&u16::try_from(trimmed).unwrap().to_le_bytes());
                out.extend_from_slice(&bytes[..trimmed]);
            }
            RowStorage::StyledPlain { bytes, cells } => {
                encode_attrs(styled_attrs(cells), out);
                let logical_len = plain_logical_len(bytes, self.dirty, self.fresh_len);
                out.extend_from_slice(&u16::try_from(logical_len).unwrap().to_le_bytes());
                out.extend_from_slice(&bytes[..logical_len]);
            }
            RowStorage::SpannedPlain {
                bytes,
                cells,
                start,
                end,
            } => {
                encode_attrs(styled_attrs(cells), out);
                out.extend_from_slice(&start.to_le_bytes());
                out.extend_from_slice(&end.to_le_bytes());
                let last_nz = bytes
                    .iter()
                    .rposition(|&b| b != 0)
                    .map_or(0, |pos| pos + 1);
                let trimmed = last_nz.max(usize::from(*end)).min(bytes.len());
                out.extend_from_slice(&u16::try_from(trimmed).unwrap().to_le_bytes());
                out.extend_from_slice(&bytes[..trimmed]);
            }
            RowStorage::Cells(cells) => {
                let logical_len = if self.dirty {
                    usize::from(self.fresh_len).min(cells.len())
                } else {
                    cells.len()
                };
                let trimmed = cells[..logical_len]
                    .iter()
                    .rposition(|cell| cell != &EMPTY_CELL)
                    .map_or(0, |pos| pos + 1);
                out.extend_from_slice(&u16::try_from(trimmed).unwrap().to_le_bytes());
                let mut prev_attrs = crate::attrs::Attrs::default();
                for cell in &cells[..trimmed] {
                    let bytes = cell.bytes();
                    let cell_attrs = *cell.attrs();
                    let attrs_changed = cell_attrs != prev_attrs;
                    let mut flags = u8::try_from(bytes.len()).unwrap();
                    if attrs_changed {
                        flags |= 0x20;
                    }
                    if cell.is_wide_continuation() {
                        flags |= 0x40;
                    }
                    if cell.is_wide() {
                        flags |= 0x80;
                    }
                    out.push(flags);
                    if attrs_changed {
                        encode_attrs(cell_attrs, out);
                        prev_attrs = cell_attrs;
                    }
                    out.extend_from_slice(bytes);
                }
            }
        }
    }

    pub(crate) fn decode_scrollback(
        data: &[u8],
        cursor: &mut usize,
        prev_cols: &mut u16,
    ) -> Self {
        const KIND_MASK: u8 = 0b0000_0111;
        const KIND_FRESH: u8 = 0;
        const KIND_REPEATED: u8 = 1;
        const KIND_PLAIN: u8 = 2;
        const KIND_STYLED: u8 = 3;
        const KIND_SPANNED: u8 = 4;
        const KIND_CELLS: u8 = 5;
        const FLAG_WRAPPED: u8 = 1 << 3;
        const FLAG_RUN_LEN: u8 = 1 << 4;
        const FLAG_DIRTY: u8 = 1 << 5;
        const FLAG_SAME_COLS: u8 = 1 << 6;

        let header = read_u8(data, cursor);
        let kind = header & KIND_MASK;
        let wrapped = header & FLAG_WRAPPED != 0;
        let has_run_len = header & FLAG_RUN_LEN != 0;
        let dirty_flag = header & FLAG_DIRTY != 0;
        let same_cols = header & FLAG_SAME_COLS != 0;

        let cols = if same_cols {
            *prev_cols
        } else {
            let c = read_u16(data, cursor);
            *prev_cols = c;
            c
        };
        let scrollback_run_len = if has_run_len {
            read_u16(data, cursor)
        } else {
            1
        };

        match kind {
            KIND_FRESH => Self {
                storage: RowStorage::Fresh(cols),
                wrapped,
                dirty: false,
                fresh_len: cols,
                plain: true,
                scrollback_run_len,
            },
            KIND_REPEATED => {
                let byte = read_u8(data, cursor);
                Self {
                    storage: RowStorage::RepeatedPlain(byte, cols),
                    wrapped,
                    dirty: false,
                    fresh_len: cols,
                    plain: true,
                    scrollback_run_len,
                }
            }
            KIND_PLAIN => {
                let trimmed = usize::from(read_u16(data, cursor));
                let src = read_slice(data, cursor, trimmed);
                let mut bytes = vec![0u8; usize::from(cols)];
                bytes[..trimmed].copy_from_slice(src);
                Self {
                    storage: RowStorage::Plain(bytes),
                    wrapped,
                    dirty: false,
                    fresh_len: cols,
                    plain: true,
                    scrollback_run_len,
                }
            }
            KIND_STYLED => {
                let attrs = decode_attrs(data, cursor);
                let logical_len = read_u16(data, cursor);
                let logical_usize = usize::from(logical_len);
                let src = read_slice(data, cursor, logical_usize);
                if let Some(cells) = styled_cells(attrs) {
                    let mut bytes = vec![0u8; usize::from(cols)];
                    bytes[..logical_usize].copy_from_slice(src);
                    Self {
                        storage: RowStorage::StyledPlain {
                            bytes: bytes.into_boxed_slice(),
                            cells,
                        },
                        wrapped,
                        dirty: dirty_flag,
                        fresh_len: if dirty_flag { logical_len } else { cols },
                        plain: true,
                        scrollback_run_len,
                    }
                } else {
                    let mut cells = Vec::with_capacity(usize::from(cols));
                    for &byte in src {
                        let mut cell = crate::Cell::new();
                        if byte == 0 {
                            cell.clear(attrs);
                        } else {
                            cell.set_ascii(byte, attrs);
                        }
                        cells.push(cell);
                    }
                    cells.resize(usize::from(cols), crate::Cell::new());
                    Self {
                        storage: RowStorage::Cells(cells),
                        wrapped,
                        dirty: false,
                        fresh_len: cols,
                        plain: true,
                        scrollback_run_len,
                    }
                }
            }
            KIND_SPANNED => {
                let attrs = decode_attrs(data, cursor);
                let start = read_u16(data, cursor);
                let end = read_u16(data, cursor);
                let trimmed = usize::from(read_u16(data, cursor));
                let src = read_slice(data, cursor, trimmed);
                if let Some(cells) = styled_cells(attrs) {
                    let mut bytes = vec![0u8; usize::from(cols)];
                    bytes[..trimmed].copy_from_slice(src);
                    Self {
                        storage: RowStorage::SpannedPlain {
                            bytes: bytes.into_boxed_slice(),
                            cells,
                            start,
                            end,
                        },
                        wrapped,
                        dirty: false,
                        fresh_len: cols,
                        plain: true,
                        scrollback_run_len,
                    }
                } else {
                    let mut cells = Vec::with_capacity(usize::from(cols));
                    for (idx, &byte) in src.iter().enumerate() {
                        let col = u16::try_from(idx).unwrap();
                        let cell_attrs = if col >= start && col < end {
                            attrs
                        } else {
                            crate::attrs::Attrs::default()
                        };
                        let mut cell = crate::Cell::new();
                        if byte == 0 {
                            cell.clear(cell_attrs);
                        } else {
                            cell.set_ascii(byte, cell_attrs);
                        }
                        cells.push(cell);
                    }
                    cells.resize(usize::from(cols), crate::Cell::new());
                    Self {
                        storage: RowStorage::Cells(cells),
                        wrapped,
                        dirty: false,
                        fresh_len: cols,
                        plain: true,
                        scrollback_run_len,
                    }
                }
            }
            KIND_CELLS => {
                let trimmed = usize::from(read_u16(data, cursor));
                let mut cells = Vec::with_capacity(usize::from(cols));
                let mut prev_attrs = crate::attrs::Attrs::default();
                let mut plain = true;
                for _ in 0..trimmed {
                    let flags = read_u8(data, cursor);
                    let len = usize::from(flags & 0x1f);
                    let attrs_changed = flags & 0x20 != 0;
                    let wide_continuation = flags & 0x40 != 0;
                    let wide = flags & 0x80 != 0;
                    if attrs_changed {
                        prev_attrs = decode_attrs(data, cursor);
                    }
                    let bytes = read_slice(data, cursor, len);
                    let cell = crate::Cell::from_parts(prev_attrs, bytes, wide, wide_continuation);
                    if !cell.is_plain() {
                        plain = false;
                    }
                    cells.push(cell);
                }
                cells.resize(usize::from(cols), crate::Cell::new());
                Self {
                    storage: RowStorage::Cells(cells),
                    wrapped,
                    dirty: false,
                    fresh_len: cols,
                    plain,
                    scrollback_run_len,
                }
            }
            _ => unreachable!("invalid scrollback row kind: {kind}"),
        }
    }

    pub(crate) fn same_contents(&self, other: &Self) -> bool {
        if self.cols() != other.cols() || self.wrapped != other.wrapped {
            return false;
        }
        match (&self.storage, &other.storage) {
            (RowStorage::Plain(left), RowStorage::Plain(right)) => plain_logical_eq(
                left,
                self.dirty,
                self.fresh_len,
                right,
                other.dirty,
                other.fresh_len,
            ),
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
                RowStorage::SpannedPlain {
                    bytes: left_bytes,
                    cells: left_cells,
                    start: left_start,
                    end: left_end,
                },
                RowStorage::SpannedPlain {
                    bytes: right_bytes,
                    cells: right_cells,
                    start: right_start,
                    end: right_end,
                },
            ) => {
                left_bytes == right_bytes
                    && left_start == right_start
                    && left_end == right_end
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
            if matches!(self.storage, RowStorage::SpannedPlain { .. }) {
                let cols = self.cols();
                self.storage = RowStorage::Fresh(cols);
                self.dirty = false;
                self.fresh_len = cols;
                self.plain = true;
                self.wrapped = false;
                return;
            }
            match &mut self.storage {
                RowStorage::Plain(_) => {
                    self.dirty = true;
                    self.fresh_len = 0;
                    self.wrapped = false;
                    return;
                }
                RowStorage::RepeatedPlain(..) => {
                    let cols = self.cols();
                    self.storage = RowStorage::Fresh(cols);
                    self.wrapped = false;
                    return;
                }
                RowStorage::Fresh(_) | RowStorage::Cells(_) => {}
                RowStorage::StyledPlain { .. } | RowStorage::SpannedPlain { .. } => unreachable!(),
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
                | RowStorage::StyledPlain { .. }
                | RowStorage::SpannedPlain { .. }
                | RowStorage::RepeatedPlain(..)
        ) {
            return;
        }
        if let RowStorage::Plain(bytes) = &self.storage {
            let fresh_len = plain_logical_len(bytes, self.dirty, self.fresh_len);
            if bytes[..fresh_len].iter().all(|byte| *byte == 0) {
                let cols = self.cols();
                self.storage = RowStorage::Fresh(cols);
                self.dirty = false;
                self.fresh_len = cols;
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
        let mut span: Option<(usize, usize, crate::attrs::Attrs)> = None;
        for (index, cell) in cells.iter().enumerate().take(fresh_len) {
            let Some((byte, cell_attrs)) = cell.ascii_with_attrs() else {
                return;
            };
            bytes[index] = byte;
            if cell_attrs == crate::attrs::Attrs::default() {
                continue;
            }
            match span {
                None => span = Some((index, index + 1, cell_attrs)),
                Some((start, end, attrs)) if attrs == cell_attrs && index == end => {
                    span = Some((start, index + 1, attrs));
                }
                Some(_) => return,
            }
        }
        let cols = self.cols();
        let old_storage = std::mem::replace(&mut self.storage, RowStorage::Fresh(cols));
        let RowStorage::Cells(cell_storage) = old_storage else {
            unreachable!()
        };
        let Some((start, end, attrs)) = span else {
            self.storage = RowStorage::Plain(bytes);
            self.dirty = false;
            self.fresh_len = cols;
            self.plain = true;
            return;
        };
        let Some(cells) = styled_cells(attrs) else {
            self.storage = RowStorage::Cells(cell_storage);
            return;
        };
        if start == 0 && end == cell_storage.len() && !self.dirty {
            self.storage = RowStorage::StyledPlain {
                bytes: bytes.into_boxed_slice(),
                cells,
            };
        } else {
            self.storage = RowStorage::SpannedPlain {
                bytes: bytes.into_boxed_slice(),
                cells,
                start: start as u16,
                end: end as u16,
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
            RowStorage::Plain(bytes) => CellIter::Plain {
                iter: bytes.iter(),
                dirty: self.dirty,
                fresh_len: usize::from(self.fresh_len),
                index: 0,
            },
            RowStorage::StyledPlain { bytes, cells } => CellIter::Styled {
                iter: bytes.iter(),
                cells,
                dirty: self.dirty,
                fresh_len: usize::from(self.fresh_len),
                index: 0,
            },
            RowStorage::SpannedPlain {
                bytes,
                cells,
                start,
                end,
            } => CellIter::Spanned {
                iter: bytes.iter(),
                cells,
                start: usize::from(*start),
                end: usize::from(*end),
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
            RowStorage::Plain(bytes) => {
                if self.dirty && col >= self.fresh_len {
                    return (usize::from(col) < bytes.len()).then_some(plain_cell(0));
                }
                bytes.get(usize::from(col)).map(|byte| plain_cell(*byte))
            }
            RowStorage::StyledPlain { bytes, cells } => {
                if self.dirty && col >= self.fresh_len {
                    return (col < self.cols()).then_some(&EMPTY_CELL);
                }
                bytes.get(usize::from(col))
                    .map(|byte| &cells[usize::from(*byte)])
            }
            RowStorage::SpannedPlain {
                bytes,
                cells,
                start,
                end,
            } => bytes.get(usize::from(col)).map(|byte| {
                if col >= *start && col < *end {
                    &cells[usize::from(*byte)]
                } else {
                    plain_cell(*byte)
                }
            }),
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

    pub(crate) fn overwrite_ascii_row(&mut self, bytes: &[u8]) -> bool {
        let cols = usize::from(self.cols());
        if bytes.len() != cols {
            return false;
        }
        let width = self.cols();
        let old_storage = std::mem::replace(&mut self.storage, RowStorage::Fresh(width));
        self.storage = match old_storage {
            RowStorage::Plain(mut row) => {
                row.copy_from_slice(bytes);
                RowStorage::Plain(row)
            }
            RowStorage::StyledPlain { bytes: row, .. }
            | RowStorage::SpannedPlain { bytes: row, .. } => {
                let mut row = row.into_vec();
                row.copy_from_slice(bytes);
                RowStorage::Plain(row)
            }
            _ => RowStorage::Plain(bytes.to_vec()),
        };
        self.dirty = false;
        self.fresh_len = self.cols();
        self.plain = true;
        true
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
            if let RowStorage::SpannedPlain {
                bytes: row,
                cells,
                start: span_start,
                end: span_end,
            } = &mut self.storage
            {
                if styled_attrs(cells) == attrs {
                    let start = usize::from(col);
                    let available = bytes.len().min(row.len() - start);
                    let write_end = start + available;
                    let spans_touch = start <= usize::from(*span_end)
                        && write_end >= usize::from(*span_start);
                    if spans_touch {
                        row[start..write_end].copy_from_slice(&bytes[..available]);
                        *span_start = (*span_start).min(col);
                        *span_end = (*span_end).max(write_end as u16);
                        return available;
                    }
                }
            }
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
            } else if matches!(self.storage, RowStorage::Fresh(_)) {
                if let Some(cells) = styled_cells(attrs) {
                    let cols = self.cols();
                    let start = usize::from(col);
                    let mut row = vec![0; usize::from(cols)];
                    let available = bytes.len().min(row.len() - start);
                    let write_end = start + available;
                    row[start..write_end].copy_from_slice(&bytes[..available]);
                    self.storage = RowStorage::SpannedPlain {
                        bytes: row.into_boxed_slice(),
                        cells,
                        start: col,
                        end: write_end as u16,
                    };
                    self.dirty = false;
                    self.fresh_len = cols;
                    self.plain = true;
                    return available;
                }
            }
            if matches!(self.storage, RowStorage::Plain(_)) {
                if let Some(cells) = styled_cells(attrs) {
                    let cols = self.cols();
                    let start = usize::from(col);
                    let available = bytes.len().min(usize::from(cols) - start);
                    let write_end = start + available;
                    let old_storage = std::mem::replace(&mut self.storage, RowStorage::Fresh(cols));
                    let RowStorage::Plain(mut row) = old_storage else {
                        unreachable!()
                    };
                    if self.dirty {
                        let fresh_len = usize::from(self.fresh_len).min(row.len());
                        row[fresh_len..].fill(0);
                    }
                    row[start..write_end].copy_from_slice(&bytes[..available]);
                    self.storage = RowStorage::SpannedPlain {
                        bytes: row.into_boxed_slice(),
                        cells,
                        start: col,
                        end: write_end as u16,
                    };
                    self.dirty = false;
                    self.fresh_len = cols;
                    self.plain = true;
                    return available;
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
            let convert_styled = matches!(self.storage, RowStorage::StyledPlain { .. })
                && self.dirty
                && col == self.fresh_len;
            if convert_styled {
                let fresh_len = self.fresh_len;
                let cols = self.cols();
                let old_storage = std::mem::replace(&mut self.storage, RowStorage::Fresh(cols));
                let RowStorage::StyledPlain { mut bytes, cells } = old_storage else {
                    unreachable!()
                };
                bytes[usize::from(fresh_len)..].fill(0);
                if fresh_len == 0 {
                    self.storage = RowStorage::Plain(bytes.into_vec());
                } else {
                    self.storage = RowStorage::SpannedPlain {
                        bytes,
                        cells,
                        start: 0,
                        end: fresh_len,
                    };
                }
                self.dirty = false;
                self.fresh_len = cols;
                self.plain = true;
            }
            if let RowStorage::SpannedPlain {
                bytes: row,
                start: span_start,
                end: span_end,
                ..
            } = &mut self.storage
            {
                let start = usize::from(col);
                let available = bytes.len().min(row.len() - start);
                let write_end = start + available;
                if write_end <= usize::from(*span_start) || start >= usize::from(*span_end) {
                    row[start..write_end].copy_from_slice(&bytes[..available]);
                    return available;
                }
            }
            self.materialize_plain();
            if let RowStorage::Plain(row) = &mut self.storage {
                let start = usize::from(col);
                let available = bytes.len().min(row.len() - start);
                if self.dirty && start > usize::from(self.fresh_len) {
                    row[usize::from(self.fresh_len)..start].fill(0);
                    self.fresh_len = col;
                }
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
        if let Some(byte) = cell.compressible_ascii() {
            let index = usize::from(i);
            let count = usize::from(count);
            match &mut self.storage {
                RowStorage::Fresh(cols) if index <= usize::from(*cols) => {
                    let cols = usize::from(*cols) + count;
                    if byte == 0 {
                        self.storage = RowStorage::Fresh(cols as u16);
                    } else {
                        let mut bytes = vec![0; cols];
                        for index in index..index + count {
                            bytes[index] = byte;
                        }
                        self.storage = RowStorage::Plain(bytes);
                    }
                    self.wrapped = false;
                    return;
                }
                RowStorage::Plain(bytes) if index <= bytes.len() => {
                    bytes.splice(index..index, std::iter::repeat(byte).take(count));
                    self.wrapped = false;
                    return;
                }
                _ => {}
            }
        }
        self.materialize();
        self.plain &= cell.is_plain();
        let index = usize::from(i);
        let count = usize::from(count).min(self.cells_vec().len().saturating_sub(index));
        self.cells_vec_mut()
            .splice(index..index, std::iter::repeat(cell).take(count));
        self.wrapped = false;
    }

    pub fn remove(&mut self, i: u16) {
        let index = usize::from(i);
        match &mut self.storage {
            RowStorage::Fresh(cols) if index < usize::from(*cols) => {
                *cols -= 1;
                self.wrapped = false;
                return;
            }
            RowStorage::Plain(bytes) if index < bytes.len() => {
                bytes.remove(index);
                self.wrapped = false;
                return;
            }
            _ => {}
        }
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
        let dirty = self.dirty;
        let fresh_len = self.fresh_len;
        let compressed = match &mut self.storage {
            RowStorage::Fresh(_) if attrs == crate::attrs::Attrs::default() => true,
            RowStorage::Plain(bytes) if attrs == crate::attrs::Attrs::default() => {
                bytes[usize::from(start)..usize::from(end)].fill(0);
                true
            }
            RowStorage::StyledPlain { bytes, cells }
                if styled_attrs(cells) == attrs && (!dirty || start <= fresh_len) =>
            {
                bytes[usize::from(start)..usize::from(end)].fill(0);
                true
            }
            _ => false,
        };
        if compressed {
            if self.dirty && matches!(self.storage, RowStorage::StyledPlain { .. }) {
                self.fresh_len = self.fresh_len.max(end);
                if self.fresh_len == self.cols() {
                    self.dirty = false;
                }
            }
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
        match &mut self.storage {
            RowStorage::Fresh(cols) => {
                *cols = len;
                self.fresh_len = self.fresh_len.min(len);
                self.wrapped = false;
                return;
            }
            RowStorage::Plain(bytes) => {
                bytes.truncate(usize::from(len));
                self.wrapped = false;
                return;
            }
            RowStorage::RepeatedPlain(byte, _) => {
                let byte = *byte;
                self.storage = RowStorage::RepeatedPlain(byte, len);
                self.wrapped = false;
                return;
            }
            RowStorage::StyledPlain { bytes, .. } => {
                let mut truncated = std::mem::take(bytes).into_vec();
                truncated.truncate(usize::from(len));
                *bytes = truncated.into_boxed_slice();
                self.fresh_len = self.fresh_len.min(len);
                self.wrapped = false;
                return;
            }
            RowStorage::SpannedPlain {
                bytes, start, end, ..
            } => {
                let mut truncated = std::mem::take(bytes).into_vec();
                truncated.truncate(usize::from(len));
                *bytes = truncated.into_boxed_slice();
                *start = (*start).min(len);
                *end = (*end).min(len);
                self.fresh_len = self.fresh_len.min(len);
                self.wrapped = false;
                return;
            }
            RowStorage::Cells(_) => {}
        }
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
        if matches!(self.storage, RowStorage::Plain(_)) && self.dirty {
            self.materialize();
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

    pub(crate) fn write_inline_contents(&self, contents: &mut Vec<u8>, width: u16) {
        let width = usize::from(width);
        match &self.storage {
            RowStorage::Fresh(_) => {}
            RowStorage::Plain(bytes) => {
                let logical_len = if self.dirty {
                    usize::from(self.fresh_len).min(bytes.len())
                } else {
                    bytes.len()
                };
                let mut end = logical_len.min(width);
                while end > 0 && bytes[end - 1] == 0 {
                    end -= 1;
                }
                for byte in &bytes[..end] {
                    contents.push(if *byte == 0 { b' ' } else { *byte });
                }
            }
            RowStorage::StyledPlain { .. } | RowStorage::SpannedPlain { .. } => {
                self.write_styled_plain_contents_impl(contents, width, false);
            }
            RowStorage::RepeatedPlain(byte, cols) => {
                contents.resize(contents.len() + usize::from(*cols).min(width), *byte);
            }
            RowStorage::Cells(_) => {
                self.write_cells_contents_impl(contents, width, false);
            }
        }
    }

    fn write_styled_plain_contents_impl(
        &self,
        contents: &mut Vec<u8>,
        width: usize,
        reset: bool,
    ) -> bool {
        let default_attrs = crate::attrs::Attrs::default();
        match &self.storage {
            RowStorage::StyledPlain { bytes, cells } => {
                let end = if self.dirty {
                    usize::from(self.fresh_len).min(bytes.len()).min(width)
                } else {
                    bytes.len().min(width)
                };
                if end == 0 {
                    return true;
                }
                let attrs = styled_attrs(cells);
                attrs.write_escape_code_diff(contents, &default_attrs);
                for byte in &bytes[..end] {
                    contents.push(if *byte == 0 { b' ' } else { *byte });
                }
                if reset {
                    write_default_attrs_escape(contents, &attrs);
                }
                true
            }
            RowStorage::SpannedPlain {
                bytes,
                cells,
                start,
                end,
            } => {
                let mut limit = bytes.len().min(width);
                let span_end = usize::from(*end).min(limit);
                while limit > span_end && limit > 0 && bytes[limit - 1] == 0 {
                    limit -= 1;
                }
                if limit == 0 {
                    return true;
                }
                let span_start = usize::from(*start).min(limit);
                let span_end = span_end.min(limit);
                let styled = styled_attrs(cells);
                for (index, byte) in bytes.iter().enumerate().take(limit) {
                    if span_start < span_end && index == span_start {
                        styled.write_escape_code_diff(contents, &default_attrs);
                    } else if span_start < span_end && index == span_end {
                        write_default_attrs_escape(contents, &styled);
                    }
                    contents.push(if *byte == 0 { b' ' } else { *byte });
                }
                if reset && span_start < span_end && span_end == limit {
                    write_default_attrs_escape(contents, &styled);
                }
                true
            }
            _ => false,
        }
    }

    pub(crate) fn write_styled_plain_contents_bytes(
        &self,
        contents: &mut Vec<u8>,
        width: u16,
    ) -> bool {
        self.write_styled_plain_contents_impl(contents, usize::from(width), true)
    }

    fn write_cells_contents_impl(
        &self,
        contents: &mut Vec<u8>,
        width: usize,
        reset: bool,
    ) -> bool {
        let RowStorage::Cells(cells) = &self.storage else {
            return false;
        };
        let limit = width.min(cells.len());
        let mut end = limit;
        while end > 0 {
            let index = end - 1;
            let virtual_empty = self.dirty && index >= usize::from(self.fresh_len);
            if !virtual_empty {
                let cell = &cells[index];
                if cell.has_contents() || cell.attrs() != &crate::attrs::Attrs::default() {
                    break;
                }
            }
            end -= 1;
        }
        if self.dirty {
            let fresh_len = usize::from(self.fresh_len);
            write_cells_iter_contents(
                contents,
                cells.iter().take(end).enumerate().map(|(index, cell)| {
                    if index >= fresh_len { &EMPTY_CELL } else { cell }
                }),
                reset,
            );
        } else {
            write_cells_iter_contents(contents, cells.iter().take(end), reset);
        }
        true
    }

    pub(crate) fn write_cells_contents_bytes(
        &self,
        contents: &mut Vec<u8>,
        width: u16,
    ) -> bool {
        self.write_cells_contents_impl(contents, usize::from(width), true)
    }

    pub(crate) fn plain_contents_len(&self, width: u16) -> Option<usize> {
        match &self.storage {
            RowStorage::Fresh(_) => Some(0),
            RowStorage::RepeatedPlain(_, cols) => Some(usize::from(width.min(*cols))),
            RowStorage::Plain(bytes) => {
                let logical_len = plain_logical_len(bytes, self.dirty, self.fresh_len);
                let len = usize::from(width).min(logical_len);
                let range = &bytes[..len];
                Some(range.iter().rposition(|byte| *byte != 0).map_or(0, |last| last + 1))
            }
            _ => None,
        }
    }

    pub(crate) fn write_plain_contents_bytes(
        &self,
        contents: &mut Vec<u8>,
        width: u16,
    ) -> bool {
        match &self.storage {
            RowStorage::Fresh(_) => true,
            RowStorage::RepeatedPlain(byte, cols) => {
                let len = usize::from(width.min(*cols));
                contents.resize(contents.len() + len, *byte);
                true
            }
            RowStorage::Plain(bytes) => {
                let logical_len = plain_logical_len(bytes, self.dirty, self.fresh_len);
                let len = usize::from(width).min(logical_len);
                let range = &bytes[..len];
                if let Some(last) = range.iter().rposition(|byte| *byte != 0) {
                    contents.reserve(last + 1);
                    for byte in &range[..=last] {
                        contents.push(if *byte == 0 { b' ' } else { *byte });
                    }
                }
                true
            }
            _ => false,
        }
    }

    pub fn has_contents(&self) -> bool {
        match &self.storage {
            RowStorage::Fresh(_) => false,
            RowStorage::Plain(bytes) => {
                bytes[..plain_logical_len(bytes, self.dirty, self.fresh_len)]
                    .iter()
                    .any(|&byte| byte != 0 && byte != b' ')
            }
            RowStorage::StyledPlain { bytes, .. } if !self.dirty => {
                bytes.iter().any(|&byte| byte != 0 && byte != b' ')
            }
            _ => self
                .cells()
                .any(|cell| cell.has_contents() && cell.contents() != " "),
        }
    }

    pub fn write_contents(&self, contents: &mut String, start: u16, width: u16, wrapping: bool) {
        let plain_bytes = match &self.storage {
            RowStorage::Plain(bytes) => {
                Some(&bytes[..plain_logical_len(bytes, self.dirty, self.fresh_len)])
            }
            RowStorage::StyledPlain { bytes, .. } if !self.dirty => Some(&bytes[..]),
            _ => None,
        };
        if let Some(bytes) = plain_bytes {
            let start_index = usize::from(start);
            let logical_len = plain_logical_len(bytes, self.dirty, self.fresh_len);
            let end_index = start_index
                .saturating_add(usize::from(width))
                .min(logical_len);
            let mut wrote = false;
            if start_index < end_index {
                let range = &bytes[start_index..end_index];
                if let Some(last) = range.iter().rposition(|byte| *byte != 0) {
                    contents.reserve(last + 1);
                    for byte in &range[..=last] {
                        contents.push(if *byte == 0 { ' ' } else { char::from(*byte) });
                    }
                    wrote = true;
                }
            }
            if !wrote && wrapping {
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

fn read_u8(data: &[u8], cursor: &mut usize) -> u8 {
    let byte = data[*cursor];
    *cursor += 1;
    byte
}

fn read_u16(data: &[u8], cursor: &mut usize) -> u16 {
    let val = u16::from_le_bytes([data[*cursor], data[*cursor + 1]]);
    *cursor += 2;
    val
}

fn read_slice<'a>(data: &'a [u8], cursor: &mut usize, len: usize) -> &'a [u8] {
    let start = *cursor;
    *cursor += len;
    &data[start..start + len]
}

fn encode_attrs(attrs: crate::attrs::Attrs, out: &mut Vec<u8>) {
    let fg_tag = match attrs.fgcolor {
        crate::Color::Default => 0u8,
        crate::Color::Idx(_) => 1u8,
        crate::Color::Rgb(..) => 2u8,
    };
    let bg_tag = match attrs.bgcolor {
        crate::Color::Default => 0u8,
        crate::Color::Idx(_) => 1u8,
        crate::Color::Rgb(..) => 2u8,
    };
    let has_mode = attrs.mode != 0;
    let hyperlink = attrs.hyperlink_id();
    let has_hyperlink = hyperlink != [0, 0];
    let mut tag = fg_tag | (bg_tag << 2);
    if has_mode {
        tag |= 1 << 4;
    }
    if has_hyperlink {
        tag |= 1 << 5;
    }
    out.push(tag);
    match attrs.fgcolor {
        crate::Color::Default => {}
        crate::Color::Idx(i) => out.push(i),
        crate::Color::Rgb(r, g, b) => out.extend_from_slice(&[r, g, b]),
    }
    match attrs.bgcolor {
        crate::Color::Default => {}
        crate::Color::Idx(i) => out.push(i),
        crate::Color::Rgb(r, g, b) => out.extend_from_slice(&[r, g, b]),
    }
    if has_mode {
        out.push(attrs.mode);
    }
    if has_hyperlink {
        out.extend_from_slice(&hyperlink);
    }
}

fn decode_attrs(data: &[u8], cursor: &mut usize) -> crate::attrs::Attrs {
    let tag = read_u8(data, cursor);
    let fg_tag = tag & 0b11;
    let bg_tag = (tag >> 2) & 0b11;
    let has_mode = tag & (1 << 4) != 0;
    let has_hyperlink = tag & (1 << 5) != 0;

    let fgcolor = match fg_tag {
        0 => crate::Color::Default,
        1 => crate::Color::Idx(read_u8(data, cursor)),
        2 => {
            let rgb = read_slice(data, cursor, 3);
            crate::Color::Rgb(rgb[0], rgb[1], rgb[2])
        }
        _ => unreachable!(),
    };
    let bgcolor = match bg_tag {
        0 => crate::Color::Default,
        1 => crate::Color::Idx(read_u8(data, cursor)),
        2 => {
            let rgb = read_slice(data, cursor, 3);
            crate::Color::Rgb(rgb[0], rgb[1], rgb[2])
        }
        _ => unreachable!(),
    };
    let mode = if has_mode { read_u8(data, cursor) } else { 0 };
    let mut attrs = crate::attrs::Attrs::default();
    attrs.fgcolor = fgcolor;
    attrs.bgcolor = bgcolor;
    attrs.mode = mode;
    if has_hyperlink {
        let id = read_slice(data, cursor, 2);
        attrs.set_hyperlink_id([id[0], id[1]]);
    }
    attrs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_style_lookups_are_not_cached() {
        let mut cache = std::collections::HashMap::new();
        let attrs = crate::attrs::Attrs::default();
        assert_eq!(cache_style_lookup(&mut cache, attrs, None), None);
        assert!(cache.is_empty());
    }
}
