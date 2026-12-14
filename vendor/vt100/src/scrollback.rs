use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::Arc;

use crate::row::Row;

thread_local! {
    static BLOCK_DECODES: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn block_decode_count() -> u64 {
    BLOCK_DECODES.with(Cell::get)
}

/// Number of distinct scrollback entries packed into one compressed block.
/// Flushing 63 entries when `hot` reaches 64 keeps 1 entry in `hot` for
/// consecutive-row RLE merging while keeping `hot`'s `VecDeque` capacity <= 64.
const BLOCK_FLUSH_ROWS: usize = 63;
const HOT_FLUSH_TRIGGER: usize = BLOCK_FLUSH_ROWS + 1;

#[derive(Clone, Debug)]
struct CompressedBlock {
    id: u64,
    total_rows: usize,
    evicted_front: usize,
    data: Box<[u8]>,
    uncompressed_len: Option<u32>,
}

impl CompressedBlock {
    fn live_rows(&self) -> usize {
        self.total_rows - self.evicted_front
    }

    fn decode(&self) -> DecodedBlock {
        BLOCK_DECODES.with(|count| count.set(count.get().wrapping_add(1)));
        let rows = if let Some(uncompressed_len) = self.uncompressed_len {
            let raw = lz4_flex::block::decompress(
                &self.data,
                usize::try_from(uncompressed_len).unwrap(),
            )
            .expect("valid lz4 scrollback block");
            decode_rows(&raw)
        } else {
            decode_rows(&self.data)
        };
        let unit_runs = rows.len() == self.total_rows;
        DecodedBlock {
            id: self.id,
            rows: Arc::from(rows),
            total_rows: self.total_rows,
            unit_runs,
        }
    }
}

#[derive(Clone, Debug)]
struct DecodedBlock {
    id: u64,
    rows: Arc<[Row]>,
    total_rows: usize,
    unit_runs: bool,
}

impl DecodedBlock {
    fn logical_row(&self, logical_index: usize) -> Option<&Row> {
        if logical_index >= self.total_rows {
            return None;
        }
        if self.unit_runs {
            return self.rows.get(logical_index);
        }
        let mut remaining = logical_index;
        for row in self.rows.iter() {
            let run = row.scrollback_run_len();
            if remaining < run {
                return Some(row);
            }
            remaining -= run;
        }
        None
    }

    fn logical_row_index(&self, logical_index: usize) -> Option<usize> {
        if logical_index >= self.total_rows {
            return None;
        }
        if self.unit_runs {
            return Some(logical_index);
        }
        let mut remaining = logical_index;
        for (idx, row) in self.rows.iter().enumerate() {
            let run = row.scrollback_run_len();
            if remaining < run {
                return Some(idx);
            }
            remaining -= run;
        }
        None
    }
}

fn encode_rows(rows: &[Row]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rows.len() * 64);
    out.extend_from_slice(&u16::try_from(rows.len()).unwrap().to_le_bytes());
    let mut prev_cols = 0u16;
    for row in rows {
        row.encode_scrollback(&mut out, &mut prev_cols);
    }
    out
}

fn decode_rows(data: &[u8]) -> Vec<Row> {
    let mut cursor = 0usize;
    let count = usize::from(u16::from_le_bytes([data[cursor], data[cursor + 1]]));
    cursor += 2;
    let mut prev_cols = 0u16;
    let mut rows = Vec::with_capacity(count);
    for _ in 0..count {
        rows.push(Row::decode_scrollback(data, &mut cursor, &mut prev_cols));
    }
    rows
}

/// Borrowed or block-shared reference to a retained scrollback row.
pub(crate) enum ScrollbackRowRef<'a> {
    Borrowed(&'a Row),
    Shared { block: Arc<[Row]>, index: usize },
}

impl ScrollbackRowRef<'_> {
    pub(crate) fn as_row(&self) -> &Row {
        match self {
            Self::Borrowed(row) => row,
            Self::Shared { block, index } => &block[*index],
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Scrollback {
    archived: VecDeque<CompressedBlock>,
    hot: VecDeque<Row>,
    hot_row_count: usize,
    row_count: usize,
    max_len: usize,
    generation: u64,
    next_block_id: u64,
    viewport_cache: Vec<DecodedBlock>,
}

impl Scrollback {
    pub(crate) fn new(max_len: usize) -> Self {
        Self {
            archived: VecDeque::new(),
            hot: VecDeque::new(),
            hot_row_count: 0,
            row_count: 0,
            max_len,
            generation: 0,
            next_block_id: 1,
            viewport_cache: Vec::new(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.row_count
    }

    pub(crate) fn archived_block_count(&self) -> usize {
        self.archived.len()
    }

    pub(crate) fn capacity(&self) -> usize {
        self.max_len
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn set_generation(&mut self, generation: u64) {
        self.generation = generation;
    }

    pub(crate) fn clear_viewport_cache(&mut self) {
        if !self.viewport_cache.is_empty() {
            self.viewport_cache.clear();
            self.viewport_cache.shrink_to_fit();
        }
    }

    pub(crate) fn refresh_viewport_cache(&mut self, first: usize, count: usize) {
        if count == 0 || self.archived.is_empty() {
            self.clear_viewport_cache();
            return;
        }
        let end = first.saturating_add(count).min(self.row_count);
        let archived_rows = self.row_count - self.hot_row_count;
        if first >= archived_rows || first >= end {
            self.clear_viewport_cache();
            return;
        }
        let needed_end = end.min(archived_rows);
        let mut needed_ids = Vec::new();
        let mut cursor = 0usize;
        for block in &self.archived {
            let live = block.live_rows();
            let block_end = cursor + live;
            if block_end > first && cursor < needed_end {
                needed_ids.push(block.id);
            }
            cursor = block_end;
            if cursor >= needed_end {
                break;
            }
        }
        if needed_ids.is_empty() {
            self.clear_viewport_cache();
            return;
        }
        // Fast path: cache already holds the exact needed blocks.
        if self.viewport_cache.len() == needed_ids.len()
            && self
                .viewport_cache
                .iter()
                .zip(&needed_ids)
                .all(|(cached, id)| cached.id == *id)
        {
            return;
        }
        let prev_cache = std::mem::take(&mut self.viewport_cache);
        let mut next_cache = Vec::with_capacity(needed_ids.len());
        let mut block_iter = self.archived.iter();
        for id in needed_ids {
            if let Some(existing) = prev_cache.iter().find(|cached| cached.id == id) {
                next_cache.push(existing.clone());
            } else if let Some(block) = block_iter.find(|block| block.id == id) {
                next_cache.push(block.decode());
            }
        }
        self.viewport_cache = next_cache;
    }

    /// Pushes one archived row, returning a reusable `Row` if one was merged or
    /// evicted from `hot` without hitting compressed storage.
    pub(crate) fn push(&mut self, archived: Row) -> Option<Row> {
        let mut reusable = None;
        let merged = if let Some(previous) = self.hot.back_mut() {
            if previous.scrollback_run_len() < usize::from(u16::MAX)
                && previous.same_contents(&archived)
            {
                previous.extend_scrollback_run();
                true
            } else {
                false
            }
        } else {
            false
        };
        if merged {
            reusable = Some(archived);
        } else {
            self.hot.push_back(archived);
        }
        self.hot_row_count += 1;
        self.row_count += 1;
        self.generation = self.generation.wrapping_add(1);

        if self.row_count > self.max_len {
            let evicted = self.evict_one_front();
            if reusable.is_none() {
                reusable = evicted;
            }
        }
        if self.hot.len() >= HOT_FLUSH_TRIGGER && self.max_len > HOT_FLUSH_TRIGGER {
            self.flush_hot_block();
        }
        reusable
    }

    fn flush_hot_block(&mut self) {
        let count = BLOCK_FLUSH_ROWS.min(self.hot.len());
        if count == 0 {
            return;
        }
        let mut batch = Vec::with_capacity(count);
        let mut total_rows = 0usize;
        for _ in 0..count {
            let row = self.hot.pop_front().unwrap();
            total_rows += row.scrollback_run_len();
            batch.push(row);
        }
        self.hot_row_count -= total_rows;
        let raw = encode_rows(&batch);
        let compressed = lz4_flex::block::compress(&raw);
        let (data, uncompressed_len) = if compressed.len() < raw.len() {
            (
                compressed.into_boxed_slice(),
                Some(u32::try_from(raw.len()).unwrap()),
            )
        } else {
            (raw.into_boxed_slice(), None)
        };
        let id = self.next_block_id;
        self.next_block_id = self.next_block_id.wrapping_add(1);
        self.archived.push_back(CompressedBlock {
            id,
            total_rows,
            evicted_front: 0,
            data,
            uncompressed_len,
        });
    }

    fn evict_one_front(&mut self) -> Option<Row> {
        self.row_count -= 1;
        if let Some(front) = self.archived.front_mut() {
            front.evicted_front += 1;
            if front.evicted_front >= front.total_rows {
                if let Some(popped) = self.archived.pop_front() {
                    if !self.viewport_cache.is_empty() {
                        self.viewport_cache.retain(|cached| cached.id != popped.id);
                    }
                }
            }
            return None;
        }
        self.hot_row_count -= 1;
        let evict_entry = {
            let front = self.hot.front_mut().unwrap();
            front.shrink_scrollback_run();
            front.scrollback_run_len() == 0
        };
        if evict_entry {
            self.hot.pop_front()
        } else {
            None
        }
    }

    pub(crate) fn set_capacity(&mut self, rows: usize) {
        self.max_len = rows;
        if self.row_count <= rows {
            return;
        }
        let mut to_evict = self.row_count - rows;
        self.row_count = rows;
        while to_evict > 0 {
            if let Some(front) = self.archived.front_mut() {
                let live = front.live_rows();
                if to_evict >= live {
                    to_evict -= live;
                    self.archived.pop_front();
                } else {
                    front.evicted_front += to_evict;
                    to_evict = 0;
                }
            } else if let Some(front) = self.hot.front_mut() {
                let run = front.scrollback_run_len();
                if to_evict >= run {
                    to_evict -= run;
                    self.hot_row_count -= run;
                    self.hot.pop_front();
                } else {
                    front.shrink_scrollback_run_by(to_evict);
                    self.hot_row_count -= to_evict;
                    to_evict = 0;
                }
            } else {
                break;
            }
        }
    }

    pub(crate) fn take_into(&mut self, dest: &mut Self) {
        dest.archived = std::mem::take(&mut self.archived);
        dest.hot = std::mem::take(&mut self.hot);
        dest.hot_row_count = std::mem::take(&mut self.hot_row_count);
        dest.row_count = std::mem::take(&mut self.row_count);
        dest.generation = self.generation;
        dest.next_block_id = self.next_block_id;
        dest.clear_viewport_cache();
        self.clear_viewport_cache();
    }

    pub(crate) fn cached_row(&self, index: usize) -> Option<&Row> {
        if index >= self.row_count {
            return None;
        }
        let archived_rows = self.row_count - self.hot_row_count;
        if index >= archived_rows {
            return self.hot_row(index - archived_rows);
        }
        let mut cursor = 0usize;
        for block in &self.archived {
            let live = block.live_rows();
            if index < cursor + live {
                let logical = block.evicted_front + (index - cursor);
                let decoded = self
                    .viewport_cache
                    .iter()
                    .find(|cached| cached.id == block.id)?;
                return decoded.logical_row(logical);
            }
            cursor += live;
        }
        None
    }

    pub(crate) fn row_ref(&self, index: usize) -> Option<ScrollbackRowRef<'_>> {
        if index >= self.row_count {
            return None;
        }
        let archived_rows = self.row_count - self.hot_row_count;
        if index >= archived_rows {
            return self
                .hot_row(index - archived_rows)
                .map(ScrollbackRowRef::Borrowed);
        }
        let mut cursor = 0usize;
        for block in &self.archived {
            let live = block.live_rows();
            if index < cursor + live {
                let logical = block.evicted_front + (index - cursor);
                if let Some(decoded) = self
                    .viewport_cache
                    .iter()
                    .find(|cached| cached.id == block.id)
                {
                    let row_idx = decoded.logical_row_index(logical)?;
                    return Some(ScrollbackRowRef::Shared {
                        block: Arc::clone(&decoded.rows),
                        index: row_idx,
                    });
                }
                let decoded = block.decode();
                let row_idx = decoded.logical_row_index(logical)?;
                return Some(ScrollbackRowRef::Shared {
                    block: decoded.rows,
                    index: row_idx,
                });
            }
            cursor += live;
        }
        None
    }

    fn hot_row(&self, index: usize) -> Option<&Row> {
        if self.hot.len() == self.hot_row_count {
            return self.hot.get(index);
        }
        let mut remaining = index;
        for row in &self.hot {
            let count = row.scrollback_run_len();
            if remaining < count {
                return Some(row);
            }
            remaining -= count;
        }
        None
    }

    pub(crate) fn iter(&self) -> ScrollbackIter<'_> {
        ScrollbackIter {
            scrollback: self,
            block_idx: 0,
            current_block: None,
            entry_idx: 0,
            run_remaining: 0,
            hot_idx: 0,
            in_hot: self.archived.is_empty(),
        }
    }

    pub(crate) fn iter_rev(&self) -> ScrollbackIterRev<'_> {
        ScrollbackIterRev {
            scrollback: self,
            in_hot: !self.hot.is_empty(),
            hot_idx: self.hot.len(),
            block_idx: self.archived.len(),
            current_block: None,
            entry_idx: 0,
            run_remaining: 0,
            block_live_remaining: 0,
        }
    }
}

pub(crate) struct ScrollbackIter<'a> {
    scrollback: &'a Scrollback,
    block_idx: usize,
    current_block: Option<Arc<[Row]>>,
    entry_idx: usize,
    run_remaining: usize,
    hot_idx: usize,
    in_hot: bool,
}

impl<'a> Iterator for ScrollbackIter<'a> {
    type Item = ScrollbackRowRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if !self.in_hot {
                if self.run_remaining > 0 {
                    self.run_remaining -= 1;
                    let block = Arc::clone(self.current_block.as_ref().unwrap());
                    let index = self.entry_idx;
                    if self.run_remaining == 0 {
                        self.entry_idx += 1;
                    }
                    return Some(ScrollbackRowRef::Shared { block, index });
                }
                if let Some(block_rows) = &self.current_block {
                    if self.entry_idx < block_rows.len() {
                        self.run_remaining = block_rows[self.entry_idx].scrollback_run_len();
                        continue;
                    }
                    self.current_block = None;
                    self.block_idx += 1;
                }
                if self.block_idx < self.scrollback.archived.len() {
                    let block = &self.scrollback.archived[self.block_idx];
                    let decoded = if let Some(cached) = self
                        .scrollback
                        .viewport_cache
                        .iter()
                        .find(|cached| cached.id == block.id)
                    {
                        Arc::clone(&cached.rows)
                    } else {
                        block.decode().rows
                    };
                    let mut skip = block.evicted_front;
                    let mut entry_idx = 0usize;
                    let mut run_remaining = 0usize;
                    while entry_idx < decoded.len() {
                        let run = decoded[entry_idx].scrollback_run_len();
                        if skip < run {
                            run_remaining = run - skip;
                            break;
                        }
                        skip -= run;
                        entry_idx += 1;
                    }
                    self.current_block = Some(decoded);
                    self.entry_idx = entry_idx;
                    self.run_remaining = run_remaining;
                    continue;
                }
                self.in_hot = true;
                self.run_remaining = 0;
            }
            if self.run_remaining > 0 {
                self.run_remaining -= 1;
                let row = &self.scrollback.hot[self.hot_idx];
                if self.run_remaining == 0 {
                    self.hot_idx += 1;
                }
                return Some(ScrollbackRowRef::Borrowed(row));
            }
            if self.hot_idx < self.scrollback.hot.len() {
                self.run_remaining = self.scrollback.hot[self.hot_idx].scrollback_run_len();
                continue;
            }
            return None;
        }
    }
}

pub(crate) struct ScrollbackIterRev<'a> {
    scrollback: &'a Scrollback,
    in_hot: bool,
    hot_idx: usize,
    block_idx: usize,
    current_block: Option<Arc<[Row]>>,
    entry_idx: usize,
    run_remaining: usize,
    block_live_remaining: usize,
}

impl<'a> Iterator for ScrollbackIterRev<'a> {
    type Item = ScrollbackRowRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.in_hot {
                if self.run_remaining > 0 {
                    self.run_remaining -= 1;
                    let row = &self.scrollback.hot[self.hot_idx];
                    return Some(ScrollbackRowRef::Borrowed(row));
                }
                if self.hot_idx > 0 {
                    self.hot_idx -= 1;
                    self.run_remaining = self.scrollback.hot[self.hot_idx].scrollback_run_len();
                    continue;
                }
                self.in_hot = false;
            }
            if self.run_remaining > 0 && self.block_live_remaining > 0 {
                self.run_remaining -= 1;
                self.block_live_remaining -= 1;
                let block = Arc::clone(self.current_block.as_ref().unwrap());
                let index = self.entry_idx;
                return Some(ScrollbackRowRef::Shared { block, index });
            }
            if self.block_live_remaining > 0 {
                if let Some(block_rows) = &self.current_block {
                    if self.entry_idx > 0 {
                        self.entry_idx -= 1;
                        self.run_remaining = block_rows[self.entry_idx].scrollback_run_len();
                        continue;
                    }
                }
            }
            self.current_block = None;
            self.run_remaining = 0;
            self.block_live_remaining = 0;
            if self.block_idx > 0 {
                self.block_idx -= 1;
                let block = &self.scrollback.archived[self.block_idx];
                let live = block.live_rows();
                if live == 0 {
                    continue;
                }
                let decoded = if let Some(cached) = self
                    .scrollback
                    .viewport_cache
                    .iter()
                    .find(|cached| cached.id == block.id)
                {
                    Arc::clone(&cached.rows)
                } else {
                    block.decode().rows
                };
                self.entry_idx = decoded.len();
                self.current_block = Some(decoded);
                self.block_live_remaining = live;
                continue;
            }
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn compressed_scrollback_round_trip_and_viewport_cache_bounds() {
        let mut parser = crate::Parser::new(24, 80, 2000);
        let mut payload = Vec::new();
        for i in 0usize..2500 {
            match i % 10 {
                0 => payload.extend_from_slice(
                    format!(
                        "\x1b[32m   Compiling\x1b[0m hyperlattice-worker-0 v0.1.{:02} (/workspace/crates/mux/src/server.rs:{i})\r\n",
                        i % 97
                    )
                    .as_bytes(),
                ),
                1 => payload.extend_from_slice(b"\r\n"),
                2 => payload.extend_from_slice(
                    format!(
                        "test mux::scrollback::case_0_{i:04} ... \x1b[32mok\x1b[0m ({}ms)\r\n",
                        (i * 7) % 45
                    )
                    .as_bytes(),
                ),
                3 => payload.extend_from_slice(
                    format!(
                        "\x1b[33mwarning\x1b[0m: unused variable `buf_{}` in crates/mux/src/render.rs:{}\r\n",
                        i % 19,
                        100 + (i % 900)
                    )
                    .as_bytes(),
                ),
                4 => payload.extend_from_slice(b"================================================================================\r\n"),
                5 => payload.extend_from_slice(
                    format!("\x1b[38;2;12;180;90;48;5;236mfull styled row {i}\x1b[0m\r\n")
                        .as_bytes(),
                ),
                6 => {
                    // Consecutive identical rows to exercise RLE across block flushes
                    payload.extend_from_slice(b"repeated-status-row\r\n");
                    payload.extend_from_slice(b"repeated-status-row\r\n");
                    payload.extend_from_slice(b"repeated-status-row\r\n");
                }
                7 => payload.extend_from_slice(
                    format!(
                        "\x1b]8;;https://example.com/{i}\x1b\\link-{i}\x1b]8;;\x1b\\ plain\r\n"
                    )
                    .as_bytes(),
                ),
                8 => payload.extend_from_slice(
                    format!("unicode line={i}: ✓ 日本語 café 🚀\r\n").as_bytes(),
                ),
                _ => payload.extend_from_slice(
                    format!(
                        "  --> crates/tui/src/terminal/mod.rs:{}:17 | wrapped long diagnostic message iteration {i} with extra context\r\n",
                        200 + (i % 800)
                    )
                    .as_bytes(),
                ),
            }
        }
        parser.process(&payload);

        let screen = parser.screen();
        assert_eq!(screen.scrollback_rows(), 2000);
        let fwd: Vec<_> = screen.scrollback_rows_detailed(0, 80).collect();
        let rev: Vec<_> = screen.scrollback_rows_detailed_rev(0, 80).collect();
        assert_eq!(fwd.len(), 2000);
        assert_eq!(rev.len(), 2000);
        for (idx, (f, r)) in fwd.iter().zip(rev.iter().rev()).enumerate() {
            assert_eq!(f, r, "forward vs reverse mismatch at {idx}");
        }

        // Scroll through archived blocks and verify viewport cache stays bounded
        for offset in (0..=2000).step_by(17) {
            parser.screen_mut().set_scrollback(offset);
            let screen = parser.screen();
            assert_eq!(screen.scrollback(), offset);
            if offset > 0 {
                let top_idx = screen.scrollback_rows() - offset;
                let mut via_view = String::new();
                screen.write_scrollback_row_contents(&mut via_view, top_idx, 0, 80);
                let via_visible: String = screen
                    .row_cells(0)
                    .unwrap()
                    .filter(|c| !c.is_wide_continuation())
                    .map(|c| if c.has_contents() { c.contents() } else { " " })
                    .collect::<String>()
                    .trim_end()
                    .to_string();
                assert_eq!(via_view, via_visible, "viewport mismatch at offset {offset}");
            }
        }
        parser.screen_mut().set_scrollback(0);
        assert_eq!(parser.screen().scrollback(), 0);

        // Shrink scrollback capacity across archived blocks
        parser.screen_mut().set_scrollback_len(150);
        assert_eq!(parser.screen().scrollback_rows(), 150);
        let shrunk: Vec<_> = parser.screen().scrollback_rows_detailed(0, 80).collect();
        assert_eq!(shrunk.as_slice(), &fwd[1850..]);
    }
}
