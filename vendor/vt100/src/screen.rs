use crate::term::BufWrite as _;
use unicode_width::UnicodeWidthChar as _;

const MODE_APPLICATION_KEYPAD: u16 = 0b0000_0001;
const MODE_APPLICATION_CURSOR: u16 = 0b0000_0010;
const MODE_HIDE_CURSOR: u16 = 0b0000_0100;
const MODE_ALTERNATE_SCREEN: u16 = 0b0000_1000;
const MODE_BRACKETED_PASTE: u16 = 0b0001_0000;
const MODE_NO_AUTOWRAP: u16 = 0b0100_0000;
const MODE_INSERT: u16 = 0b1000_0000;
const MODE_NEWLINE: u16 = 0b1_0000_0000;
const MODE_ALTERNATE_SAVE_CURSOR: u16 = 0b10_0000_0000;
const MODE_FOCUS_REPORTING: u16 = 0b100_0000_0000;

const SGR_STACK_BOLD: u32 = 1 << 0;
const SGR_STACK_FAINT: u32 = 1 << 1;
const SGR_STACK_ITALIC: u32 = 1 << 2;
const SGR_STACK_UNDERLINE: u32 = 1 << 3;
const SGR_STACK_INVERSE: u32 = 1 << 4;
const SGR_STACK_FOREGROUND: u32 = 1 << 5;
const SGR_STACK_BACKGROUND: u32 = 1 << 6;
const SGR_STACK_ALL: u32 = SGR_STACK_BOLD
    | SGR_STACK_FAINT
    | SGR_STACK_ITALIC
    | SGR_STACK_UNDERLINE
    | SGR_STACK_INVERSE
    | SGR_STACK_FOREGROUND
    | SGR_STACK_BACKGROUND;
const SGR_STACK_LIMIT: usize = 10;

#[derive(Clone, Copy, Debug)]
struct SavedSgrAttrs {
    attrs: crate::attrs::Attrs,
    selected: u32,
}

#[derive(Clone, Debug, Default)]
struct SgrStack {
    entries: Vec<SavedSgrAttrs>,
    used: usize,
}

/// The xterm mouse handling mode currently in use.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum MouseProtocolMode {
    /// Mouse handling is disabled.
    #[default]
    None,

    /// Mouse button events should be reported on button press. Also known as
    /// X10 mouse mode.
    Press,

    /// Mouse button events should be reported on button press and release.
    /// Also known as VT200 mouse mode.
    PressRelease,

    // Highlight,
    /// Mouse button events should be reported on button press and release, as
    /// well as when the mouse moves between cells while a button is held
    /// down.
    ButtonMotion,

    /// Mouse button events should be reported on button press and release,
    /// and mouse motion events should be reported when the mouse moves
    /// between cells regardless of whether a button is held down or not.
    AnyMotion,
    // DecLocator,
}

/// The encoding to use for the enabled [`MouseProtocolMode`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum MouseProtocolEncoding {
    /// Default single-printable-byte encoding.
    #[default]
    Default,

    /// UTF-8-based encoding.
    Utf8,

    /// SGR-like encoding.
    Sgr,
    // Urxvt,
}


/// A borrowed or block-backed retained scrollback row.
pub struct ScrollbackRow<'a> {
    row: crate::scrollback::ScrollbackRowRef<'a>,
}

impl ScrollbackRow<'_> {
    /// Appends the selected columns as plain text, without a line ending.
    pub fn write_contents(&self, contents: &mut String, start: u16, width: u16) {
        self.row.as_row().write_contents(contents, start, width, false);
    }

    /// Returns the row's cells.
    pub fn cells(&self) -> impl Iterator<Item = &crate::Cell> + '_ {
        self.row.as_row().cells()
    }

    /// Writes the row's contents without allocating cells when every cell has
    /// default styling. Returns false when the row needs styled rendering.
    pub fn write_plain_contents_bytes(&self, contents: &mut Vec<u8>, width: u16) -> bool {
        self.row.as_row().write_plain_contents_bytes(contents, width)
    }

    /// Returns the byte length of a plain row without writing it, or `None`
    /// when the row needs styled rendering.
    #[must_use]
    pub fn plain_contents_len(&self, width: u16) -> Option<usize> {
        self.row.as_row().plain_contents_len(width)
    }

    /// Writes a compact styled ASCII row without expanding cells. Returns
    /// false when the row needs general cell rendering.
    pub fn write_styled_plain_contents_bytes(&self, contents: &mut Vec<u8>, width: u16) -> bool {
        self.row
            .as_row()
            .write_styled_plain_contents_bytes(contents, width)
    }

    /// Writes a general cell-backed row without collecting cell references.
    /// Returns false for compact row representations.
    pub fn write_cells_contents_bytes(&self, contents: &mut Vec<u8>, width: u16) -> bool {
        self.row.as_row().write_cells_contents_bytes(contents, width)
    }

    /// Returns whether the row soft-wraps into the next row.
    #[must_use]
    pub fn wrapped(&self) -> bool {
        self.row.as_row().wrapped()
    }

    /// Returns whether the row has a cell at or beyond `width`.
    #[must_use]
    pub fn exceeds(&self, width: u16) -> bool {
        self.row.as_row().get(width).is_some()
    }
}


/// Represents the overall terminal state.
#[derive(Clone, Debug)]

pub struct Screen {
    grid: crate::grid::Grid,
    alternate_grid: Option<Box<crate::grid::Grid>>,

    attrs: crate::attrs::Attrs,
    saved_attrs: crate::attrs::Attrs,
    alternate_saved_attrs: crate::attrs::Attrs,

    sgr_stack: Option<Box<SgrStack>>,

    modes: u16,
    mouse_protocol_mode: MouseProtocolMode,
    mouse_protocol_encoding: MouseProtocolEncoding,
}

impl Screen {
    pub(crate) fn new(
        size: crate::grid::Size,
        scrollback_len: usize,
    ) -> Self {
        let mut grid = crate::grid::Grid::new(size, scrollback_len);
        grid.allocate_rows();
        Self {
            grid,
            alternate_grid: None,

            attrs: crate::attrs::Attrs::default(),
            saved_attrs: crate::attrs::Attrs::default(),
            alternate_saved_attrs: crate::attrs::Attrs::default(),

            sgr_stack: None,

            modes: 0,
            mouse_protocol_mode: MouseProtocolMode::default(),
            mouse_protocol_encoding: MouseProtocolEncoding::default(),
        }
    }

    /// Resizes the terminal.
    pub fn set_size(&mut self, rows: u16, cols: u16) {
        if rows == 0 || cols == 0 {
            return;
        }
        let size = crate::grid::Size { rows, cols };
        if self.grid.size() == size
            && self
                .alternate_grid
                .as_ref()
                .is_none_or(|grid| grid.size() == size)
        {
            return;
        }
        self.grid.set_size(size);
        if let Some(grid) = &mut self.alternate_grid {
            grid.set_size(size);
        }
    }

    /// Returns the current size of the terminal.
    ///
    /// The return value will be (rows, cols).
    #[must_use]
    pub fn size(&self) -> (u16, u16) {
        let size = self.grid().size();
        (size.rows, size.cols)
    }

    /// Scrolls to the given position in the scrollback.
    ///
    /// This position indicates the offset from the top of the screen, and
    /// should be `0` to put the normal screen in view.
    ///
    /// This affects the return values of methods called on the screen: for
    /// instance, `screen.cell(0, 0)` will return the top left corner of the
    /// screen after taking the scrollback offset into account.
    ///
    /// The value given will be clamped to the actual size of the scrollback.
    pub fn set_scrollback(&mut self, rows: usize) {
        self.grid_mut().set_scrollback(rows);
    }

    /// Returns the current position in the scrollback.
    ///
    /// This position indicates the offset from the top of the screen, and is
    /// `0` when the normal screen is in view.
    #[must_use]
    pub fn scrollback(&self) -> usize {
        self.grid().scrollback()
    }

    /// Sets the maximum number of scrollback rows retained, discarding the
    /// oldest rows when the new limit is lower.
    pub fn set_scrollback_len(&mut self, rows: usize) {
        self.grid_mut().set_scrollback_len(rows);
    }

    /// Returns the text contents of the terminal.
    ///
    /// This will not include any formatting information, and will be in plain
    /// text format.
    #[must_use]
    pub fn contents(&self) -> String {
        let mut contents = String::new();
        self.write_contents(&mut contents);
        contents
    }

    fn write_contents(&self, contents: &mut String) {
        self.grid().write_contents(contents);
    }

    /// Returns the text contents of the terminal by row, restricted to the
    /// given subset of columns.
    ///
    /// This will not include any formatting information, and will be in plain
    /// text format.
    ///
    /// Newlines will not be included.
    pub fn rows(
        &self,
        start: u16,
        width: u16,
    ) -> impl Iterator<Item = String> + '_ {
        self.grid().visible_rows().map(move |row| {
            let mut contents = String::new();
            row.write_contents(&mut contents, start, width, false);
            contents
        })
    }

    /// Fold over visible row text while reusing one internal row buffer.
    ///
    /// The row text is identical to [`Self::rows`], but callers scanning every
    /// row do not allocate a fresh string for each row.
    pub fn fold_rows<T>(
        &self,
        start: u16,
        width: u16,
        acc: T,
        f: impl FnMut(T, &str) -> T,
    ) -> T {
        self.fold_rows_limited(start, width, usize::MAX, acc, f)
    }

    /// Writes at most `limit` visible rows as inline terminal contents and
    /// folds them into an accumulator.
    ///
    /// This is the bounded form of [`Self::fold_rows`].
    pub fn fold_rows_limited<T>(
        &self,
        start: u16,
        width: u16,
        limit: usize,
        mut acc: T,
        mut f: impl FnMut(T, &str) -> T,
    ) -> T {
        let mut contents = String::new();
        for row in self.grid().visible_rows().take(limit) {
            contents.clear();
            row.write_contents(&mut contents, start, width, false);
            acc = f(acc, &contents);
        }
        acc
    }

    /// Returns the text contents and soft-wrap marker for each visible row.
    ///
    /// This is useful for terminal multiplexers that reconstruct scrollback
    /// row-by-row without losing whether a row continues on the next row.
    pub fn rows_detailed(
        &self,
        start: u16,
        width: u16,
    ) -> impl Iterator<Item = (String, bool)> + '_ {
        self.grid().visible_rows().map(move |row| {
            let mut contents = String::new();
            row.write_contents(&mut contents, start, width, false);
            (contents, row.wrapped())
        })
    }

    /// Returns text contents and soft-wrap markers for retained scrollback rows,
    /// oldest first, without applying the screen's interactive scrollback offset.
    pub fn scrollback_rows_detailed(
        &self,
        start: u16,
        width: u16,
    ) -> impl Iterator<Item = (String, bool)> + '_ {
        self.grid().scrollback_row_iter().map(move |row| {
            let row = row.as_row();
            let mut contents = String::new();
            row.write_contents(&mut contents, start, width, false);
            (contents, row.wrapped())
        })
    }

    /// Fold over retained scrollback row text, oldest first, while reusing one
    /// internal row buffer.
    ///
    /// The row text is identical to [`Self::scrollback_rows_detailed`], but
    /// callers scanning every row do not allocate a fresh string for each row.
    pub fn fold_scrollback_rows<T>(
        &self,
        start: u16,
        width: u16,
        mut acc: T,
        mut f: impl FnMut(T, &str) -> T,
    ) -> T {
        let mut contents = String::new();
        for row in self.grid().scrollback_row_iter() {
            contents.clear();
            row.as_row()
                .write_contents(&mut contents, start, width, false);
            acc = f(acc, &contents);
        }
        acc
    }

    /// Returns text contents and soft-wrap markers for retained scrollback rows,
    /// newest first, without applying the screen's interactive scrollback offset.
    pub fn scrollback_rows_detailed_rev(
        &self,
        start: u16,
        width: u16,
    ) -> impl Iterator<Item = (String, bool)> + '_ {
        self.grid().scrollback_row_iter_rev().map(move |row| {
            let row = row.as_row();
            let mut contents = String::new();
            row.write_contents(&mut contents, start, width, false);
            (contents, row.wrapped())
        })
    }

    /// Returns whether each retained scrollback row has a cell beyond `width`,
    /// oldest first, without applying the screen's interactive scrollback offset.
    pub fn scrollback_rows_exceed(
        &self,
        width: u16,
    ) -> impl Iterator<Item = bool> + '_ {
        self.grid()
            .scrollback_row_iter()
            .map(move |row| row.as_row().get(width).is_some())
    }

    /// Returns the maximum number of scrollback rows retained by this screen.
    #[must_use]
    pub fn scrollback_capacity(&self) -> usize {
        self.grid().scrollback_len()
    }

    /// Returns the number of scrollback rows currently retained by this screen.
    #[must_use]
    pub fn scrollback_rows(&self) -> usize {
        self.grid().scrollback_rows()
    }

    /// Returns the number of compressed archived scrollback blocks currently retained.
    #[doc(hidden)]
    #[must_use]
    pub fn scrollback_archived_blocks(&self) -> usize {
        self.grid().scrollback_archived_blocks()
    }

    /// Returns the number of rows ever archived into the primary screen's
    /// scrollback buffer.
    ///
    /// Unlike [`Self::scrollback_rows`], this count is not reduced when old
    /// rows are evicted. It wraps at `u64::MAX`.
    #[must_use]
    pub fn scrollback_generation(&self) -> u64 {
        self.grid.scrollback_generation()
    }

    /// Overrides the primary screen scrollback generation.
    ///
    /// Terminal emulators reconstructing a serialized screen can use this to
    /// restore metadata that is not representable as terminal output.
    pub fn set_scrollback_generation(&mut self, generation: u64) {
        self.grid.set_scrollback_generation(generation);
    }

    /// Moves retained primary scrollback and populated visible rows into `dest`.
    pub fn take_scrollback_into(&mut self, dest: &mut Self) {
        self.grid.take_scrollback_into(&mut dest.grid);
    }

    /// Returns the text contents of the terminal logically between two cells.
    /// This will include the remainder of the starting row after `start_col`,
    /// followed by the entire contents of the rows between `start_row` and
    /// `end_row`, followed by the beginning of the `end_row` up until
    /// `end_col`. This is useful for things like determining the contents of
    /// a clipboard selection.
    #[must_use]
    pub fn contents_between(
        &self,
        start_row: u16,
        start_col: u16,
        end_row: u16,
        end_col: u16,
    ) -> String {
        match start_row.cmp(&end_row) {
            std::cmp::Ordering::Less => {
                let (_, cols) = self.size();
                let mut contents = String::new();
                for (i, row) in self
                    .grid()
                    .visible_rows()
                    .enumerate()
                    .skip(usize::from(start_row))
                    .take(usize::from(end_row) - usize::from(start_row) + 1)
                {
                    if i == usize::from(start_row) {
                        row.write_contents(
                            &mut contents,
                            start_col,
                            cols - start_col,
                            false,
                        );
                        if !row.wrapped() {
                            contents.push('\n');
                        }
                    } else if i == usize::from(end_row) {
                        row.write_contents(&mut contents, 0, end_col, false);
                    } else {
                        row.write_contents(&mut contents, 0, cols, false);
                        if !row.wrapped() {
                            contents.push('\n');
                        }
                    }
                }
                contents
            }
            std::cmp::Ordering::Equal => {
                if start_col < end_col {
                    self.rows(start_col, end_col - start_col)
                        .nth(usize::from(start_row))
                        .unwrap_or_default()
                } else {
                    String::new()
                }
            }
            std::cmp::Ordering::Greater => String::new(),
        }
    }

    /// Return escape codes sufficient to reproduce the entire contents of the
    /// current terminal state. This is a convenience wrapper around
    /// [`contents_formatted`](Self::contents_formatted) and
    /// [`input_mode_formatted`](Self::input_mode_formatted).
    #[must_use]
    pub fn state_formatted(&self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_contents_formatted(&mut contents);
        self.write_input_mode_formatted(&mut contents);
        contents
    }

    /// Return escape codes sufficient to turn the terminal state of the
    /// screen `prev` into the current terminal state. This is a convenience
    /// wrapper around [`contents_diff`](Self::contents_diff) and
    /// [`input_mode_diff`](Self::input_mode_diff).
    #[must_use]
    pub fn state_diff(&self, prev: &Self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_contents_diff(&mut contents, prev);
        self.write_input_mode_diff(&mut contents, prev);
        contents
    }

    /// Returns the formatted visible contents of the terminal.
    ///
    /// Formatting information will be included inline as terminal escape
    /// codes. The result will be suitable for feeding directly to a raw
    /// terminal parser, and will result in the same visual output.
    #[must_use]
    pub fn contents_formatted(&self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_contents_formatted(&mut contents);
        contents
    }

    fn write_contents_formatted(&self, contents: &mut Vec<u8>) {
        crate::term::HideCursor::new(self.hide_cursor()).write_buf(contents);
        let prev_attrs = self.grid().write_contents_formatted(contents);
        self.attrs.write_escape_code_diff(contents, &prev_attrs);
    }

    /// Returns the formatted visible contents of the terminal by row,
    /// restricted to the given subset of columns.
    ///
    /// Formatting information will be included inline as terminal escape
    /// codes. The result will be suitable for feeding directly to a raw
    /// terminal parser, and will result in the same visual output.
    ///
    /// You are responsible for positioning the cursor before printing each
    /// row, and the final cursor position after displaying each row is
    /// unspecified.
    // the unwraps in this method shouldn't be reachable
    #[allow(clippy::missing_panics_doc)]
    pub fn rows_formatted(
        &self,
        start: u16,
        width: u16,
    ) -> impl Iterator<Item = Vec<u8>> + '_ {
        let mut wrapping = false;
        self.grid().visible_rows().enumerate().map(move |(i, row)| {
            // number of rows in a grid is stored in a u16 (see Size), so
            // visible_rows can never return enough rows to overflow here
            let i = i.try_into().unwrap();
            let mut contents = vec![];
            row.write_contents_formatted(
                &mut contents,
                start,
                width,
                i,
                wrapping,
                None,
                None,
            );
            if start == 0 && width == self.grid.size().cols {
                wrapping = row.wrapped();
            }
            contents
        })
    }

    /// Returns a terminal byte stream sufficient to turn the visible contents
    /// of the screen described by `prev` into the visible contents of the
    /// screen described by `self`.
    ///
    /// The result of rendering `prev.contents_formatted()` followed by
    /// `self.contents_diff(prev)` should be equivalent to the result of
    /// rendering `self.contents_formatted()`. This is primarily useful when
    /// you already have a terminal parser whose state is described by `prev`,
    /// since the diff will likely require less memory and cause less
    /// flickering than redrawing the entire screen contents.
    #[must_use]
    pub fn contents_diff(&self, prev: &Self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_contents_diff(&mut contents, prev);
        contents
    }

    fn write_contents_diff(&self, contents: &mut Vec<u8>, prev: &Self) {
        if self.hide_cursor() != prev.hide_cursor() {
            crate::term::HideCursor::new(self.hide_cursor())
                .write_buf(contents);
        }
        let prev_attrs = self.grid().write_contents_diff(
            contents,
            prev.grid(),
            prev.attrs,
        );
        self.attrs.write_escape_code_diff(contents, &prev_attrs);
    }

    /// Returns a sequence of terminal byte streams sufficient to turn the
    /// visible contents of the subset of each row from `prev` (as described
    /// by `start` and `width`) into the visible contents of the corresponding
    /// row subset in `self`.
    ///
    /// You are responsible for positioning the cursor before printing each
    /// row, and the final cursor position after displaying each row is
    /// unspecified.
    // the unwraps in this method shouldn't be reachable
    #[allow(clippy::missing_panics_doc)]
    pub fn rows_diff<'a>(
        &'a self,
        prev: &'a Self,
        start: u16,
        width: u16,
    ) -> impl Iterator<Item = Vec<u8>> + 'a {
        self.grid()
            .visible_rows()
            .zip(prev.grid().visible_rows())
            .enumerate()
            .map(move |(i, (row, prev_row))| {
                // number of rows in a grid is stored in a u16 (see Size), so
                // visible_rows can never return enough rows to overflow here
                let i = i.try_into().unwrap();
                let mut contents = vec![];
                row.write_contents_diff(
                    &mut contents,
                    prev_row,
                    start,
                    width,
                    i,
                    false,
                    false,
                    crate::grid::Pos { row: i, col: start },
                    crate::attrs::Attrs::default(),
                );
                contents
            })
    }

    /// Returns terminal escape sequences sufficient to set the current
    /// terminal's input modes.
    ///
    /// Supported modes are:
    /// * application keypad
    /// * application cursor
    /// * bracketed paste
    /// * xterm mouse support
    #[must_use]
    pub fn input_mode_formatted(&self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_input_mode_formatted(&mut contents);
        contents
    }

    fn write_input_mode_formatted(&self, contents: &mut Vec<u8>) {
        crate::term::ApplicationKeypad::new(
            self.mode(MODE_APPLICATION_KEYPAD),
        )
        .write_buf(contents);
        crate::term::ApplicationCursor::new(
            self.mode(MODE_APPLICATION_CURSOR),
        )
        .write_buf(contents);
        crate::term::BracketedPaste::new(self.mode(MODE_BRACKETED_PASTE))
            .write_buf(contents);
        crate::term::FocusReporting::new(self.mode(MODE_FOCUS_REPORTING))
            .write_buf(contents);
        crate::term::MouseProtocolMode::new(
            self.mouse_protocol_mode,
            MouseProtocolMode::None,
        )
        .write_buf(contents);
        crate::term::MouseProtocolEncoding::new(
            self.mouse_protocol_encoding,
            MouseProtocolEncoding::Default,
        )
        .write_buf(contents);
    }

    /// Returns terminal escape sequences sufficient to change the previous
    /// terminal's input modes to the input modes enabled in the current
    /// terminal.
    #[must_use]
    pub fn input_mode_diff(&self, prev: &Self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_input_mode_diff(&mut contents, prev);
        contents
    }

    fn write_input_mode_diff(&self, contents: &mut Vec<u8>, prev: &Self) {
        if self.mode(MODE_APPLICATION_KEYPAD)
            != prev.mode(MODE_APPLICATION_KEYPAD)
        {
            crate::term::ApplicationKeypad::new(
                self.mode(MODE_APPLICATION_KEYPAD),
            )
            .write_buf(contents);
        }
        if self.mode(MODE_APPLICATION_CURSOR)
            != prev.mode(MODE_APPLICATION_CURSOR)
        {
            crate::term::ApplicationCursor::new(
                self.mode(MODE_APPLICATION_CURSOR),
            )
            .write_buf(contents);
        }
        if self.mode(MODE_BRACKETED_PASTE) != prev.mode(MODE_BRACKETED_PASTE)
        {
            crate::term::BracketedPaste::new(self.mode(MODE_BRACKETED_PASTE))
                .write_buf(contents);
        }
        if self.mode(MODE_FOCUS_REPORTING) != prev.mode(MODE_FOCUS_REPORTING) {
            crate::term::FocusReporting::new(self.mode(MODE_FOCUS_REPORTING))
                .write_buf(contents);
        }
        crate::term::MouseProtocolMode::new(
            self.mouse_protocol_mode,
            prev.mouse_protocol_mode,
        )
        .write_buf(contents);
        crate::term::MouseProtocolEncoding::new(
            self.mouse_protocol_encoding,
            prev.mouse_protocol_encoding,
        )
        .write_buf(contents);
    }

    /// Returns terminal escape sequences sufficient to set the current
    /// terminal's drawing attributes.
    ///
    /// Supported drawing attributes are:
    /// * fgcolor
    /// * bgcolor
    /// * bold
    /// * dim
    /// * italic
    /// * underline
    /// * inverse
    ///
    /// This is not typically necessary, since
    /// [`contents_formatted`](Self::contents_formatted) will leave
    /// the current active drawing attributes in the correct state, but this
    /// can be useful in the case of drawing additional things on top of a
    /// terminal output, since you will need to restore the terminal state
    /// without the terminal contents necessarily being the same.
    #[must_use]
    pub fn attributes_formatted(&self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_attributes_formatted(&mut contents);
        contents
    }

    fn write_attributes_formatted(&self, contents: &mut Vec<u8>) {
        crate::term::ClearAttrs.write_buf(contents);
        self.attrs.write_escape_code_diff(
            contents,
            &crate::attrs::Attrs::default(),
        );
    }

    /// Returns the current cursor position of the terminal.
    ///
    /// The return value will be (row, col).
    #[must_use]
    pub fn cursor_position(&self) -> (u16, u16) {
        let pos = self.grid().pos();
        (pos.row, pos.col)
    }

    /// Returns the cursor position to report for a cursor-position report.
    ///
    /// The return value will be (row, col), zero-based, with a pending-wrap
    /// column clamped to the last visible column and origin-mode rows made
    /// relative to the scroll region.
    #[must_use]
    pub fn cursor_report_position(&self) -> (u16, u16) {
        let mut pos = self.grid().pos();
        let size = self.grid().size();
        if pos.col >= size.cols {
            pos.col = size.cols.saturating_sub(1);
        }
        if self.grid().origin_mode() {
            pos.row = pos.row.saturating_sub(self.grid().scroll_top());
        }
        (pos.row, pos.col)
    }

    /// Returns terminal escape sequences sufficient to set the current
    /// cursor state of the terminal.
    ///
    /// This is not typically necessary, since
    /// [`contents_formatted`](Self::contents_formatted) will leave
    /// the cursor in the correct state, but this can be useful in the case of
    /// drawing additional things on top of a terminal output, since you will
    /// need to restore the terminal state without the terminal contents
    /// necessarily being the same.
    ///
    /// Note that the bytes returned by this function may alter the active
    /// drawing attributes, because it may require redrawing existing cells in
    /// order to position the cursor correctly (for instance, in the case
    /// where the cursor is past the end of a row). Therefore, you should
    /// ensure to reset the active drawing attributes if necessary after
    /// processing this data, for instance by using
    /// [`attributes_formatted`](Self::attributes_formatted).
    #[must_use]
    pub fn cursor_state_formatted(&self) -> Vec<u8> {
        let mut contents = vec![];
        self.write_cursor_state_formatted(&mut contents);
        contents
    }

    fn write_cursor_state_formatted(&self, contents: &mut Vec<u8>) {
        crate::term::HideCursor::new(self.hide_cursor()).write_buf(contents);
        self.grid()
            .write_cursor_position_formatted(contents, None, None);

        // we don't just call write_attributes_formatted here, because that
        // would still be confusing - consider the case where the user sets
        // their own unrelated drawing attributes (on a different parser
        // instance) and then calls cursor_state_formatted. just documenting
        // it and letting the user handle it on their own is more
        // straightforward.
    }

    /// Writes visible rows as inline terminal contents into one shared buffer.
    ///
    /// The caller is responsible for positioning the cursor and clearing each
    /// row first. Cursor movement and erasure are intentionally omitted, while
    /// styling is emitted inline and trailing default empty cells are omitted.
    /// `suffix` is appended after every row. The returned ranges refer to
    /// `contents` and include each row's suffix.
    pub fn write_inline_rows(
        &self,
        width: u16,
        rows: u16,
        suffix: &[u8],
        contents: &mut Vec<u8>,
    ) -> Vec<std::ops::Range<usize>> {
        let mut ranges = Vec::with_capacity(usize::from(rows));
        for row in self.grid().visible_rows().take(usize::from(rows)) {
            let start = contents.len();
            row.write_inline_contents(contents, width);
            contents.extend_from_slice(suffix);
            ranges.push(start..contents.len());
        }
        ranges
    }

    /// Returns the [`Cell`](crate::Cell) object at the given location in the
    /// terminal, if it exists.
    #[must_use]
    pub fn cell(&self, row: u16, col: u16) -> Option<&crate::Cell> {
        self.grid().visible_cell(crate::grid::Pos { row, col })
    }

    /// Writes the text contents of a visible row without allocating a row string.
    pub fn write_row_contents(
        &self,
        out: &mut String,
        row: u16,
        start: u16,
        width: u16,
    ) -> bool {
        let Some(row) = self.grid().visible_row(row) else {
            return false;
        };
        row.write_contents(out, start, width, false);
        true
    }


    /// Writes a visible row's contents without allocating cells when every
    /// cell has default styling. Missing rows are empty. Returns false when
    /// the row needs styled rendering.
    #[must_use]
    pub fn write_plain_row_contents_bytes(
        &self,
        row: u16,
        contents: &mut Vec<u8>,
        width: u16,
    ) -> bool {
        self.grid().visible_row(row).is_none_or(|row| {
            row.write_plain_contents_bytes(contents, width)
        })
    }

    /// Returns the byte length of a visible plain row without writing it.
    /// Missing rows are empty. Returns `None` when the row needs styled rendering.
    #[must_use]
    pub fn plain_row_contents_len(&self, row: u16, width: u16) -> Option<usize> {
        self.grid()
            .visible_row(row)
            .map_or(Some(0), |row| row.plain_contents_len(width))
    }

    /// Writes a compact styled ASCII visible row without expanding cells.
    /// Missing rows are empty. Returns false when the row needs general cell rendering.
    pub fn write_styled_plain_row_contents_bytes(
        &self,
        row: u16,
        contents: &mut Vec<u8>,
        width: u16,
    ) -> bool {
        self.grid().visible_row(row).is_none_or(|row| {
            row.write_styled_plain_contents_bytes(contents, width)
        })
    }

    /// Writes a general cell-backed visible row without collecting cell references.
    /// Missing rows are empty. Returns false for compact row representations.
    pub fn write_cells_row_contents_bytes(
        &self,
        row: u16,
        contents: &mut Vec<u8>,
        width: u16,
    ) -> bool {
        self.grid()
            .visible_row(row)
            .is_none_or(|row| row.write_cells_contents_bytes(contents, width))
    }

    /// Returns the cells in a visible row.
    #[must_use]
    pub fn row_cells(&self, row: u16) -> Option<impl Iterator<Item = &crate::Cell> + '_> {
        self.grid().visible_row(row).map(crate::row::Row::cells)
    }

    /// Writes the text contents of a retained scrollback row without allocating a row string.
    pub fn write_scrollback_row_contents(
        &self,
        out: &mut String,
        row: usize,
        start: u16,
        width: u16,
    ) -> bool {
        let Some(row) = self.grid().scrollback_row(row) else {
            return false;
        };
        row.as_row().write_contents(out, start, width, false);
        true
    }

    /// Returns the cells in a retained scrollback row, oldest first.
    #[must_use]
    pub fn scrollback_row_cells(
        &self,
        row: usize,
    ) -> Option<impl Iterator<Item = std::borrow::Cow<'_, crate::Cell>> + '_> {
        let row = self.grid().scrollback_row(row)?;
        let cells: Vec<std::borrow::Cow<'_, crate::Cell>> = match row {
            crate::scrollback::ScrollbackRowRef::Borrowed(row) => {
                row.cells().map(std::borrow::Cow::Borrowed).collect()
            }
            crate::scrollback::ScrollbackRowRef::Shared { block, index } => block[index]
                .cells()
                .cloned()
                .map(std::borrow::Cow::Owned)
                .collect(),
        };
        Some(cells.into_iter())
    }


    /// Iterates retained scrollback rows oldest first without re-scanning compressed runs.
    pub fn scrollback_row_views(&self) -> impl Iterator<Item = ScrollbackRow<'_>> + '_ {
        self.grid()
            .scrollback_row_iter()
            .map(|row| ScrollbackRow { row })
    }

    /// Iterates retained scrollback rows newest first without expanding unchanged prefixes.
    pub fn scrollback_row_views_rev(&self) -> impl Iterator<Item = ScrollbackRow<'_>> + '_ {
        self.grid()
            .scrollback_row_iter_rev()
            .map(|row| ScrollbackRow { row })
    }

    /// Returns whether a retained scrollback row soft-wraps to the next row.
    #[must_use]
    pub fn scrollback_row_wrapped(&self, row: usize) -> bool {
        self.grid()
            .scrollback_row(row)
            .is_some_and(|row| row.as_row().wrapped())
    }

    /// Returns whether the text in row `row` should wrap to the next line.
    #[must_use]
    pub fn row_wrapped(&self, row: u16) -> bool {
        self.grid()
            .visible_row(row)
            .is_some_and(crate::row::Row::wrapped)
    }

    /// Returns whether the alternate screen is currently in use.
    #[must_use]
    pub fn alternate_screen(&self) -> bool {
        self.mode(MODE_ALTERNATE_SCREEN)
    }

    /// Returns the active screen's scrolling region as zero-based
    /// `(top, bottom)` row bounds.
    #[must_use]
    pub fn scroll_region(&self) -> (u16, u16) {
        (self.grid().scroll_top(), self.grid().scroll_bottom())
    }

    /// Returns whether the active alternate screen was entered through the
    /// cursor-saving private mode 1049 rather than mode 47.
    #[must_use]
    pub fn alternate_screen_saves_cursor(&self) -> bool {
        self.mode(MODE_ALTERNATE_SAVE_CURSOR)
    }

    /// Returns a copy of the primary-screen state while the alternate screen
    /// is active.
    ///
    /// The primary grid keeps its own contents and cursor while the alternate
    /// screen is active. Drawing attributes are global terminal state rather
    /// than grid contents; when the alternate screen was entered through the
    /// common private mode 1049, the attributes to restore on exit are the
    /// saved primary attributes.
    #[must_use]
    pub fn primary_screen_state(&self) -> Option<Self> {
        if !self.alternate_screen() {
            return None;
        }
        let mut primary = Self {
            grid: self.grid.clone(),
            alternate_grid: None,
            attrs: self.attrs,
            saved_attrs: self.saved_attrs,
            alternate_saved_attrs: self.alternate_saved_attrs,
            sgr_stack: self.sgr_stack.clone(),
            modes: self.modes,
            mouse_protocol_mode: self.mouse_protocol_mode,
            mouse_protocol_encoding: self.mouse_protocol_encoding,
        };
        let saves_cursor = primary.alternate_screen_saves_cursor();
        primary.exit_alternate_grid();
        primary.clear_mode(MODE_ALTERNATE_SAVE_CURSOR);
        if saves_cursor {
            primary.attrs = primary.saved_attrs;
        }
        Some(primary)
    }

    /// Returns whether the terminal should be in application keypad mode.
    #[must_use]
    pub fn application_keypad(&self) -> bool {
        self.mode(MODE_APPLICATION_KEYPAD)
    }

    /// Returns whether the terminal should be in application cursor mode.
    #[must_use]
    pub fn application_cursor(&self) -> bool {
        self.mode(MODE_APPLICATION_CURSOR)
    }

    /// Returns whether origin mode is enabled.
    #[must_use]
    pub fn origin_mode(&self) -> bool {
        self.grid().origin_mode()
    }

    /// Returns whether the terminal should be in hide cursor mode.
    #[must_use]
    pub fn hide_cursor(&self) -> bool {
        self.mode(MODE_HIDE_CURSOR)
    }

    /// Returns whether the terminal should be in bracketed paste mode.
    #[must_use]
    pub fn bracketed_paste(&self) -> bool {
        self.mode(MODE_BRACKETED_PASTE)
    }

    /// Returns whether focus-in and focus-out events should be reported.
    #[must_use]
    pub fn focus_reporting(&self) -> bool {
        self.mode(MODE_FOCUS_REPORTING)
    }

    /// Returns whether printable output wraps at the right margin.
    #[must_use]
    pub fn autowrap(&self) -> bool {
        !self.mode(MODE_NO_AUTOWRAP)
    }

    /// Returns whether printable output inserts cells instead of replacing them.
    #[must_use]
    pub fn insert_mode(&self) -> bool {
        self.mode(MODE_INSERT)
    }

    /// Returns whether line-feed controls also return the cursor to column zero.
    #[must_use]
    pub fn newline_mode(&self) -> bool {
        self.mode(MODE_NEWLINE)
    }

    /// Returns the currently active [`MouseProtocolMode`].
    #[must_use]
    pub fn mouse_protocol_mode(&self) -> MouseProtocolMode {
        self.mouse_protocol_mode
    }

    /// Returns the currently active [`MouseProtocolEncoding`].
    #[must_use]
    pub fn mouse_protocol_encoding(&self) -> MouseProtocolEncoding {
        self.mouse_protocol_encoding
    }

    /// Returns the currently active foreground color.
    #[must_use]
    pub fn fgcolor(&self) -> crate::Color {
        self.attrs.fgcolor
    }

    /// Returns the currently active background color.
    #[must_use]
    pub fn bgcolor(&self) -> crate::Color {
        self.attrs.bgcolor
    }

    /// Returns whether newly drawn text should be rendered with the bold text
    /// attribute.
    #[must_use]
    pub fn bold(&self) -> bool {
        self.attrs.bold()
    }

    /// Returns whether newly drawn text should be rendered with the dim text
    /// attribute.
    #[must_use]
    pub fn dim(&self) -> bool {
        self.attrs.dim()
    }

    /// Returns whether newly drawn text should be rendered with the italic
    /// text attribute.
    #[must_use]
    pub fn italic(&self) -> bool {
        self.attrs.italic()
    }

    /// Returns whether newly drawn text should be rendered with the
    /// underlined text attribute.
    #[must_use]
    pub fn underline(&self) -> bool {
        self.attrs.underline()
    }

    /// Returns whether newly drawn text should be rendered with the inverse
    /// text attribute.
    #[must_use]
    pub fn inverse(&self) -> bool {
        self.attrs.inverse()
    }

    pub(crate) fn grid(&self) -> &crate::grid::Grid {
        if self.mode(MODE_ALTERNATE_SCREEN) {
            self.alternate_grid
                .as_deref()
                .expect("alternate grid is allocated while active")
        } else {
            &self.grid
        }
    }

    fn alternate_grid_mut(&mut self) -> &mut crate::grid::Grid {
        let size = self.grid.size();
        self.alternate_grid
            .get_or_insert_with(|| Box::new(crate::grid::Grid::new(size, 0)))
    }

    fn grid_mut(&mut self) -> &mut crate::grid::Grid {
        if self.mode(MODE_ALTERNATE_SCREEN) {
            self.alternate_grid_mut()
        } else {
            &mut self.grid
        }
    }

    fn enter_alternate_grid(&mut self) {
        self.grid_mut().set_scrollback(0);
        self.set_mode(MODE_ALTERNATE_SCREEN);
        self.alternate_grid_mut().allocate_rows();
    }

    fn exit_alternate_grid(&mut self) {
        self.clear_mode(MODE_ALTERNATE_SCREEN);
    }

    fn save_cursor(&mut self) {
        if self.mode(MODE_ALTERNATE_SCREEN) {
            self.alternate_grid_mut().save_cursor();
            self.alternate_saved_attrs = self.attrs;
        } else {
            self.grid.save_cursor();
            self.saved_attrs = self.attrs;
        }
    }

    fn restore_cursor(&mut self) {
        if self.mode(MODE_ALTERNATE_SCREEN) {
            self.alternate_grid_mut().restore_cursor();
            self.attrs = self.alternate_saved_attrs;
        } else {
            self.grid.restore_cursor();
            self.attrs = self.saved_attrs;
        }
    }

    fn set_mode(&mut self, mode: u16) {
        self.modes |= mode;
    }

    fn clear_mode(&mut self, mode: u16) {
        self.modes &= !mode;
    }

    fn mode(&self, mode: u16) -> bool {
        self.modes & mode != 0
    }

    fn set_mouse_mode(&mut self, mode: MouseProtocolMode) {
        self.mouse_protocol_mode = mode;
    }

    fn clear_mouse_mode(&mut self, mode: MouseProtocolMode) {
        if self.mouse_protocol_mode == mode {
            self.mouse_protocol_mode = MouseProtocolMode::default();
        }
    }

    fn set_mouse_encoding(&mut self, encoding: MouseProtocolEncoding) {
        self.mouse_protocol_encoding = encoding;
    }

    fn clear_mouse_encoding(&mut self, encoding: MouseProtocolEncoding) {
        if self.mouse_protocol_encoding == encoding {
            self.mouse_protocol_encoding = MouseProtocolEncoding::default();
        }
    }
}

impl Screen {
    pub(crate) fn text_ascii_batch(&mut self, bytes: &[u8]) {
        let insert_mode = self.insert_mode();
        if insert_mode {
            let pos = self.grid().pos();
            let split_wide = pos.col < self.grid().size().cols
                && self
                    .grid()
                    .drawing_cell(pos)
                    .is_some_and(|cell| cell.is_wide() || cell.is_wide_continuation());
            if split_wide {
                for &byte in bytes {
                    self.text(char::from(byte));
                }
                return;
            }
        }
        let attrs = self.attrs;
        let mut index = 0;
        while index < bytes.len() {
            let pos = self.grid().pos();
            let size = self.grid().size();
            if pos.col >= size.cols {
                if self.autowrap() {
                    let last_cell = self
                        .grid()
                        .drawing_cell(crate::grid::Pos {
                            row: pos.row,
                            col: size.cols - 1,
                        })
                        .unwrap();
                    let wrap =
                        last_cell.has_contents() || last_cell.is_wide_continuation();
                    self.grid_mut().col_wrap(1, wrap);
                } else {
                    self.grid_mut().col_set(size.cols - 1);
                }
                continue;
            }
            if !insert_mode
                && self.autowrap()
                && pos.col == 0
                && self
                    .grid_mut()
                    .write_scrolling_ascii_bulk(&bytes[index..], attrs)
            {
                return;
            }
            let autowrap = self.autowrap();
            let available = usize::from(size.cols - pos.col).min(bytes.len() - index);
            let written;
            {
                let grid = self.grid_mut();
                if insert_mode {
                    grid.insert_cells(available as u16);
                }
                let row = grid.drawing_row_mut(pos.row).unwrap();
                written = row.write_ascii_run(pos.col, &bytes[index..index + available], attrs);
                if written > 0 {
                    if autowrap {
                        grid.col_inc(written as u16);
                    } else {
                        grid.col_inc_clamp(written as u16);
                    }
                }
            }
            index += written;
            if written < available {
                self.text(bytes[index] as char);
                index += 1;
            }
        }
    }

    pub(crate) fn text(&mut self, c: char) {
        let size = self.grid().size();
        let attrs = self.attrs;

        let width = c.width();
        if width.is_none() && (u32::from(c)) < 256 {
            // don't even try to draw control characters
            return;
        }
        let width = width
            .unwrap_or(1)
            .try_into()
            // width() can only return 0, 1, or 2
            .unwrap();
        if width != 0 && self.grid().pos().col >= size.cols && !self.autowrap() {
            self.grid_mut().col_set(size.cols - 1);
        }
        let pos = self.grid().pos();
        if width > 1 && !self.autowrap() && pos.col > size.cols - width {
            return;
        }
        if width > size.cols {
            // A wide character cannot be represented in a narrower terminal:
            // there is no column available for its continuation cell.
            return;
        }

        if c.is_ascii() && c >= ' ' && c != '\x7f' && pos.col < size.cols {
            let autowrap = self.autowrap();
            let can_write_ascii = self
                .grid()
                .drawing_row(pos.row)
                .and_then(|row| row.get(pos.col))
                .is_some_and(|cell| !cell.is_wide() && !cell.is_wide_continuation());
            if can_write_ascii {
                if self.insert_mode() {
                    self.grid_mut().insert_cells(1);
                }
                let grid = self.grid_mut();
                let row = grid.drawing_row_mut(pos.row).unwrap();
                if row.write_ascii(pos.col, c as u8, attrs) {
                    if autowrap {
                        grid.col_inc(1);
                    } else {
                        grid.col_inc_clamp(1);
                    }
                    return;
                }
            }
        }

        // it doesn't make any sense to wrap if the last column in a row
        // didn't already have contents. don't try to handle the case where a
        // character wraps because there was only one column left in the
        // previous row - literally everything handles this case differently,
        // and this is tmux behavior (and also the simplest). i'm open to
        // reconsidering this behavior, but only with a really good reason
        // (xterm handles this by introducing the concept of triple width
        // cells, which i really don't want to do).
        let mut wrap = false;
        if pos.col > size.cols - width {
            let last_cell = self
                .grid()
                .drawing_cell(crate::grid::Pos {
                    row: pos.row,
                    col: size.cols - 1,
                })
                // pos.row is valid, since it comes directly from
                // self.grid().pos() which we assume to always have a valid
                // row value. size.cols - 1 is also always a valid column.
                .unwrap();
            if last_cell.has_contents() || last_cell.is_wide_continuation() {
                wrap = true;
            }
        }
        self.grid_mut().col_wrap(width, wrap);
        let pos = self.grid().pos();

        if c.is_ascii() && c >= ' ' && c != '\x7f' && width == 1 {
            let autowrap = self.autowrap();
            let can_write_ascii = self
                .grid()
                .drawing_row(pos.row)
                .and_then(|row| row.get(pos.col))
                .is_some_and(|cell| !cell.is_wide() && !cell.is_wide_continuation());
            if can_write_ascii {
                if self.insert_mode() {
                    self.grid_mut().insert_cells(1);
                }
                let grid = self.grid_mut();
                let row = grid.drawing_row_mut(pos.row).unwrap();
                if row.write_ascii(pos.col, c as u8, attrs) {
                    if autowrap {
                        grid.col_inc(1);
                    } else {
                        grid.col_inc_clamp(1);
                    }
                    return;
                }
            }
        }

        if width == 0 {
            let nowrap_margin = !self.autowrap() && pos.col == size.cols - 1;
            if pos.col > 0 || nowrap_margin {
                let mut col = if nowrap_margin { pos.col } else { pos.col - 1 };
                let wide_continuation = self
                    .grid()
                    .drawing_cell(crate::grid::Pos {
                        row: pos.row,
                        col,
                    })
                    .unwrap()
                    .is_wide_continuation();
                if wide_continuation {
                    col = col.saturating_sub(1);
                }
                let prev_cell = self
                    .grid_mut()
                    .drawing_cell_mut(crate::grid::Pos {
                        row: pos.row,
                        col,
                    })
                    .unwrap();
                prev_cell.append(c);
            } else if pos.row > 0 {
                let prev_row = self
                    .grid()
                    .drawing_row(pos.row - 1)
                    // pos.row is valid, since it comes directly from
                    // self.grid().pos() which we assume to always have a
                    // valid row value. pos.row - 1 is valid because we just
                    // checked for pos.row > 0.
                    .unwrap();
                if prev_row.wrapped() {
                    let mut prev_cell = self
                        .grid_mut()
                        .drawing_cell_mut(crate::grid::Pos {
                            row: pos.row - 1,
                            col: size.cols - 1,
                        })
                        // pos.row is valid, since it comes directly from
                        // self.grid().pos() which we assume to always have a
                        // valid row value. pos.row - 1 is valid because we
                        // just checked for pos.row > 0. col of size.cols - 1
                        // is always valid.
                        .unwrap();
                    if prev_cell.is_wide_continuation() {
                        prev_cell = self
                            .grid_mut()
                            .drawing_cell_mut(crate::grid::Pos {
                                row: pos.row - 1,
                                col: size.cols - 2,
                            })
                            // pos.row is valid, since it comes directly from
                            // self.grid().pos() which we assume to always
                            // have a valid row value. pos.row - 1 is valid
                            // because we just checked for pos.row > 0. col of
                            // size.cols - 2 is valid because the cell at
                            // size.cols - 1 is a wide continuation character,
                            // so it must have the first half of the wide
                            // character before it.
                            .unwrap();
                    }
                    prev_cell.append(c);
                }
            }
        } else {
            if self.insert_mode()
                && self
                    .grid()
                    .drawing_cell(pos)
                    .unwrap()
                    .is_wide_continuation()
            {
                let prev_cell = self
                    .grid_mut()
                    .drawing_cell_mut(crate::grid::Pos {
                        row: pos.row,
                        col: pos.col - 1,
                    })
                    .unwrap();
                prev_cell.clear(attrs);
                self.grid_mut()
                    .drawing_cell_mut(pos)
                    .unwrap()
                    .set_wide_continuation(false);
            }
            if self.insert_mode() {
                self.grid_mut().insert_cells(width);
            }
            if self
                .grid()
                .drawing_cell(pos)
                // pos.row is valid because we assume self.grid().pos() to
                // always have a valid row value. pos.col is valid because we
                // called col_wrap() immediately before this, which ensures
                // that self.grid().pos().col has a valid value.
                .unwrap()
                .is_wide_continuation()
            {
                let prev_cell = self
                    .grid_mut()
                    .drawing_cell_mut(crate::grid::Pos {
                        row: pos.row,
                        col: pos.col - 1,
                    })
                    // pos.row is valid because we assume self.grid().pos() to
                    // always have a valid row value. pos.col is valid because
                    // we called col_wrap() immediately before this, which
                    // ensures that self.grid().pos().col has a valid value.
                    // pos.col - 1 is valid because the cell at pos.col is a
                    // wide continuation character, so it must have the first
                    // half of the wide character before it.
                    .unwrap();
                prev_cell.clear(attrs);
            }

            if self
                .grid()
                .drawing_cell(pos)
                // pos.row is valid because we assume self.grid().pos() to
                // always have a valid row value. pos.col is valid because we
                // called col_wrap() immediately before this, which ensures
                // that self.grid().pos().col has a valid value.
                .unwrap()
                .is_wide()
            {
                let next_cell = self
                    .grid_mut()
                    .drawing_cell_mut(crate::grid::Pos {
                        row: pos.row,
                        col: pos.col + 1,
                    })
                    // pos.row is valid because we assume self.grid().pos() to
                    // always have a valid row value. pos.col is valid because
                    // we called col_wrap() immediately before this, which
                    // ensures that self.grid().pos().col has a valid value.
                    // pos.col + 1 is valid because the cell at pos.col is a
                    // wide character, so it must have the second half of the
                    // wide character after it.
                    .unwrap();
                next_cell.set(' ', attrs);
            }

            let cell = self
                .grid_mut()
                .drawing_cell_mut(pos)
                // pos.row is valid because we assume self.grid().pos() to
                // always have a valid row value. pos.col is valid because we
                // called col_wrap() immediately before this, which ensures
                // that self.grid().pos().col has a valid value.
                .unwrap();
            cell.set(c, attrs);
            if width == 1 && !self.autowrap() {
                self.grid_mut().col_inc_clamp(1);
            } else {
                self.grid_mut().col_inc(1);
            }
            if width > 1 {
                let pos = self.grid().pos();
                if self
                    .grid()
                    .drawing_cell(pos)
                    // pos.row is valid because we assume self.grid().pos() to
                    // always have a valid row value. pos.col is valid because
                    // we called col_wrap() earlier, which ensures that
                    // self.grid().pos().col has a valid value. this is true
                    // even though we just called col_inc, because this branch
                    // only happens if width > 1, and col_wrap takes width
                    // into account.
                    .unwrap()
                    .is_wide()
                {
                    let next_next_pos = crate::grid::Pos {
                        row: pos.row,
                        col: pos.col + 1,
                    };
                    let next_next_cell = self
                        .grid_mut()
                        .drawing_cell_mut(next_next_pos)
                        // pos.row is valid because we assume
                        // self.grid().pos() to always have a valid row value.
                        // pos.col is valid because we called col_wrap()
                        // earlier, which ensures that self.grid().pos().col
                        // has a valid value. this is true even though we just
                        // called col_inc, because this branch only happens if
                        // width > 1, and col_wrap takes width into account.
                        // pos.col + 1 is valid because the cell at pos.col is
                        // wide, and so it must have the second half of the
                        // wide character after it.
                        .unwrap();
                    next_next_cell.clear(attrs);
                    if next_next_pos.col == size.cols - 1 {
                        self.grid_mut()
                            .drawing_row_mut(pos.row)
                            // we assume self.grid().pos().row is always valid
                            .unwrap()
                            .wrap(false);
                    }
                }
                let next_cell = self
                    .grid_mut()
                    .drawing_cell_mut(pos)
                    // pos.row is valid because we assume self.grid().pos() to
                    // always have a valid row value. pos.col is valid because
                    // we called col_wrap() earlier, which ensures that
                    // self.grid().pos().col has a valid value. this is true
                    // even though we just called col_inc, because this branch
                    // only happens if width > 1, and col_wrap takes width
                    // into account.
                    .unwrap();
                next_cell.clear(crate::attrs::Attrs::default());
                next_cell.set_wide_continuation(true);
                if self.autowrap() {
                    self.grid_mut().col_inc(1);
                } else {
                    self.grid_mut().col_inc_clamp(1);
                }
            }
        }
    }

    // control codes

    pub(crate) fn bs(&mut self) {
        self.grid_mut().col_dec(1);
    }

    pub(crate) fn tab(&mut self) {
        self.grid_mut().col_tab();
    }

    pub(crate) fn lf(&mut self) {
        self.grid_mut().row_inc_scroll(1);
        if self.newline_mode() {
            self.grid_mut().col_set(0);
        }
    }

    pub(crate) fn vt(&mut self) {
        self.lf();
    }

    pub(crate) fn ff(&mut self) {
        self.lf();
    }

    pub(crate) fn cr(&mut self) {
        self.grid_mut().col_set(0);
    }

    // escape codes

    // ESC 7
    pub(crate) fn decsc(&mut self) {
        self.save_cursor();
    }

    // ESC 8
    pub(crate) fn decrc(&mut self) {
        self.restore_cursor();
    }

    // ESC =
    pub(crate) fn deckpam(&mut self) {
        self.set_mode(MODE_APPLICATION_KEYPAD);
    }

    // ESC >
    pub(crate) fn deckpnm(&mut self) {
        self.clear_mode(MODE_APPLICATION_KEYPAD);
    }

    // ESC M
    pub(crate) fn ri(&mut self) {
        self.grid_mut().row_dec_scroll(1);
    }

    // ESC # 8
    pub(crate) fn decaln(&mut self) {
        self.attrs = crate::attrs::Attrs::default();
        let size = self.grid.size();
        self.grid_mut().set_origin_mode(false);
        self.grid_mut().set_scroll_region(0, size.rows - 1);
        let attrs = self.attrs;
        for row_index in 0..size.rows {
            if let Some(row) = self.grid_mut().drawing_row_mut(row_index) {
                row.clear(attrs);
                for col in 0..size.cols {
                    if let Some(cell) = row.get_mut(col) {
                        cell.set_ascii(b'E', attrs);
                    }
                }
            }
        }
    }

    // CSI # { / CSI # p
    pub(crate) fn xtpushsgr(&mut self, params: &vte::Params) {
        let omitted = params.is_empty()
            || (params.len() == 1 && params.iter().next().is_some_and(|param| param == &[0]));
        let selected = if omitted {
            SGR_STACK_ALL
        } else {
            let mut selected = 0;
            for param in params.iter() {
                for value in param {
                    selected |= match value {
                        1 => SGR_STACK_BOLD,
                        2 => SGR_STACK_FAINT,
                        3 => SGR_STACK_ITALIC,
                        4 => SGR_STACK_UNDERLINE,
                        7 => SGR_STACK_INVERSE,
                        10 | 30 => SGR_STACK_FOREGROUND,
                        11 | 31 => SGR_STACK_BACKGROUND,
                        _ => 0,
                    };
                }
            }
            selected
        };
        let stack = self.sgr_stack.get_or_insert_with(Box::default);
        if stack.used < SGR_STACK_LIMIT {
            stack.entries.push(SavedSgrAttrs {
                attrs: self.attrs,
                selected,
            });
        }
        stack.used += 1;
    }

    // CSI # } / CSI # q
    pub(crate) fn xtpopsgr(&mut self) {
        let Some(stack) = self.sgr_stack.as_mut() else {
            return;
        };
        if stack.used == 0 {
            return;
        }
        let stored = stack.used <= SGR_STACK_LIMIT;
        stack.used -= 1;
        if !stored {
            return;
        }
        let Some(saved) = stack.entries.pop() else {
            return;
        };
        if saved.selected & SGR_STACK_BOLD != 0 {
            if saved.attrs.bold() {
                self.attrs.set_bold();
            } else if self.attrs.bold() {
                self.attrs.set_normal_intensity();
            }
        }
        if saved.selected & SGR_STACK_FAINT != 0 {
            if saved.attrs.dim() {
                self.attrs.set_dim();
            } else if self.attrs.dim() {
                self.attrs.set_normal_intensity();
            }
        }
        if saved.selected & SGR_STACK_ITALIC != 0 {
            self.attrs.set_italic(saved.attrs.italic());
        }
        if saved.selected & SGR_STACK_UNDERLINE != 0 {
            self.attrs.set_underline(saved.attrs.underline());
        }
        if saved.selected & SGR_STACK_INVERSE != 0 {
            self.attrs.set_inverse(saved.attrs.inverse());
        }
        if saved.selected & SGR_STACK_FOREGROUND != 0 {
            self.attrs.fgcolor = saved.attrs.fgcolor;
        }
        if saved.selected & SGR_STACK_BACKGROUND != 0 {
            self.attrs.bgcolor = saved.attrs.bgcolor;
        }
    }

    // OSC 8
    pub(crate) fn set_hyperlink(&mut self, uri: &[u8]) {
        self.attrs.set_hyperlink_uri(uri);
    }

    // ESC c
    pub(crate) fn ris(&mut self) {
        *self = Self::new(self.grid.size(), self.grid.scrollback_len());
    }

    // csi codes

    // CSI @
    pub(crate) fn ich(&mut self, count: u16) {
        self.grid_mut().insert_cells(count);
    }

    // CSI A
    pub(crate) fn cuu(&mut self, offset: u16) {
        self.grid_mut().row_dec_clamp(offset);
    }

    // CSI B
    pub(crate) fn cud(&mut self, offset: u16) {
        self.grid_mut().row_inc_clamp(offset);
    }

    // CSI C
    pub(crate) fn cuf(&mut self, offset: u16) {
        self.grid_mut().col_inc_clamp(offset);
    }

    // CSI D
    pub(crate) fn cub(&mut self, offset: u16) {
        self.grid_mut().col_dec(offset);
    }

    // CSI E
    pub(crate) fn cnl(&mut self, offset: u16) {
        self.grid_mut().col_set(0);
        self.grid_mut().row_inc_clamp(offset);
    }

    // CSI F
    pub(crate) fn cpl(&mut self, offset: u16) {
        self.grid_mut().col_set(0);
        self.grid_mut().row_dec_clamp(offset);
    }

    // CSI G
    pub(crate) fn cha(&mut self, col: u16) {
        self.grid_mut().col_set(col - 1);
    }

    // CSI H
    pub(crate) fn cup(&mut self, (row, col): (u16, u16)) {
        self.grid_mut().set_pos(crate::grid::Pos {
            row: row - 1,
            col: col - 1,
        });
    }

    // CSI J
    pub(crate) fn ed(
        &mut self,
        mode: u16,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        let attrs = self.attrs;
        match mode {
            0 => self.grid_mut().erase_all_forward(attrs),
            1 => self.grid_mut().erase_all_backward(attrs),
            2 => self.grid_mut().erase_all(attrs),
            _ => unhandled(self),
        }
    }

    // CSI ? J
    pub(crate) fn decsed(
        &mut self,
        mode: u16,
        unhandled: impl FnMut(&mut Self),
    ) {
        self.ed(mode, unhandled);
    }

    // CSI K
    pub(crate) fn el(
        &mut self,
        mode: u16,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        let attrs = self.attrs;
        match mode {
            0 => self.grid_mut().erase_row_forward(attrs),
            1 => self.grid_mut().erase_row_backward(attrs),
            2 => self.grid_mut().erase_row(attrs),
            _ => unhandled(self),
        }
    }

    // CSI ? K
    pub(crate) fn decsel(
        &mut self,
        mode: u16,
        unhandled: impl FnMut(&mut Self),
    ) {
        self.el(mode, unhandled);
    }

    // CSI L
    pub(crate) fn il(&mut self, count: u16) {
        self.grid_mut().insert_lines(count);
    }

    // CSI M
    pub(crate) fn dl(&mut self, count: u16) {
        self.grid_mut().delete_lines(count);
    }

    // CSI P
    pub(crate) fn dch(&mut self, count: u16) {
        self.grid_mut().delete_cells(count);
    }

    // CSI S
    pub(crate) fn su(&mut self, count: u16) {
        self.grid_mut().scroll_up(count);
    }

    // CSI T
    pub(crate) fn sd(&mut self, count: u16) {
        self.grid_mut().scroll_down(count);
    }

    // CSI X
    pub(crate) fn ech(&mut self, count: u16) {
        let attrs = self.attrs;
        self.grid_mut().erase_cells(count, attrs);
    }

    // CSI d
    pub(crate) fn vpa(&mut self, row: u16) {
        self.grid_mut().row_set(row - 1);
    }

    // CSI h
    pub(crate) fn sm(
        &mut self,
        params: &vte::Params,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        for param in params {
            match param {
                [4] => self.set_mode(MODE_INSERT),
                [20] => self.set_mode(MODE_NEWLINE),
                _ => unhandled(self),
            }
        }
    }

    // CSI l
    pub(crate) fn rm(
        &mut self,
        params: &vte::Params,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        for param in params {
            match param {
                [4] => self.clear_mode(MODE_INSERT),
                [20] => self.clear_mode(MODE_NEWLINE),
                _ => unhandled(self),
            }
        }
    }

    // CSI ? h
    pub(crate) fn decset(
        &mut self,
        params: &vte::Params,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        for param in params {
            match param {
                [1] => self.set_mode(MODE_APPLICATION_CURSOR),
                [6] => self.grid_mut().set_origin_mode(true),
                [7] => self.clear_mode(MODE_NO_AUTOWRAP),
                [9] => self.set_mouse_mode(MouseProtocolMode::Press),
                [25] => self.clear_mode(MODE_HIDE_CURSOR),
                [47] => {
                    self.clear_mode(MODE_ALTERNATE_SAVE_CURSOR);
                    self.enter_alternate_grid();
                }
                [1000] => {
                    self.set_mouse_mode(MouseProtocolMode::PressRelease);
                }
                [1002] => {
                    self.set_mouse_mode(MouseProtocolMode::ButtonMotion);
                }
                [1003] => self.set_mouse_mode(MouseProtocolMode::AnyMotion),
                [1004] => self.set_mode(MODE_FOCUS_REPORTING),
                [1005] => {
                    self.set_mouse_encoding(MouseProtocolEncoding::Utf8);
                }
                [1006] => {
                    self.set_mouse_encoding(MouseProtocolEncoding::Sgr);
                }
                [1049] => {
                    self.set_mode(MODE_ALTERNATE_SAVE_CURSOR);
                    self.decsc();
                    self.alternate_grid_mut().clear();
                    self.enter_alternate_grid();
                }
                [2004] => self.set_mode(MODE_BRACKETED_PASTE),
                _ => unhandled(self),
            }
        }
    }

    // CSI ? l
    pub(crate) fn decrst(
        &mut self,
        params: &vte::Params,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        for param in params {
            match param {
                [1] => self.clear_mode(MODE_APPLICATION_CURSOR),
                [6] => self.grid_mut().set_origin_mode(false),
                [7] => self.set_mode(MODE_NO_AUTOWRAP),
                [9] => self.clear_mouse_mode(MouseProtocolMode::Press),
                [25] => self.set_mode(MODE_HIDE_CURSOR),
                [47] => {
                    self.exit_alternate_grid();
                    self.clear_mode(MODE_ALTERNATE_SAVE_CURSOR);
                }
                [1000] => {
                    self.clear_mouse_mode(MouseProtocolMode::PressRelease);
                }
                [1002] => {
                    self.clear_mouse_mode(MouseProtocolMode::ButtonMotion);
                }
                [1003] => {
                    self.clear_mouse_mode(MouseProtocolMode::AnyMotion);
                }
                [1004] => self.clear_mode(MODE_FOCUS_REPORTING),
                [1005] => {
                    self.clear_mouse_encoding(MouseProtocolEncoding::Utf8);
                }
                [1006] => {
                    self.clear_mouse_encoding(MouseProtocolEncoding::Sgr);
                }
                [1049] => {
                    self.exit_alternate_grid();
                    self.clear_mode(MODE_ALTERNATE_SAVE_CURSOR);
                    self.decrc();
                }
                [2004] => self.clear_mode(MODE_BRACKETED_PASTE),
                _ => unhandled(self),
            }
        }
    }

    // CSI m
    pub(crate) fn sgr(
        &mut self,
        params: &vte::Params,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        // XXX really i want to just be able to pass in a default Params
        // instance with a 0 in it, but vte doesn't allow creating new Params
        // instances
        if params.is_empty() {
            self.attrs = crate::attrs::Attrs::default();
            return;
        }

        let mut iter = params.iter();

        macro_rules! next_param {
            () => {
                match iter.next() {
                    Some(n) => n,
                    _ => return,
                }
            };
        }

        macro_rules! to_u8 {
            ($n:expr) => {
                if let Some(n) = u16_to_u8($n) {
                    n
                } else {
                    return;
                }
            };
        }

        macro_rules! next_param_u8 {
            () => {
                if let &[n] = next_param!() {
                    to_u8!(n)
                } else {
                    return;
                }
            };
        }

        loop {
            match next_param!() {
                [0] => self.attrs.reset_preserve_hyperlink(),
                [1] => self.attrs.set_bold(),
                [2] => self.attrs.set_dim(),
                [3] => self.attrs.set_italic(true),
                [4] => self.attrs.set_underline(true),
                [5 | 6] => self.attrs.set_blink(true),
                [7] => self.attrs.set_inverse(true),
                [8] => self.attrs.set_conceal(true),
                [9] => self.attrs.set_strikethrough(true),
                [22] => self.attrs.set_normal_intensity(),
                [23] => self.attrs.set_italic(false),
                [24] => self.attrs.set_underline(false),
                [25] => self.attrs.set_blink(false),
                [27] => self.attrs.set_inverse(false),
                [28] => self.attrs.set_conceal(false),
                [29] => self.attrs.set_strikethrough(false),
                [n] if (30..=37).contains(n) => {
                    self.attrs.fgcolor = crate::Color::Idx(to_u8!(*n) - 30);
                }
                [38, 2, r, g, b] => {
                    self.attrs.fgcolor =
                        crate::Color::Rgb(to_u8!(*r), to_u8!(*g), to_u8!(*b));
                }
                [38, 5, i] => {
                    self.attrs.fgcolor = crate::Color::Idx(to_u8!(*i));
                }
                [38] => match next_param!() {
                    [2] => {
                        let r = next_param_u8!();
                        let g = next_param_u8!();
                        let b = next_param_u8!();
                        self.attrs.fgcolor = crate::Color::Rgb(r, g, b);
                    }
                    [5] => {
                        self.attrs.fgcolor =
                            crate::Color::Idx(next_param_u8!());
                    }
                    _ => {
                        unhandled(self);
                        return;
                    }
                },
                [39] => {
                    self.attrs.fgcolor = crate::Color::Default;
                }
                [n] if (40..=47).contains(n) => {
                    self.attrs.bgcolor = crate::Color::Idx(to_u8!(*n) - 40);
                }
                [48, 2, r, g, b] => {
                    self.attrs.bgcolor =
                        crate::Color::Rgb(to_u8!(*r), to_u8!(*g), to_u8!(*b));
                }
                [48, 5, i] => {
                    self.attrs.bgcolor = crate::Color::Idx(to_u8!(*i));
                }
                [48] => match next_param!() {
                    [2] => {
                        let r = next_param_u8!();
                        let g = next_param_u8!();
                        let b = next_param_u8!();
                        self.attrs.bgcolor = crate::Color::Rgb(r, g, b);
                    }
                    [5] => {
                        self.attrs.bgcolor =
                            crate::Color::Idx(next_param_u8!());
                    }
                    _ => {
                        unhandled(self);
                        return;
                    }
                },
                [49] => {
                    self.attrs.bgcolor = crate::Color::Default;
                }
                [n] if (90..=97).contains(n) => {
                    self.attrs.fgcolor = crate::Color::Idx(to_u8!(*n) - 82);
                }
                [n] if (100..=107).contains(n) => {
                    self.attrs.bgcolor = crate::Color::Idx(to_u8!(*n) - 92);
                }
                _ => unhandled(self),
            }
        }
    }

    fn rectangle(&mut self, values: [u16; 4], fill: Option<char>) {
        let size = self.grid.size();
        let row_offset = if self.grid.origin_mode() { self.grid.scroll_top() } else { 0 };
        let max_row = if self.grid.origin_mode() { self.grid.scroll_bottom() + 1 } else { size.rows };
        let clamp_row = |value: u16, default: u16| {
            let value = if value == 0 { default } else { value };
            value.saturating_add(row_offset).clamp(1, max_row) - 1
        };
        let clamp_col = |value: u16, default: u16| {
            let value = if value == 0 { default } else { value };
            value.clamp(1, size.cols) - 1
        };
        let top = clamp_row(values[0], 1);
        let left = clamp_col(values[1], 1);
        let bottom = clamp_row(values[2], size.rows);
        let right = clamp_col(values[3], size.cols);
        if top <= bottom && left <= right {
            let attrs = self.attrs;
            self.grid_mut().fill_rectangle(top, left, bottom, right, fill, attrs);
        }
    }

    // CSI Pt ; Pl ; Pb ; Pr $ z
    pub(crate) fn decera(&mut self, params: &vte::Params) {
        let mut values = [0_u16; 4];
        for (index, value) in values.iter_mut().enumerate() {
            if let Some(param) = params.iter().nth(index).and_then(|param| param.first()) {
                *value = *param;
            }
        }
        self.rectangle(values, None);
    }

    // CSI Pc ; Pt ; Pl ; Pb ; Pr $ x
    pub(crate) fn decfra(&mut self, params: &vte::Params) {
        let code = params.iter().next().and_then(|param| param.first()).copied().unwrap_or(32);
        let fill = if code == 0 { ' ' } else { char::from_u32(u32::from(code)).unwrap_or(' ') };
        if fill.is_control() || !matches!(unicode_width::UnicodeWidthChar::width(fill), Some(1 | 2)) {
            return;
        }
        let mut values = [0_u16; 4];
        for (index, value) in values.iter_mut().enumerate() {
            if let Some(param) = params.iter().nth(index + 1).and_then(|param| param.first()) {
                *value = *param;
            }
        }
        self.rectangle(values, Some(fill));
    }

    // CSI r
    pub(crate) fn decstbm(&mut self, (top, bottom): (u16, u16)) {
        self.grid_mut().set_scroll_region(top - 1, bottom - 1);
    }
}

fn u16_to_u8(i: u16) -> Option<u8> {
    if i > u16::from(u8::MAX) {
        None
    } else {
        // safe because we just ensured that the value fits in a u8
        Some(i.try_into().unwrap())
    }
}
