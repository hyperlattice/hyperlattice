use crate::ids::WorkerId;
use crate::orchestration::ContextEntry;
use crate::orchestration_codec::CompactTimestamp;
use chrono::{DateTime, Utc};
use hashbrown::HashMap;
use std::fmt;
use std::sync::Arc;

const MAGIC: &[u8; 4] = b"HLCE";
const VERSION: u8 = 1;
const MAX_VARINT_BYTES: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryJournalCodecError {
    InvalidMagic,
    UnsupportedVersion(u8),
    Truncated,
    InvalidVarInt,
    InvalidUtf8,
    InvalidCompression,
    CompressedJournalTooLarge {
        uncompressed_bytes: usize,
        maximum_bytes: usize,
    },
    AllocationFailed,
    TrailingBytes(usize),
    TimestampOutOfRange,
}

impl fmt::Display for EntryJournalCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => write!(f, "invalid context entry journal magic"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported context entry journal version {version}")
            }
            Self::Truncated => write!(f, "truncated context entry journal"),
            Self::InvalidVarInt => write!(f, "invalid variable-length integer"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 in context entry journal"),
            Self::InvalidCompression => write!(f, "invalid LZ4-compressed context entry journal"),
            Self::CompressedJournalTooLarge {
                uncompressed_bytes,
                maximum_bytes,
            } => write!(
                f,
                "compressed context entry journal expands to {uncompressed_bytes} bytes, above the {maximum_bytes} byte limit"
            ),
            Self::AllocationFailed => write!(f, "unable to allocate context entry journal tables"),
            Self::TrailingBytes(count) => {
                write!(f, "{count} trailing bytes after context entry journal")
            }
            Self::TimestampOutOfRange => {
                write!(
                    f,
                    "timestamp is outside the context entry journal nanosecond range"
                )
            }
        }
    }
}

impl std::error::Error for EntryJournalCodecError {}

fn write_uvarint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn unzigzag(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

fn write_svarint(out: &mut Vec<u8>, value: i64) {
    write_uvarint(out, zigzag(value));
}

fn integer_width(maximum: u64) -> u8 {
    if maximum <= u64::from(u8::MAX) {
        1
    } else if maximum <= u64::from(u16::MAX) {
        2
    } else if maximum <= u64::from(u32::MAX) {
        4
    } else {
        8
    }
}

fn write_fixed_uint(out: &mut Vec<u8>, value: u64, width: u8) {
    match width {
        1 => out.push(value as u8),
        2 => out.extend_from_slice(&(value as u16).to_le_bytes()),
        4 => out.extend_from_slice(&(value as u32).to_le_bytes()),
        8 => out.extend_from_slice(&value.to_le_bytes()),
        _ => unreachable!("invalid integer width"),
    }
}

fn timestamp_nanos(at: DateTime<Utc>) -> Result<i64, EntryJournalCodecError> {
    at.timestamp_nanos_opt()
        .ok_or(EntryJournalCodecError::TimestampOutOfRange)
}

#[derive(Default)]
struct Interner<'a> {
    indices: HashMap<&'a str, u32>,
    values: Vec<&'a str>,
}

impl<'a> Interner<'a> {
    fn intern(&mut self, value: &'a str) {
        if !self.indices.contains_key(value) {
            let index = self.values.len() as u32;
            self.indices.insert(value, index);
            self.values.push(value);
        }
    }
}

fn collect_tables<'a>(entries: &'a [ContextEntry]) -> (Interner<'a>, Vec<WorkerId>) {
    let mut interner = Interner::default();
    let mut workers = Vec::new();
    let mut worker_indices = HashMap::new();
    for entry in entries {
        interner.intern(&entry.key);
        interner.intern(&entry.value);
        if let Some(worker) = entry.author_worker
            && !worker_indices.contains_key(&worker)
        {
            worker_indices.insert(worker, workers.len() as u32);
            workers.push(worker);
        }
    }
    (interner, workers)
}

pub fn encode_context_entry_journal(
    entries: &[ContextEntry],
) -> Result<Vec<u8>, EntryJournalCodecError> {
    let (interner, workers) = collect_tables(entries);
    let mut worker_indices = HashMap::new();
    for (index, worker) in workers.iter().enumerate() {
        worker_indices.insert(*worker, index as u64);
    }

    let first_version = entries.first().map(|entry| entry.version).unwrap_or(0);
    let mut version_deltas = Vec::with_capacity(entries.len().saturating_sub(1));
    let mut maximum_version_delta = 0u64;
    let first_time = entries
        .first()
        .map(|entry| timestamp_nanos(entry.updated_at))
        .transpose()?
        .unwrap_or(0);
    let mut time_deltas = Vec::with_capacity(entries.len().saturating_sub(1));
    let mut maximum_time_delta = 0u64;
    for pair in entries.windows(2) {
        let version_delta = zigzag(pair[1].version.wrapping_sub(pair[0].version) as i64);
        maximum_version_delta = maximum_version_delta.max(version_delta);
        version_deltas.push(version_delta);

        let time_delta = zigzag(
            timestamp_nanos(pair[1].updated_at)?
                .checked_sub(timestamp_nanos(pair[0].updated_at)?)
                .ok_or(EntryJournalCodecError::TimestampOutOfRange)?,
        );
        maximum_time_delta = maximum_time_delta.max(time_delta);
        time_deltas.push(time_delta);
    }

    let string_width = integer_width(interner.values.len().saturating_sub(1) as u64);
    let worker_width = integer_width(workers.len() as u64);
    let constant_version_delta = if !version_deltas.is_empty()
        && version_deltas
            .iter()
            .all(|delta| *delta == version_deltas[0])
    {
        Some(version_deltas[0])
    } else {
        None
    };
    let constant_time_delta =
        if !time_deltas.is_empty() && time_deltas.iter().all(|delta| *delta == time_deltas[0]) {
            Some(time_deltas[0])
        } else {
            None
        };
    let version_width = constant_version_delta
        .map(|_| 0)
        .unwrap_or_else(|| integer_width(maximum_version_delta));
    let time_width = constant_time_delta
        .map(|_| 0)
        .unwrap_or_else(|| integer_width(maximum_time_delta));
    let mut out = Vec::with_capacity(64 + entries.len() * 8);
    out.extend_from_slice(MAGIC);
    out.push(VERSION);

    write_uvarint(&mut out, interner.values.len() as u64);
    for value in &interner.values {
        write_uvarint(&mut out, value.len() as u64);
        out.extend_from_slice(value.as_bytes());
    }
    write_uvarint(&mut out, workers.len() as u64);
    for worker in &workers {
        out.extend_from_slice(worker.0.as_bytes());
    }

    write_uvarint(&mut out, entries.len() as u64);
    out.push(string_width);
    out.push(string_width);
    out.push(worker_width);
    out.push(version_width);
    out.push(time_width);
    write_uvarint(&mut out, first_version);
    if version_width == 0 {
        write_uvarint(&mut out, constant_version_delta.unwrap_or(0));
    }
    write_svarint(&mut out, first_time);
    if time_width == 0 {
        write_uvarint(&mut out, constant_time_delta.unwrap_or(0));
    }
    for entry in entries {
        write_fixed_uint(
            &mut out,
            u64::from(interner.indices[entry.key.as_ref()]),
            string_width,
        );
    }
    for entry in entries {
        write_fixed_uint(
            &mut out,
            u64::from(interner.indices[entry.value.as_ref()]),
            string_width,
        );
    }
    for entry in entries {
        let encoded_worker = entry
            .author_worker
            .map(|worker| worker_indices[&worker] + 1)
            .unwrap_or(0);
        write_fixed_uint(&mut out, encoded_worker, worker_width);
    }
    if version_width != 0 {
        for delta in version_deltas {
            write_fixed_uint(&mut out, delta, version_width);
        }
    }
    if time_width != 0 {
        for delta in time_deltas {
            write_fixed_uint(&mut out, delta, time_width);
        }
    }
    Ok(out)
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.position
    }

    fn byte(&mut self) -> Result<u8, EntryJournalCodecError> {
        let byte = *self
            .bytes
            .get(self.position)
            .ok_or(EntryJournalCodecError::Truncated)?;
        self.position += 1;
        Ok(byte)
    }

    fn bytes(&mut self, len: usize) -> Result<&'a [u8], EntryJournalCodecError> {
        if self.remaining() < len {
            return Err(EntryJournalCodecError::Truncated);
        }
        let start = self.position;
        self.position += len;
        Ok(&self.bytes[start..start + len])
    }

    fn uvarint(&mut self) -> Result<u64, EntryJournalCodecError> {
        let first = self.byte()?;
        if first < 0x80 {
            return Ok(u64::from(first));
        }
        let mut value = u64::from(first & 0x7f);
        for shift in (7..MAX_VARINT_BYTES * 7).step_by(7) {
            let byte = self.byte()?;
            let low = u64::from(byte & 0x7f);
            if shift == 63 && low > 1 {
                return Err(EntryJournalCodecError::InvalidVarInt);
            }
            value |= low << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(EntryJournalCodecError::InvalidVarInt)
    }

    fn count(&mut self) -> Result<usize, EntryJournalCodecError> {
        let count =
            usize::try_from(self.uvarint()?).map_err(|_| EntryJournalCodecError::InvalidVarInt)?;
        if count > self.remaining() {
            return Err(EntryJournalCodecError::Truncated);
        }
        Ok(count)
    }

    fn fixed_uint(&mut self, width: u8) -> Result<u64, EntryJournalCodecError> {
        match width {
            1 => Ok(u64::from(self.byte()?)),
            2 => Ok(u64::from(u16::from_le_bytes(
                self.bytes(2)?.try_into().unwrap(),
            ))),
            4 => Ok(u64::from(u32::from_le_bytes(
                self.bytes(4)?.try_into().unwrap(),
            ))),
            8 => Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap())),
            _ => Err(EntryJournalCodecError::InvalidVarInt),
        }
    }

    fn uuid(&mut self) -> Result<uuid::Uuid, EntryJournalCodecError> {
        Ok(uuid::Uuid::from_bytes(self.bytes(16)?.try_into().unwrap()))
    }

    fn svarint(&mut self) -> Result<i64, EntryJournalCodecError> {
        Ok(unzigzag(self.uvarint()?))
    }
}

fn read_borrowed_string_table<'a>(
    reader: &mut Reader<'a>,
) -> Result<Vec<&'a str>, EntryJournalCodecError> {
    let count = reader.count()?;
    let mut strings = Vec::new();
    strings
        .try_reserve(count)
        .map_err(|_| EntryJournalCodecError::AllocationFailed)?;
    for _ in 0..count {
        let len = usize::try_from(reader.uvarint()?)
            .map_err(|_| EntryJournalCodecError::InvalidVarInt)?;
        strings.push(
            std::str::from_utf8(reader.bytes(len)?)
                .map_err(|_| EntryJournalCodecError::InvalidUtf8)?,
        );
    }
    Ok(strings)
}

fn read_worker_table(reader: &mut Reader<'_>) -> Result<Vec<WorkerId>, EntryJournalCodecError> {
    let count =
        usize::try_from(reader.uvarint()?).map_err(|_| EntryJournalCodecError::InvalidVarInt)?;
    if count > reader.remaining() / 16 {
        return Err(EntryJournalCodecError::Truncated);
    }
    let mut workers = Vec::new();
    workers
        .try_reserve(count)
        .map_err(|_| EntryJournalCodecError::AllocationFailed)?;
    for _ in 0..count {
        workers.push(WorkerId(reader.uuid()?));
    }
    Ok(workers)
}

struct JournalHeader<'a> {
    strings: Vec<&'a str>,
    workers: Vec<WorkerId>,
    entry_count: usize,
    key_width: u8,
    value_width: u8,
    worker_width: u8,
    version_width: u8,
    time_width: u8,
    first_version: u64,
    first_time: i64,
    constant_version_delta: u64,
    constant_time_delta: u64,
}

fn read_header<'a>(
    bytes: &'a [u8],
) -> Result<(Reader<'a>, JournalHeader<'a>), EntryJournalCodecError> {
    let mut reader = Reader::new(bytes);
    if reader.bytes(MAGIC.len())? != MAGIC {
        return Err(EntryJournalCodecError::InvalidMagic);
    }
    let version = reader.byte()?;
    if version != VERSION {
        return Err(EntryJournalCodecError::UnsupportedVersion(version));
    }
    let strings = read_borrowed_string_table(&mut reader)?;
    let workers = read_worker_table(&mut reader)?;
    let entry_count = reader.count()?;
    let key_width = reader.byte()?;
    let value_width = reader.byte()?;
    let worker_width = reader.byte()?;
    let version_width = reader.byte()?;
    let time_width = reader.byte()?;
    for width in [key_width, value_width, worker_width] {
        if !matches!(width, 1 | 2 | 4 | 8) {
            return Err(EntryJournalCodecError::InvalidVarInt);
        }
    }
    for width in [version_width, time_width] {
        if !matches!(width, 0 | 1 | 2 | 4 | 8) {
            return Err(EntryJournalCodecError::InvalidVarInt);
        }
    }
    let first_version = reader.uvarint()?;
    let constant_version_delta = if version_width == 0 {
        reader.uvarint()?
    } else {
        0
    };
    let first_time = reader.svarint()?;
    let constant_time_delta = if time_width == 0 {
        reader.uvarint()?
    } else {
        0
    };
    Ok((
        reader,
        JournalHeader {
            strings,
            workers,
            entry_count,
            key_width,
            value_width,
            worker_width,
            version_width,
            time_width,
            first_version,
            first_time,
            constant_version_delta,
            constant_time_delta,
        },
    ))
}

struct Columns<'a> {
    keys: Reader<'a>,
    values: Reader<'a>,
    workers: Reader<'a>,
    versions: Reader<'a>,
    times: Reader<'a>,
}

fn read_columns<'a>(
    reader: &mut Reader<'a>,
    header: &JournalHeader<'a>,
) -> Result<Columns<'a>, EntryJournalCodecError> {
    let column_len = |width: u8| {
        header
            .entry_count
            .checked_mul(usize::from(width))
            .ok_or(EntryJournalCodecError::InvalidVarInt)
    };
    Ok(Columns {
        keys: Reader::new(reader.bytes(column_len(header.key_width)?)?),
        values: Reader::new(reader.bytes(column_len(header.value_width)?)?),
        workers: Reader::new(reader.bytes(column_len(header.worker_width)?)?),
        versions: Reader::new(
            reader.bytes(
                header
                    .entry_count
                    .saturating_sub(1)
                    .checked_mul(usize::from(header.version_width))
                    .ok_or(EntryJournalCodecError::InvalidVarInt)?,
            )?,
        ),
        times: Reader::new(
            reader.bytes(
                header
                    .entry_count
                    .saturating_sub(1)
                    .checked_mul(usize::from(header.time_width))
                    .ok_or(EntryJournalCodecError::InvalidVarInt)?,
            )?,
        ),
    })
}

fn string_at<'a>(strings: &[&'a str], index: u64) -> Result<&'a str, EntryJournalCodecError> {
    strings
        .get(usize::try_from(index).map_err(|_| EntryJournalCodecError::InvalidVarInt)?)
        .copied()
        .ok_or(EntryJournalCodecError::InvalidVarInt)
}

fn worker_at(
    workers: &[WorkerId],
    encoded: u64,
) -> Result<Option<WorkerId>, EntryJournalCodecError> {
    if encoded == 0 {
        return Ok(None);
    }
    workers
        .get(usize::try_from(encoded - 1).map_err(|_| EntryJournalCodecError::InvalidVarInt)?)
        .copied()
        .map(Some)
        .ok_or(EntryJournalCodecError::InvalidVarInt)
}

#[inline(always)]
fn chunk_uint<const WIDTH: u8>(chunk: &[u8]) -> u64 {
    match WIDTH {
        1 => u64::from(chunk[0]),
        2 => u64::from(u16::from_le_bytes(chunk.try_into().unwrap())),
        4 => u64::from(u32::from_le_bytes(chunk.try_into().unwrap())),
        8 => u64::from_le_bytes(chunk.try_into().unwrap()),
        _ => unreachable!("invalid integer width"),
    }
}

#[inline(always)]
fn chunk_index<const WIDTH: u8>(chunk: &[u8]) -> Result<usize, EntryJournalCodecError> {
    let value = chunk_uint::<WIDTH>(chunk);
    if WIDTH <= 4 {
        Ok(value as usize)
    } else {
        usize::try_from(value).map_err(|_| EntryJournalCodecError::InvalidVarInt)
    }
}

pub trait ContextEntryJournalVisitor {
    fn context_entry(
        &mut self,
        _key: &str,
        _value: &str,
        _author_worker: Option<WorkerId>,
        _version: u64,
        _updated_at: CompactTimestamp,
    ) {
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_columns_fixed<
    V: ContextEntryJournalVisitor,
    const KEY_WIDTH: u8,
    const VALUE_WIDTH: u8,
    const WORKER_WIDTH: u8,
    const VERSION_WIDTH: u8,
    const TIME_WIDTH: u8,
>(
    header: &JournalHeader<'_>,
    columns: &mut Columns<'_>,
    visitor: &mut V,
) -> Result<(), EntryJournalCodecError> {
    let mut previous_version = header.first_version;
    let mut previous_time = header.first_time;
    let mut key_chunks = columns.keys.bytes.chunks_exact(usize::from(KEY_WIDTH));
    let mut value_chunks = columns.values.bytes.chunks_exact(usize::from(VALUE_WIDTH));
    let mut worker_chunks = columns
        .workers
        .bytes
        .chunks_exact(usize::from(WORKER_WIDTH));
    let empty: &[u8] = &[];
    let mut version_chunks = if VERSION_WIDTH == 0 {
        empty.chunks_exact(1)
    } else {
        columns
            .versions
            .bytes
            .chunks_exact(usize::from(VERSION_WIDTH))
    };
    let mut time_chunks = if TIME_WIDTH == 0 {
        empty.chunks_exact(1)
    } else {
        columns.times.bytes.chunks_exact(usize::from(TIME_WIDTH))
    };
    let mut nanos = previous_time;
    for index in 0..header.entry_count {
        let key_index =
            chunk_index::<KEY_WIDTH>(key_chunks.next().ok_or(EntryJournalCodecError::Truncated)?)?;
        let value_index = chunk_index::<VALUE_WIDTH>(
            value_chunks
                .next()
                .ok_or(EntryJournalCodecError::Truncated)?,
        )?;
        let author_worker = worker_at(
            &header.workers,
            chunk_uint::<WORKER_WIDTH>(
                worker_chunks
                    .next()
                    .ok_or(EntryJournalCodecError::Truncated)?,
            ),
        )?;
        if index != 0 {
            let version_delta = if VERSION_WIDTH == 0 {
                unzigzag(header.constant_version_delta)
            } else {
                unzigzag(chunk_uint::<VERSION_WIDTH>(
                    version_chunks
                        .next()
                        .ok_or(EntryJournalCodecError::Truncated)?,
                ))
            };
            previous_version = ((previous_version as i64).wrapping_add(version_delta)) as u64;
            let time_delta = if TIME_WIDTH == 0 {
                unzigzag(header.constant_time_delta)
            } else {
                unzigzag(chunk_uint::<TIME_WIDTH>(
                    time_chunks
                        .next()
                        .ok_or(EntryJournalCodecError::Truncated)?,
                ))
            };
            nanos = previous_time
                .checked_add(time_delta)
                .ok_or(EntryJournalCodecError::InvalidVarInt)?;
            previous_time = nanos;
        }
        visitor.context_entry(
            string_at(&header.strings, key_index as u64)?,
            string_at(&header.strings, value_index as u64)?,
            author_worker,
            previous_version,
            CompactTimestamp(nanos),
        );
    }
    Ok(())
}

pub fn scan_context_entry_journal<V: ContextEntryJournalVisitor>(
    bytes: &[u8],
    visitor: &mut V,
) -> Result<(), EntryJournalCodecError> {
    let (mut reader, header) = read_header(bytes)?;
    let mut columns = read_columns(&mut reader, &header)?;
    macro_rules! scan_fixed {
        ($key:literal, $value:literal, $worker:literal, $version:literal, $time:literal) => {{
            scan_columns_fixed::<V, $key, $value, $worker, $version, $time>(
                &header,
                &mut columns,
                visitor,
            )?;
            if reader.remaining() != 0 {
                return Err(EntryJournalCodecError::TrailingBytes(reader.remaining()));
            }
            return Ok(());
        }};
    }
    match (
        header.key_width,
        header.value_width,
        header.worker_width,
        header.version_width,
        header.time_width,
    ) {
        (2, 2, 1, 1, 1) => scan_fixed!(2, 2, 1, 1, 1),
        (1, 1, 1, 1, 1) => scan_fixed!(1, 1, 1, 1, 1),
        (2, 2, 1, 2, 1) => scan_fixed!(2, 2, 1, 2, 1),
        (1, 1, 1, 2, 1) => scan_fixed!(1, 1, 1, 2, 1),
        (2, 2, 1, 1, 0) => scan_fixed!(2, 2, 1, 1, 0),
        (1, 1, 1, 1, 0) => scan_fixed!(1, 1, 1, 1, 0),
        (2, 2, 1, 2, 0) => scan_fixed!(2, 2, 1, 2, 0),
        (1, 1, 1, 2, 0) => scan_fixed!(1, 1, 1, 2, 0),
        (2, 2, 1, 0, 0) => scan_fixed!(2, 2, 1, 0, 0),
        (1, 1, 1, 0, 0) => scan_fixed!(1, 1, 1, 0, 0),
        _ => {}
    }

    let mut previous_version = header.first_version;
    let mut previous_time = header.first_time;
    let mut nanos = previous_time;
    for index in 0..header.entry_count {
        let key_index = columns.keys.fixed_uint(header.key_width)?;
        let value_index = columns.values.fixed_uint(header.value_width)?;
        let author_worker = worker_at(
            &header.workers,
            columns.workers.fixed_uint(header.worker_width)?,
        )?;
        if index != 0 {
            let version_delta = if header.version_width == 0 {
                unzigzag(header.constant_version_delta)
            } else {
                unzigzag(columns.versions.fixed_uint(header.version_width)?)
            };
            previous_version = ((previous_version as i64).wrapping_add(version_delta)) as u64;
            let time_delta = if header.time_width == 0 {
                unzigzag(header.constant_time_delta)
            } else {
                unzigzag(columns.times.fixed_uint(header.time_width)?)
            };
            nanos = previous_time
                .checked_add(time_delta)
                .ok_or(EntryJournalCodecError::InvalidVarInt)?;
            previous_time = nanos;
        }
        visitor.context_entry(
            string_at(&header.strings, key_index)?,
            string_at(&header.strings, value_index)?,
            author_worker,
            previous_version,
            CompactTimestamp(nanos),
        );
    }
    if reader.remaining() != 0 {
        return Err(EntryJournalCodecError::TrailingBytes(reader.remaining()));
    }
    Ok(())
}

pub fn decode_context_entry_journal(
    bytes: &[u8],
) -> Result<Vec<ContextEntry>, EntryJournalCodecError> {
    struct DecodeVisitor {
        entries: Vec<ContextEntry>,
        strings: HashMap<Arc<str>, Arc<str>>,
    }
    impl DecodeVisitor {
        fn intern(&mut self, text: &str) -> Arc<str> {
            if let Some(shared) = self.strings.get(text) {
                return shared.clone();
            }
            let shared: Arc<str> = Arc::from(text);
            self.strings.insert(shared.clone(), shared.clone());
            shared
        }
    }
    impl ContextEntryJournalVisitor for DecodeVisitor {
        fn context_entry(
            &mut self,
            key: &str,
            value: &str,
            author_worker: Option<WorkerId>,
            version: u64,
            updated_at: CompactTimestamp,
        ) {
            let key = self.intern(key);
            let value = self.intern(value);
            self.entries.push(ContextEntry {
                key,
                value,
                author_worker,
                version,
                updated_at: updated_at.to_datetime(),
            });
        }
    }
    let entry_count = {
        let (_, header) = read_header(bytes)?;
        header.entry_count
    };
    let mut entries = Vec::new();
    entries
        .try_reserve(entry_count)
        .map_err(|_| EntryJournalCodecError::AllocationFailed)?;
    let mut visitor = DecodeVisitor {
        entries,
        strings: HashMap::new(),
    };
    scan_context_entry_journal(bytes, &mut visitor)?;
    Ok(visitor.entries)
}

pub const MAX_COMPRESSED_ENTRY_JOURNAL_EXPANSION: usize = 256 * 1024 * 1024;

pub fn encode_context_entry_journal_lz4(
    entries: &[ContextEntry],
) -> Result<Vec<u8>, EntryJournalCodecError> {
    Ok(lz4_flex::block::compress_prepend_size(
        &encode_context_entry_journal(entries)?,
    ))
}

pub fn decode_context_entry_journal_lz4_with_limit(
    bytes: &[u8],
    maximum_uncompressed_bytes: usize,
) -> Result<Vec<u8>, EntryJournalCodecError> {
    if bytes.len() < 4 {
        return Err(EntryJournalCodecError::InvalidCompression);
    }
    let uncompressed_bytes = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    if uncompressed_bytes > maximum_uncompressed_bytes {
        return Err(EntryJournalCodecError::CompressedJournalTooLarge {
            uncompressed_bytes,
            maximum_bytes: maximum_uncompressed_bytes,
        });
    }
    lz4_flex::block::decompress_size_prepended(bytes)
        .map_err(|_| EntryJournalCodecError::InvalidCompression)
}

pub fn decode_context_entry_journal_lz4(
    bytes: &[u8],
) -> Result<Vec<ContextEntry>, EntryJournalCodecError> {
    let raw =
        decode_context_entry_journal_lz4_with_limit(bytes, MAX_COMPRESSED_ENTRY_JOURNAL_EXPANSION)?;
    decode_context_entry_journal(&raw)
}

pub fn scan_context_entry_journal_lz4<V: ContextEntryJournalVisitor>(
    bytes: &[u8],
    visitor: &mut V,
) -> Result<(), EntryJournalCodecError> {
    let raw =
        decode_context_entry_journal_lz4_with_limit(bytes, MAX_COMPRESSED_ENTRY_JOURNAL_EXPANSION)?;
    scan_context_entry_journal(&raw, visitor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time() -> DateTime<Utc> {
        DateTime::from_timestamp(1_786_000_000, 123_456_789).unwrap()
    }

    fn sample_entries() -> Vec<ContextEntry> {
        (0..8)
            .map(|index| ContextEntry {
                key: Arc::from(format!("decision/{}", index % 2)),
                value: Arc::from(format!("value/{}", index % 3)),
                author_worker: (index % 2 == 0).then(|| WorkerId::from_u128(1)),
                version: index as u64 + 1,
                updated_at: time(),
            })
            .collect()
    }

    #[test]
    fn entry_journal_round_trips() {
        let entries = sample_entries();
        let encoded = encode_context_entry_journal(&entries).unwrap();
        assert_eq!(decode_context_entry_journal(&encoded).unwrap(), entries);
    }

    #[test]
    fn lz4_entry_journal_round_trips_and_enforces_limit() {
        let entries = sample_entries();
        let raw = encode_context_entry_journal(&entries).unwrap();
        let compressed = encode_context_entry_journal_lz4(&entries).unwrap();
        assert_eq!(
            decode_context_entry_journal_lz4(&compressed).unwrap(),
            entries
        );
        assert!(matches!(
            decode_context_entry_journal_lz4_with_limit(&compressed, raw.len() - 1),
            Err(EntryJournalCodecError::CompressedJournalTooLarge { .. })
        ));
    }

    #[test]
    fn scan_visits_every_entry() {
        struct Visitor {
            count: usize,
            versions: u64,
        }
        impl ContextEntryJournalVisitor for Visitor {
            fn context_entry(
                &mut self,
                _key: &str,
                _value: &str,
                _author_worker: Option<WorkerId>,
                version: u64,
                _updated_at: CompactTimestamp,
            ) {
                self.count += 1;
                self.versions += version;
            }
        }
        let entries = sample_entries();
        let compressed = encode_context_entry_journal_lz4(&entries).unwrap();
        let mut visitor = Visitor {
            count: 0,
            versions: 0,
        };
        scan_context_entry_journal_lz4(&compressed, &mut visitor).unwrap();
        assert_eq!(visitor.count, entries.len());
        assert_eq!(visitor.versions, 36);
    }

    #[test]
    fn decoded_repeated_text_shares_allocations() {
        let shared_key: Arc<str> = Arc::from("shared-key");
        let shared_value: Arc<str> = Arc::from("shared-value");
        let entries = (0..4)
            .map(|index| ContextEntry {
                key: Arc::from(shared_key.as_ref()),
                value: Arc::from(shared_value.as_ref()),
                author_worker: None,
                version: index as u64,
                updated_at: time(),
            })
            .collect::<Vec<_>>();
        let decoded =
            decode_context_entry_journal(&encode_context_entry_journal(&entries).unwrap()).unwrap();
        assert!(Arc::ptr_eq(&decoded[0].key, &decoded[1].key));
        assert!(Arc::ptr_eq(&decoded[0].value, &decoded[1].value));
    }

    #[test]
    fn constant_delta_columns_round_trip_in_fallback_scanner() {
        let entries = (0..300)
            .map(|index| ContextEntry {
                key: Arc::from("key"),
                value: Arc::from("value"),
                author_worker: Some(WorkerId::from_u128(index as u128 + 1)),
                version: index as u64 + 1,
                updated_at: time(),
            })
            .collect::<Vec<_>>();
        let encoded = encode_context_entry_journal(&entries).unwrap();
        assert_eq!(decode_context_entry_journal(&encoded).unwrap(), entries);
    }

    #[test]
    fn nonmonotonic_versions_and_timestamps_round_trip() {
        let base = time();
        let entries = vec![
            ContextEntry {
                key: Arc::from("a"),
                value: Arc::from("one"),
                author_worker: None,
                version: u64::MAX - 2,
                updated_at: base,
            },
            ContextEntry {
                key: Arc::from("b"),
                value: Arc::from("two"),
                author_worker: None,
                version: 3,
                updated_at: base - chrono::Duration::microseconds(50),
            },
            ContextEntry {
                key: Arc::from("a"),
                value: Arc::from("three"),
                author_worker: None,
                version: 1,
                updated_at: base + chrono::Duration::microseconds(25),
            },
        ];
        let encoded = encode_context_entry_journal(&entries).unwrap();
        assert_eq!(decode_context_entry_journal(&encoded).unwrap(), entries);
    }

    #[test]
    fn truncated_and_trailing_journals_are_rejected() {
        let entries = sample_entries();
        let encoded = encode_context_entry_journal(&entries).unwrap();
        assert!(matches!(
            decode_context_entry_journal(&encoded[..encoded.len() - 1]),
            Err(EntryJournalCodecError::Truncated)
        ));
        let mut trailing = encoded;
        trailing.push(0);
        assert!(matches!(
            decode_context_entry_journal(&trailing),
            Err(EntryJournalCodecError::TrailingBytes(1))
        ));
    }
}
