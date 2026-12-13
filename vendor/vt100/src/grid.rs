use crate::term::BufWrite as _;

#[derive(Clone, Debug)]
pub struct Grid {
    size: Size,
    pos: Pos,
    saved_pos: Pos,
    rows: Vec<Option<Box<crate::row::Row>>>,
    blank_row: crate::row::Row,
    scroll_top: u16,
    scroll_bottom: u16,
    origin_mode: bool,
    saved_origin_mode: bool,
    scrollback: std::collections::VecDeque<crate::row::Row>,
    scrollback_row_count: usize,
    scrollback_generation: u64,
    scrollback_len: usize,
    scrollback_offset: usize,
}


impl Grid {
    pub fn new(size: Size, scrollback_len: usize) -> Self {
        Self {
            size,
            pos: Pos::default(),
            saved_pos: Pos::default(),
            rows: Vec::new(),
            blank_row: crate::row::Row::new(size.cols),
            scroll_top: 0,
            scroll_bottom: size.rows - 1,
            origin_mode: false,
            saved_origin_mode: false,
            scrollback: std::collections::VecDeque::new(),
            scrollback_row_count: 0,
            scrollback_generation: 0,
            scrollback_len,
            scrollback_offset: 0,
        }
    }

    pub fn allocate_rows(&mut self) {
        if self.rows.is_empty() {
            self.rows
                .extend(std::iter::repeat_n(None, usize::from(self.size.rows)));
        }
    }

    fn slot_row<'a>(&'a self, slot: &'a Option<Box<crate::row::Row>>) -> &'a crate::row::Row {
        slot.as_deref().unwrap_or(&self.blank_row)
    }

    fn materialize_slot(slot: &mut Option<Box<crate::row::Row>>, cols: u16) -> &mut crate::row::Row {
        &mut **slot.get_or_insert_with(|| Box::new(crate::row::Row::new(cols)))
    }

    fn clear_slot(
        slot: &mut Option<Box<crate::row::Row>>,
        cols: u16,
        attrs: crate::attrs::Attrs,
    ) {
        if attrs == crate::attrs::Attrs::default() {
            *slot = None;
        } else {
            Self::materialize_slot(slot, cols).clear(attrs);
        }
    }

    pub fn clear(&mut self) {
        self.pos = Pos::default();
        self.saved_pos = Pos::default();
        for row in &mut self.rows {
            *row = None;
        }
        self.scroll_top = 0;
        self.scroll_bottom = self.size.rows - 1;
        self.origin_mode = false;
        self.saved_origin_mode = false;
    }

    pub fn size(&self) -> Size {
        self.size
    }

    fn archive_resized_row(&mut self, mut row: crate::row::Row) {
        if self.scrollback_len == 0 {
            return;
        }
        row.compress();
        if let Some(archived) = row.repeated_plain_archive() {
            self.push_compressed_scrollback(archived);
        } else {
            self.push_compressed_scrollback(crate::row::Row::archive_uncompressed(row));
        }
    }

    pub fn take_scrollback_into(&mut self, dest: &mut Self) {
        if dest.scrollback_len == 0 {
            return;
        }
        dest.scrollback = std::mem::take(&mut self.scrollback);
        dest.scrollback_row_count = std::mem::take(&mut self.scrollback_row_count);
        dest.scrollback_generation = self.scrollback_generation;
        self.scrollback_offset = 0;

        let last_populated = self
            .rows
            .iter()
            .rposition(|slot| slot.as_ref().is_some_and(|row| row.has_contents()));
        if let Some(last) = last_populated {
            for slot in self.rows.drain(..=last) {
                let mut row = slot
                    .map(|row| *row)
                    .unwrap_or_else(|| self.blank_row.clone());
                if dest.size.cols != self.size.cols {
                    row.wrap(false);
                    row.resize(dest.size.cols, crate::Cell::new());
                }
                dest.archive_resized_row(row);
            }
        }
        while dest.scrollback_row_count > dest.scrollback_len {
            dest.scrollback_row_count -= 1;
            let evict_entry = {
                let front = dest.scrollback.front_mut().unwrap();
                front.shrink_scrollback_run();
                front.scrollback_run_len() == 0
            };
            if evict_entry {
                dest.scrollback.pop_front();
            }
        }
        dest.scrollback_offset = 0;
    }

    pub fn set_size(&mut self, size: Size) {
        if size.cols != self.size.cols {
            for row in &mut self.rows {
                if let Some(row) = row {
                    row.wrap(false);
                }
            }
        }

        if self.scroll_bottom == self.size.rows - 1 {
            self.scroll_bottom = size.rows - 1;
        }

        let mut archived_rows = 0;
        while self.rows.len() > usize::from(size.rows) {
            let row = self.rows.remove(0);
            self.archive_resized_row(
                row.map(|row| *row)
                    .unwrap_or_else(|| self.blank_row.clone()),
            );
            archived_rows += 1;
        }
        if archived_rows > 0 {
            let archived_rows_u16 = archived_rows.min(usize::from(u16::MAX)) as u16;
            self.pos.row = self.pos.row.saturating_sub(archived_rows_u16);
            self.saved_pos.row = self.saved_pos.row.saturating_sub(archived_rows_u16);
            if self.scrollback_offset > 0 {
                self.scrollback_offset = self
                    .scrollback_row_count
                    .min(self.scrollback_offset + archived_rows);
            }
        }

        self.size = size;
        self.blank_row = crate::row::Row::new(size.cols);
        for row in &mut self.rows {
            if let Some(row) = row {
                row.resize(size.cols, crate::Cell::new());
            }
        }
        self.rows.resize(usize::from(size.rows), None);

        if self.scroll_bottom >= size.rows {
            self.scroll_bottom = size.rows - 1;
        }
        if self.scroll_bottom < self.scroll_top {
            self.scroll_top = 0;
        }

        self.row_clamp_top(false);
        self.row_clamp_bottom(false);
        self.col_clamp();

        if self.saved_pos.row > self.size.rows - 1 {
            self.saved_pos.row = self.size.rows - 1;
        }
        if self.saved_pos.col > self.size.cols - 1 {
            self.saved_pos.col = self.size.cols - 1;
        }
    }

    pub fn pos(&self) -> Pos {
        self.pos
    }

    pub fn scroll_top(&self) -> u16 {
        self.scroll_top
    }

    pub fn origin_mode(&self) -> bool {
        self.origin_mode
    }

    pub fn set_pos(&mut self, mut pos: Pos) {
        if self.origin_mode {
            pos.row = pos.row.saturating_add(self.scroll_top);
        }
        self.pos = pos;
        self.row_clamp_top(self.origin_mode);
        self.row_clamp_bottom(self.origin_mode);
        self.col_clamp();
    }

    pub fn save_cursor(&mut self) {
        self.saved_pos = self.pos;
        self.saved_origin_mode = self.origin_mode;
    }

    pub fn restore_cursor(&mut self) {
        self.pos = self.saved_pos;
        self.origin_mode = self.saved_origin_mode;
    }

    pub fn visible_rows(&self) -> impl Iterator<Item = &crate::row::Row> {
        let rows_len = self.rows.len();
        let scrollback_rows = rows_len.min(self.scrollback_offset);
        let first = self
            .scrollback_row_count
            .saturating_sub(self.scrollback_offset);
        (0..rows_len).map(move |index| {
            if index < scrollback_rows {
                self.scrollback_row(first + index)
                    .unwrap_or(&self.blank_row)
            } else {
                self.slot_row(&self.rows[index - scrollback_rows])
            }
        })
    }

    pub fn visible_row(&self, row: u16) -> Option<&crate::row::Row> {
        let index = usize::from(row);
        let rows_len = self.rows.len();
        if index >= rows_len {
            return None;
        }
        let scrollback_rows = rows_len.min(self.scrollback_offset);
        if index < scrollback_rows {
            let first = self.scrollback_row_count.saturating_sub(self.scrollback_offset);
            return self.scrollback_row(first + index);
        }
        self.rows
            .get(index - scrollback_rows)
            .map(|slot| self.slot_row(slot))
    }

    pub fn drawing_row(&self, row: u16) -> Option<&crate::row::Row> {
        self.rows
            .get(usize::from(row))
            .map(|slot| self.slot_row(slot))
    }

    pub fn drawing_row_mut(
        &mut self,
        row: u16,
    ) -> Option<&mut crate::row::Row> {
        let cols = self.size.cols;
        self.rows
            .get_mut(usize::from(row))
            .map(|slot| Self::materialize_slot(slot, cols))
    }

    pub fn current_row_mut(&mut self) -> &mut crate::row::Row {
        self.drawing_row_mut(self.pos.row)
            // we assume self.pos.row is always valid
            .unwrap()
    }

    pub fn visible_cell(&self, pos: Pos) -> Option<&crate::Cell> {
        self.visible_row(pos.row).and_then(|r| r.get(pos.col))
    }

    pub fn drawing_cell(&self, pos: Pos) -> Option<&crate::Cell> {
        self.drawing_row(pos.row).and_then(|r| r.get(pos.col))
    }

    pub fn drawing_cell_mut(&mut self, pos: Pos) -> Option<&mut crate::Cell> {
        self.drawing_row_mut(pos.row)
            .and_then(|r| r.get_mut(pos.col))
    }

    pub fn scrollback_len(&self) -> usize {
        self.scrollback_len
    }

    pub fn set_scrollback_len(&mut self, rows: usize) {
        self.scrollback_len = rows;
        while self.scrollback_row_count > rows {
            self.scrollback_row_count -= 1;
            let evict_entry = {
                let Some(front) = self.scrollback.front_mut() else {
                    break;
                };
                front.shrink_scrollback_run();
                front.scrollback_run_len() == 0
            };
            if evict_entry {
                self.scrollback.pop_front();
            }
        }
        self.scrollback_offset = self.scrollback_offset.min(self.scrollback_row_count);
    }

    pub fn scrollback_rows(&self) -> usize {
        self.scrollback_row_count
    }

    pub fn scrollback_generation(&self) -> u64 {
        self.scrollback_generation
    }

    pub fn set_scrollback_generation(&mut self, generation: u64) {
        self.scrollback_generation = generation;
    }

    pub fn scrollback_row_iter(&self) -> impl Iterator<Item = &crate::row::Row> {
        self.scrollback.iter().flat_map(|row| {
            std::iter::repeat(row).take(row.scrollback_run_len())
        })
    }

    pub fn scrollback_row_iter_rev(&self) -> impl Iterator<Item = &crate::row::Row> {
        self.scrollback.iter().rev().flat_map(|row| {
            std::iter::repeat(row).take(row.scrollback_run_len())
        })
    }

    pub fn scrollback_row(&self, index: usize) -> Option<&crate::row::Row> {
        if self.scrollback.len() == self.scrollback_row_count {
            return self.scrollback.get(index);
        }
        let mut remaining = index;
        for row in &self.scrollback {
            let count = row.scrollback_run_len();
            if remaining < count {
                return Some(row);
            }
            remaining -= count;
        }
        None
    }

    pub fn scrollback(&self) -> usize {
        self.scrollback_offset
    }

    pub fn set_scrollback(&mut self, rows: usize) {
        self.scrollback_offset = rows.min(self.scrollback_row_count);
    }

    pub fn write_contents(&self, contents: &mut String) {
        let mut wrapping = false;
        for row in self.visible_rows() {
            row.write_contents(contents, 0, self.size.cols, wrapping);
            if !row.wrapped() {
                contents.push('\n');
            }
            wrapping = row.wrapped();
        }

        while contents.ends_with('\n') {
            contents.truncate(contents.len() - 1);
        }
    }

    pub fn write_contents_formatted(
        &self,
        contents: &mut Vec<u8>,
    ) -> crate::attrs::Attrs {
        crate::term::ClearAttrs.write_buf(contents);
        crate::term::ClearScreen.write_buf(contents);

        let mut prev_attrs = crate::attrs::Attrs::default();
        let mut prev_pos = Pos::default();
        let mut wrapping = false;
        for (i, row) in self.visible_rows().enumerate() {
            // we limit the number of cols to a u16 (see Size), so
            // visible_rows() can never return more rows than will fit
            let i = i.try_into().unwrap();
            let (new_pos, new_attrs) = row.write_contents_formatted(
                contents,
                0,
                self.size.cols,
                i,
                wrapping,
                Some(prev_pos),
                Some(prev_attrs),
            );
            prev_pos = new_pos;
            prev_attrs = new_attrs;
            wrapping = row.wrapped();
        }

        self.write_cursor_position_formatted(
            contents,
            Some(prev_pos),
            Some(prev_attrs),
        );

        prev_attrs
    }

    pub fn write_contents_diff(
        &self,
        contents: &mut Vec<u8>,
        prev: &Self,
        mut prev_attrs: crate::attrs::Attrs,
    ) -> crate::attrs::Attrs {
        let mut prev_pos = prev.pos;
        let mut wrapping = false;
        let mut prev_wrapping = false;
        for (i, (row, prev_row)) in
            self.visible_rows().zip(prev.visible_rows()).enumerate()
        {
            // we limit the number of cols to a u16 (see Size), so
            // visible_rows() can never return more rows than will fit
            let i = i.try_into().unwrap();
            let (new_pos, new_attrs) = row.write_contents_diff(
                contents,
                prev_row,
                0,
                self.size.cols,
                i,
                wrapping,
                prev_wrapping,
                prev_pos,
                prev_attrs,
            );
            prev_pos = new_pos;
            prev_attrs = new_attrs;
            wrapping = row.wrapped();
            prev_wrapping = prev_row.wrapped();
        }

        self.write_cursor_position_formatted(
            contents,
            Some(prev_pos),
            Some(prev_attrs),
        );

        prev_attrs
    }

    pub fn write_cursor_position_formatted(
        &self,
        contents: &mut Vec<u8>,
        prev_pos: Option<Pos>,
        prev_attrs: Option<crate::attrs::Attrs>,
    ) {
        let prev_attrs = prev_attrs.unwrap_or_default();
        // writing a character to the last column of a row doesn't wrap the
        // cursor immediately - it waits until the next character is actually
        // drawn. it is only possible for the cursor to have this kind of
        // position after drawing a character though, so if we end in this
        // position, we need to redraw the character at the end of the row.
        if prev_pos != Some(self.pos) && self.pos.col >= self.size.cols {
            let mut pos = Pos {
                row: self.pos.row,
                col: self.size.cols - 1,
            };
            if self
                .drawing_cell(pos)
                // we assume self.pos.row is always valid, and self.size.cols
                // - 1 is always a valid column
                .unwrap()
                .is_wide_continuation()
            {
                pos.col = self.size.cols - 2;
            }
            let cell =
                // we assume self.pos.row is always valid, and self.size.cols
                // - 2 must be a valid column because self.size.cols - 1 is
                // always valid and we just checked that the cell at
                // self.size.cols - 1 is a wide continuation character, which
                // means that the first half of the wide character must be
                // before it
                self.drawing_cell(pos).unwrap();
            if cell.has_contents() {
                if let Some(prev_pos) = prev_pos {
                    crate::term::MoveFromTo::new(prev_pos, pos)
                        .write_buf(contents);
                } else {
                    crate::term::MoveTo::new(pos).write_buf(contents);
                }
                cell.attrs().write_escape_code_diff(contents, &prev_attrs);
                contents.extend(cell.contents().as_bytes());
                prev_attrs.write_escape_code_diff(contents, cell.attrs());
            } else {
                // if the cell doesn't have contents, we can't have gotten
                // here by drawing a character in the last column. this means
                // that as far as i'm aware, we have to have reached here from
                // a newline when we were already after the end of an earlier
                // row. in the case where we are already after the end of an
                // earlier row, we can just write a few newlines, otherwise we
                // also need to do the same as above to get ourselves to after
                // the end of a row.
                let mut found = false;
                for i in (0..self.pos.row).rev() {
                    pos.row = i;
                    pos.col = self.size.cols - 1;
                    if self
                        .drawing_cell(pos)
                        // i is always less than self.pos.row, which we assume
                        // to be always valid, so it must also be valid.
                        // self.size.cols - 1 is always a valid col.
                        .unwrap()
                        .is_wide_continuation()
                    {
                        pos.col = self.size.cols - 2;
                    }
                    let cell = self
                        .drawing_cell(pos)
                        // i is always less than self.pos.row, which we assume
                        // to be always valid, so it must also be valid.
                        // self.size.cols - 2 is valid because self.size.cols
                        // - 1 is always valid, and col gets set to
                        // self.size.cols - 2 when the cell at self.size.cols
                        // - 1 is a wide continuation character, meaning that
                        // the first half of the wide character must be before
                        // it
                        .unwrap();
                    if cell.has_contents() {
                        if let Some(prev_pos) = prev_pos {
                            if prev_pos.row != i
                                || prev_pos.col < self.size.cols
                            {
                                crate::term::MoveFromTo::new(prev_pos, pos)
                                    .write_buf(contents);
                                cell.attrs().write_escape_code_diff(
                                    contents,
                                    &prev_attrs,
                                );
                                contents.extend(cell.contents().as_bytes());
                                prev_attrs.write_escape_code_diff(
                                    contents,
                                    cell.attrs(),
                                );
                            }
                        } else {
                            crate::term::MoveTo::new(pos).write_buf(contents);
                            cell.attrs().write_escape_code_diff(
                                contents,
                                &prev_attrs,
                            );
                            contents.extend(cell.contents().as_bytes());
                            prev_attrs.write_escape_code_diff(
                                contents,
                                cell.attrs(),
                            );
                        }
                        contents.extend(
                            "\n".repeat(usize::from(self.pos.row - i))
                                .as_bytes(),
                        );
                        found = true;
                        break;
                    }
                }

                // this can happen if you get the cursor off the end of a row,
                // and then do something to clear the end of the current row
                // without moving the cursor (IL, DL, ED, EL, etc). we know
                // there can't be something in the last column because we
                // would have caught that above, so it should be safe to
                // overwrite it.
                if !found {
                    pos = Pos {
                        row: self.pos.row,
                        col: self.size.cols - 1,
                    };
                    if let Some(prev_pos) = prev_pos {
                        crate::term::MoveFromTo::new(prev_pos, pos)
                            .write_buf(contents);
                    } else {
                        crate::term::MoveTo::new(pos).write_buf(contents);
                    }
                    contents.push(b' ');
                    // we know that the cell has no contents, but it still may
                    // have drawing attributes (background color, etc)
                    let end_cell = self
                        .drawing_cell(pos)
                        // we assume self.pos.row is always valid, and
                        // self.size.cols - 1 is always a valid column
                        .unwrap();
                    end_cell
                        .attrs()
                        .write_escape_code_diff(contents, &prev_attrs);
                    crate::term::SaveCursor.write_buf(contents);
                    crate::term::Backspace.write_buf(contents);
                    crate::term::EraseChar::new(1).write_buf(contents);
                    crate::term::RestoreCursor.write_buf(contents);
                    prev_attrs
                        .write_escape_code_diff(contents, end_cell.attrs());
                }
            }
        } else if let Some(prev_pos) = prev_pos {
            crate::term::MoveFromTo::new(prev_pos, self.pos)
                .write_buf(contents);
        } else {
            crate::term::MoveTo::new(self.pos).write_buf(contents);
        }
    }

    pub fn erase_all(&mut self, attrs: crate::attrs::Attrs) {
        for row in &mut self.rows {
            Self::clear_slot(row, self.size.cols, attrs);
        }
    }

    pub fn erase_all_forward(&mut self, attrs: crate::attrs::Attrs) {
        let pos = self.pos;
        for row in self.rows.iter_mut().skip(usize::from(pos.row) + 1) {
            Self::clear_slot(row, self.size.cols, attrs);
        }

        self.erase_row_forward(attrs);
    }

    pub fn erase_all_backward(&mut self, attrs: crate::attrs::Attrs) {
        let pos = self.pos;
        for row in self.rows.iter_mut().take(usize::from(pos.row)) {
            Self::clear_slot(row, self.size.cols, attrs);
        }

        self.erase_row_backward(attrs);
    }

    pub fn erase_row(&mut self, attrs: crate::attrs::Attrs) {
        self.current_row_mut().clear(attrs);
    }

    pub fn erase_row_forward(&mut self, attrs: crate::attrs::Attrs) {
        let size = self.size;
        let pos = self.pos;
        let row = self.current_row_mut();
        row.erase_range(pos.col, size.cols, attrs);
    }

    pub fn erase_row_backward(&mut self, attrs: crate::attrs::Attrs) {
        let size = self.size;
        let pos = self.pos;
        let row = self.current_row_mut();
        row.erase_range(0, pos.col.min(size.cols - 1) + 1, attrs);
    }

    pub fn insert_cells(&mut self, count: u16) {
        let size = self.size;
        let pos = self.pos;
        let wide = pos.col < size.cols
            && self
                .drawing_cell(pos)
                // we assume self.pos.row is always valid, and we know we are
                // not off the end of a row because we just checked pos.col <
                // size.cols
                .unwrap()
                .is_wide_continuation();
        let row = self.current_row_mut();
        if wide {
            for _ in 0..count {
                row.get_mut(pos.col).unwrap().set_wide_continuation(false);
                row.insert(pos.col, crate::Cell::new());
                row.get_mut(pos.col).unwrap().set_wide_continuation(true);
            }
        } else {
            row.insert_cells(pos.col, count, crate::Cell::new());
        }
        row.truncate(size.cols);
    }

    pub fn delete_cells(&mut self, count: u16) {
        let size = self.size;
        let pos = self.pos;
        let row = self.current_row_mut();
        for _ in 0..(count.min(size.cols - pos.col)) {
            row.remove(pos.col);
        }
        row.resize(size.cols, crate::Cell::new());
    }

    pub fn erase_cells(&mut self, count: u16, attrs: crate::attrs::Attrs) {
        let pos = self.pos;
        let row = self.current_row_mut();
        row.erase_range(pos.col, pos.col.saturating_add(count), attrs);
    }

    pub fn insert_lines(&mut self, count: u16) {
        for _ in 0..count {
            self.rows.remove(usize::from(self.scroll_bottom));
            self.rows.insert(usize::from(self.pos.row), None);
            // self.scroll_bottom is maintained to always be a valid row
            if let Some(row) = &mut self.rows[usize::from(self.scroll_bottom)] {
                row.wrap(false);
            }
        }
    }

    pub fn delete_lines(&mut self, count: u16) {
        for _ in 0..(count.min(self.size.rows - self.pos.row)) {
            self.rows
                .insert(usize::from(self.scroll_bottom) + 1, None);
            self.rows.remove(usize::from(self.pos.row));
        }
    }

    fn push_compressed_scrollback(&mut self, archived: crate::row::Row) {
        let mut push_entry = true;
        if let Some(previous) = self.scrollback.back_mut() {
            if previous.scrollback_run_len() < usize::from(u16::MAX)
                && previous.same_contents(&archived)
            {
                previous.extend_scrollback_run();
                push_entry = false;
            }
        }
        if push_entry {
            self.scrollback.push_back(archived);
        }
        self.scrollback_row_count += 1;
        self.scrollback_generation = self.scrollback_generation.wrapping_add(1);
        if self.scrollback_row_count > self.scrollback_len {
            self.scrollback_row_count -= 1;
            let evict_entry = {
                let front = self.scrollback.front_mut().unwrap();
                front.shrink_scrollback_run();
                front.scrollback_run_len() == 0
            };
            if evict_entry {
                self.scrollback.pop_front();
            }
        }
    }

    pub fn write_scrolling_ascii_bulk(
        &mut self,
        bytes: &[u8],
        attrs: crate::attrs::Attrs,
    ) -> bool {
        let rows = usize::from(self.size.rows);
        let cols = usize::from(self.size.cols);
        let pending_wrap = self.pos.col == self.size.cols;
        if rows == 0
            || cols == 0
            || bytes.len() < cols
            || self.scroll_top != 0
            || self.scroll_bottom != self.size.rows - 1
            || (self.pos.col != 0 && !pending_wrap)
        {
            return false;
        }

        let logical_rows = bytes.len().div_ceil(cols);
        let mut start_row = usize::from(self.pos.row);
        if pending_wrap {
            let wrap = self
                .drawing_cell(Pos {
                    row: self.pos.row,
                    col: self.size.cols - 1,
                })
                .is_some_and(|cell| cell.has_contents() || cell.is_wide_continuation());
            if wrap {
                self.current_row_mut().wrap(true);
            }
            start_row += 1;
        }
        let capacity = rows.saturating_sub(start_row);
        let scroll = logical_rows.saturating_sub(capacity);
        if scroll > 0 && self.scrollback_len > 0 {
            let existing_archived = scroll.min(start_row);
            let skip = scroll.saturating_sub(self.scrollback_len);
            for sequence in skip..scroll {
                let archived = if sequence < existing_archived {
                    let slot = &mut self.rows[sequence];
                    if let Some(row) = slot.as_deref_mut() {
                        row.compress();
                        if let Some(archived) = row.repeated_plain_archive() {
                            archived
                        } else {
                            crate::row::Row::archive_uncompressed(row.clone())
                        }
                    } else {
                        crate::row::Row::archive_uncompressed(self.blank_row.clone())
                    }
                } else {
                    let logical_row = sequence - existing_archived;
                    let start = logical_row * cols;
                    let end = (start + cols).min(bytes.len());
                    let row_bytes = &bytes[start..end];
                    let mut row = crate::row::Row::new(self.size.cols);
                    if attrs != crate::attrs::Attrs::default()
                        || !row.overwrite_ascii_row(row_bytes)
                    {
                        row.clear(attrs);
                        row.write_ascii_run(0, row_bytes, attrs);
                    }
                    row.wrap(logical_row + 1 < logical_rows);
                    row.compress();
                    row.repeated_plain_archive()
                        .unwrap_or_else(|| crate::row::Row::archive_uncompressed(row))
                };
                self.push_compressed_scrollback(archived);
            }
            if self.scrollback_offset > 0 {
                self.scrollback_offset = self
                    .scrollback_row_count
                    .min(self.scrollback_offset + scroll);
            }
        }
        if scroll > 0 && scroll < rows {
            rotate_rows_left(&mut self.rows, 0, rows - 1, scroll);
        }

        let first_visible_logical_row = scroll.saturating_sub(start_row);
        for logical_row in first_visible_logical_row..logical_rows {
            let screen_row = start_row + logical_row - scroll;
            if screen_row >= rows {
                break;
            }
            let start = logical_row * cols;
            let end = (start + cols).min(bytes.len());
            let row = Self::materialize_slot(&mut self.rows[screen_row], self.size.cols);
            let row_bytes = &bytes[start..end];
            if attrs != crate::attrs::Attrs::default() || !row.overwrite_ascii_row(row_bytes) {
                row.clear(attrs);
                row.write_ascii_run(0, row_bytes, attrs);
            }
            row.wrap(logical_row + 1 < logical_rows);
        }

        let final_col = bytes.len() % cols;
        self.pos.row = (start_row + logical_rows - 1 - scroll) as u16;
        self.pos.col = if final_col == 0 {
            self.size.cols
        } else {
            final_col as u16
        };
        true
    }

    pub fn scroll_up(&mut self, count: u16) {
        let top = usize::from(self.scroll_top);
        let bottom = usize::from(self.scroll_bottom);
        if top > bottom || bottom >= self.rows.len() {
            return;
        }
        let region_len = bottom - top + 1;
        let count = usize::from(count).min(region_len);
        if count == 0 {
            return;
        }
        let keep_scrollback = self.scrollback_len > 0 && !self.scroll_region_active();
        rotate_rows_left(&mut self.rows, top, bottom, count);
        let first_removed = bottom + 1 - count;
        if keep_scrollback {
            for index in first_removed..=bottom {
                if self.rows[index].is_none() {
                    self.push_compressed_scrollback(crate::row::Row::archive_uncompressed(
                        self.blank_row.clone(),
                    ));
                    continue;
                }
                let fast_archived = {
                    let row = self.rows[index].as_deref_mut().unwrap();
                    row.compress();
                    row.repeated_plain_archive()
                };
                if let Some(archived) = fast_archived {
                    self.push_compressed_scrollback(archived);
                    let row = self.rows[index].as_deref_mut().unwrap();
                    row.clear(crate::attrs::Attrs::default());
                    row.resize(self.size.cols, crate::Cell::new());
                    continue;
                }
                let removed = self.rows[index]
                    .take()
                    .map(|row| *row)
                    .unwrap_or_else(|| self.blank_row.clone());
                let archived = crate::row::Row::archive_uncompressed(removed);
                let mut reused = None;
                let mut push_entry = None;
                if let Some(previous) = self.scrollback.back_mut() {
                    if previous.scrollback_run_len() < usize::from(u16::MAX)
                        && previous.same_contents(&archived)
                    {
                        previous.extend_scrollback_run();
                        if reused.is_none() {
                            reused = Some(archived);
                        }
                    } else {
                        push_entry = Some(archived);
                    }
                } else {
                    push_entry = Some(archived);
                }
                if let Some(entry) = push_entry {
                    self.scrollback.push_back(entry);
                }
                self.scrollback_row_count += 1;
                self.scrollback_generation = self.scrollback_generation.wrapping_add(1);
                let evicted = if self.scrollback_row_count > self.scrollback_len {
                    self.scrollback_row_count -= 1;
                    let evict_entry = {
                        let front = self.scrollback.front_mut().unwrap();
                        front.shrink_scrollback_run();
                        front.scrollback_run_len() == 0
                    };
                    if evict_entry {
                        self.scrollback.pop_front()
                    } else {
                        None
                    }
                } else {
                    None
                };
                let mut blank = if let Some(reusable) = reused {
                    reusable
                } else {
                    evicted.unwrap_or_else(|| crate::row::Row::new(self.size.cols))
                };
                blank.clear(crate::attrs::Attrs::default());
                blank.resize(self.size.cols, crate::Cell::new());
                self.rows[index] = Some(Box::new(blank));
            }
            if self.scrollback_offset > 0 {
                self.scrollback_offset = self
                    .scrollback_row_count
                    .min(self.scrollback_offset + count);
            }
        } else {
            for index in first_removed..=bottom {
                if let Some(row) = &mut self.rows[index] {
                    row.resize(self.size.cols, crate::Cell::new());
                    row.clear(crate::attrs::Attrs::default());
                }
            }
        }
    }

    pub fn scroll_down(&mut self, count: u16) {
        let top = usize::from(self.scroll_top);
        let bottom = usize::from(self.scroll_bottom);
        if top > bottom || bottom >= self.rows.len() {
            return;
        }
        let region_len = bottom - top + 1;
        let count = usize::from(count).min(region_len);
        if count == 0 {
            return;
        }
        rotate_rows_right(&mut self.rows, top, bottom, count);
        for index in top..top + count {
            if let Some(row) = &mut self.rows[index] {
                row.clear(crate::attrs::Attrs::default());
            }
        }
        if let Some(row) = &mut self.rows[bottom] {
            row.wrap(false);
        }
    }

    pub fn set_scroll_region(&mut self, top: u16, bottom: u16) {
        let bottom = bottom.min(self.size().rows - 1);
        if top < bottom {
            self.scroll_top = top;
            self.scroll_bottom = bottom;
        } else {
            self.scroll_top = 0;
            self.scroll_bottom = self.size().rows - 1;
        }
        self.pos.row = self.scroll_top;
        self.pos.col = 0;
    }

    fn in_scroll_region(&self) -> bool {
        self.pos.row >= self.scroll_top && self.pos.row <= self.scroll_bottom
    }

    fn scroll_region_active(&self) -> bool {
        self.scroll_top != 0 || self.scroll_bottom != self.size.rows - 1
    }

    pub fn scroll_bottom(&self) -> u16 {
        self.scroll_bottom
    }

    pub fn fill_rectangle(
        &mut self,
        top: u16,
        left: u16,
        bottom: u16,
        right: u16,
        fill: Option<char>,
        attrs: crate::attrs::Attrs,
    ) {
        let fill_width = fill.and_then(unicode_width::UnicodeWidthChar::width).unwrap_or(0);
        for row_index in top..=bottom {
            let mut col = left;
            while col <= right {
                let existing = self.drawing_cell(Pos { row: row_index, col }).map(|cell| {
                    (cell.fgcolor(), cell.bgcolor(), cell.has_contents() || cell.is_wide() || cell.is_wide_continuation(), *cell.attrs())
                });
                let mut attrs = attrs;
                if let Some((fgcolor, bgcolor, _, _)) = existing {
                    attrs.fgcolor = fgcolor;
                    attrs.bgcolor = bgcolor;
                }
                if fill.is_none()
                    && existing.is_some_and(|(_, _, has_contents, existing_attrs)| {
                        !has_contents && existing_attrs == attrs
                    })
                {
                    col = col.saturating_add(1);
                    continue;
                }
                let width = if fill_width == 2 && col == right { 0 } else { fill_width };
                let row_cols = self.size.cols;
                let row = self.drawing_row_mut(row_index).unwrap();
                let wrapped = row.wrapped();
                row.erase(col, attrs);
                if width == 2 {
                    row.erase(col + 1, attrs);
                }
                if let Some(fill) = fill.filter(|_| width > 0) {
                    row.get_mut(col).unwrap().set(fill, attrs);
                    if width == 2 {
                        let continuation = row.get_mut(col + 1).unwrap();
                        continuation.clear(attrs);
                        continuation.set_wide_continuation(true);
                    }
                    if col + width as u16 - 1 == row_cols - 1 {
                        row.wrap(wrapped);
                    }
                    col = col.saturating_add(width as u16);
                } else {
                    col = col.saturating_add(1);
                }
            }
        }
    }

    pub fn set_origin_mode(&mut self, mode: bool) {
        self.origin_mode = mode;
        self.set_pos(Pos { row: 0, col: 0 });
    }

    pub fn row_inc_clamp(&mut self, count: u16) {
        let in_scroll_region = self.in_scroll_region();
        self.pos.row = self.pos.row.saturating_add(count);
        self.row_clamp_bottom(in_scroll_region);
    }

    pub fn row_inc_scroll(&mut self, count: u16) -> u16 {
        self.col_clamp();
        let in_scroll_region = self.in_scroll_region();
        self.pos.row = self.pos.row.saturating_add(count);
        let lines = self.row_clamp_bottom(in_scroll_region);
        if in_scroll_region {
            self.scroll_up(lines);
            lines
        } else {
            0
        }
    }

    pub fn row_dec_clamp(&mut self, count: u16) {
        let in_scroll_region = self.in_scroll_region();
        self.pos.row = self.pos.row.saturating_sub(count);
        self.row_clamp_top(in_scroll_region);
    }

    pub fn row_dec_scroll(&mut self, count: u16) {
        let in_scroll_region = self.in_scroll_region();
        // need to account for clamping by both row_clamp_top and by
        // saturating_sub
        let extra_lines = count.saturating_sub(self.pos.row);
        self.pos.row = self.pos.row.saturating_sub(count);
        let lines = self.row_clamp_top(in_scroll_region);
        self.scroll_down(lines + extra_lines);
    }

    pub fn row_set(&mut self, i: u16) {
        self.pos.row = i;
        self.row_clamp();
    }

    pub fn col_inc(&mut self, count: u16) {
        self.pos.col = self.pos.col.saturating_add(count);
    }

    pub fn col_inc_clamp(&mut self, count: u16) {
        self.pos.col = self.pos.col.saturating_add(count);
        self.col_clamp();
    }

    pub fn col_dec(&mut self, count: u16) {
        self.pos.col = self.pos.col.saturating_sub(count);
    }

    pub fn col_tab(&mut self) {
        self.pos.col -= self.pos.col % 8;
        self.pos.col += 8;
        self.col_clamp();
    }

    pub fn col_set(&mut self, i: u16) {
        self.pos.col = i;
        self.col_clamp();
    }

    pub fn col_wrap(&mut self, width: u16, wrap: bool) {
        if self.pos.col > self.size.cols - width {
            let mut prev_pos = self.pos;
            self.pos.col = 0;
            // A one-row-high scroll region moves the wrapped row directly into
            // scrollback. Mark it before scrolling in that case; otherwise keep
            // the historical position-adjusted semantics exactly.
            let scrolls_offscreen = prev_pos.row == 0
                && self.in_scroll_region()
                && self.scroll_bottom == 0;
            if scrolls_offscreen {
                if let Some(row) = self.drawing_row_mut(prev_pos.row) {
                    row.wrap(wrap);
                }
            }
            let scrolled = self.row_inc_scroll(1);
            if scrolls_offscreen {
                return;
            }
            prev_pos.row -= scrolled;
            let new_pos = self.pos;
            self.drawing_row_mut(prev_pos.row)
                // we assume self.pos.row is always valid, and so prev_pos.row
                // must be valid because it is always less than or equal to
                // self.pos.row
                .unwrap()
                .wrap(wrap && prev_pos.row + 1 == new_pos.row);
        }
    }

    fn row_clamp_top(&mut self, limit_to_scroll_region: bool) -> u16 {
        if limit_to_scroll_region && self.pos.row < self.scroll_top {
            let rows = self.scroll_top - self.pos.row;
            self.pos.row = self.scroll_top;
            rows
        } else {
            0
        }
    }

    fn row_clamp_bottom(&mut self, limit_to_scroll_region: bool) -> u16 {
        let bottom = if limit_to_scroll_region {
            self.scroll_bottom
        } else {
            self.size.rows - 1
        };
        if self.pos.row > bottom {
            let rows = self.pos.row - bottom;
            self.pos.row = bottom;
            rows
        } else {
            0
        }
    }

    fn row_clamp(&mut self) {
        if self.pos.row > self.size.rows - 1 {
            self.pos.row = self.size.rows - 1;
        }
    }

    fn col_clamp(&mut self) {
        if self.pos.col > self.size.cols - 1 {
            self.pos.col = self.size.cols - 1;
        }
    }
}

fn reverse_rows<T>(
    rows: &mut Vec<T>,
    mut first: usize,
    mut last: usize,
) {
    while first < last {
        rows.swap(first, last);
        first += 1;
        last -= 1;
    }
}

fn rotate_rows_left<T>(
    rows: &mut Vec<T>,
    first: usize,
    last: usize,
    count: usize,
) {
    if first == 0 && last + 1 == rows.len() {
        rows.rotate_left(count);
        return;
    }
    let len = last + 1 - first;
    let count = count % len;
    if count == 0 {
        return;
    }
    reverse_rows(rows, first, first + count - 1);
    reverse_rows(rows, first + count, last);
    reverse_rows(rows, first, last);
}

fn rotate_rows_right<T>(
    rows: &mut Vec<T>,
    first: usize,
    last: usize,
    count: usize,
) {
    if first == 0 && last + 1 == rows.len() {
        rows.rotate_right(count);
        return;
    }
    let len = last + 1 - first;
    let count = count % len;
    if count != 0 {
        rotate_rows_left(rows, first, last, len - count);
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Size {
    pub rows: u16,
    pub cols: u16,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Pos {
    pub row: u16,
    pub col: u16,
}
