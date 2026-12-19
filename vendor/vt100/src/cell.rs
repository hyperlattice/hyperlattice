use unicode_width::UnicodeWidthChar as _;

const INLINE_CONTENT_BYTES: usize = 4;
// chosen to preserve the maximum inline content length accepted before this representation change
const CONTENT_BYTES: usize = 22;

const IS_WIDE: u8 = 0b1000_0000;
const IS_WIDE_CONTINUATION: u8 = 0b0100_0000;
const LEN_BITS: u8 = 0b0001_1111;

/// Represents a single terminal cell.
#[derive(Clone, Debug, Eq)]
pub struct Cell {
    attrs: crate::attrs::Attrs,
    contents: [u8; INLINE_CONTENT_BYTES],
    len: u8,
    overflow: Option<Box<[u8; CONTENT_BYTES]>>,
}
const _: () = assert!(std::mem::size_of::<Cell>() == 24);

impl PartialEq<Self> for Cell {
    fn eq(&self, other: &Self) -> bool {
        if self.len != other.len {
            return false;
        }
        if self.attrs != other.attrs {
            return false;
        }
        self.bytes() == other.bytes()
    }
}

impl Cell {
    pub(crate) const fn empty() -> Self {
        Self {
            attrs: crate::attrs::Attrs::empty(),
            contents: [0; INLINE_CONTENT_BYTES],
            len: 0,
            overflow: None,
        }
    }

    pub(crate) fn new() -> Self {
        Self::empty()
    }

    pub(crate) fn from_parts(
        attrs: crate::attrs::Attrs,
        bytes: &[u8],
        wide: bool,
        wide_continuation: bool,
    ) -> Self {
        let len = bytes.len().min(CONTENT_BYTES);
        let mut cell = Self {
            attrs,
            contents: [0; INLINE_CONTENT_BYTES],
            len: u8::try_from(len).unwrap(),
            overflow: None,
        };
        if len <= INLINE_CONTENT_BYTES {
            cell.contents[..len].copy_from_slice(&bytes[..len]);
        } else {
            let mut overflow = Box::new([0; CONTENT_BYTES]);
            overflow[..len].copy_from_slice(&bytes[..len]);
            cell.overflow = Some(overflow);
        }
        cell.set_wide(wide);
        cell.set_wide_continuation(wide_continuation);
        cell
    }

    fn len(&self) -> usize {
        usize::from(self.len & LEN_BITS)
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        if let Some(overflow) = &self.overflow {
            &overflow[..self.len()]
        } else {
            &self.contents[..self.len()]
        }
    }

    fn overflow_bytes(&mut self) -> &mut [u8; CONTENT_BYTES] {
        if self.overflow.is_none() {
            let mut overflow = Box::new([0; CONTENT_BYTES]);
            let len = self.len().min(INLINE_CONTENT_BYTES);
            overflow[..len].copy_from_slice(&self.contents[..len]);
            self.overflow = Some(overflow);
        }
        self.overflow.as_mut().unwrap()
    }

    pub(crate) fn set(&mut self, c: char, a: crate::attrs::Attrs) {
        self.len = 0;
        self.overflow = None;
        self.append_char(0, c);
        // strings in this context should always be an arbitrary character
        // followed by zero or more zero-width characters, so we should only
        // have to look at the first character
        self.set_wide(c.width().unwrap_or(1) > 1);
        self.attrs = a;
    }

    pub(crate) fn set_ascii(&mut self, c: u8, a: crate::attrs::Attrs) {
        self.contents[0] = c;
        self.len = 1;
        self.attrs = a;
        if self.overflow.is_some() {
            self.overflow = None;
        }
    }

    pub(crate) fn set_plain_ascii(&mut self, c: u8, a: crate::attrs::Attrs) {
        debug_assert!(self.is_plain());
        self.contents[0] = c;
        self.len = 1;
        self.attrs = a;
    }

    pub(crate) fn clear_plain(&mut self, attrs: crate::attrs::Attrs) {
        debug_assert!(self.is_plain());
        self.len = 0;
        self.attrs = attrs;
    }

    pub(crate) fn is_plain(&self) -> bool {
        self.overflow.is_none() && self.len & (IS_WIDE | IS_WIDE_CONTINUATION) == 0
    }

    pub(crate) fn ascii_with_attrs(&self) -> Option<(u8, crate::attrs::Attrs)> {
        if !self.is_plain() {
            return None;
        }
        if self.len() == 0 {
            return Some((0, self.attrs));
        }
        if self.len() == 1 && (0x20..0x7f).contains(&self.contents[0]) {
            Some((self.contents[0], self.attrs))
        } else {
            None
        }
    }

    pub(crate) fn compressible_ascii(&self) -> Option<u8> {
        let (byte, attrs) = self.ascii_with_attrs()?;
        (attrs == crate::attrs::Attrs::default()).then_some(byte)
    }

    pub(crate) fn append(&mut self, c: char) {
        let len = self.len();
        if len >= CONTENT_BYTES - 4 {
            return;
        }
        if len == 0 {
            self.contents[0] = b' ';
            self.len += 1;
        }

        // we already checked that we have space for another codepoint
        self.append_char(self.len(), c);
    }

    // Writes bytes representing c at start
    // Requires caller to verify start <= CODEPOINTS_IN_CELL * 4
    fn append_char(&mut self, start: usize, c: char) {
        let len = c.len_utf8();
        if self.overflow.is_none() && start + len <= INLINE_CONTENT_BYTES {
            c.encode_utf8(&mut self.contents[start..]);
        } else {
            c.encode_utf8(&mut self.overflow_bytes()[start..]);
        }
        self.len += u8::try_from(len).unwrap();
    }

    pub(crate) fn clear(&mut self, attrs: crate::attrs::Attrs) {
        self.len = 0;
        self.attrs = attrs;
        if self.overflow.is_some() {
            self.overflow = None;
        }
    }

    /// Returns the text contents of the cell.
    ///
    /// Can include multiple unicode characters if combining characters are
    /// used, but will contain at most one character with a non-zero character
    /// width.
    // Since contents has been constructed by appending chars encoded as UTF-8 it will be valid UTF-8
    #[allow(clippy::missing_panics_doc)]
    #[must_use]
    pub fn contents(&self) -> &str {
        std::str::from_utf8(self.bytes()).unwrap()
    }

    /// Returns whether the cell contains any text data.
    #[must_use]
    pub fn has_contents(&self) -> bool {
        self.len() > 0
    }

    /// Returns whether the text data in the cell represents a wide character.
    #[must_use]
    pub fn is_wide(&self) -> bool {
        self.len & IS_WIDE != 0
    }

    /// Returns whether the cell contains the second half of a wide character
    /// (in other words, whether the previous cell in the row contains a wide
    /// character)
    #[must_use]
    pub fn is_wide_continuation(&self) -> bool {
        self.len & IS_WIDE_CONTINUATION != 0
    }

    fn set_wide(&mut self, wide: bool) {
        if wide {
            self.len |= IS_WIDE;
        } else {
            self.len &= !IS_WIDE;
        }
    }

    pub(crate) fn set_wide_continuation(&mut self, wide: bool) {
        if wide {
            self.len |= IS_WIDE_CONTINUATION;
        } else {
            self.len &= !IS_WIDE_CONTINUATION;
        }
    }

    pub(crate) fn attrs(&self) -> &crate::attrs::Attrs {
        &self.attrs
    }

    /// Returns the foreground color of the cell.
    #[must_use]
    pub fn fgcolor(&self) -> crate::Color {
        self.attrs.fgcolor
    }

    /// Returns the background color of the cell.
    #[must_use]
    pub fn bgcolor(&self) -> crate::Color {
        self.attrs.bgcolor
    }

    /// Returns whether the cell should be rendered with the bold text
    /// attribute.
    #[must_use]
    pub fn bold(&self) -> bool {
        self.attrs.bold()
    }

    /// Returns whether the cell should be rendered with the dim text
    /// attribute.
    #[must_use]
    pub fn dim(&self) -> bool {
        self.attrs.dim()
    }

    /// Returns whether the cell should be rendered with the italic text
    /// attribute.
    #[must_use]
    pub fn italic(&self) -> bool {
        self.attrs.italic()
    }

    /// Returns whether the cell should be rendered with the underlined text
    /// attribute.
    #[must_use]
    pub fn underline(&self) -> bool {
        self.attrs.underline()
    }

    /// Returns whether the cell should be rendered with the inverse text
    /// attribute.
    #[must_use]
    pub fn inverse(&self) -> bool {
        self.attrs.inverse()
    }

    /// Returns whether the cell should be rendered with the blink text
    /// attribute.
    #[must_use]
    pub fn blink(&self) -> bool {
        self.attrs.blink()
    }

    /// Returns whether the cell should be concealed.
    #[must_use]
    pub fn conceal(&self) -> bool {
        self.attrs.conceal()
    }

    /// Returns whether the cell should be rendered with strikethrough text.
    #[must_use]
    pub fn strikethrough(&self) -> bool {
        self.attrs.strikethrough()
    }

    /// Returns the hyperlink target attached to the cell.
    #[must_use]
    pub fn hyperlink(&self) -> Option<&'static str> {
        self.attrs.hyperlink()
    }
}
