#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn printable_ascii_scan_avx2(bytes: &[u8], mut index: usize) -> usize {
    use core::arch::x86_64::{
        _mm256_cmpgt_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_or_si256,
        _mm256_set1_epi8, _mm256_xor_si256,
    };
    unsafe {
        let sign_bit = _mm256_set1_epi8(-128);
        let lower = _mm256_set1_epi8(0x20_u8.wrapping_sub(0x80) as i8);
        let upper = _mm256_set1_epi8(0x7e_u8.wrapping_sub(0x80) as i8);
        while index + 32 <= bytes.len() {
            let input = _mm256_loadu_si256(bytes.as_ptr().add(index).cast());
            let shifted = _mm256_xor_si256(input, sign_bit);
            let below = _mm256_cmpgt_epi8(lower, shifted);
            let above = _mm256_cmpgt_epi8(shifted, upper);
            if _mm256_movemask_epi8(_mm256_or_si256(below, above)) != 0 {
                break;
            }
            index += 32;
        }
    }
    index
}


#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn printable_ascii_scan_neon(bytes: &[u8], mut index: usize) -> usize {
    use core::arch::aarch64::{
        vdupq_n_u8, vgetq_lane_u64, vld1q_u8, vcgtq_u8, vcltq_u8, vorrq_u8,
        vreinterpretq_u64_u8,
    };
    unsafe {
        let lower = vdupq_n_u8(0x20);
        let upper = vdupq_n_u8(0x7e);
        while index + 16 <= bytes.len() {
            let input = vld1q_u8(bytes.as_ptr().add(index).cast());
            let below = vcltq_u8(input, lower);
            let above = vcgtq_u8(input, upper);
            let invalid = vorrq_u8(below, above);
            let invalid_bits = vreinterpretq_u64_u8(invalid);
            if vgetq_lane_u64::<0>(invalid_bits) | vgetq_lane_u64::<1>(invalid_bits) != 0 {
                break;
            }
            index += 16;
        }
    }
    index
}

fn printable_ascii_len(bytes: &[u8]) -> usize {
    const ONES: u64 = u64::MAX / 0xff;
    const HIGHS: u64 = ONES * 0x80;
    const SPACES: u64 = ONES * 0x20;
    let mut index = 0;
    // Probe the first bytes with the cheaper scalar-sized loop. Short
    // control-separated input stays on this path, while long printable output
    // promotes to wider vector scans below.
    while index + 8 <= bytes.len() && index < 32 {
        let word = u64::from_ne_bytes(bytes[index..index + 8].try_into().unwrap());
        let below_space = word.wrapping_sub(SPACES) & !word & HIGHS;
        let above_tilde = (word.wrapping_add(ONES) | word) & HIGHS;
        if (below_space | above_tilde) != 0 {
            break;
        }
        index += 8;
    }
    #[cfg(target_arch = "aarch64")]
    if index == 32 {
        // SAFETY: NEON is part of the aarch64 baseline, and the helper only
        // reads in-bounds 16-byte blocks before returning the new index.
        index = unsafe { printable_ascii_scan_neon(bytes, index) };
    }
    #[cfg(target_arch = "x86_64")]
    if index == 32 {
        use core::arch::x86_64::{
            _mm_cmpgt_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8,
            _mm_xor_si128,
        };
        // SSE2 is part of the x86_64 baseline. Bytes are shifted into signed
        // order with XOR 0x80 so two signed comparisons exactly select the
        // printable ASCII range 0x20..=0x7e.
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 support was detected above, and the helper only
            // reads in-bounds 32-byte blocks before returning the new index.
            index = unsafe { printable_ascii_scan_avx2(bytes, index) };
        } else {
            unsafe {
                let sign_bit = _mm_set1_epi8(-128);
                let lower = _mm_set1_epi8(0x20_u8.wrapping_sub(0x80) as i8);
                let upper = _mm_set1_epi8(0x7e_u8.wrapping_sub(0x80) as i8);
                while index + 16 <= bytes.len() {
                    let input = _mm_loadu_si128(bytes.as_ptr().add(index).cast());
                    let shifted = _mm_xor_si128(input, sign_bit);
                    let below = _mm_cmpgt_epi8(lower, shifted);
                    let above = _mm_cmpgt_epi8(shifted, upper);
                    if _mm_movemask_epi8(_mm_or_si128(below, above)) != 0 {
                        break;
                    }
                    index += 16;
                }
            }
        }
    }
    while index + 8 <= bytes.len() {
        let word = u64::from_ne_bytes(bytes[index..index + 8].try_into().unwrap());
        // Standard packed-byte range tests: nonzero high bits here mean a
        // byte is below 0x20 or above 0x7e. Falls back to the exact scalar
        // loop so chunking never changes where the printable prefix ends.
        let below_space = word.wrapping_sub(SPACES) & !word & HIGHS;
        let above_tilde = (word.wrapping_add(ONES) | word) & HIGHS;
        if (below_space | above_tilde) != 0 {
            break;
        }
        index += 8;
    }
    while index < bytes.len() && (0x20..0x7f).contains(&bytes[index]) {
        index += 1;
    }
    index
}

/// A parser for terminal output which produces an in-memory representation of
/// the terminal contents.
pub struct Parser<CB: crate::callbacks::Callbacks = ()> {
    parser: vte::Parser,
    screen: crate::perform::WrappedScreen<CB>,
}

impl Parser {
    /// Creates a new terminal parser of the given size and with the given
    /// amount of scrollback.
    #[must_use]
    pub fn new(rows: u16, cols: u16, scrollback_len: usize) -> Self {
        Self {
            parser: vte::Parser::new(),
            screen: crate::perform::WrappedScreen::new(
                rows,
                cols,
                scrollback_len,
            ),
        }
    }
}

impl<CB: crate::callbacks::Callbacks> Parser<CB> {
    /// Creates a new terminal parser of the given size and with the given
    /// amount of scrollback. Terminal events will be reported via method
    /// calls on the provided [`Callbacks`](crate::callbacks::Callbacks)
    /// implementation.
    pub fn new_with_callbacks(
        rows: u16,
        cols: u16,
        scrollback_len: usize,
        callbacks: CB,
    ) -> Self {
        Self {
            parser: vte::Parser::new(),
            screen: crate::perform::WrappedScreen::new_with_callbacks(
                rows,
                cols,
                scrollback_len,
                callbacks,
            ),
        }
    }

    /// Processes the contents of the given byte string, and updates the
    /// in-memory terminal state.
    pub fn process(&mut self, bytes: &[u8]) {
        let mut remaining = bytes;
        if self.parser.can_fast_path_ground() {
            let printable = printable_ascii_len(bytes);
            if printable >= 256 {
                self.screen.flush_printable();
                self.screen.screen.text_ascii_batch(&bytes[..printable]);
                remaining = &bytes[printable..];
            }
        }
        self.parser.advance(&mut self.screen, remaining);
        self.screen.flush_printable();
    }

    /// Returns a reference to a [`Screen`](crate::Screen) object containing
    /// the terminal state.
    #[must_use]
    pub fn screen(&self) -> &crate::Screen {
        &self.screen.screen
    }

    /// Returns a mutable reference to a [`Screen`](crate::Screen) object
    /// containing the terminal state.
    #[must_use]
    pub fn screen_mut(&mut self) -> &mut crate::Screen {
        &mut self.screen.screen
    }

    /// Returns a reference to the [`Callbacks`](crate::callbacks::Callbacks)
    /// state object passed into the constructor.
    pub fn callbacks(&self) -> &CB {
        &self.screen.callbacks
    }

    /// Returns a mutable reference to the
    /// [`Callbacks`](crate::callbacks::Callbacks) state object passed into
    /// the constructor.
    pub fn callbacks_mut(&mut self) -> &mut CB {
        &mut self.screen.callbacks
    }
}

impl Default for Parser {
    /// Returns a parser with dimensions 80x24 and no scrollback.
    fn default() -> Self {
        Self::new(24, 80, 0)
    }
}

impl std::io::Write for Parser {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.process(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::printable_ascii_len;

    #[test]
    fn shrinking_rows_archives_top_rows_and_keeps_bottom_rows() {
        let mut parser = crate::Parser::new(3, 20, 10);
        parser.process(b"one\r\ntwo\r\nthree");
        parser.screen_mut().set_size(2, 20);

        let scrollback = parser
            .screen()
            .scrollback_rows_detailed(0, 20)
            .map(|(row, _)| row)
            .collect::<Vec<_>>();
        assert_eq!(scrollback, vec!["one"]);
        let visible = parser
            .screen()
            .rows_detailed(0, 20)
            .map(|(row, _)| row)
            .collect::<Vec<_>>();
        assert_eq!(visible, vec!["two", "three"]);
    }

    #[test]
    fn scrollback_generation_counts_archived_rows_through_eviction() {
        let mut parser = crate::Parser::new(3, 20, 4);
        for line in 0..20 {
            parser.process(format!("line {line}\r\n").as_bytes());
        }
        assert_eq!(parser.screen().scrollback_rows(), 4);
        let generation = parser.screen().scrollback_generation();
        assert!(generation > 4);

        parser.process(b"another\r\n");
        assert_eq!(parser.screen().scrollback_rows(), 4);
        assert_eq!(parser.screen().scrollback_generation(), generation + 1);
    }

    #[test]
    fn printable_ascii_len_matches_exact_ascii_boundaries() {
        for len in [0, 1, 7, 8, 15, 16, 31, 32, 33, 63, 64, 255] {
            assert_eq!(printable_ascii_len(&vec![b'a'; len]), len);
        }
        assert_eq!(printable_ascii_len(&[b' '; 96]), 96);
        assert_eq!(printable_ascii_len(&[b'~'; 96]), 96);

        for invalid in [0, 0x1f, 0x7f, 0x80, 0xff] {
            for position in [0, 1, 7, 8, 15, 16, 31, 32, 33, 63, 64, 95] {
                let mut input = vec![b'a'; 96];
                input[position] = invalid;
                assert_eq!(
                    printable_ascii_len(&input),
                    position,
                    "byte {invalid:#x} at position {position}"
                );
            }
        }
    }
}
