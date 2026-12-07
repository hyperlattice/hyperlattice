use crate::ids::WorkerId;
use crate::orchestration::ContextEntry;
use crate::orchestration_codec::CompactTimestamp;
use chrono::{DateTime, Utc};
use hashbrown::HashMap;
use std::fmt;
use std::sync::Arc;

const MAGIC: &[u8; 4] = b"HLCE";
const VERSION: u8 = 2;
const MAX_VARINT_BYTES: usize = 10;
pub const DEFAULT_ENTRY_JOURNAL_ROW_LIMIT: usize = 1_048_576;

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
    TooManyEntries {
        entry_count: usize,
        maximum_entries: usize,
    },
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
            Self::TooManyEntries {
                entry_count,
                maximum_entries,
            } => write!(
                f,
                "context entry journal has {entry_count} entries, above the {maximum_entries} entry limit"
            ),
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

const DELTA_COLUMN: u8 = 0x80;

fn modular_delta(previous: u64, current: u64, modulus: u64) -> i64 {
    let forward = if current >= previous {
        current - previous
    } else {
        modulus - (previous - current)
    };
    if forward <= modulus / 2 {
        forward as i64
    } else {
        forward as i64 - modulus as i64
    }
}

struct ReferenceColumn {
    width_byte: u8,
    first: u64,
    base: u64,
    modulus: u64,
    constant_delta: u64,
    deltas: Vec<u64>,
}

fn analyze_reference_column(
    entry_count: usize,
    reference_at: &impl Fn(usize) -> u64,
    absolute_width: u8,
) -> ReferenceColumn {
    if entry_count < 2 {
        return ReferenceColumn {
            width_byte: absolute_width,
            first: 0,
            base: 0,
            modulus: 0,
            constant_delta: 0,
            deltas: Vec::new(),
        };
    }
    let mut base = u64::MAX;
    let mut maximum_reference = 0u64;
    for index in 0..entry_count {
        let reference = reference_at(index);
        base = base.min(reference);
        maximum_reference = maximum_reference.max(reference);
    }
    let ring = maximum_reference - base + 1;
    let mut maximum_delta = 0u64;
    let mut first_delta = None;
    let mut constant = true;
    let mut previous = reference_at(0) - base;
    for index in 1..entry_count {
        let current = reference_at(index) - base;
        let delta = zigzag(modular_delta(previous, current, ring));
        maximum_delta = maximum_delta.max(delta);
        if let Some(first) = first_delta {
            constant &= delta == first;
        } else {
            first_delta = Some(delta);
        }
        previous = current;
    }
    let constant_delta = constant.then_some(first_delta.unwrap_or(0));
    let deltas = if constant_delta.is_some() {
        Vec::new()
    } else {
        let mut deltas = Vec::with_capacity(entry_count - 1);
        let mut previous = reference_at(0) - base;
        for index in 1..entry_count {
            let current = reference_at(index) - base;
            deltas.push(zigzag(modular_delta(previous, current, ring)));
            previous = current;
        }
        deltas
    };
    let delta_width = constant_delta
        .map(|_| 0)
        .unwrap_or_else(|| integer_width(maximum_delta));
    if delta_width < absolute_width {
        ReferenceColumn {
            width_byte: DELTA_COLUMN | delta_width,
            first: reference_at(0),
            base,
            modulus: ring,
            constant_delta: constant_delta.unwrap_or(0),
            deltas,
        }
    } else {
        ReferenceColumn {
            width_byte: absolute_width,
            first: 0,
            base: 0,
            modulus: 0,
            constant_delta: 0,
            deltas: Vec::new(),
        }
    }
}

fn write_reference_header(out: &mut Vec<u8>, column: &ReferenceColumn) {
    if column.width_byte & DELTA_COLUMN == 0 {
        return;
    }
    write_uvarint(out, column.first);
    write_uvarint(out, column.base);
    write_uvarint(out, column.modulus);
    if column.width_byte & !DELTA_COLUMN == 0 {
        write_uvarint(out, column.constant_delta);
    }
}

fn write_reference_column(
    out: &mut Vec<u8>,
    entry_count: usize,
    reference_at: &impl Fn(usize) -> u64,
    column: &ReferenceColumn,
) {
    let width = column.width_byte & !DELTA_COLUMN;
    if column.width_byte & DELTA_COLUMN != 0 {
        if width != 0 {
            for delta in &column.deltas {
                write_fixed_uint(out, *delta, width);
            }
        }
    } else {
        for index in 0..entry_count {
            write_fixed_uint(out, reference_at(index), width);
        }
    }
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
    }
    for entry in entries {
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
    if entries.len() > DEFAULT_ENTRY_JOURNAL_ROW_LIMIT {
        return Err(EntryJournalCodecError::TooManyEntries {
            entry_count: entries.len(),
            maximum_entries: DEFAULT_ENTRY_JOURNAL_ROW_LIMIT,
        });
    }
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

    let key_reference_at = |index: usize| u64::from(interner.indices[entries[index].key.as_ref()]);
    let value_reference_at =
        |index: usize| u64::from(interner.indices[entries[index].value.as_ref()]);
    let worker_reference_at = |index: usize| {
        entries[index]
            .author_worker
            .map(|worker| worker_indices[&worker] + 1)
            .unwrap_or(0)
    };
    let string_width = integer_width(interner.values.len().saturating_sub(1) as u64);
    let worker_width = integer_width(workers.len() as u64);
    let key_column = analyze_reference_column(entries.len(), &key_reference_at, string_width);
    let value_column = analyze_reference_column(entries.len(), &value_reference_at, string_width);
    let worker_column = analyze_reference_column(entries.len(), &worker_reference_at, worker_width);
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
    out.push(key_column.width_byte);
    out.push(value_column.width_byte);
    out.push(worker_column.width_byte);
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
    write_reference_header(&mut out, &key_column);
    write_reference_header(&mut out, &value_column);
    write_reference_header(&mut out, &worker_column);
    write_reference_column(&mut out, entries.len(), &key_reference_at, &key_column);
    write_reference_column(&mut out, entries.len(), &value_reference_at, &value_column);
    write_reference_column(
        &mut out,
        entries.len(),
        &worker_reference_at,
        &worker_column,
    );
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

fn split_reference_width(width_byte: u8) -> Result<(bool, u8), EntryJournalCodecError> {
    let delta = width_byte & DELTA_COLUMN != 0;
    let width = width_byte & !DELTA_COLUMN;
    if !matches!(width, 0 | 1 | 2 | 4 | 8) || (!delta && width == 0) {
        return Err(EntryJournalCodecError::InvalidVarInt);
    }
    Ok((delta, width))
}

fn read_reference_header(
    reader: &mut Reader<'_>,
    width_byte: u8,
) -> Result<(u64, u64, u64, u64), EntryJournalCodecError> {
    let (delta, width) = split_reference_width(width_byte)?;
    if !delta {
        return Ok((0, 0, 0, 0));
    }
    let first = reader.uvarint()?;
    let base = reader.uvarint()?;
    let modulus = reader.uvarint()?;
    let constant_delta = if width == 0 { reader.uvarint()? } else { 0 };
    Ok((first, base, modulus, constant_delta))
}

fn advance_reference(
    current: &mut u64,
    reader: &mut Reader<'_>,
    width_byte: u8,
    constant_delta: u64,
    base: u64,
    modulus: u64,
) -> Result<(), EntryJournalCodecError> {
    let width = width_byte & !DELTA_COLUMN;
    let delta = if width == 0 {
        unzigzag(constant_delta)
    } else {
        unzigzag(reader.fixed_uint(width)?)
    };
    if modulus == 0 {
        return Err(EntryJournalCodecError::InvalidVarInt);
    }
    let normalized = i128::from(*current - base);
    *current = ((normalized + i128::from(delta)).rem_euclid(i128::from(modulus)) + i128::from(base))
        as u64;
    Ok(())
}

fn reference_column_len(
    entry_count: usize,
    width_byte: u8,
) -> Result<usize, EntryJournalCodecError> {
    let (delta, width) = split_reference_width(width_byte)?;
    let rows = if delta {
        entry_count.saturating_sub(1)
    } else {
        entry_count
    };
    rows.checked_mul(usize::from(width))
        .ok_or(EntryJournalCodecError::InvalidVarInt)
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
    first_key: u64,
    first_value: u64,
    first_worker: u64,
    constant_key_delta: u64,
    constant_value_delta: u64,
    constant_worker_delta: u64,
    key_base: u64,
    value_base: u64,
    worker_base: u64,
    key_modulus: u64,
    value_modulus: u64,
    worker_modulus: u64,
}

fn read_header<'a>(
    bytes: &'a [u8],
    maximum_entries: usize,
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
    let entry_count =
        usize::try_from(reader.uvarint()?).map_err(|_| EntryJournalCodecError::InvalidVarInt)?;
    if entry_count > maximum_entries {
        return Err(EntryJournalCodecError::TooManyEntries {
            entry_count,
            maximum_entries,
        });
    }
    let key_width = reader.byte()?;
    let value_width = reader.byte()?;
    let worker_width = reader.byte()?;
    let version_width = reader.byte()?;
    let time_width = reader.byte()?;
    for width in [key_width, value_width, worker_width] {
        split_reference_width(width)?;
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
    let (first_key, key_base, key_modulus, constant_key_delta) =
        read_reference_header(&mut reader, key_width)?;
    let (first_value, value_base, value_modulus, constant_value_delta) =
        read_reference_header(&mut reader, value_width)?;
    let (first_worker, worker_base, worker_modulus, constant_worker_delta) =
        read_reference_header(&mut reader, worker_width)?;
    let maximum_string_reference = strings.len().saturating_sub(1) as u64;
    if key_width & DELTA_COLUMN != 0 {
        validate_reference_header(first_key, key_base, key_modulus, maximum_string_reference)?;
    }
    if value_width & DELTA_COLUMN != 0 {
        validate_reference_header(
            first_value,
            value_base,
            value_modulus,
            maximum_string_reference,
        )?;
    }
    if worker_width & DELTA_COLUMN != 0 {
        validate_reference_header(
            first_worker,
            worker_base,
            worker_modulus,
            workers.len() as u64,
        )?;
    }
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
            first_key,
            first_value,
            first_worker,
            constant_key_delta,
            constant_value_delta,
            constant_worker_delta,
            key_base,
            value_base,
            worker_base,
            key_modulus,
            value_modulus,
            worker_modulus,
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
    Ok(Columns {
        keys: Reader::new(
            reader.bytes(reference_column_len(header.entry_count, header.key_width)?)?,
        ),
        values: Reader::new(reader.bytes(reference_column_len(
            header.entry_count,
            header.value_width,
        )?)?),
        workers: Reader::new(reader.bytes(reference_column_len(
            header.entry_count,
            header.worker_width,
        )?)?),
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
fn validate_reference_header(
    first: u64,
    base: u64,
    modulus: u64,
    maximum_inclusive: u64,
) -> Result<(), EntryJournalCodecError> {
    let Some(end) = modulus
        .checked_sub(1)
        .and_then(|offset| base.checked_add(offset))
    else {
        return Err(EntryJournalCodecError::InvalidVarInt);
    };
    if end > maximum_inclusive
        || first < base
        || first
            .checked_sub(base)
            .ok_or(EntryJournalCodecError::InvalidVarInt)?
            >= modulus
    {
        return Err(EntryJournalCodecError::InvalidVarInt);
    }
    Ok(())
}

fn positive_modular_step(delta: i64, modulus: u64) -> u64 {
    (i128::from(delta).rem_euclid(i128::from(modulus))) as u64
}

fn advance_positive_reference(current: &mut u64, base: u64, modulus: u64, step: u64) {
    let mut next = *current - base + step;
    if next >= modulus {
        next -= modulus;
    }
    *current = base + next;
}

fn scan_constant_reference_columns<V: ContextEntryJournalVisitor>(
    header: &JournalHeader<'_>,
    visitor: &mut V,
) -> Result<(), EntryJournalCodecError> {
    let key_step = positive_modular_step(unzigzag(header.constant_key_delta), header.key_modulus);
    let value_step =
        positive_modular_step(unzigzag(header.constant_value_delta), header.value_modulus);
    let worker_step = positive_modular_step(
        unzigzag(header.constant_worker_delta),
        header.worker_modulus,
    );
    let version_delta = unzigzag(header.constant_version_delta);
    let time_delta = unzigzag(header.constant_time_delta);
    let mut key_index = header.first_key;
    let mut value_index = header.first_value;
    let mut worker_reference = header.first_worker;
    let mut version = header.first_version;
    let mut nanos = header.first_time;
    for index in 0..header.entry_count {
        if index != 0 {
            advance_positive_reference(
                &mut key_index,
                header.key_base,
                header.key_modulus,
                key_step,
            );
            advance_positive_reference(
                &mut value_index,
                header.value_base,
                header.value_modulus,
                value_step,
            );
            advance_positive_reference(
                &mut worker_reference,
                header.worker_base,
                header.worker_modulus,
                worker_step,
            );
            version = ((version as i64).wrapping_add(version_delta)) as u64;
            nanos = nanos
                .checked_add(time_delta)
                .ok_or(EntryJournalCodecError::InvalidVarInt)?;
        }
        visitor.context_entry(
            string_at(&header.strings, key_index)?,
            string_at(&header.strings, value_index)?,
            worker_at(&header.workers, worker_reference)?,
            version,
            CompactTimestamp(nanos),
        );
    }
    Ok(())
}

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
    scan_context_entry_journal_with_row_limit(bytes, visitor, DEFAULT_ENTRY_JOURNAL_ROW_LIMIT)
}

pub fn scan_context_entry_journal_with_row_limit<V: ContextEntryJournalVisitor>(
    bytes: &[u8],
    visitor: &mut V,
    maximum_entries: usize,
) -> Result<(), EntryJournalCodecError> {
    let (mut reader, header) = read_header(bytes, maximum_entries)?;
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
        (DELTA_COLUMN, DELTA_COLUMN, DELTA_COLUMN, 0, 0) => {
            scan_constant_reference_columns(&header, visitor)?;
            if reader.remaining() != 0 {
                return Err(EntryJournalCodecError::TrailingBytes(reader.remaining()));
            }
            return Ok(());
        }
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
    let mut key_reference = header.first_key;
    let mut value_reference = header.first_value;
    let mut worker_reference = header.first_worker;
    for index in 0..header.entry_count {
        let key_index = if header.key_width & DELTA_COLUMN != 0 {
            if index != 0 {
                advance_reference(
                    &mut key_reference,
                    &mut columns.keys,
                    header.key_width,
                    header.constant_key_delta,
                    header.key_base,
                    header.key_modulus,
                )?;
            }
            key_reference
        } else {
            columns.keys.fixed_uint(header.key_width)?
        };
        let value_index = if header.value_width & DELTA_COLUMN != 0 {
            if index != 0 {
                advance_reference(
                    &mut value_reference,
                    &mut columns.values,
                    header.value_width,
                    header.constant_value_delta,
                    header.value_base,
                    header.value_modulus,
                )?;
            }
            value_reference
        } else {
            columns.values.fixed_uint(header.value_width)?
        };
        let encoded_worker = if header.worker_width & DELTA_COLUMN != 0 {
            if index != 0 {
                advance_reference(
                    &mut worker_reference,
                    &mut columns.workers,
                    header.worker_width,
                    header.constant_worker_delta,
                    header.worker_base,
                    header.worker_modulus,
                )?;
            }
            worker_reference
        } else {
            columns.workers.fixed_uint(header.worker_width)?
        };
        let author_worker = worker_at(&header.workers, encoded_worker)?;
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
    decode_context_entry_journal_with_row_limit(bytes, DEFAULT_ENTRY_JOURNAL_ROW_LIMIT)
}

pub fn decode_context_entry_journal_with_row_limit(
    bytes: &[u8],
    maximum_entries: usize,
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
        let (_, header) = read_header(bytes, maximum_entries)?;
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
    scan_context_entry_journal_with_row_limit(bytes, &mut visitor, maximum_entries)?;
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
    decode_context_entry_journal_lz4_with_row_limit(bytes, DEFAULT_ENTRY_JOURNAL_ROW_LIMIT)
}

pub fn decode_context_entry_journal_lz4_with_row_limit(
    bytes: &[u8],
    maximum_entries: usize,
) -> Result<Vec<ContextEntry>, EntryJournalCodecError> {
    let raw =
        decode_context_entry_journal_lz4_with_limit(bytes, MAX_COMPRESSED_ENTRY_JOURNAL_EXPANSION)?;
    decode_context_entry_journal_with_row_limit(&raw, maximum_entries)
}

pub fn scan_context_entry_journal_lz4<V: ContextEntryJournalVisitor>(
    bytes: &[u8],
    visitor: &mut V,
) -> Result<(), EntryJournalCodecError> {
    scan_context_entry_journal_lz4_with_row_limit(bytes, visitor, DEFAULT_ENTRY_JOURNAL_ROW_LIMIT)
}

pub fn scan_context_entry_journal_lz4_with_row_limit<V: ContextEntryJournalVisitor>(
    bytes: &[u8],
    visitor: &mut V,
    maximum_entries: usize,
) -> Result<(), EntryJournalCodecError> {
    let raw =
        decode_context_entry_journal_lz4_with_limit(bytes, MAX_COMPRESSED_ENTRY_JOURNAL_EXPANSION)?;
    scan_context_entry_journal_with_row_limit(&raw, visitor, maximum_entries)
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
    fn row_limit_is_enforced_before_scanning_or_decoding() {
        struct Visitor;
        impl ContextEntryJournalVisitor for Visitor {}
        let entries = sample_entries();
        let encoded = encode_context_entry_journal(&entries).unwrap();
        assert!(matches!(
            decode_context_entry_journal_with_row_limit(&encoded, entries.len() - 1),
            Err(EntryJournalCodecError::TooManyEntries { .. })
        ));
        let mut visitor = Visitor;
        assert!(matches!(
            scan_context_entry_journal_with_row_limit(&encoded, &mut visitor, entries.len() - 1),
            Err(EntryJournalCodecError::TooManyEntries { .. })
        ));
        assert!(decode_context_entry_journal(&encoded).is_ok());
    }

    #[test]
    fn positive_modular_step_handles_extreme_corrupt_values() {
        assert_eq!(
            positive_modular_step(i64::MIN, u64::MAX),
            (i128::from(i64::MIN).rem_euclid(i128::from(u64::MAX))) as u64
        );
    }

    #[test]
    fn corrupt_reference_ring_is_rejected() {
        let entries = (0..12)
            .map(|index| ContextEntry {
                key: Arc::from(format!("key/{}", index % 4)),
                value: Arc::from(format!("value/{}", index % 5)),
                author_worker: Some(WorkerId::from_u128((index % 3) as u128 + 1)),
                version: index as u64 + 1,
                updated_at: time(),
            })
            .collect::<Vec<_>>();
        let encoded = encode_context_entry_journal(&entries).unwrap();
        let mut reader = Reader::new(&encoded);
        reader.bytes(MAGIC.len()).unwrap();
        reader.byte().unwrap();
        read_borrowed_string_table(&mut reader).unwrap();
        read_worker_table(&mut reader).unwrap();
        reader.uvarint().unwrap();
        let key_width = reader.byte().unwrap();
        reader.byte().unwrap();
        reader.byte().unwrap();
        let version_width = reader.byte().unwrap();
        let time_width = reader.byte().unwrap();
        reader.uvarint().unwrap();
        if version_width == 0 {
            reader.uvarint().unwrap();
        }
        reader.svarint().unwrap();
        if time_width == 0 {
            reader.uvarint().unwrap();
        }
        assert_ne!(key_width & DELTA_COLUMN, 0);
        reader.uvarint().unwrap();
        reader.uvarint().unwrap();
        let modulus_start = reader.position;
        reader.uvarint().unwrap();
        let modulus_end = reader.position;
        let mut corrupt = encoded[..modulus_start].to_vec();
        write_uvarint(&mut corrupt, u64::MAX);
        corrupt.extend_from_slice(&encoded[modulus_end..]);
        struct Visitor;
        impl ContextEntryJournalVisitor for Visitor {}
        let mut visitor = Visitor;
        assert!(matches!(
            scan_context_entry_journal(&corrupt, &mut visitor),
            Err(EntryJournalCodecError::InvalidVarInt)
        ));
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
