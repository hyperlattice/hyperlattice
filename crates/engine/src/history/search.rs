use super::{FileFingerprint, Found, MAX_HISTORY_LINE_BYTES, Source, claude, codex, cursor, devin};
use chrono::{DateTime, Utc};
use hl_core::{
    AgentEvent, HistorySearchHit, SessionId, ToolContent, fold_search_text,
    original_span_for_folded_match,
};
use memchr::memmem::Finder;
use rayon::prelude::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::LazyLock;
use xxhash_rust::xxh3::Xxh3;
use zstd::stream::raw::Operation;

static CODEX_MARKER: LazyLock<Finder<'static>> =
    LazyLock::new(|| Finder::new(b"\"response_item\""));
static CLAUDE_USER_MARKER: LazyLock<Finder<'static>> = LazyLock::new(|| Finder::new(b"\"user\""));
static CLAUDE_ASSISTANT_MARKER: LazyLock<Finder<'static>> =
    LazyLock::new(|| Finder::new(b"\"assistant\""));

thread_local! {
    static COMPRESSED_BLOCK_DECODER: RefCell<zstd::stream::raw::Decoder<'static>> =
        RefCell::new(zstd::stream::raw::Decoder::new().expect("compressed history decoder"));
    static COMPRESSED_BLOCK_COMPRESSOR: RefCell<zstd::bulk::Compressor<'static>> = RefCell::new({
        let mut compressor =
            zstd::bulk::Compressor::new(1).expect("compressed history compressor");
        compressor
            .set_parameter(zstd::zstd_safe::CParameter::WindowLog(COMPRESSED_BLOCK_SIZE.trailing_zeros()))
            .expect("compressed history window");
        compressor
    });
}

const PARALLEL_SEARCH_BYTES: usize = 1024 * 1024;
const SNIPPET_CONTEXT: usize = 48;

pub type SearchHit = HistorySearchHit;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RefreshStats {
    pub unchanged: usize,
    pub appended: usize,
    pub rebuilt: usize,
    pub removed: usize,
    pub bytes_read: u64,
}

#[derive(Default)]
pub struct SearchIndex {
    docs: HashMap<SessionId, Doc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Revision {
    File {
        fingerprint: FileFingerprint,
        offset: u64,
        prefix_hash: u128,
    },
    Activity(DateTime<Utc>),
    Missing,
}

const COMPRESSED_BLOCK_SIZE: usize = 32 * 1024;
const COMPRESSION_THRESHOLD: usize = 256 * 1024;
const INCREMENTAL_COMPRESSION_THRESHOLD: usize = 8 * 1024;
const FILE_COMPRESSION_THRESHOLD: u64 = 128 * 1024;
const BLOOM_WORDS: usize = 32;
const BLOOM_BITS: usize = BLOOM_WORDS * 64;

const fn ascii_lowercase_table() -> [u8; 256] {
    let mut table = [0_u8; 256];
    let mut index = 0;
    while index < 256 {
        table[index] = if index >= b'A' as usize && index <= b'Z' as usize {
            index as u8 + 32
        } else {
            index as u8
        };
        index += 1;
    }
    table
}

const fn ascii_presence_table() -> [u128; 256] {
    let mut table = [0_u128; 256];
    let mut index = 0;
    while index < 256 {
        let lower = if index >= b'A' as usize && index <= b'Z' as usize {
            index + 32
        } else {
            index
        };
        table[index] = if lower < 128 { 1_u128 << lower } else { 0 };
        index += 1;
    }
    table
}

static ASCII_LOWER: [u8; 256] = ascii_lowercase_table();
static ASCII_PRESENT_BIT: [u128; 256] = ascii_presence_table();

fn trigram_key(bytes: &[u8]) -> u32 {
    u32::from(bytes[0].to_ascii_lowercase()) << 16
        | u32::from(bytes[1].to_ascii_lowercase()) << 8
        | u32::from(bytes[2].to_ascii_lowercase())
}

fn bloom_positions(key: u32) -> [usize; 3] {
    let x = u64::from(key);
    let a = x.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32;
    let b = (x ^ 0xbf58_476d_1ce4_e5b9).wrapping_mul(0x94d0_49bb_1331_11eb) >> 32;
    let c = (x ^ 0x2545_f491_4f6c_dd1d).wrapping_mul(0xff51_afd7_ed55_8ccd) >> 32;
    [
        (a as usize) & (BLOOM_BITS - 1),
        (b as usize) & (BLOOM_BITS - 1),
        (c as usize) & (BLOOM_BITS - 1),
    ]
}

fn bloom_insert(bloom: &mut [u64; BLOOM_WORDS], key: u32) {
    for bit in bloom_positions(key) {
        bloom[bit / 64] |= 1_u64 << (bit % 64);
    }
}

fn bloom_maybe(bloom: &[u64; BLOOM_WORDS], key: u32) -> bool {
    bloom_positions(key)
        .into_iter()
        .all(|bit| bloom[bit / 64] & (1_u64 << (bit % 64)) != 0)
}

fn bloom_insert_bytes(bloom: &mut [u64; BLOOM_WORDS], bytes: &[u8]) -> [u64; 4] {
    debug_assert!(bytes.is_ascii());
    let mut present = 0_u128;
    if bytes.len() < 64 {
        for raw in bytes {
            present |= 1_u128 << raw.to_ascii_lowercase();
        }
        for window in bytes.windows(3) {
            bloom_insert(bloom, trigram_key(window));
        }
        return [present as u64, (present >> 64) as u64, 0, 0];
    }

    if bytes.len() < 1024 {
        bloom_insert_trigrams::<512>(bloom, bytes, &mut present);
    } else {
        bloom_insert_trigrams::<4096>(bloom, bytes, &mut present);
    }
    [present as u64, (present >> 64) as u64, 0, 0]
}

fn bloom_insert_trigrams<const SEEN_ENTRIES: usize>(
    bloom: &mut [u64; BLOOM_WORDS],
    bytes: &[u8],
    present: &mut u128,
) {
    let mut seen = [u32::MAX; SEEN_ENTRIES];
    let mut trigram = 0_u32;
    for (index, raw) in bytes.iter().enumerate() {
        let byte = ASCII_LOWER[usize::from(*raw)];
        *present |= ASCII_PRESENT_BIT[usize::from(*raw)];
        trigram = (trigram << 8 | u32::from(byte)) & 0x00ff_ffff;
        if index < 2 {
            continue;
        }
        let key = trigram;
        let slot = (key ^ key >> 12) as usize & (seen.len() - 1);
        let entry = &mut seen[slot];
        if *entry != key {
            *entry = key;
            bloom_insert(bloom, key);
        }
    }
}

fn ascii_bytes_present(parts: [&[u8]; 3]) -> [u64; 4] {
    let mut present = 0_u128;
    for part in parts {
        for raw in part {
            present |= ASCII_PRESENT_BIT[usize::from(*raw)];
        }
    }
    [present as u64, (present >> 64) as u64, 0, 0]
}

fn byte_maybe(bitmap: &[u64; 4], byte: u8) -> bool {
    let byte = usize::from(byte.to_ascii_lowercase());
    bitmap[byte / 64] & (1_u64 << (byte % 64)) != 0
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CompressedBlock {
    compressed: Vec<u8>,
    len: usize,
}

const COMPRESSED_BLOOM_GROUP_SIZE: usize = 4;

fn compressed_block_bytes(bytes: &[u8]) -> Vec<u8> {
    COMPRESSED_BLOCK_COMPRESSOR.with(|cell| {
        let mut compressor = cell.borrow_mut();
        let mut compressed = Vec::with_capacity(zstd::compress_bound(bytes.len()));
        compressor
            .compress_to_buffer(bytes, &mut compressed)
            .expect("compress history block");
        compressed.shrink_to_fit();
        compressed
    })
}

fn compressed_block_bloom(bytes: &[u8], previous_end: &[u8]) -> ([u64; BLOOM_WORDS], [u64; 4]) {
    let mut bloom = [0_u64; BLOOM_WORDS];
    let bytes_present = bloom_insert_bytes(&mut bloom, bytes);
    if !previous_end.is_empty() && !bytes.is_empty() {
        let mut boundary = Vec::with_capacity(previous_end.len() + bytes.len().min(2));
        boundary.extend_from_slice(previous_end);
        boundary.extend_from_slice(&bytes[..bytes.len().min(2)]);
        bloom_insert_bytes(&mut bloom, &boundary);
    }
    (bloom, bytes_present)
}

fn compressed_block(original: &str) -> CompressedBlock {
    let bytes = original.as_bytes();
    CompressedBlock {
        compressed: compressed_block_bytes(bytes),
        len: bytes.len(),
    }
}

fn decompress(block: &CompressedBlock) -> Vec<u8> {
    zstd::bulk::decompress(&block.compressed, COMPRESSED_BLOCK_SIZE)
        .expect("compressed history block")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct AsciiText {
    blocks: Vec<CompressedBlock>,
    block_blooms: Vec<[u64; BLOOM_WORDS]>,
    starts: Vec<usize>,
    original_tail: String,
    len: usize,
    compressed_end: [u8; 2],
    compressed_end_len: usize,
    compressed_bytes_present: [u64; 4],
    // Includes up to two boundary bytes, so absence is exact but presence is conservative.
    tail_byte_filter: [u64; 4],
    bloom: [u64; BLOOM_WORDS],
}

impl AsciiText {
    fn bloom_group_mut(&mut self, block_index: usize) -> &mut [u64; BLOOM_WORDS] {
        let group = block_index / COMPRESSED_BLOOM_GROUP_SIZE;
        if self.block_blooms.len() <= group {
            self.block_blooms.resize(group + 1, [0_u64; BLOOM_WORDS]);
        }
        &mut self.block_blooms[group]
    }

    fn trailing_end(&self) -> ([u8; 2], usize) {
        let tail = self.original_tail.as_bytes();
        if tail.len() >= 2 {
            let mut end = [0; 2];
            end.copy_from_slice(&tail[tail.len() - 2..]);
            (end, 2)
        } else if let [byte] = tail {
            if self.compressed_end_len == 0 {
                ([*byte, 0], 1)
            } else {
                ([self.compressed_end[self.compressed_end_len - 1], *byte], 2)
            }
        } else {
            (self.compressed_end, self.compressed_end_len)
        }
    }

    fn append_raw(&mut self, text: &str) {
        self.append_raw_with_suffix(text, "");
    }

    fn append_line(&mut self, text: &str) {
        self.append_raw_with_suffix(text, "\n");
    }

    fn append_raw_with_suffix(&mut self, text: &str, suffix: &str) {
        debug_assert!(text.is_ascii());
        debug_assert!(suffix.is_ascii());
        let (prior_end, prior_end_len) = self.trailing_end();
        self.len += text.len() + suffix.len();
        self.original_tail.push_str(text);
        self.original_tail.push_str(suffix);
        if self.original_tail.len() >= COMPRESSED_BLOCK_SIZE {
            let tail = std::mem::take(&mut self.original_tail);
            let compressed_len = tail.len() / COMPRESSED_BLOCK_SIZE * COMPRESSED_BLOCK_SIZE;
            for chunk in tail.as_bytes()[..compressed_len]
                .as_chunks::<COMPRESSED_BLOCK_SIZE>()
                .0
            {
                self.push_block(std::str::from_utf8(chunk).expect("ascii history block"));
            }
            self.original_tail = tail[compressed_len..].to_owned();
            let added_bytes = ascii_bytes_present([
                &self.compressed_end[..self.compressed_end_len],
                self.original_tail.as_bytes(),
                b"",
            ]);
            self.tail_byte_filter = [0; 4];
            for (target, source) in self.tail_byte_filter.iter_mut().zip(added_bytes) {
                *target |= source;
            }
        } else {
            let added_bytes = ascii_bytes_present([
                &prior_end[..prior_end_len],
                text.as_bytes(),
                suffix.as_bytes(),
            ]);
            for (target, source) in self.tail_byte_filter.iter_mut().zip(added_bytes) {
                *target |= source;
            }
        }
    }

    fn push_block(&mut self, block: &str) {
        if block.is_empty() {
            return;
        }
        let previous_end = self.compressed_end;
        let previous_end_len = self.compressed_end_len;
        let bytes = block.as_bytes();
        let compressed = compressed_block(block);
        let (block_bloom, block_bytes) =
            compressed_block_bloom(bytes, &previous_end[..previous_end_len]);
        for (target, source) in self.compressed_bytes_present.iter_mut().zip(block_bytes) {
            *target |= source;
        }
        let start = self
            .starts
            .last()
            .zip(self.blocks.last())
            .map_or(0, |(start, block)| start + block.len);
        for (target, source) in self.bloom.iter_mut().zip(block_bloom) {
            *target |= source;
        }
        let block_index = self.blocks.len();
        for (target, source) in self
            .bloom_group_mut(block_index)
            .iter_mut()
            .zip(block_bloom)
        {
            *target |= source;
        }
        self.starts.push(start);
        self.blocks.push(compressed);
        self.compressed_end = [0; 2];
        if bytes.len() >= 2 {
            self.compressed_end_len = 2;
            self.compressed_end
                .copy_from_slice(&bytes[bytes.len() - 2..]);
        } else if let [byte] = bytes {
            if previous_end_len == 0 {
                self.compressed_end_len = 1;
                self.compressed_end[0] = *byte;
            } else {
                self.compressed_end_len = 2;
                self.compressed_end = [previous_end[previous_end_len - 1], *byte];
            }
        } else {
            self.compressed_end_len = 0;
        }
    }

    fn compact(&mut self) {
        if !self.original_tail.is_empty() {
            let tail = std::mem::take(&mut self.original_tail);
            self.tail_byte_filter = [0; 4];
            self.push_block(&tail);
        }
    }

    fn append_compressed(&mut self, source: AsciiText) {
        if self.len == 0 {
            *self = source;
            return;
        }
        self.compact();
        if source.blocks.is_empty() {
            self.append_raw(&source.original_tail);
            return;
        }
        let source_compressed_len = source.compressed_len();
        for (target, source_bits) in self
            .compressed_bytes_present
            .iter_mut()
            .zip(source.compressed_bytes_present)
        {
            *target |= source_bits;
        }
        for (target, source_bits) in self.bloom.iter_mut().zip(source.bloom) {
            *target |= source_bits;
        }
        let target_block_base = self.blocks.len();
        let first = decompress(&source.blocks[0]);
        if !first.is_empty() && self.compressed_end_len > 0 {
            let mut boundary = Vec::with_capacity(self.compressed_end_len + first.len().min(2));
            boundary.extend_from_slice(&self.compressed_end[..self.compressed_end_len]);
            boundary.extend_from_slice(&first[..first.len().min(2)]);
            bloom_insert_bytes(self.bloom_group_mut(target_block_base), &boundary);
            bloom_insert_bytes(&mut self.bloom, &boundary);
            if first.len() == 1 && source.blocks.len() > 1 {
                let second = decompress(&source.blocks[1]);
                if let Some(&next) = second.first() {
                    let boundary = [
                        self.compressed_end[self.compressed_end_len - 1],
                        first[0],
                        next,
                    ];
                    bloom_insert_bytes(self.bloom_group_mut(target_block_base + 1), &boundary);
                    bloom_insert_bytes(&mut self.bloom, &boundary);
                }
            }
        }
        let source_block_count = source.blocks.len();
        for (source_group, bits) in source.block_blooms.iter().enumerate() {
            let source_start = source_group * COMPRESSED_BLOOM_GROUP_SIZE;
            if source_start >= source_block_count {
                break;
            }
            let source_end =
                (source_start + COMPRESSED_BLOOM_GROUP_SIZE).min(source_block_count) - 1;
            let first_target = target_block_base + source_start;
            let last_target = target_block_base + source_end;
            for target_group in first_target / COMPRESSED_BLOOM_GROUP_SIZE
                ..=last_target / COMPRESSED_BLOOM_GROUP_SIZE
            {
                if self.block_blooms.len() <= target_group {
                    self.block_blooms
                        .resize(target_group + 1, [0_u64; BLOOM_WORDS]);
                }
                for (target, source) in self.block_blooms[target_group].iter_mut().zip(bits.iter())
                {
                    *target |= *source;
                }
            }
        }
        let base = self.compressed_len();
        for (start, block) in source.starts.into_iter().zip(source.blocks) {
            self.starts.push(base + start);
            self.blocks.push(block);
        }
        self.len += source_compressed_len;
        if source.compressed_end_len == 1 && self.compressed_end_len > 0 {
            self.compressed_end = [
                self.compressed_end[self.compressed_end_len - 1],
                source.compressed_end[0],
            ];
            self.compressed_end_len = 2;
        } else {
            self.compressed_end = source.compressed_end;
            self.compressed_end_len = source.compressed_end_len;
        }
        self.append_raw(&source.original_tail);
    }

    fn compressed_len(&self) -> usize {
        self.starts
            .last()
            .zip(self.blocks.last())
            .map_or(0, |(start, block)| start + block.len)
    }

    fn materialize(&self) -> String {
        let mut bytes = Vec::with_capacity(self.len);
        for block in &self.blocks {
            bytes.extend_from_slice(&decompress(block));
        }
        bytes.extend_from_slice(self.original_tail.as_bytes());
        String::from_utf8(bytes).expect("ascii history block")
    }

    fn group_bloom_maybe(&self, block_index: usize, key: u32) -> bool {
        self.block_blooms
            .get(block_index / COMPRESSED_BLOOM_GROUP_SIZE)
            .is_none_or(|bloom| bloom_maybe(bloom, key))
    }

    fn needle_can_match(&self, block_index: usize, needle: &[u8]) -> bool {
        match needle.len() {
            0 => true,
            1 | 2 => true,
            _ => self.group_bloom_maybe(block_index, trigram_key(&needle[..3])),
        }
    }

    fn needle_part_can_match(&self, block_index: usize, needle: &[u8]) -> bool {
        match needle.len() {
            0 => true,
            1 | 2 => true,
            _ => needle
                .windows(3)
                .any(|window| self.group_bloom_maybe(block_index, trigram_key(window))),
        }
    }

    fn tail_has_trigram(&self, key: u32) -> bool {
        let tail = self.original_tail.as_bytes();
        if tail.windows(3).any(|window| trigram_key(window) == key) {
            return true;
        }
        if self.compressed_end_len == 0 || tail.is_empty() {
            return false;
        }
        let mut boundary = [0_u8; 4];
        let mut len = 0;
        for byte in self
            .compressed_end
            .iter()
            .take(self.compressed_end_len)
            .chain(tail.iter().take(2))
        {
            boundary[len] = *byte;
            len += 1;
        }
        boundary[..len]
            .windows(3)
            .any(|window| trigram_key(window) == key)
    }

    fn document_can_match(&self, needle: &[u8]) -> bool {
        if needle.is_empty() {
            return true;
        }
        let rarest = needle
            .iter()
            .max_by_key(|byte| ascii_frequency_class(**byte))
            .copied()
            .unwrap_or_default();
        let rarest = rarest.to_ascii_lowercase();
        if !byte_maybe(&self.compressed_bytes_present, rarest)
            && !byte_maybe(&self.tail_byte_filter, rarest)
        {
            return false;
        }
        match needle.len() {
            1 => true,
            2 => true,
            _ => needle.windows(3).all(|window| {
                let key = trigram_key(window);
                bloom_maybe(&self.bloom, key)
                    || (!self.original_tail.is_empty()
                        && window
                            .iter()
                            .all(|byte| byte_maybe(&self.tail_byte_filter, *byte))
                        && self.tail_has_trigram(key))
            }),
        }
    }

    #[cfg(test)]
    fn find_needle(&self, needle: &str, finder: &Finder<'_>, len: usize) -> Option<(usize, usize)> {
        let mut cache = AsciiScanCache::default();
        self.find_needle_from_with_cache(
            needle,
            finder,
            AsciiNeedle::new(needle),
            len,
            0,
            &mut cache,
        )
    }

    fn find_needle_from_with_cache(
        &self,
        needle: &str,
        finder: &Finder<'_>,
        ascii: AsciiNeedle,
        len: usize,
        from: usize,
        cache: &mut AsciiScanCache,
    ) -> Option<(usize, usize)> {
        if len == 0 || from >= self.len || len > self.len - from {
            return None;
        }
        let needle_bytes = needle.as_bytes();
        if !self.document_can_match(needle_bytes) {
            return None;
        }
        let mut needed = vec![false; self.blocks.len()];
        let mut has_candidate = false;
        for index in 0..self.blocks.len() {
            if !self.needle_can_match(index, needle_bytes) {
                continue;
            }
            needed[index] = true;
            has_candidate = true;
            let boundary_start = self.starts[index].saturating_sub(2);
            for previous in (0..index).rev() {
                let end = self.starts[previous] + self.blocks[previous].len;
                if end <= boundary_start {
                    break;
                }
                needed[previous] = true;
            }
            let prefix_len = needle_bytes.len().min(3);
            let mut continuation = needle_bytes.len() - prefix_len;
            for (next, needed_block) in needed.iter_mut().enumerate().skip(index + 1) {
                if continuation == 0 {
                    break;
                }
                let next_block = &self.blocks[next];
                if next_block.len >= 3 && !self.needle_part_can_match(next, needle_bytes) {
                    break;
                }
                *needed_block = true;
                continuation = continuation.saturating_sub(next_block.len);
            }
        }
        if !self.original_tail.is_empty() {
            let boundary_start = self.compressed_len().saturating_sub(2);
            for previous in (0..self.blocks.len()).rev() {
                let end = self.starts[previous] + self.blocks[previous].len;
                if end <= boundary_start {
                    break;
                }
                needed[previous] = true;
            }
        } else if !has_candidate {
            return None;
        }

        let mut carry = Vec::new();
        for (index, block) in self.blocks.iter().enumerate() {
            let position = self.starts[index];
            let block_end = position + block.len;
            if block_end <= from {
                continue;
            }
            if !needed[index] {
                carry.clear();
                continue;
            }
            let skip = from.saturating_sub(position).min(block.len);
            if let Some(found) = scan_compressed_block(
                self as *const Self as usize,
                index,
                block,
                position,
                skip,
                needle,
                finder,
                ascii,
                len,
                &mut carry,
                cache,
            ) {
                return Some(found);
            }
        }
        let position = self.compressed_len();
        let skip = from.saturating_sub(position).min(self.original_tail.len());
        find_ascii_streaming(
            &self.original_tail.as_bytes()[skip..],
            position + skip,
            needle,
            finder,
            ascii,
            len,
            &mut carry,
        )
    }

    fn validate_phrase(
        &self,
        start: usize,
        first_end: usize,
        rest: &[String],
        cache: &AsciiScanCache,
    ) -> Option<usize> {
        if cache.owner == Some(self as *const Self as usize) {
            let block_start = self.starts[cache.block_index];
            if start >= block_start {
                let byte_at = |position: usize| {
                    position
                        .checked_sub(block_start)
                        .and_then(|offset| cache.bytes.get(offset))
                        .copied()
                };
                let mut missing = false;
                let mut byte_or_missing = |position: usize| {
                    let byte = byte_at(position);
                    missing |= byte.is_none();
                    byte
                };
                let mut validate = || {
                    if start > 0
                        && byte_or_missing(start - 1)
                            .is_some_and(|byte| ascii_word_byte(Some(byte)))
                    {
                        return None;
                    }
                    let mut position = first_end;
                    if byte_or_missing(position).is_some_and(|byte| ascii_word_byte(Some(byte))) {
                        return None;
                    }
                    let mut end = first_end;
                    for word in rest {
                        loop {
                            let byte = byte_or_missing(position)?;
                            if ascii_word_byte(Some(byte)) {
                                break;
                            }
                            position += 1;
                            end += 1;
                        }
                        for expected in word.as_bytes() {
                            let byte = byte_or_missing(position)?;
                            if byte.to_ascii_lowercase() != *expected {
                                return None;
                            }
                            position += 1;
                            end += 1;
                        }
                        if byte_or_missing(position).is_some_and(|byte| ascii_word_byte(Some(byte)))
                        {
                            return None;
                        }
                    }
                    Some(end)
                };
                let validated = validate();
                if !missing {
                    return validated;
                }
            }
        }
        let mut cursor = AsciiByteCursor::new(self);
        if start > 0 {
            cursor.seek(start - 1);
            if ascii_word_byte(cursor.next_byte()) {
                return None;
            }
        }
        cursor.seek(first_end);
        if ascii_word_byte(cursor.peek_byte()) {
            return None;
        }
        let mut end = first_end;
        for word in rest {
            loop {
                let byte = cursor.peek_byte()?;
                if ascii_word_byte(Some(byte)) {
                    break;
                }
                cursor.next_byte();
                end += 1;
            }
            for expected in word.as_bytes() {
                if cursor.next_byte()?.to_ascii_lowercase() != *expected {
                    return None;
                }
                end += 1;
            }
            if ascii_word_byte(cursor.peek_byte()) {
                return None;
            }
        }
        Some(end)
    }

    #[cfg(test)]
    fn find_phrase(
        &self,
        first: &str,
        first_finder: &Finder<'_>,
        first_len: usize,
        rest: &[String],
    ) -> Option<(usize, usize)> {
        let mut cache = AsciiScanCache::default();
        self.find_phrase_with_cache(
            first,
            first_finder,
            first_len,
            AsciiNeedle::new(first),
            rest,
            &mut cache,
        )
    }

    fn find_phrase_with_cache(
        &self,
        first: &str,
        first_finder: &Finder<'_>,
        first_len: usize,
        first_ascii: AsciiNeedle,
        rest: &[String],
        cache: &mut AsciiScanCache,
    ) -> Option<(usize, usize)> {
        let mut search_from = 0;
        while let Some((start, first_end)) = self.find_needle_from_with_cache(
            first,
            first_finder,
            first_ascii,
            first_len,
            search_from,
            cache,
        ) {
            if let Some(end) = self.validate_phrase(start, first_end, rest, cache) {
                return Some((start, end));
            }
            search_from = start + first_len.max(1);
        }
        None
    }

    fn original_window(&self, at: usize, end: usize) -> (String, usize) {
        let wanted_start = at.saturating_sub(SNIPPET_CONTEXT + 1);
        let wanted_end = (end + SNIPPET_CONTEXT + 1).min(self.len);
        let mut block_start = self.blocks.len();
        let mut block_end = 0;
        for (index, block) in self.blocks.iter().enumerate() {
            let start = self.starts[index];
            let stop = start + block.len;
            if stop > wanted_start && block_start == self.blocks.len() {
                block_start = index;
            }
            if start < wanted_end {
                block_end = index + 1;
            }
            if stop >= wanted_end && block_start != self.blocks.len() {
                break;
            }
        }
        let mut bytes = Vec::new();
        let mut global_start = self.len;
        if block_start < self.blocks.len() {
            global_start = self.starts[block_start];
            for block in &self.blocks[block_start..block_end] {
                bytes.extend_from_slice(&decompress(block));
            }
        }
        let compressed_len = self.compressed_len();
        if wanted_end > compressed_len {
            if block_start == self.blocks.len() {
                global_start = compressed_len;
            }
            bytes.extend_from_slice(self.original_tail.as_bytes());
        }
        let text = String::from_utf8(bytes).expect("ascii original block");
        (text, global_start)
    }

    fn cached_snippet_at(&self, at: usize, end: usize, cache: &AsciiScanCache) -> Option<String> {
        if cache.owner != Some(self as *const Self as usize) {
            return None;
        }
        let block_start = *self.starts.get(cache.block_index)?;
        let at_offset = at.checked_sub(block_start)?;
        let end_offset = end.checked_sub(block_start)?;
        if end_offset > cache.bytes.len() || at_offset > end_offset {
            return None;
        }
        memchr::memchr(b'\n', &cache.bytes[end_offset..])?;
        if block_start > 0 && memchr::memrchr(b'\n', &cache.bytes[..at_offset]).is_none() {
            return None;
        }
        let original = ascii_text(&cache.bytes);
        Some(make_snippet(
            original,
            at_offset,
            end_offset.saturating_sub(at_offset),
        ))
    }

    fn snippet_at(&self, at: usize, end: usize) -> String {
        let (original, global_start) = self.original_window(at, end);
        let at = at.saturating_sub(global_start).min(original.len());
        let end = end.saturating_sub(global_start).min(original.len());
        make_snippet(&original, at, end.saturating_sub(at))
    }
}

struct AsciiByteCursor<'a> {
    text: &'a AsciiText,
    position: usize,
    block_index: Option<usize>,
    block: Vec<u8>,
}

impl<'a> AsciiByteCursor<'a> {
    fn new(text: &'a AsciiText) -> Self {
        Self {
            text,
            position: 0,
            block_index: None,
            block: Vec::new(),
        }
    }

    fn seek(&mut self, position: usize) {
        self.position = position;
    }

    fn peek_byte(&mut self) -> Option<u8> {
        if self.position >= self.text.len {
            return None;
        }
        let compressed_len = self.text.compressed_len();
        if self.position >= compressed_len {
            return self
                .text
                .original_tail
                .as_bytes()
                .get(self.position - compressed_len)
                .copied();
        }
        let index = self
            .text
            .starts
            .partition_point(|start| *start <= self.position)
            .saturating_sub(1);
        if self.block_index != Some(index) {
            self.block = decompress(&self.text.blocks[index]);
            self.block_index = Some(index);
        }
        self.block
            .get(self.position - self.text.starts[index])
            .copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let byte = self.peek_byte()?;
        self.position += 1;
        Some(byte)
    }
}

#[derive(Default)]
struct AsciiScanCache {
    owner: Option<usize>,
    block_index: usize,
    bytes: Vec<u8>,
    complete: bool,
    decoder_position: usize,
    decoder_compressed_position: usize,
    decoder_active: bool,
}

impl AsciiScanCache {
    fn matches(&self, owner: usize, block_index: usize) -> bool {
        self.owner == Some(owner) && self.block_index == block_index && !self.bytes.is_empty()
    }

    fn reset(&mut self, owner: usize, block_index: usize) {
        self.owner = Some(owner);
        self.block_index = block_index;
        self.bytes.clear();
        self.complete = false;
        self.decoder_position = 0;
        self.decoder_compressed_position = 0;
        self.decoder_active = false;
    }
}

fn ascii_text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).expect("ascii history block")
}

fn find_ascii_streaming(
    bytes: &[u8],
    position: usize,
    needle: &str,
    finder: &Finder<'_>,
    ascii: AsciiNeedle,
    len: usize,
    carry: &mut Vec<u8>,
) -> Option<(usize, usize)> {
    if !bytes.is_empty() && !carry.is_empty() {
        let mut boundary = Vec::with_capacity(carry.len() + (len - 1).min(bytes.len()));
        boundary.extend_from_slice(carry);
        boundary.extend_from_slice(&bytes[..(len - 1).min(bytes.len())]);
        if let Some(at) = find_ascii_case_insensitive(ascii_text(&boundary), needle, finder, ascii)
            && at < carry.len()
        {
            let at = position - carry.len() + at;
            return Some((at, at + len));
        }
    }
    if let Some(at) = find_ascii_case_insensitive(ascii_text(bytes), needle, finder, ascii) {
        return Some((position + at, position + at + len));
    }
    if len > 1 {
        carry.extend_from_slice(bytes);
        if carry.len() > len - 1 {
            let remove = carry.len() - (len - 1);
            carry.drain(..remove);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn scan_compressed_block(
    owner: usize,
    index: usize,
    block: &CompressedBlock,
    position: usize,
    skip: usize,
    needle: &str,
    finder: &Finder<'_>,
    ascii: AsciiNeedle,
    len: usize,
    carry: &mut Vec<u8>,
    cache: &mut AsciiScanCache,
) -> Option<(usize, usize)> {
    let cache_matches = cache.matches(owner, index);
    let mut tracking = cache_matches;
    let mut effective_skip = skip;
    if cache_matches {
        if skip < cache.bytes.len() {
            if let Some(found) = find_ascii_streaming(
                &cache.bytes[skip..],
                position + skip,
                needle,
                finder,
                ascii,
                len,
                carry,
            ) {
                return Some(found);
            }
            if cache.complete {
                return None;
            }
        } else if cache.complete {
            return None;
        }
        effective_skip = effective_skip.max(cache.bytes.len());
        if skip >= cache.bytes.len() {
            carry.clear();
        }
    } else if skip == 0 {
        cache.reset(owner, index);
        tracking = true;
    }

    COMPRESSED_BLOCK_DECODER.with(|cell| {
        let mut decoder = cell.borrow_mut();
        let continuity = tracking
            && cache.decoder_active
            && cache.decoder_position == cache.bytes.len()
            && cache.decoder_compressed_position <= block.compressed.len();
        let mut plaintext_position = if continuity {
            cache.decoder_position
        } else {
            0
        };
        let mut compressed_position = if continuity {
            cache.decoder_compressed_position
        } else {
            0
        };
        if !continuity {
            decoder.reinit().expect("compressed history decoder");
        }
        let mut buffer = [0_u8; 8 * 1024];
        let mut remaining_skip = effective_skip.saturating_sub(plaintext_position);
        let mut found = None;
        let mut newline_after_hit = false;
        while plaintext_position < block.len {
            let input = if compressed_position < block.compressed.len() {
                &block.compressed[compressed_position..]
            } else {
                &[]
            };
            let status = decoder
                .run_on_buffers(input, &mut buffer)
                .expect("compressed history block");
            compressed_position += status.bytes_read;
            let read = status.bytes_written;
            if read == 0 {
                if compressed_position >= block.compressed.len() {
                    break;
                }
                continue;
            }
            let chunk_position = plaintext_position;
            plaintext_position += read;
            if tracking && plaintext_position > cache.bytes.len() {
                let start = cache.bytes.len().saturating_sub(chunk_position).min(read);
                cache.bytes.extend_from_slice(&buffer[start..read]);
            }
            if remaining_skip >= read {
                remaining_skip -= read;
                continue;
            }
            let start = remaining_skip;
            remaining_skip = 0;
            if found.is_none()
                && let Some(hit) = find_ascii_streaming(
                    &buffer[start..read],
                    position + chunk_position + start,
                    needle,
                    finder,
                    ascii,
                    len,
                    carry,
                )
            {
                found = Some(hit);
            }
            if found.is_some() && !tracking {
                break;
            }
            if let Some((_, hit_end)) = found {
                let local_hit_end = hit_end.saturating_sub(position);
                let after_hit = local_hit_end.saturating_sub(chunk_position).min(read);
                newline_after_hit |=
                    after_hit < read && memchr::memchr(b'\n', &buffer[after_hit..read]).is_some();
                if newline_after_hit {
                    break;
                }
            }
        }
        if tracking {
            cache.decoder_position = plaintext_position;
            cache.decoder_compressed_position = compressed_position;
            cache.decoder_active = plaintext_position < block.len;
            cache.complete = plaintext_position >= block.len;
        } else {
            cache.decoder_active = false;
        }
        found
    })
}

const WORD_ALPHABET: usize = 37;
const WORD_SENTINEL: u8 = WORD_ALPHABET as u8;

const fn ascii_word_index_value(byte: u8) -> u8 {
    let lower = byte | 0x20;
    let alpha = lower.wrapping_sub(b'a');
    if alpha < 26 {
        alpha
    } else {
        let digit = byte.wrapping_sub(b'0');
        if digit < 10 {
            digit + 26
        } else if byte == b'_' {
            36
        } else {
            WORD_SENTINEL
        }
    }
}

fn ascii_word_index(byte: u8) -> Option<usize> {
    let index = ascii_word_index_value(byte);
    (index != WORD_SENTINEL).then_some(usize::from(index))
}

#[inline(always)]
fn mark_word_pair_indexes(pairs: &mut [u64; WORD_ALPHABET], first: u8, second: u8) {
    pairs[usize::from(first.min(WORD_SENTINEL - 1))] |= 1_u64 << second.min(WORD_SENTINEL - 1);
}

fn word_pair_present(pairs: &[u64; WORD_ALPHABET], first: u8, second: u8) -> bool {
    match (ascii_word_index(first), ascii_word_index(second)) {
        (Some(first), Some(second)) => pairs[first] & (1_u64 << second) != 0,
        _ => false,
    }
}

fn scan_word_pairs(bytes: &[u8], pairs: &mut [u64; WORD_ALPHABET]) {
    let mut previous_token_end = None;
    let mut previous = WORD_SENTINEL;
    for byte in bytes.iter().copied() {
        let index = ascii_word_index_value(byte);
        if index != WORD_SENTINEL {
            if previous != WORD_SENTINEL {
                mark_word_pair_indexes(pairs, previous, index);
            } else if let Some(last) = previous_token_end {
                mark_word_pair_indexes(pairs, last, index);
            }
        } else if previous != WORD_SENTINEL {
            previous_token_end = Some(previous);
        }
        previous = index;
    }
}

fn ascii_term_pairs_present(pairs: &[u64; WORD_ALPHABET], needle: &[u8]) -> bool {
    if !needle.is_ascii() {
        return true;
    }
    needle.windows(2).all(|pair| {
        if ascii_word_index(pair[0]).is_some() && ascii_word_index(pair[1]).is_some() {
            word_pair_present(pairs, pair[0], pair[1])
        } else {
            true
        }
    })
}

fn ascii_byte_present(presence: u128, byte: u8) -> bool {
    byte.is_ascii() && presence & (1_u128 << byte) != 0
}

fn ascii_needle_present(presence: u128, needle: &[u8]) -> bool {
    if !needle.is_ascii() {
        return true;
    }
    needle.iter().all(|byte| {
        if byte.is_ascii_alphabetic() {
            ascii_byte_present(presence, byte.to_ascii_lowercase())
                || ascii_byte_present(presence, byte.to_ascii_uppercase())
        } else {
            ascii_byte_present(presence, *byte)
        }
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Text {
    byte_presence: u128,
    word_pairs: [u64; WORD_ALPHABET],
    original: String,
    folded: String,
    ascii: bool,
    compressed: Option<AsciiText>,
    compress_immediately: bool,
}

impl Default for Text {
    fn default() -> Self {
        Self {
            original: String::new(),
            folded: String::new(),
            ascii: true,
            compressed: None,
            compress_immediately: false,
            byte_presence: 0,
            word_pairs: [0; WORD_ALPHABET],
        }
    }
}

impl Text {
    fn enable_compression(&mut self) {
        self.compress_immediately = true;
    }

    fn compress_ascii(&mut self) {
        let threshold = if self.compress_immediately {
            INCREMENTAL_COMPRESSION_THRESHOLD
        } else {
            COMPRESSION_THRESHOLD
        };
        if self.compressed.is_some() || !self.ascii || self.original.len() < threshold {
            return;
        }
        let mut compressed = AsciiText::default();
        compressed.append_raw(&self.original);
        compressed.compact();
        self.compressed = Some(compressed);
        self.original.clear();
        self.original.shrink_to_fit();
    }

    fn materialize_compressed(&mut self) {
        if let Some(compressed) = self.compressed.take() {
            self.original = compressed.materialize();
            debug_assert!(self.folded.is_empty());
            debug_assert!(self.ascii);
        }
    }

    fn materialize_folded(&mut self) {
        self.materialize_compressed();
        if self.ascii {
            self.folded = fold_search_text(&self.original);
            self.ascii = false;
        }
    }

    fn push(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if let Some(compressed) = &mut self.compressed {
            if text.is_ascii() {
                compressed.append_line(text);
                return;
            }
            self.materialize_compressed();
        }
        if !text.is_ascii() {
            self.materialize_folded();
        }
        if self.ascii {
            for byte in text.bytes() {
                self.byte_presence |= 1u128 << byte;
            }
            self.byte_presence |= 1u128 << b'\n';
            scan_word_pairs(text.as_bytes(), &mut self.word_pairs);
        }
        self.original.push_str(text);
        self.original.push('\n');
        if !self.ascii {
            self.folded.push_str(&fold_search_text(text));
            self.folded.push('\n');
        }
        self.compress_ascii();
    }

    fn extend(&mut self, mut other: Text) {
        if self.len() == 0 {
            *self = other;
            return;
        }
        if let Some(compressed) = &mut self.compressed
            && other.ascii
        {
            if let Some(source) = other.compressed.take() {
                compressed.append_compressed(source);
            } else {
                compressed.append_raw(&other.original);
            }
            return;
        }
        self.materialize_compressed();
        other.materialize_compressed();
        if !other.ascii {
            self.materialize_folded();
        }
        self.byte_presence |= other.byte_presence;
        for (a, b) in self.word_pairs.iter_mut().zip(other.word_pairs) {
            *a |= b;
        }
        self.original.push_str(&other.original);
        if self.ascii {
            debug_assert!(other.ascii);
        } else if other.ascii {
            self.folded.push_str(&other.original.to_ascii_lowercase());
        } else {
            self.folded.push_str(&other.folded);
        }
        self.compress_ascii();
    }

    fn can_contain(&self, needle: &str) -> bool {
        if self.len() == 0 {
            return false;
        }
        if let Some(compressed) = &self.compressed {
            return compressed.document_can_match(needle.as_bytes());
        }
        !self.ascii
            || (ascii_needle_present(self.byte_presence, needle.as_bytes())
                && ascii_term_pairs_present(&self.word_pairs, needle.as_bytes()))
    }

    fn len(&self) -> usize {
        self.compressed
            .as_ref()
            .map_or(self.original.len(), |compressed| compressed.len)
    }

    fn compact(&mut self) {
        if let Some(compressed) = &mut self.compressed {
            compressed.compact();
        }
        self.original.shrink_to_fit();
        self.folded.shrink_to_fit();
    }

    fn find_needle_with_cache(
        &self,
        needle: &str,
        finder: &Finder<'_>,
        len: usize,
        ascii: AsciiNeedle,
        cache: &mut AsciiScanCache,
    ) -> Option<(usize, usize)> {
        if let Some(compressed) = &self.compressed {
            return compressed.find_needle_from_with_cache(needle, finder, ascii, len, 0, cache);
        }
        if self.ascii {
            find_ascii_case_insensitive(&self.original, needle, finder, ascii)
                .map(|at| (at, at + len))
        } else {
            finder.find(self.folded.as_bytes()).map(|at| (at, at + len))
        }
    }

    #[cfg(test)]
    fn find_needle(&self, needle: &str, finder: &Finder<'_>, len: usize) -> Option<(usize, usize)> {
        let mut cache = AsciiScanCache::default();
        self.find_needle_with_cache(needle, finder, len, AsciiNeedle::new(needle), &mut cache)
    }

    fn find_phrase_with_cache(
        &self,
        first: &str,
        first_finder: &Finder<'_>,
        first_len: usize,
        first_ascii: AsciiNeedle,
        rest: &[String],
        cache: &mut AsciiScanCache,
    ) -> Option<(usize, usize)> {
        if let Some(compressed) = &self.compressed {
            return compressed.find_phrase_with_cache(
                first,
                first_finder,
                first_len,
                first_ascii,
                rest,
                cache,
            );
        }
        if self.ascii {
            find_ascii_phrase(
                &self.original,
                first,
                first_finder,
                first_len,
                first_ascii,
                rest,
            )
        } else {
            find_phrase(&self.folded, first_finder, first_len, rest)
        }
    }

    fn cached_snippet_at(&self, at: usize, end: usize, cache: &AsciiScanCache) -> Option<String> {
        self.compressed
            .as_ref()
            .and_then(|compressed| compressed.cached_snippet_at(at, end, cache))
    }

    fn snippet_at(&self, at: usize, end: usize) -> String {
        if let Some(compressed) = &self.compressed {
            return compressed.snippet_at(at, end);
        }
        let (start, stop) = if self.ascii {
            (at, end)
        } else {
            original_span_for_folded_match(&self.original, at, end).unwrap_or((at, end))
        };
        make_snippet(&self.original, start, stop.saturating_sub(start))
    }
}

#[derive(Debug)]
struct Doc {
    session: SessionId,
    source: Source,
    title: String,
    title_folded: String,
    updated_at: DateTime<Utc>,
    revision: Revision,
    committed: Text,
    pending: Text,
}

enum Update {
    Keep,
    Retitle,
    Append(Doc),
    Replace(Doc),
}

enum Plan<'a> {
    Keep,
    Append(&'a Doc, FileFingerprint),
    Rebuild,
}

impl SearchIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    pub fn refresh(&mut self, found: &[Found]) -> RefreshStats {
        let mut seen = HashSet::with_capacity(found.len());
        let unique: Vec<&Found> = found
            .iter()
            .filter(|found| seen.insert(found.session_id()))
            .collect();
        let removed_before = self.docs.len();
        self.docs.retain(|session, _| seen.contains(session));
        let mut stats = RefreshStats {
            removed: removed_before - self.docs.len(),
            ..RefreshStats::default()
        };
        let docs = &self.docs;
        let updates: Vec<(Update, RefreshStats)> = unique
            .par_iter()
            .with_min_len(8)
            .map(|found| {
                let session = found.session_id();
                let existing = docs.get(&session);
                let mut stats = RefreshStats::default();
                let doc = match plan(existing, found) {
                    Plan::Keep => {
                        stats.unchanged = 1;
                        let doc = existing.unwrap();
                        if doc.title != found.title || doc.updated_at != found.updated_at {
                            Update::Retitle
                        } else {
                            Update::Keep
                        }
                    }
                    Plan::Append(doc, fingerprint) => {
                        match append(doc, found, fingerprint, &mut stats) {
                            Some(doc) => {
                                stats.appended = 1;
                                Update::Append(doc)
                            }
                            None => {
                                stats.rebuilt = 1;
                                Update::Replace(build(found, &mut stats))
                            }
                        }
                    }
                    Plan::Rebuild => {
                        stats.rebuilt = 1;
                        Update::Replace(build(found, &mut stats))
                    }
                };
                (doc, stats)
            })
            .collect();
        for (found, (update, delta)) in unique.into_iter().zip(updates) {
            stats.unchanged += delta.unchanged;
            stats.appended += delta.appended;
            stats.rebuilt += delta.rebuilt;
            stats.bytes_read += delta.bytes_read;
            match update {
                Update::Keep => {}
                Update::Retitle => {
                    let doc = self.docs.get_mut(&found.session_id()).unwrap();
                    doc.title_folded = fold_search_text(&found.title);
                    doc.title.clone_from(&found.title);
                    doc.updated_at = found.updated_at;
                }
                Update::Append(mut delta) => {
                    let doc = self.docs.get_mut(&delta.session).unwrap();
                    doc.committed.extend(delta.committed);
                    delta.committed = std::mem::take(&mut doc.committed);
                    *doc = delta;
                }
                Update::Replace(doc) => {
                    self.docs.insert(doc.session, doc);
                }
            }
        }
        stats
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        let query = query.trim();
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }
        let matcher = Matcher::new(query);
        let total: usize = self
            .docs
            .values()
            .map(|doc| doc.committed.len() + doc.pending.len())
            .sum();
        let mut hits: Vec<SearchHit> = if total >= PARALLEL_SEARCH_BYTES {
            self.docs
                .par_iter()
                .filter_map(|(_, doc)| matcher.hit(doc))
                .collect()
        } else {
            self.docs
                .values()
                .filter_map(|doc| matcher.hit(doc))
                .collect()
        };
        hits.sort_by(|a, b| {
            b.title_match
                .cmp(&a.title_match)
                .then(b.updated_at.cmp(&a.updated_at))
                .then(a.session.cmp(&b.session))
        });
        hits.truncate(limit);
        hits
    }
}

pub fn search_uncached(found: &[Found], query: &str, limit: usize) -> Vec<SearchHit> {
    let mut index = SearchIndex::new();
    index.refresh(found);
    index.search(query, limit)
}

fn plan<'a>(existing: Option<&'a Doc>, found: &Found) -> Plan<'a> {
    let Some(doc) = existing.filter(|doc| doc.source == found.source) else {
        return Plan::Rebuild;
    };
    match (&found.source, &doc.revision) {
        (Source::Devin { .. } | Source::Cursor { .. } | Source::Pi(_), Revision::Activity(at))
            if *at == found.updated_at =>
        {
            Plan::Keep
        }
        (Source::Codex(path) | Source::Claude(path), Revision::File { fingerprint, .. }) => {
            match FileFingerprint::at(path) {
                Some(current) if current == *fingerprint => Plan::Keep,
                Some(current) => Plan::Append(doc, current),
                None => Plan::Rebuild,
            }
        }
        (Source::Codex(path) | Source::Claude(path), Revision::Missing)
            if FileFingerprint::at(path).is_none() =>
        {
            Plan::Keep
        }
        _ => Plan::Rebuild,
    }
}

fn empty_doc(found: &Found, revision: Revision) -> Doc {
    Doc {
        session: found.session_id(),
        source: found.source.clone(),
        title: found.title.clone(),
        title_folded: fold_search_text(&found.title),
        updated_at: found.updated_at,
        revision,
        committed: Text::default(),
        pending: Text::default(),
    }
}

fn build(found: &Found, stats: &mut RefreshStats) -> Doc {
    match &found.source {
        Source::Pi(path) => {
            // A new entry can switch branches and invalidate earlier indexed messages.
            let mut doc = empty_doc(found, Revision::Activity(found.updated_at));
            if let Ok(builder) = super::pi::load(path, true) {
                push_events(&mut doc.committed, &builder.events);
            }
            doc.committed.compact();
            doc
        }
        Source::Devin { db, id } => {
            let mut doc = empty_doc(found, Revision::Activity(found.updated_at));
            if let Ok(builder) = devin::load(db, id) {
                push_events(&mut doc.committed, &builder.events);
            }
            doc.committed.compact();
            doc.pending.compact();
            doc
        }
        Source::Cursor { db, id } => {
            let mut doc = empty_doc(found, Revision::Activity(found.updated_at));
            if let Ok(builder) = cursor::load(db, id) {
                push_events(&mut doc.committed, &builder.events);
            }
            doc.committed.compact();
            doc.pending.compact();
            doc
        }
        Source::Codex(path) | Source::Claude(path) => {
            let Some(fingerprint) = FileFingerprint::at(path) else {
                return empty_doc(found, Revision::Missing);
            };
            let Some(mut doc) = read_history(path, found, fingerprint, None, stats) else {
                return empty_doc(found, Revision::Missing);
            };
            doc.committed.compact();
            doc.pending.compact();
            doc
        }
    }
}

fn append(
    doc: &Doc,
    found: &Found,
    fingerprint: FileFingerprint,
    stats: &mut RefreshStats,
) -> Option<Doc> {
    let (Source::Codex(path) | Source::Claude(path)) = &found.source else {
        return None;
    };
    let Revision::File {
        offset,
        prefix_hash,
        ..
    } = doc.revision
    else {
        return None;
    };
    read_history(path, found, fingerprint, Some((offset, prefix_hash)), stats)
}

// Validate the entire old prefix (including middle-only rewrites), then
// continue the same digest and parse only new records from this file handle.
fn read_history(
    path: &std::path::Path,
    found: &Found,
    fingerprint: FileFingerprint,
    prefix: Option<(u64, u128)>,
    stats: &mut RefreshStats,
) -> Option<Doc> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut buffer = vec![0; 64 * 1024];
    let mut digest = Xxh3::new();
    let mut position = 0;
    if let Some((offset, expected)) = prefix {
        if offset > fingerprint.len {
            return None;
        }
        while position < offset {
            let count = (offset - position).min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..count]).ok()?;
            digest.update(&buffer[..count]);
            position += count as u64;
            stats.bytes_read += count as u64;
        }
        if digest.digest128() != expected {
            return None;
        }
    }
    let mut doc = empty_doc(found, Revision::Missing);
    if fingerprint.len >= FILE_COMPRESSION_THRESHOLD {
        doc.committed.enable_compression();
        doc.pending.enable_compression();
    }
    let mut offset = position;
    let mut committed_digest = digest.clone();
    let mut line = Vec::new();
    while position < fingerprint.len {
        let count = (fingerprint.len - position).min(buffer.len() as u64) as usize;
        let chunk = &mut buffer[..count];
        file.read_exact(chunk).ok()?;
        stats.bytes_read += count as u64;
        let mut start = 0;
        for end in memchr::memchr_iter(b'\n', chunk) {
            let part = &chunk[start..end];
            if line.is_empty() {
                index_line(&found.source, part, &mut doc.committed);
            } else {
                super::append_capped(&mut line, part);
                index_line(&found.source, &line, &mut doc.committed);
                line.clear();
            }
            start = end + 1;
        }
        // Only newline-terminated records survive the next refresh.
        if start > 0 {
            digest.update(&chunk[..start]);
            committed_digest = digest.clone();
            offset = position + start as u64;
        }
        digest.update(&chunk[start..]);
        super::append_capped(&mut line, &chunk[start..]);
        position += count as u64;
    }
    index_line(&found.source, &line, &mut doc.pending);
    doc.revision = Revision::File {
        fingerprint,
        offset,
        prefix_hash: committed_digest.digest128(),
    };
    Some(doc)
}

fn index_line(source: &Source, line: &[u8], out: &mut Text) {
    if line.is_empty() || line.len() > MAX_HISTORY_LINE_BYTES {
        return;
    }
    let builder = match source {
        Source::Codex(_) => {
            if CODEX_MARKER.find(line).is_none() {
                return;
            }
            let Ok(entry): Result<codex::Record, _> = sonic_rs::from_slice(line) else {
                return;
            };
            codex::build(std::iter::once(entry))
        }
        Source::Claude(_) => {
            if CLAUDE_USER_MARKER.find(line).is_none()
                && CLAUDE_ASSISTANT_MARKER.find(line).is_none()
            {
                return;
            }
            let Ok(entry): Result<claude::Record, _> = sonic_rs::from_slice(line) else {
                return;
            };
            claude::build(std::iter::once(entry))
        }
        Source::Devin { .. } | Source::Cursor { .. } | Source::Pi(_) => return,
    };
    push_events(out, &builder.finish());
}

fn push_events(out: &mut Text, events: &[AgentEvent]) {
    for event in events {
        match event {
            AgentEvent::UserMessage(text)
            | AgentEvent::TextDelta(text)
            | AgentEvent::ThoughtDelta(text) => out.push(text),
            AgentEvent::ToolCall(call) => {
                out.push(&call.title);
                push_content(out, &call.content);
            }
            AgentEvent::ToolUpdate(update) => {
                if let Some(title) = &update.title {
                    out.push(title);
                }
                if let Some(content) = &update.content {
                    push_content(out, content);
                }
            }
            _ => {}
        }
    }
}

fn push_content(out: &mut Text, content: &[ToolContent]) {
    for part in content {
        match part {
            ToolContent::Text(text) => out.push(text),
            ToolContent::Terminal(terminal) => {
                out.push(&terminal.command);
                out.push(&terminal.output);
            }
            ToolContent::Diff(diff) => {
                if let Some(old) = &diff.old_text {
                    out.push(old);
                }
                out.push(&diff.new_text);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Requirement {
    Term(String),
    Phrase(Vec<String>),
}

#[derive(Clone, Copy)]
struct AsciiNeedle {
    pivot: usize,
    lower: u8,
    upper: u8,
    alphabetic: bool,
}

impl AsciiNeedle {
    fn new(needle: &str) -> Self {
        let bytes = needle.as_bytes();
        let pivot = bytes
            .iter()
            .enumerate()
            .max_by_key(|(index, byte)| (ascii_frequency_class(**byte), *index))
            .map(|(index, _)| index)
            .unwrap_or(0);
        let pivot_byte = bytes.get(pivot).copied().unwrap_or(0);
        Self {
            pivot,
            lower: pivot_byte.to_ascii_lowercase(),
            upper: pivot_byte.to_ascii_uppercase(),
            alphabetic: bytes.iter().any(u8::is_ascii_alphabetic),
        }
    }
}

enum CompiledRequirement {
    Term {
        term: String,
        finder: Finder<'static>,
        len: usize,
        ascii: AsciiNeedle,
    },
    Phrase {
        first: String,
        first_finder: Finder<'static>,
        first_len: usize,
        first_ascii: AsciiNeedle,
        rest: Vec<String>,
    },
}

struct Matcher {
    requirements: Vec<CompiledRequirement>,
    exact_unquoted: Option<(String, Finder<'static>, usize, AsciiNeedle)>,
}

fn snippet_at(indexed: &Text, at: usize, end: usize) -> String {
    indexed.snippet_at(at, end)
}

impl Matcher {
    fn new(query: &str) -> Self {
        let parsed = parse_requirements(query);
        let exact_unquoted = (parsed.len() > 1
            && parsed
                .iter()
                .all(|requirement| matches!(requirement, Requirement::Term(_))))
        .then(|| {
            let folded = fold_search_text(query.trim());
            let len = folded.len();
            (
                folded.clone(),
                Finder::new(folded.as_bytes()).into_owned(),
                len,
                AsciiNeedle::new(&folded),
            )
        });
        let requirements = parsed
            .into_iter()
            .filter_map(|req| match req {
                Requirement::Term(term) => {
                    let len = term.len();
                    Some(CompiledRequirement::Term {
                        finder: Finder::new(term.as_bytes()).into_owned(),
                        ascii: AsciiNeedle::new(&term),
                        term,
                        len,
                    })
                }
                Requirement::Phrase(mut words) => {
                    if words.is_empty() {
                        return None;
                    }
                    let first = words.remove(0);
                    let first_len = first.len();
                    Some(CompiledRequirement::Phrase {
                        first_finder: Finder::new(first.as_bytes()).into_owned(),
                        first_ascii: AsciiNeedle::new(&first),
                        first,
                        first_len,
                        rest: words,
                    })
                }
            })
            .collect();
        Self {
            requirements,
            exact_unquoted,
        }
    }

    fn hit(&self, doc: &Doc) -> Option<SearchHit> {
        // Delay Unicode offset conversion and formatting until every term matched.
        let mut scan_cache = AsciiScanCache::default();
        let title_hits: Vec<bool> = self
            .requirements
            .iter()
            .map(|requirement| find_requirement(&doc.title_folded, requirement).is_some())
            .collect();
        let title_match = title_hits.iter().all(|hit| *hit);
        for (requirement, title_hit) in self.requirements.iter().zip(&title_hits) {
            if !title_hit
                && let CompiledRequirement::Term { term, .. } = requirement
                && !doc.committed.can_contain(term)
                && !doc.pending.can_contain(term)
            {
                return None;
            }
        }
        let mut candidate = None;
        let mut exact_found = false;
        if let Some((needle, finder, len, ascii)) = &self.exact_unquoted {
            for text in [&doc.committed, &doc.pending] {
                if let Some((at, end)) =
                    text.find_needle_with_cache(needle, finder, *len, *ascii, &mut scan_cache)
                {
                    candidate = Some((text, at, end));
                    exact_found = true;
                    break;
                }
            }
        }
        if !exact_found {
            for (requirement, title_hit) in self.requirements.iter().zip(&title_hits) {
                if let Some((at, end)) =
                    find_text_requirement(&doc.committed, requirement, &mut scan_cache)
                {
                    candidate.get_or_insert((&doc.committed, at, end));
                } else if let Some((at, end)) =
                    find_text_requirement(&doc.pending, requirement, &mut scan_cache)
                {
                    candidate.get_or_insert((&doc.pending, at, end));
                } else if !title_hit {
                    return None;
                }
            }
        }
        let snippet = candidate.map(|(text, at, end)| {
            text.cached_snippet_at(at, end, &scan_cache)
                .unwrap_or_else(|| snippet_at(text, at, end))
        });
        (title_match || snippet.is_some()).then(|| SearchHit {
            session: doc.session,
            title: doc.title.clone(),
            updated_at: doc.updated_at,
            title_match,
            snippet,
        })
    }
}

fn parse_requirements(query: &str) -> Vec<Requirement> {
    let mut requirements = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let chars = query.trim().chars();
    for char in chars {
        if let Some(closing) = quote {
            if char == closing {
                finish_phrase(&mut current, &mut requirements);
                quote = None;
            } else {
                current.push(char);
            }
            continue;
        }
        match char {
            '"' | '“' if current.is_empty() => {
                quote = Some(if char == '“' { '”' } else { '"' });
            }
            char if char.is_whitespace() => push_term(&mut current, &mut requirements),
            _ => current.push(char),
        }
    }
    if quote.is_some() {
        finish_phrase(&mut current, &mut requirements);
    } else {
        push_term(&mut current, &mut requirements);
    }
    requirements
}

fn push_term(current: &mut String, requirements: &mut Vec<Requirement>) {
    let term = fold_search_text(current.trim());
    if !term.is_empty() {
        requirements.push(Requirement::Term(term));
    }
    current.clear();
}

fn finish_phrase(current: &mut String, requirements: &mut Vec<Requirement>) {
    let words: Vec<String> = current
        .split_whitespace()
        .map(fold_search_text)
        .filter(|word| !word.is_empty())
        .collect();
    if !words.is_empty() {
        requirements.push(Requirement::Phrase(words));
    }
    current.clear();
}

fn find_text_requirement(
    text: &Text,
    requirement: &CompiledRequirement,
    cache: &mut AsciiScanCache,
) -> Option<(usize, usize)> {
    match requirement {
        CompiledRequirement::Term {
            finder,
            term,
            len,
            ascii,
        } => text.find_needle_with_cache(term, finder, *len, *ascii, cache),
        CompiledRequirement::Phrase {
            first_finder,
            first,
            first_len,
            first_ascii,
            rest,
        } => {
            text.find_phrase_with_cache(first, first_finder, *first_len, *first_ascii, rest, cache)
        }
    }
}

fn find_ascii_case_insensitive(
    text: &str,
    needle: &str,
    finder: &Finder<'_>,
    ascii: AsciiNeedle,
) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if !needle.is_ascii() {
        return None;
    }
    let bytes = text.as_bytes();
    let needle_bytes = needle.as_bytes();
    if needle_bytes.len() > bytes.len() {
        return None;
    }
    if !ascii.alphabetic {
        return finder.find(bytes);
    }
    find_ascii_case_insensitive_scalar(bytes, needle_bytes, ascii)
}

fn find_ascii_case_insensitive_scalar(
    bytes: &[u8],
    needle: &[u8],
    ascii: AsciiNeedle,
) -> Option<usize> {
    if needle.len() == 1 {
        return memchr::memchr2(ascii.lower, ascii.upper, bytes);
    }
    for position in memchr::memchr2_iter(ascii.lower, ascii.upper, bytes) {
        let Some(start) = position.checked_sub(ascii.pivot) else {
            continue;
        };
        let end = start + needle.len();
        if end <= bytes.len() && bytes[start..end].eq_ignore_ascii_case(needle) {
            return Some(start);
        }
    }
    None
}

fn ascii_frequency_class(byte: u8) -> u8 {
    match byte.to_ascii_lowercase() {
        b' ' | b'e' | b't' => 0,
        b'a' | b'o' | b'i' | b'n' => 1,
        b's' | b'h' | b'r' => 2,
        b'd' | b'l' | b'u' => 3,
        b'c' | b'm' | b'w' => 4,
        b'f' | b'g' | b'y' | b'p' | b'b' => 5,
        b'v' | b'k' | b'0'..=b'9' => 6,
        b'j' | b'x' | b'q' | b'z' => 7,
        b'_' | b'-' | b'/' | b'.' | b':' => 8,
        _ => 9,
    }
}

fn ascii_word_byte(byte: Option<u8>) -> bool {
    byte.is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn ascii_boundary_before(text: &[u8], at: usize) -> bool {
    !ascii_word_byte(at.checked_sub(1).and_then(|index| text.get(index)).copied())
}

fn ascii_boundary_after(text: &[u8], at: usize) -> bool {
    !ascii_word_byte(text.get(at).copied())
}

fn skip_ascii_non_word(text: &[u8], mut at: usize) -> usize {
    while at < text.len() && !ascii_word_byte(Some(text[at])) {
        at += 1;
    }
    at
}

fn find_ascii_phrase(
    text: &str,
    first: &str,
    first_finder: &Finder<'_>,
    first_len: usize,
    first_ascii: AsciiNeedle,
    rest: &[String],
) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut offset = 0;
    while let Some(relative) =
        find_ascii_case_insensitive(&text[offset..], first, first_finder, first_ascii)
    {
        let start = offset + relative;
        if !ascii_boundary_before(bytes, start) {
            offset = start + first_len.max(1);
            continue;
        }
        let mut end = start + first_len;
        let mut matched = ascii_boundary_after(bytes, end);
        if matched {
            for word in rest {
                end = skip_ascii_non_word(bytes, end);
                let word_end = end + word.len();
                if word_end > bytes.len()
                    || !bytes[end..word_end].eq_ignore_ascii_case(word.as_bytes())
                {
                    matched = false;
                    break;
                }
                end = word_end;
                if !ascii_boundary_after(bytes, end) {
                    matched = false;
                    break;
                }
            }
        }
        if matched {
            return Some((start, end));
        }
        offset = start + first_len.max(1);
    }
    None
}

fn find_requirement(text: &str, requirement: &CompiledRequirement) -> Option<(usize, usize)> {
    match requirement {
        CompiledRequirement::Term { finder, len, .. } => {
            finder.find(text.as_bytes()).map(|at| (at, at + *len))
        }
        CompiledRequirement::Phrase {
            first_finder,
            first_len,
            rest,
            ..
        } => find_phrase(text, first_finder, *first_len, rest),
    }
}

fn find_phrase(
    text: &str,
    first_finder: &Finder<'_>,
    first_len: usize,
    rest: &[String],
) -> Option<(usize, usize)> {
    let mut offset = 0;
    while let Some(relative) = first_finder.find(&text.as_bytes()[offset..]) {
        let start = offset + relative;
        if !word_boundary_before(text, start) {
            offset = start + first_len.max(1);
            continue;
        }
        let mut end = start + first_len;
        let mut matched = word_boundary_after(text, end);
        if matched {
            for word in rest {
                end = skip_non_word(text, end);
                if !text[end..].starts_with(word.as_str()) {
                    matched = false;
                    break;
                }
                end += word.len();
                if !word_boundary_after(text, end) {
                    matched = false;
                    break;
                }
            }
        }
        if matched {
            return Some((start, end));
        }
        offset = start + first_len.max(1);
    }
    None
}

fn is_word_char(char: Option<char>) -> bool {
    char.is_some_and(|char| char.is_alphanumeric() || char == '_')
}

fn word_boundary_before(text: &str, at: usize) -> bool {
    !is_word_char(text.get(..at).and_then(|prefix| prefix.chars().next_back()))
}

fn word_boundary_after(text: &str, at: usize) -> bool {
    !is_word_char(text.get(at..).and_then(|suffix| suffix.chars().next()))
}

fn skip_non_word(text: &str, mut at: usize) -> usize {
    while let Some(char) = text.get(at..).and_then(|suffix| suffix.chars().next()) {
        if is_word_char(Some(char)) {
            break;
        }
        at += char.len_utf8();
    }
    at
}

fn make_snippet(text: &str, at: usize, len: usize) -> String {
    let line_start = memchr::memrchr(b'\n', &text.as_bytes()[..at]).map_or(0, |index| index + 1);
    let line_end = memchr::memchr(b'\n', &text.as_bytes()[at + len..])
        .map_or(text.len(), |index| at + len + index);
    let mut start = at.saturating_sub(SNIPPET_CONTEXT).max(line_start);
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (at + len + SNIPPET_CONTEXT).min(line_end);
    while !text.is_char_boundary(end) {
        end += 1;
    }
    let body: String = text[start..end]
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    let body = body.trim();
    match (start > line_start, end < line_end) {
        (true, true) => format!("…{body}…"),
        (true, false) => format!("…{body}"),
        (false, true) => format!("{body}…"),
        (false, false) => body.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::AccountRef;
    use hl_core::AccountSlot;
    use std::io::Write;
    use std::path::{Path, PathBuf};

    fn codex_line(role: &str, text: &str) -> String {
        let kind = if role == "user" {
            "input_text"
        } else {
            "output_text"
        };
        format!(
            "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"{role}\",\"content\":[{{\"type\":\"{kind}\",\"text\":\"{text}\"}}]}}}}\n"
        )
    }

    fn claude_line(text: &str) -> String {
        format!(
            "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}},{{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"Bash\",\"input\":{{\"command\":\"cargo build\"}}}}]}}}}\n"
        )
    }

    fn found(source: Source, native: &str, title: &str) -> Found {
        let (slot, updated_at) = match &source {
            Source::Codex(path) => (
                AccountSlot::CodexMain,
                FileFingerprint::at(path).unwrap().time(),
            ),
            Source::Claude(path) => (
                AccountSlot::ClaudeMain,
                FileFingerprint::at(path).unwrap().time(),
            ),
            Source::Pi(path) => (
                AccountSlot::PiMain,
                FileFingerprint::at(path).unwrap().time(),
            ),
            Source::Devin { .. } => (
                AccountSlot::DevinMain,
                DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
            ),
            Source::Cursor { .. } => (
                AccountSlot::CursorMain,
                DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
            ),
        };
        Found {
            account: AccountRef::from_slot(slot),
            native_id: native.into(),
            title: title.into(),
            cwd: PathBuf::from("/code"),
            updated_at,
            source,
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        paths: Vec<PathBuf>,
        found: Vec<Found>,
    }

    fn fixture(count: usize) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        let mut found_list = Vec::new();
        for index in 0..count {
            let codex = dir.path().join(format!("rollout-{index}.jsonl"));
            let mut text = String::from("{\"type\":\"session_meta\",\"payload\":{\"id\":\"x\"}}\n");
            text.push_str(&codex_line("user", &format!("Fix the retry loop {index}")));
            text.push_str(&codex_line(
                "assistant",
                &format!("Looked at Parser {index}"),
            ));
            std::fs::write(&codex, text).unwrap();
            found_list.push(found(
                Source::Codex(codex.clone()),
                &format!("codex-{index}"),
                &format!("Codex chat {index}"),
            ));
            paths.push(codex);
            let claude = dir.path().join(format!("claude-{index}.jsonl"));
            std::fs::write(&claude, claude_line(&format!("Claude answer {index}"))).unwrap();
            found_list.push(found(
                Source::Claude(claude.clone()),
                &format!("claude-{index}"),
                &format!("Claude chat {index}"),
            ));
            paths.push(claude);
        }
        Fixture {
            _dir: dir,
            paths,
            found: found_list,
        }
    }

    fn refound(found: &[Found]) -> Vec<Found> {
        found
            .iter()
            .map(|item| match &item.source {
                Source::Codex(path) | Source::Claude(path) | Source::Pi(path) => Found {
                    updated_at: FileFingerprint::at(path).map_or(item.updated_at, |f| f.time()),
                    ..item.clone()
                },
                Source::Devin { .. } | Source::Cursor { .. } => item.clone(),
            })
            .collect()
    }

    fn assert_matches_uncached(index: &SearchIndex, found: &[Found], queries: &[&str]) {
        for query in queries {
            assert_eq!(
                index.search(query, 1000),
                search_uncached(found, query, 1000),
                "query {query:?}"
            );
        }
    }

    fn append_to(path: &Path, text: &str) {
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    #[ignore = "manual timing and peak RSS measurement"]
    fn large_history_refresh() {
        let mut fixture = fixture(1);
        let path = &fixture.paths[0];
        let block = format!("{}\n", "x".repeat(65535));
        let mut file = std::fs::File::create(path).unwrap();
        for _ in 0..2048 {
            file.write_all(block.as_bytes()).unwrap();
        }
        drop(file);
        append_to(
            path,
            &codex_line("user", &format!("é{}", "a".repeat(4 * 1024 * 1024))),
        );
        let mut index = SearchIndex::new();
        let start = std::time::Instant::now();
        index.refresh(&fixture.found);
        eprintln!("build {:?}", start.elapsed());
        let start = std::time::Instant::now();
        for i in 0..50 {
            fixture.found[0].title = format!("rename {i}");
            assert_eq!(index.refresh(&fixture.found).unchanged, 2);
        }
        eprintln!("50 renames {:?}", start.elapsed());
        let start = std::time::Instant::now();
        for _ in 0..10 {
            assert!(index.search("absent", 1).is_empty());
        }
        eprintln!("10 misses {:?}", start.elapsed());
        append_to(path, &codex_line("assistant", "new content"));
        let start = std::time::Instant::now();
        assert_eq!(index.refresh(&fixture.found).appended, 1);
        eprintln!("append {:?}", start.elapsed());
        assert_eq!(index.search("new content", 1).len(), 1);
    }

    #[test]
    fn split_records_survive_renames_and_multiple_appends() {
        let mut fixture = fixture(1);
        let path = &fixture.paths[0];
        let first = codex_line("user", &format!("{} original", "x".repeat(300000)));
        std::fs::write(path, &first).unwrap();
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        let id = fixture.found[0].session_id();
        let buffer = index.docs[&id]
            .committed
            .compressed
            .as_ref()
            .and_then(|compressed| compressed.blocks.first())
            .map(|block| block.compressed.as_ptr())
            .expect("large history is compressed");
        fixture.found[0].title = "Renamed Café".into();
        assert_eq!(index.refresh(&fixture.found).bytes_read, 0);
        assert_eq!(
            index.docs[&id]
                .committed
                .compressed
                .as_ref()
                .and_then(|compressed| compressed.blocks.first())
                .map(|block| block.compressed.as_ptr()),
            Some(buffer)
        );
        assert!(index.search("renamed", 1)[0].title_match);

        let second = codex_line("assistant", &format!("{} pending", "y".repeat(100000)));
        append_to(path, second.trim_end());
        assert_eq!(index.refresh(&fixture.found).appended, 1);
        assert!(index.docs[&id].committed.compressed.is_some());
        assert_eq!(index.search("pending", 1).len(), 1);
        append_to(path, "\n");
        assert_eq!(index.refresh(&fixture.found).appended, 1);
        append_to(path, &codex_line("user", "latest"));
        assert_eq!(index.refresh(&fixture.found).appended, 1);
        assert_matches_uncached(&index, &fixture.found, &["original", "pending", "latest"]);
    }

    #[test]
    fn indexes_titles_and_transcript_content() {
        let fixture = fixture(3);
        let mut index = SearchIndex::new();
        let stats = index.refresh(&fixture.found);
        assert_eq!(stats.rebuilt, 6);
        let hits = index.search("RETRY loop 1", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Codex chat 1");
        assert!(!hits[0].title_match);
        assert_eq!(hits[0].snippet.as_deref(), Some("Fix the retry loop 1"));
        let hits = index.search("claude chat", 10);
        assert_eq!(hits.len(), 3);
        assert!(hits.iter().all(|hit| hit.title_match));
        assert_eq!(index.search("bash  cargo build", 10).len(), 3);
        assert!(index.search("nothing like this", 10).is_empty());
    }

    #[test]
    fn unquoted_words_can_be_apart_and_quoted_words_must_stay_together() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [
            ("apart", "missing notes. The osprey files are elsewhere"),
            ("together", "the Missing osprey files turned up"),
            ("wrapped", "still missing,    osprey   files"),
            ("inflected", "the missing osprey filesystem turned up"),
        ];
        let mut list = Vec::new();
        for (index, (name, text)) in cases.iter().enumerate() {
            let path = dir.path().join(format!("{name}.jsonl"));
            std::fs::write(&path, codex_line("user", text)).unwrap();
            list.push(found(
                Source::Codex(path),
                name,
                &format!("Neutral {index}"),
            ));
        }
        let mut index = SearchIndex::new();
        index.refresh(&list);
        let titles = |query: &str| {
            let mut titles: Vec<_> = index
                .search(query, 10)
                .into_iter()
                .map(|hit| hit.title)
                .collect();
            titles.sort();
            titles
        };
        assert_eq!(
            titles("missing osprey files"),
            vec![
                "Neutral 0".to_string(),
                "Neutral 1".to_string(),
                "Neutral 2".to_string(),
                "Neutral 3".to_string(),
            ]
        );
        assert_eq!(
            titles("\"missing osprey files\""),
            vec!["Neutral 1".to_string(), "Neutral 2".to_string()]
        );
        assert_eq!(
            titles("missing \"osprey files\""),
            vec![
                "Neutral 0".to_string(),
                "Neutral 1".to_string(),
                "Neutral 2".to_string(),
            ]
        );
    }

    #[test]
    fn quote_characters_inside_a_word_stay_literal() {
        assert_eq!(
            parse_requirements(r#"type="message" "osprey files""#),
            vec![
                Requirement::Term(r#"type="message""#.into()),
                Requirement::Phrase(vec!["osprey".into(), "files".into()]),
            ]
        );
    }

    #[test]
    fn unchanged_files_are_not_read_again() {
        let fixture = fixture(4);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        let stats = index.refresh(&fixture.found);
        assert_eq!(stats.unchanged, 8);
        assert_eq!(stats.bytes_read, 0);
        assert_matches_uncached(&index, &fixture.found, &["retry", "answer 2", "chat"]);
    }

    #[test]
    fn appended_content_matches_an_uncached_scan() {
        let fixture = fixture(4);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        assert!(index.search("brand new needle", 10).is_empty());
        append_to(&fixture.paths[2], &codex_line("user", "brand new needle"));
        append_to(&fixture.paths[3], &claude_line("Another brand new needle"));
        let found = refound(&fixture.found);
        let stats = index.refresh(&found);
        assert_eq!(stats.appended, 2);
        assert_eq!(stats.rebuilt, 0);
        assert_eq!(stats.unchanged, 6);
        assert_eq!(index.search("brand new needle", 10).len(), 2);
        assert_matches_uncached(
            &index,
            &found,
            &["brand new needle", "retry", "answer", "chat 1", "cargo"],
        );
    }

    #[test]
    fn a_partial_trailing_line_is_indexed_and_completed_later() {
        let fixture = fixture(1);
        let path = &fixture.paths[0];
        let line = codex_line("assistant", "streamed half then whole");
        let (first, second) = line.split_at(40);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        append_to(path, first);
        let found = refound(&fixture.found);
        index.refresh(&found);
        assert!(index.search("streamed half", 10).is_empty());
        assert_matches_uncached(&index, &found, &["streamed half", "retry"]);
        append_to(path, second.trim_end_matches('\n'));
        let found = refound(&fixture.found);
        let stats = index.refresh(&found);
        assert_eq!(stats.appended, 1);
        assert_eq!(index.search("streamed half", 10).len(), 1);
        assert_matches_uncached(&index, &found, &["streamed half", "retry"]);
        append_to(
            path,
            &format!("\n{}", codex_line("user", "after the newline")),
        );
        let found = refound(&fixture.found);
        index.refresh(&found);
        assert_eq!(index.search("after the newline", 10).len(), 1);
        assert_matches_uncached(&index, &found, &["streamed half", "after the newline"]);
    }

    #[test]
    fn rewritten_and_truncated_files_are_rebuilt() {
        let fixture = fixture(3);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        let mut longer = codex_line("user", "Rewritten from scratch");
        longer.push_str(&"x".repeat(64));
        longer.push('\n');
        longer.push_str(&codex_line("assistant", "padding padding padding padding"));
        std::fs::write(&fixture.paths[0], &longer).unwrap();
        std::fs::write(&fixture.paths[1], claude_line("short")).unwrap();
        let found = refound(&fixture.found);
        let stats = index.refresh(&found);
        assert_eq!(stats.rebuilt, 2);
        assert!(index.search("retry loop 0", 10).is_empty());
        assert!(index.search("claude answer 0", 10).is_empty());
        assert_eq!(index.search("rewritten from scratch", 10).len(), 1);
        assert_matches_uncached(&index, &found, &["rewritten", "short", "retry", "answer"]);
    }

    #[test]
    fn a_large_file_rewritten_beyond_its_boundary_window_is_rebuilt() {
        let fixture = fixture(1);
        let path = &fixture.paths[0];
        let mut text = String::new();
        for line in 0..200 {
            text.push_str(&codex_line("assistant", &format!("filler line {line:04}")));
        }
        std::fs::write(path, &text).unwrap();
        let mut index = SearchIndex::new();
        index.refresh(&refound(&fixture.found));
        let rewritten = text.replacen("filler line 0199", "swapped line 0199", 1);
        let mut rewritten = rewritten.replacen("filler line 0000", "swapped line 0000", 1);
        rewritten.push_str(&codex_line("user", "and appended"));
        std::fs::write(path, &rewritten).unwrap();
        let found = refound(&fixture.found);
        let stats = index.refresh(&found);
        assert_eq!(stats.rebuilt, 1);
        assert_matches_uncached(
            &index,
            &found,
            &["swapped line", "filler line 0199", "appended"],
        );
    }

    #[test]
    fn a_middle_only_rewrite_with_an_append_is_rebuilt() {
        let fixture = fixture(1);
        let path = &fixture.paths[0];
        let mut text = String::new();
        for line in 0..120 {
            text.push_str(&codex_line("assistant", &format!("filler line {line:04}")));
        }
        text.push_str(&codex_line("user", "middle monday"));
        for line in 120..240 {
            text.push_str(&codex_line("assistant", &format!("filler line {line:04}")));
        }
        std::fs::write(path, &text).unwrap();
        let mut index = SearchIndex::new();
        index.refresh(&refound(&fixture.found));
        let rewritten = text.replacen("middle monday", "middle friday", 1)
            + &codex_line("user", "appended tail");
        std::fs::write(path, &rewritten).unwrap();
        let found = refound(&fixture.found);
        let stats = index.refresh(&found);
        assert_eq!(stats.rebuilt, 1);
        assert_matches_uncached(
            &index,
            &found,
            &["middle monday", "middle friday", "appended tail"],
        );
    }

    #[test]
    fn deleted_sessions_leave_the_index() {
        let fixture = fixture(3);
        let mut index = SearchIndex::new();
        index.refresh(&fixture.found);
        std::fs::remove_file(&fixture.paths[0]).unwrap();
        let found: Vec<Found> = fixture.found[1..].to_vec();
        let stats = index.refresh(&found);
        assert_eq!(stats.removed, 1);
        assert_eq!(index.len(), 5);
        assert!(index.search("retry loop 0", 10).is_empty());
        assert_matches_uncached(&index, &found, &["retry", "chat"]);
    }

    #[test]
    fn devin_sessions_reload_only_when_their_activity_changes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.db");
        let connection = rusqlite::Connection::open(&db).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, working_directory TEXT NOT NULL, \
                 title TEXT, last_activity_at INTEGER NOT NULL, main_chain_id INTEGER, hidden INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE message_nodes (session_id TEXT, node_id INTEGER, parent_node_id INTEGER, chat_message TEXT);
                 INSERT INTO sessions VALUES ('fox', '/code', 'Plan', 1800000000, 1, 0);
                 INSERT INTO message_nodes VALUES ('fox', 0, NULL, '{\"role\":\"user\",\"content\":\"plan the cache\"}');
                 INSERT INTO message_nodes VALUES ('fox', 1, 0, '{\"role\":\"assistant\",\"content\":\"First draft\"}');",
            )
            .unwrap();
        let source = Source::Devin {
            db: db.clone(),
            id: "fox".into(),
        };
        let first = vec![found(source, "fox", "Plan")];
        let mut index = SearchIndex::new();
        index.refresh(&first);
        assert_eq!(index.search("first draft", 10).len(), 1);
        connection
            .execute_batch(
                "INSERT INTO message_nodes VALUES ('fox', 2, 1, '{\"role\":\"assistant\",\"content\":\"Second draft\"}');
                 UPDATE sessions SET main_chain_id = 2, last_activity_at = 1800000100;",
            )
            .unwrap();
        assert_eq!(index.refresh(&first).unchanged, 1);
        let second = vec![Found {
            updated_at: DateTime::from_timestamp(1_800_000_100, 0).unwrap(),
            ..first[0].clone()
        }];
        assert_eq!(index.refresh(&second).rebuilt, 1);
        assert_eq!(index.search("second draft", 10).len(), 1);
        assert_matches_uncached(&index, &second, &["draft", "plan"]);
    }

    #[test]
    fn cached_folding_matches_whole_transcript_across_appends() {
        let mut text = Text::default();
        text.push("Café Σ");
        let mut tail = Text::default();
        tail.push("\u{301}Resume\u{301} Σίγμα");
        tail.push("ASCII");
        text.extend(tail);
        assert_eq!(text.folded, fold_search_text(&text.original));

        let mut ascii_tail = Text::default();
        ascii_tail.push("MixedCase ASCII");
        text.extend(ascii_tail);
        assert_eq!(text.folded, fold_search_text(&text.original));
    }

    #[test]
    fn unicode_queries_fold_case_and_ranking_puts_titles_first() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.jsonl");
        let b = dir.path().join("b.jsonl");
        std::fs::write(&a, codex_line("user", "Überprüfe den Café")).unwrap();
        std::fs::write(&b, codex_line("user", "nothing")).unwrap();
        let list = vec![
            found(Source::Codex(a), "a", "Notes"),
            found(Source::Codex(b), "b", "ÜBERPRÜFE café title"),
        ];
        let mut index = SearchIndex::new();
        index.refresh(&list);
        let hits = index.search("überprüfe", 10);
        assert_eq!(hits.len(), 2);
        assert!(hits[0].title_match);
        assert_eq!(hits[0].title, "ÜBERPRÜFE café title");
        assert_eq!(hits[1].snippet.as_deref(), Some("Überprüfe den Café"));
        assert_eq!(index.search("CAFÉ", 1).len(), 1);
        let unaccented = index.search("uberprufe", 10);
        assert_eq!(unaccented.len(), 2);
        assert!(unaccented[0].title_match);
        assert!(
            unaccented
                .iter()
                .any(|hit| hit.snippet.as_deref() == Some("Überprüfe den Café"))
        );
        assert_eq!(index.search("cafe\u{301}", 10).len(), 2);
    }
    #[test]
    fn compressed_ascii_text_matches_across_compressed_block_boundaries() {
        let mut ascii = AsciiText::default();
        ascii.append_raw(&format!("{}ab", "x".repeat(COMPRESSED_BLOCK_SIZE - 2)));
        ascii.append_raw(&format!("c{}", "y".repeat(COMPRESSED_BLOCK_SIZE - 1)));
        ascii.compact();
        let needle = "abc";
        let finder = Finder::new(needle.as_bytes());
        assert_eq!(
            ascii.find_needle(needle, &finder, needle.len()),
            Some((COMPRESSED_BLOCK_SIZE - 2, COMPRESSED_BLOCK_SIZE + 1))
        );
    }

    #[test]
    fn one_byte_compressed_blocks_preserve_cross_block_trigrams() {
        let mut ascii = AsciiText::default();
        ascii.append_raw(&format!("{}z", "x".repeat(COMPRESSED_BLOCK_SIZE - 1)));
        ascii.append_raw("\n");
        ascii.compact();
        ascii.append_raw(&format!("alpha{}\n", "y".repeat(COMPRESSED_BLOCK_SIZE - 6)));
        ascii.compact();
        let needle = "z\nalpha";
        let finder = Finder::new(needle.as_bytes());
        assert_eq!(
            ascii.find_needle(needle, &finder, needle.len()),
            Some((
                COMPRESSED_BLOCK_SIZE - 1,
                COMPRESSED_BLOCK_SIZE - 1 + needle.len()
            ))
        );
    }

    #[test]
    fn compressed_snippets_keep_ellipses_at_block_boundaries() {
        let mut leading = AsciiText::default();
        let needle = "needle";
        let mut text = "x".repeat(COMPRESSED_BLOCK_SIZE + SNIPPET_CONTEXT);
        text.push_str(needle);
        text.push_str(&"x".repeat(200));
        leading.append_raw(&text);
        let at = COMPRESSED_BLOCK_SIZE + SNIPPET_CONTEXT;
        let snippet = leading.snippet_at(at, at + needle.len());
        assert!(
            snippet.starts_with('…'),
            "missing leading ellipsis: {snippet}"
        );

        let mut trailing = AsciiText::default();
        let end = COMPRESSED_BLOCK_SIZE - SNIPPET_CONTEXT;
        let at = end - needle.len();
        let mut text = "x".repeat(at);
        text.push_str(needle);
        text.push_str(&"x".repeat(200));
        trailing.append_raw(&text);
        let snippet = trailing.snippet_at(at, end);
        assert!(
            snippet.ends_with('…'),
            "missing trailing ellipsis: {snippet}"
        );
    }

    #[test]
    fn compressed_phrases_match_across_block_boundaries() {
        let mut ascii = AsciiText::default();
        let mut text = "x".repeat(COMPRESSED_BLOCK_SIZE - 3);
        text.push(' ');
        text.push_str("Alpha OMEGA");
        text.push(' ');
        text.push_str(&"y".repeat(COMPRESSED_BLOCK_SIZE));
        ascii.append_raw(&text);
        let first = Finder::new(b"alpha");
        assert_eq!(
            ascii.find_phrase("alpha", &first, 5, &["omega".to_string()]),
            Some((COMPRESSED_BLOCK_SIZE - 2, COMPRESSED_BLOCK_SIZE - 2 + 11))
        );
    }

    #[test]
    fn compressed_streaming_search_matches_plain_search() {
        let alphabet = b"abcde fg_-  ";
        let mut bytes = Vec::new();
        let mut state = 0x9e37_79b9_u64;
        while bytes.len() < COMPRESSED_BLOCK_SIZE * 2 + 512 {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            bytes.push(alphabet[(state >> 32) as usize % alphabet.len()]);
        }
        let injection = b" alpha -- omega ";
        let at = COMPRESSED_BLOCK_SIZE - 2;
        bytes.splice(at..at + injection.len(), injection.iter().copied());
        let text = String::from_utf8(bytes).unwrap();
        let mut ascii = AsciiText::default();
        ascii.append_raw(&text);

        for (first, rest) in [
            ("alpha", vec!["omega".to_string()]),
            ("missing", vec!["omega".to_string()]),
        ] {
            let finder = Finder::new(first.as_bytes());
            assert_eq!(
                ascii.find_phrase(first, &finder, first.len(), &rest),
                find_ascii_phrase(
                    &text,
                    first,
                    &finder,
                    first.len(),
                    AsciiNeedle::new(first),
                    &rest
                ),
                "phrase {first}"
            );
        }
        for start in [
            COMPRESSED_BLOCK_SIZE - 2,
            COMPRESSED_BLOCK_SIZE - 1,
            COMPRESSED_BLOCK_SIZE,
            COMPRESSED_BLOCK_SIZE + 1,
        ] {
            let needle = &text[start..start + 12];
            let finder = Finder::new(needle.as_bytes());
            let plain =
                find_ascii_case_insensitive(&text, needle, &finder, AsciiNeedle::new(needle))
                    .map(|at| (at, at + needle.len()));
            assert_eq!(
                ascii.find_needle(needle, &finder, needle.len()),
                plain,
                "needle at {start}"
            );
        }
    }

    #[test]
    fn append_compressed_preserves_boundary_context_after_a_one_byte_source_block() {
        let mut target = AsciiText::default();
        target.append_raw("za");
        target.compact();
        let mut source = AsciiText::default();
        source.append_raw("q");
        source.compact();
        source.append_raw(&"r".repeat(COMPRESSED_BLOCK_SIZE));
        target.append_compressed(source);

        let finder = Finder::new(b"aqr");
        assert_eq!(target.find_needle("aqr", &finder, 3), Some((1, 4)));
    }

    #[test]
    fn append_compressed_preserves_boundary_context_before_a_source_tail() {
        let mut target = AsciiText::default();
        target.append_raw("za");
        target.compact();
        let mut source = AsciiText::default();
        source.append_raw("q");
        source.compact();
        source.append_raw("r");
        target.append_compressed(source);

        let finder = Finder::new(b"aqr");
        assert_eq!(target.find_needle("aqr", &finder, 3), Some((1, 4)));
    }

    #[test]
    fn compressed_search_matches_when_only_the_term_suffix_crosses_into_the_next_block() {
        let needle = "bcclfxzvj";
        let mut plain = "x".repeat(COMPRESSED_BLOCK_SIZE - 4);
        plain.push_str(needle);
        plain.push_str(&"y".repeat(COMPRESSED_BLOCK_SIZE - 5));
        let mut text = AsciiText::default();
        text.append_raw(&plain);
        let finder = Finder::new(needle.as_bytes());
        assert_eq!(
            text.find_needle(needle, &finder, needle.len()),
            Some((
                COMPRESSED_BLOCK_SIZE - 4,
                COMPRESSED_BLOCK_SIZE - 4 + needle.len()
            ))
        );
    }

    fn reference_bloom_insert_bytes(bloom: &mut [u64; BLOOM_WORDS], bytes: &[u8]) {
        for window in bytes.windows(3) {
            bloom_insert(bloom, trigram_key(window));
        }
    }

    #[test]
    fn fused_bloom_insertion_matches_reference_bits() {
        for len in [64_usize, 65, 257, 1024] {
            let bytes: Vec<u8> = (0..len)
                .map(|index| {
                    let value = (index as u32).wrapping_mul(37).wrapping_add(11) % 52;
                    if value < 26 {
                        b'a' + value as u8
                    } else {
                        b'A' + (value - 26) as u8
                    }
                })
                .collect();
            let mut actual = [0_u64; BLOOM_WORDS];
            let mut expected = [0_u64; BLOOM_WORDS];
            let actual_bytes = bloom_insert_bytes(&mut actual, &bytes);
            reference_bloom_insert_bytes(&mut expected, &bytes);
            assert_eq!(actual, expected, "len {len}");
            let mut expected_bytes = [0_u64; 4];
            for byte in &bytes {
                let byte = usize::from(byte.to_ascii_lowercase());
                expected_bytes[byte / 64] |= 1_u64 << (byte % 64);
            }
            assert_eq!(actual_bytes, expected_bytes, "len {len} bytes");
        }
    }

    #[test]
    fn multi_term_compressed_search_falls_back_to_scattered_terms() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scattered.jsonl");
        let mut body = String::from("alpha ");
        body.push_str(&"filler ".repeat(COMPRESSED_BLOCK_SIZE / 4));
        body.push_str("omega");
        let mut text = String::from("{\"type\":\"session_meta\",\"payload\":{\"id\":\"x\"}}\n");
        text.push_str(&codex_line("assistant", &body));
        std::fs::write(&path, text).unwrap();
        let found = vec![found(Source::Codex(path), "scattered", "Scattered terms")];
        let mut index = SearchIndex::new();
        index.refresh(&found);
        let hits = index.search("alpha omega", 10);
        assert_eq!(hits.len(), 1);
        assert!(
            hits[0]
                .snippet
                .as_deref()
                .is_some_and(|snippet| snippet.contains("alpha"))
        );
    }

    #[test]
    fn compressed_ascii_text_matches_across_compressed_and_tail_boundaries() {
        let mut ascii = AsciiText::default();
        let first = format!("{}ab", "x".repeat(COMPRESSED_BLOCK_SIZE - 2));
        ascii.append_raw(&first);
        ascii.append_raw("\n");
        ascii.append_raw("tail start");
        let text = Text {
            compressed: Some(ascii),
            ..Text::default()
        };
        assert!(text.compressed.is_some());

        let needle = "ab\ntail start";
        let finder = Finder::new(needle.as_bytes());
        assert_eq!(
            text.find_needle(needle, &finder, needle.len()),
            Some((
                COMPRESSED_BLOCK_SIZE - 2,
                COMPRESSED_BLOCK_SIZE - 2 + needle.len()
            ))
        );
    }

    #[test]
    fn compressed_document_byte_gate_checks_the_uncompressed_tail() {
        let mut text = AsciiText::default();
        text.append_raw(&"x".repeat(COMPRESSED_BLOCK_SIZE));
        text.append_raw("ztail");
        assert!(text.document_can_match(b"z"));
        assert!(!text.document_can_match(b"q"));
    }

    #[test]
    fn compressed_document_trigram_gate_checks_the_uncompressed_tail() {
        let mut text = AsciiText::default();
        text.append_raw(&"abcx y z w ".repeat(3000));
        assert!(!text.original_tail.is_empty());
        assert!(text.document_can_match(b"abcx"));
        assert!(!text.document_can_match(b"abcxyzw"));
    }

    #[test]
    fn compressed_document_trigram_gate_checks_the_tail_boundary() {
        let mut text = AsciiText::default();
        let mut block = "x".repeat(COMPRESSED_BLOCK_SIZE - 2);
        block.push_str("ab");
        text.append_raw(&block);
        text.append_raw("cdef");
        assert!(!text.original_tail.is_empty());
        assert!(text.document_can_match(b"abc"));
    }

    #[test]
    fn compressed_tail_byte_filter_tracks_remainders() {
        let mut text = AsciiText::default();
        let mut original = "x".repeat(COMPRESSED_BLOCK_SIZE);
        original.push('z');
        text.append_raw(&original);
        assert!(byte_maybe(&text.tail_byte_filter, b'z'));
        assert!(!byte_maybe(&text.tail_byte_filter, b'q'));
        text.compact();
        assert!(!byte_maybe(&text.tail_byte_filter, b'z'));
        assert!(text.document_can_match(b"z"));
    }

    #[test]
    fn compressed_cached_chunks_preserve_boundary_matches() {
        let mut text = AsciiText::default();
        let mut original = String::from("alpha");
        original.push_str(&"x".repeat(8000 - original.len()));
        original.push('\n');
        original.push_str(&"x".repeat(8191 - original.len()));
        original.push('z');
        original.push('z');
        original.push_str(&"y".repeat(COMPRESSED_BLOCK_SIZE - original.len()));
        text.append_raw(&original);
        assert_eq!(text.blocks.len(), 1);

        let alpha = Finder::new(b"alpha");
        let zzz = Finder::new(b"zz");
        let mut cache = AsciiScanCache::default();
        assert_eq!(
            text.find_needle_from_with_cache(
                "alpha",
                &alpha,
                AsciiNeedle::new("alpha"),
                5,
                0,
                &mut cache
            ),
            Some((0, 5))
        );
        assert_eq!(cache.bytes.len(), 8192);
        assert_eq!(
            text.find_needle_from_with_cache("zz", &zzz, AsciiNeedle::new("zz"), 2, 0, &mut cache),
            Some((8191, 8193))
        );
    }

    #[test]
    fn compressed_cached_chunks_respect_later_search_offsets() {
        let mut text = AsciiText::default();
        let mut original = String::from("alpha");
        original.push_str(&"x".repeat(8000 - original.len()));
        original.push('\n');
        original.push_str(&"x".repeat(8192 - original.len()));
        original.push_str(&"y".repeat(COMPRESSED_BLOCK_SIZE - original.len()));
        text.append_raw(&original);

        let alpha = Finder::new(b"alpha");
        let yy = Finder::new(b"yy");
        let mut cache = AsciiScanCache::default();
        assert_eq!(
            text.find_needle_from_with_cache(
                "alpha",
                &alpha,
                AsciiNeedle::new("alpha"),
                5,
                0,
                &mut cache
            ),
            Some((0, 5))
        );
        assert_eq!(cache.bytes.len(), 8192);
        assert_eq!(
            text.find_needle_from_with_cache(
                "yy",
                &yy,
                AsciiNeedle::new("yy"),
                2,
                8200,
                &mut cache
            ),
            Some((8200, 8202))
        );
    }

    #[test]
    fn compressed_cached_chunks_do_not_match_across_skipped_bytes() {
        let mut text = AsciiText::default();
        let mut original = String::from("alpha");
        original.push_str(&"x".repeat(8191 - original.len()));
        original.push('z');
        original.push('z');
        original.push_str(&"y".repeat(COMPRESSED_BLOCK_SIZE - original.len()));
        text.append_raw(&original);

        let alpha = Finder::new(b"alpha");
        let zz = Finder::new(b"zz");
        let mut cache = AsciiScanCache::default();
        assert_eq!(
            text.find_needle_from_with_cache(
                "alpha",
                &alpha,
                AsciiNeedle::new("alpha"),
                5,
                0,
                &mut cache
            ),
            Some((0, 5))
        );
        assert_eq!(
            text.find_needle_from_with_cache(
                "zz",
                &zz,
                AsciiNeedle::new("zz"),
                2,
                8193,
                &mut cache
            ),
            None
        );
    }

    #[test]
    fn compressed_cached_scanning_matches_plain_offsets() {
        let alphabet = b"abcde fg";
        let mut bytes = Vec::new();
        let mut state = 0x853c_49e6_u64;
        while bytes.len() < COMPRESSED_BLOCK_SIZE * 2 + 128 {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            bytes.push(alphabet[(state >> 32) as usize % alphabet.len()]);
        }
        bytes[8191] = b'z';
        bytes[8192] = b'z';
        bytes[COMPRESSED_BLOCK_SIZE - 1] = b'q';
        bytes[COMPRESSED_BLOCK_SIZE] = b'r';
        let plain = String::from_utf8(bytes).unwrap();
        let mut text = AsciiText::default();
        text.append_raw(&plain);

        for needle in ["z", "zz", "qr", "alpha", &plain[5000..5012]] {
            let finder = Finder::new(needle.as_bytes());
            let mut cache = AsciiScanCache::default();
            let mut from = 0;
            for _ in 0..6 {
                let expected = plain[from..]
                    .find(needle)
                    .map(|at| (from + at, from + at + needle.len()));
                let actual = text.find_needle_from_with_cache(
                    needle,
                    &finder,
                    AsciiNeedle::new(needle),
                    needle.len(),
                    from,
                    &mut cache,
                );
                assert_eq!(actual, expected, "needle {needle:?} from {from}");
                let Some((_, end)) = expected else {
                    break;
                };
                from = end;
            }
        }
    }

    #[test]
    fn small_ascii_appends_keep_large_transcripts_compressed() {
        let mut target = Text::default();
        target.push(&"x".repeat(COMPRESSION_THRESHOLD + COMPRESSED_BLOCK_SIZE));
        target.compact();
        assert!(target.compressed.is_some());

        let mut source = Text::default();
        source.push("small append needle");
        target.extend(source);
        assert!(target.compressed.is_some());
        let needle = "small append needle";
        let finder = Finder::new(needle.as_bytes());
        assert!(target.find_needle(needle, &finder, needle.len()).is_some());

        let mut plain_target = Text::default();
        plain_target.push(&"a".repeat(COMPRESSION_THRESHOLD / 2));
        let mut plain_source = Text::default();
        plain_source.push(&"b".repeat(COMPRESSION_THRESHOLD / 2));
        plain_target.extend(plain_source);
        assert!(plain_target.compressed.is_some());
    }

    #[test]
    fn compressed_ascii_text_preserves_snippets_and_phrase_order() {
        let mut text = Text::default();
        let first = format!("{} alpha", "x".repeat(COMPRESSED_BLOCK_SIZE - 6));
        text.push(&first);
        for index in 0..900 {
            text.push(&format!("padding line {index:04} padding padding padding"));
        }
        text.push("omega ending");
        text.compact();

        let phrase = Matcher::new("\"alpha padding line 0000\"");
        let Some((at, end)) = find_text_requirement(
            &text,
            &phrase.requirements[0],
            &mut AsciiScanCache::default(),
        ) else {
            panic!("compressed phrase should match");
        };
        let snippet = text.snippet_at(at, end);
        assert!(snippet.contains("alpha"));
        assert!(snippet.contains("padding line 0000"));
    }
    #[test]
    fn append_compressed_preserves_ungrouped_source_bloom_bits() {
        let mut target = AsciiText::default();
        for block in ["aa", "bb", "cc"] {
            target.append_raw(block);
            target.compact();
        }
        let mut source = AsciiText::default();
        for block in ["dd", "ee", "ff", "gg", "zzneedle"] {
            source.append_raw(block);
            source.compact();
        }
        target.append_compressed(source);

        let needle = "zzneedle";
        let finder = Finder::new(needle.as_bytes());
        assert_eq!(
            target.find_needle(needle, &finder, needle.len()),
            Some((14, 22))
        );
    }

    #[test]
    fn compressed_appends_preserve_cross_owner_boundary_matches() {
        let mut left = AsciiText::default();
        left.append_raw(&format!("{}ab", "x".repeat(COMPRESSED_BLOCK_SIZE - 2)));
        left.compact();
        let mut right = AsciiText::default();
        right.append_raw(&format!("c{}", "y".repeat(COMPRESSED_BLOCK_SIZE - 1)));
        right.compact();
        left.append_compressed(right);
        let needle = "abc";
        let finder = Finder::new(needle.as_bytes());
        assert_eq!(
            left.find_needle(needle, &finder, needle.len()),
            Some((COMPRESSED_BLOCK_SIZE - 2, COMPRESSED_BLOCK_SIZE + 1))
        );
    }
}

#[cfg(test)]
#[path = "search_properties.rs"]
mod properties;
