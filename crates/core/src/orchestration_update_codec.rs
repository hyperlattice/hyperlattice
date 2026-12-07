use crate::ids::{OrchestrationRunId, ProjectId, WorkerId};
use crate::orchestration::{ContextScope, ContextUpdate, ContextUpdateKind, SharedText};
use crate::orchestration_codec::CompactTimestamp;
use chrono::{DateTime, Utc};
use hashbrown::HashMap;
use std::fmt;
use std::sync::Arc;

const MAGIC: &[u8; 4] = b"HLUC";
const VERSION: u8 = 1;
const MAX_VARINT_BYTES: usize = 10;
pub const MAX_COMPRESSED_CONTEXT_UPDATE_EXPANSION: usize = 256 * 1024 * 1024;

#[derive(Debug)]
pub enum ContextUpdateCodecError {
    InvalidMagic,
    UnsupportedVersion(u8),
    Truncated,
    InvalidVarInt,
    InvalidUtf8,
    InvalidEnum(u8),
    InvalidCompression,
    CompressedUpdatesTooLarge {
        uncompressed_bytes: usize,
        maximum_bytes: usize,
    },
    AllocationFailed,
    TrailingBytes(usize),
    TimestampOutOfRange,
}

impl fmt::Display for ContextUpdateCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => write!(f, "invalid context update codec magic"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported context update codec version {version}")
            }
            Self::Truncated => write!(f, "truncated context update journal"),
            Self::InvalidVarInt => write!(f, "invalid variable-length integer"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 in context update journal"),
            Self::InvalidEnum(value) => write!(f, "invalid context update enum value {value}"),
            Self::InvalidCompression => write!(f, "invalid LZ4-compressed context updates"),
            Self::CompressedUpdatesTooLarge {
                uncompressed_bytes,
                maximum_bytes,
            } => write!(
                f,
                "compressed context updates expand to {uncompressed_bytes} bytes, above the {maximum_bytes} byte limit"
            ),
            Self::AllocationFailed => write!(f, "unable to allocate context update tables"),
            Self::TrailingBytes(count) => {
                write!(f, "{count} trailing bytes after context update journal")
            }
            Self::TimestampOutOfRange => {
                write!(
                    f,
                    "timestamp is outside the context update nanosecond range"
                )
            }
        }
    }
}

impl std::error::Error for ContextUpdateCodecError {}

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

fn timestamp_nanos(at: DateTime<Utc>) -> Result<i64, ContextUpdateCodecError> {
    at.timestamp_nanos_opt()
        .ok_or(ContextUpdateCodecError::TimestampOutOfRange)
}

struct Interner {
    values: Vec<SharedText>,
    indices: HashMap<Arc<str>, u32>,
}

impl Interner {
    fn intern(&mut self, value: &SharedText) {
        if self.indices.contains_key(value.as_ref()) {
            return;
        }
        self.indices.insert(value.clone(), self.values.len() as u32);
        self.values.push(value.clone());
    }
}

fn collect_tables(updates: &[ContextUpdate]) -> (Interner, Vec<WorkerId>, Vec<ContextScope>) {
    let mut interner = Interner {
        values: Vec::new(),
        indices: HashMap::new(),
    };
    let mut workers = Vec::new();
    let mut worker_indices = HashMap::new();
    let mut scopes = Vec::new();
    let mut scope_indices = HashMap::new();
    for update in updates {
        if let Some(subject) = &update.subject {
            interner.intern(subject);
        }
        if let Some(worker) = update.worker
            && !worker_indices.contains_key(&worker)
        {
            worker_indices.insert(worker, workers.len() as u32);
            workers.push(worker);
        }
        if !scope_indices.contains_key(&update.scope) {
            scope_indices.insert(update.scope, scopes.len() as u32);
            scopes.push(update.scope);
        }
    }
    (interner, workers, scopes)
}

pub fn encode_context_update_journal(
    updates: &[ContextUpdate],
) -> Result<Vec<u8>, ContextUpdateCodecError> {
    let (interner, workers, scopes) = collect_tables(updates);
    let worker_indices: HashMap<_, _> = workers
        .iter()
        .enumerate()
        .map(|(index, worker)| (*worker, index as u64))
        .collect();
    let scope_indices: HashMap<_, _> = scopes
        .iter()
        .enumerate()
        .map(|(index, scope)| (*scope, index as u64))
        .collect();

    let first_sequence = updates.first().map(|update| update.sequence).unwrap_or(0);
    let first_time = updates
        .first()
        .map(|update| timestamp_nanos(update.updated_at))
        .transpose()?
        .unwrap_or(0);
    let mut sequence_deltas = Vec::with_capacity(updates.len().saturating_sub(1));
    let mut time_deltas = Vec::with_capacity(updates.len().saturating_sub(1));
    let mut maximum_sequence_delta = 0u64;
    let mut maximum_time_delta = 0u64;
    for pair in updates.windows(2) {
        let sequence_delta = zigzag(pair[1].sequence.wrapping_sub(pair[0].sequence) as i64);
        maximum_sequence_delta = maximum_sequence_delta.max(sequence_delta);
        sequence_deltas.push(sequence_delta);
        let time_delta = zigzag(
            timestamp_nanos(pair[1].updated_at)?
                .checked_sub(timestamp_nanos(pair[0].updated_at)?)
                .ok_or(ContextUpdateCodecError::TimestampOutOfRange)?,
        );
        maximum_time_delta = maximum_time_delta.max(time_delta);
        time_deltas.push(time_delta);
    }
    let constant_sequence_delta = (!sequence_deltas.is_empty()
        && sequence_deltas
            .iter()
            .all(|delta| *delta == sequence_deltas[0]))
    .then_some(sequence_deltas.first().copied().unwrap_or(0));
    let constant_time_delta = (!time_deltas.is_empty()
        && time_deltas.iter().all(|delta| *delta == time_deltas[0]))
    .then_some(time_deltas.first().copied().unwrap_or(0));
    let sequence_width = constant_sequence_delta
        .map(|_| 0)
        .unwrap_or_else(|| integer_width(maximum_sequence_delta));
    let time_width = constant_time_delta
        .map(|_| 0)
        .unwrap_or_else(|| integer_width(maximum_time_delta));

    let scope_width = integer_width(scopes.len().saturating_sub(1) as u64);
    let subject_width = integer_width(interner.values.len() as u64);
    let worker_width = integer_width(workers.len() as u64);
    let mut out = Vec::with_capacity(64 + updates.len() * 4);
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
    write_uvarint(&mut out, scopes.len() as u64);
    for scope in &scopes {
        match scope {
            ContextScope::Run(run) => {
                out.push(0);
                out.extend_from_slice(run.0.as_bytes());
            }
            ContextScope::Project(project) => {
                out.push(1);
                out.extend_from_slice(project.0.as_bytes());
            }
        }
    }

    write_uvarint(&mut out, updates.len() as u64);
    out.push(scope_width);
    out.push(subject_width);
    out.push(worker_width);
    out.push(sequence_width);
    out.push(time_width);
    write_uvarint(&mut out, first_sequence);
    if sequence_width == 0 {
        write_uvarint(&mut out, constant_sequence_delta.unwrap_or(0));
    }
    write_svarint(&mut out, first_time);
    if time_width == 0 {
        write_uvarint(&mut out, constant_time_delta.unwrap_or(0));
    }

    for update in updates {
        write_fixed_uint(&mut out, scope_indices[&update.scope], scope_width);
    }
    for update in updates {
        let encoded = update
            .subject
            .as_ref()
            .map(|subject| u64::from(interner.indices[subject.as_ref()]) + 1)
            .unwrap_or(0);
        write_fixed_uint(&mut out, encoded, subject_width);
    }
    for update in updates {
        let encoded = update
            .worker
            .map(|worker| worker_indices[&worker] + 1)
            .unwrap_or(0);
        write_fixed_uint(&mut out, encoded, worker_width);
    }
    for update in updates {
        out.push(match update.kind {
            ContextUpdateKind::RunCreated => 0,
            ContextUpdateKind::Brief => 1,
            ContextUpdateKind::Entry => 2,
            ContextUpdateKind::Handoff => 3,
            ContextUpdateKind::Ownership => 4,
        });
    }
    if sequence_width != 0 {
        for delta in sequence_deltas {
            write_fixed_uint(&mut out, delta, sequence_width);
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

    fn byte(&mut self) -> Result<u8, ContextUpdateCodecError> {
        let byte = *self
            .bytes
            .get(self.position)
            .ok_or(ContextUpdateCodecError::Truncated)?;
        self.position += 1;
        Ok(byte)
    }

    fn bytes(&mut self, len: usize) -> Result<&'a [u8], ContextUpdateCodecError> {
        if self.remaining() < len {
            return Err(ContextUpdateCodecError::Truncated);
        }
        let start = self.position;
        self.position += len;
        Ok(&self.bytes[start..start + len])
    }

    fn fixed_uint(&mut self, width: u8) -> Result<u64, ContextUpdateCodecError> {
        match width {
            1 => Ok(u64::from(self.byte()?)),
            2 => Ok(u64::from(u16::from_le_bytes(
                self.bytes(2)?.try_into().unwrap(),
            ))),
            4 => Ok(u64::from(u32::from_le_bytes(
                self.bytes(4)?.try_into().unwrap(),
            ))),
            8 => Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap())),
            _ => Err(ContextUpdateCodecError::InvalidVarInt),
        }
    }

    fn uuid(&mut self) -> Result<uuid::Uuid, ContextUpdateCodecError> {
        Ok(uuid::Uuid::from_bytes(self.bytes(16)?.try_into().unwrap()))
    }

    fn uvarint(&mut self) -> Result<u64, ContextUpdateCodecError> {
        let first = self.byte()?;
        if first < 0x80 {
            return Ok(u64::from(first));
        }
        let mut value = u64::from(first & 0x7f);
        for shift in (7..MAX_VARINT_BYTES * 7).step_by(7) {
            let byte = self.byte()?;
            let low = u64::from(byte & 0x7f);
            if shift == 63 && low > 1 {
                return Err(ContextUpdateCodecError::InvalidVarInt);
            }
            value |= low << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(ContextUpdateCodecError::InvalidVarInt)
    }

    fn count(&mut self) -> Result<usize, ContextUpdateCodecError> {
        let count =
            usize::try_from(self.uvarint()?).map_err(|_| ContextUpdateCodecError::InvalidVarInt)?;
        if count > self.remaining() {
            return Err(ContextUpdateCodecError::Truncated);
        }
        Ok(count)
    }

    fn svarint(&mut self) -> Result<i64, ContextUpdateCodecError> {
        Ok(unzigzag(self.uvarint()?))
    }
}

fn read_borrowed_string_table<'a>(
    reader: &mut Reader<'a>,
) -> Result<Vec<&'a str>, ContextUpdateCodecError> {
    let count = reader.count()?;
    let mut strings = Vec::new();
    strings
        .try_reserve(count)
        .map_err(|_| ContextUpdateCodecError::AllocationFailed)?;
    for _ in 0..count {
        let len = usize::try_from(reader.uvarint()?)
            .map_err(|_| ContextUpdateCodecError::InvalidVarInt)?;
        strings.push(
            std::str::from_utf8(reader.bytes(len)?)
                .map_err(|_| ContextUpdateCodecError::InvalidUtf8)?,
        );
    }
    Ok(strings)
}

fn read_owned_string_table(
    reader: &mut Reader<'_>,
) -> Result<Vec<SharedText>, ContextUpdateCodecError> {
    let count = reader.count()?;
    let mut strings = Vec::new();
    strings
        .try_reserve(count)
        .map_err(|_| ContextUpdateCodecError::AllocationFailed)?;
    for _ in 0..count {
        let len = usize::try_from(reader.uvarint()?)
            .map_err(|_| ContextUpdateCodecError::InvalidVarInt)?;
        strings.push(Arc::from(
            std::str::from_utf8(reader.bytes(len)?)
                .map_err(|_| ContextUpdateCodecError::InvalidUtf8)?,
        ));
    }
    Ok(strings)
}

fn read_worker_table(reader: &mut Reader<'_>) -> Result<Vec<WorkerId>, ContextUpdateCodecError> {
    let count =
        usize::try_from(reader.uvarint()?).map_err(|_| ContextUpdateCodecError::InvalidVarInt)?;
    if count > reader.remaining() / 16 {
        return Err(ContextUpdateCodecError::Truncated);
    }
    let mut workers = Vec::new();
    workers
        .try_reserve(count)
        .map_err(|_| ContextUpdateCodecError::AllocationFailed)?;
    for _ in 0..count {
        workers.push(WorkerId(reader.uuid()?));
    }
    Ok(workers)
}

fn read_scope_table(reader: &mut Reader<'_>) -> Result<Vec<ContextScope>, ContextUpdateCodecError> {
    let count =
        usize::try_from(reader.uvarint()?).map_err(|_| ContextUpdateCodecError::InvalidVarInt)?;
    if count > reader.remaining() / 17 {
        return Err(ContextUpdateCodecError::Truncated);
    }
    let mut scopes = Vec::new();
    scopes
        .try_reserve(count)
        .map_err(|_| ContextUpdateCodecError::AllocationFailed)?;
    for _ in 0..count {
        let scope = match reader.byte()? {
            0 => ContextScope::Run(OrchestrationRunId(reader.uuid()?)),
            1 => ContextScope::Project(ProjectId(reader.uuid()?)),
            value => return Err(ContextUpdateCodecError::InvalidEnum(value)),
        };
        scopes.push(scope);
    }
    Ok(scopes)
}

pub trait ContextUpdateJournalVisitor {
    fn context_update(
        &mut self,
        _sequence: u64,
        _scope: ContextScope,
        _kind: ContextUpdateKind,
        _subject: Option<&str>,
        _worker: Option<WorkerId>,
        _updated_at: CompactTimestamp,
    ) {
    }
}

struct JournalHeader<'a> {
    strings: Vec<&'a str>,
    workers: Vec<WorkerId>,
    scopes: Vec<ContextScope>,
    update_count: usize,
    scope_width: u8,
    subject_width: u8,
    worker_width: u8,
    sequence_width: u8,
    time_width: u8,
    first_sequence: u64,
    first_time: i64,
    constant_sequence_delta: u64,
    constant_time_delta: u64,
}

fn read_header<'a>(
    bytes: &'a [u8],
) -> Result<(Reader<'a>, JournalHeader<'a>), ContextUpdateCodecError> {
    let mut reader = Reader::new(bytes);
    if reader.bytes(MAGIC.len())? != MAGIC {
        return Err(ContextUpdateCodecError::InvalidMagic);
    }
    let version = reader.byte()?;
    if version != VERSION {
        return Err(ContextUpdateCodecError::UnsupportedVersion(version));
    }
    let strings = read_borrowed_string_table(&mut reader)?;
    let workers = read_worker_table(&mut reader)?;
    let scopes = read_scope_table(&mut reader)?;
    let update_count = reader.count()?;
    let scope_width = reader.byte()?;
    let subject_width = reader.byte()?;
    let worker_width = reader.byte()?;
    let sequence_width = reader.byte()?;
    let time_width = reader.byte()?;
    for width in [scope_width, subject_width, worker_width] {
        if !matches!(width, 1 | 2 | 4 | 8) {
            return Err(ContextUpdateCodecError::InvalidVarInt);
        }
    }
    for width in [sequence_width, time_width] {
        if !matches!(width, 0 | 1 | 2 | 4 | 8) {
            return Err(ContextUpdateCodecError::InvalidVarInt);
        }
    }
    let first_sequence = reader.uvarint()?;
    let constant_sequence_delta = if sequence_width == 0 {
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
            scopes,
            update_count,
            scope_width,
            subject_width,
            worker_width,
            sequence_width,
            time_width,
            first_sequence,
            first_time,
            constant_sequence_delta,
            constant_time_delta,
        },
    ))
}

struct Columns<'a> {
    scopes: Reader<'a>,
    subjects: Reader<'a>,
    workers: Reader<'a>,
    kinds: Reader<'a>,
    sequences: Reader<'a>,
    times: Reader<'a>,
}

fn read_columns<'a>(
    reader: &mut Reader<'a>,
    header: &JournalHeader<'a>,
) -> Result<Columns<'a>, ContextUpdateCodecError> {
    let column_len = |width: u8| {
        header
            .update_count
            .checked_mul(usize::from(width))
            .ok_or(ContextUpdateCodecError::InvalidVarInt)
    };
    let delta_len = |width: u8| {
        header
            .update_count
            .saturating_sub(1)
            .checked_mul(usize::from(width))
            .ok_or(ContextUpdateCodecError::InvalidVarInt)
    };
    Ok(Columns {
        scopes: Reader::new(reader.bytes(column_len(header.scope_width)?)?),
        subjects: Reader::new(reader.bytes(column_len(header.subject_width)?)?),
        workers: Reader::new(reader.bytes(column_len(header.worker_width)?)?),
        kinds: Reader::new(reader.bytes(header.update_count)?),
        sequences: Reader::new(reader.bytes(delta_len(header.sequence_width)?)?),
        times: Reader::new(reader.bytes(delta_len(header.time_width)?)?),
    })
}

fn kind_at(value: u8) -> Result<ContextUpdateKind, ContextUpdateCodecError> {
    match value {
        0 => Ok(ContextUpdateKind::RunCreated),
        1 => Ok(ContextUpdateKind::Brief),
        2 => Ok(ContextUpdateKind::Entry),
        3 => Ok(ContextUpdateKind::Handoff),
        4 => Ok(ContextUpdateKind::Ownership),
        value => Err(ContextUpdateCodecError::InvalidEnum(value)),
    }
}

fn scope_at(
    scopes: &[ContextScope],
    encoded: u64,
) -> Result<ContextScope, ContextUpdateCodecError> {
    scopes
        .get(usize::try_from(encoded).map_err(|_| ContextUpdateCodecError::InvalidVarInt)?)
        .copied()
        .ok_or(ContextUpdateCodecError::InvalidVarInt)
}

fn optional_string_at<'a>(
    strings: &[&'a str],
    encoded: u64,
) -> Result<Option<&'a str>, ContextUpdateCodecError> {
    if encoded == 0 {
        return Ok(None);
    }
    strings
        .get(usize::try_from(encoded - 1).map_err(|_| ContextUpdateCodecError::InvalidVarInt)?)
        .copied()
        .map(Some)
        .ok_or(ContextUpdateCodecError::InvalidVarInt)
}

fn optional_worker_at(
    workers: &[WorkerId],
    encoded: u64,
) -> Result<Option<WorkerId>, ContextUpdateCodecError> {
    if encoded == 0 {
        return Ok(None);
    }
    workers
        .get(usize::try_from(encoded - 1).map_err(|_| ContextUpdateCodecError::InvalidVarInt)?)
        .copied()
        .map(Some)
        .ok_or(ContextUpdateCodecError::InvalidVarInt)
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

fn scan_columns_fixed<
    V: ContextUpdateJournalVisitor,
    const SCOPE_WIDTH: u8,
    const SUBJECT_WIDTH: u8,
    const WORKER_WIDTH: u8,
    const SEQUENCE_WIDTH: u8,
    const TIME_WIDTH: u8,
>(
    header: &JournalHeader<'_>,
    columns: &mut Columns<'_>,
    visitor: &mut V,
) -> Result<(), ContextUpdateCodecError> {
    let empty: &[u8] = &[];
    let mut scope_chunks = columns.scopes.bytes.chunks_exact(usize::from(SCOPE_WIDTH));
    let mut subject_chunks = columns
        .subjects
        .bytes
        .chunks_exact(usize::from(SUBJECT_WIDTH));
    let mut worker_chunks = columns
        .workers
        .bytes
        .chunks_exact(usize::from(WORKER_WIDTH));
    let mut kind_bytes = columns.kinds.bytes.iter();
    let mut sequence_chunks = if SEQUENCE_WIDTH == 0 {
        empty.chunks_exact(1)
    } else {
        columns
            .sequences
            .bytes
            .chunks_exact(usize::from(SEQUENCE_WIDTH))
    };
    let mut time_chunks = if TIME_WIDTH == 0 {
        empty.chunks_exact(1)
    } else {
        columns.times.bytes.chunks_exact(usize::from(TIME_WIDTH))
    };
    let mut sequence = header.first_sequence;
    let mut nanos = header.first_time;
    for index in 0..header.update_count {
        if index != 0 {
            let sequence_delta = if SEQUENCE_WIDTH == 0 {
                unzigzag(header.constant_sequence_delta)
            } else {
                unzigzag(chunk_uint::<SEQUENCE_WIDTH>(
                    sequence_chunks
                        .next()
                        .ok_or(ContextUpdateCodecError::Truncated)?,
                ))
            };
            sequence = ((sequence as i64).wrapping_add(sequence_delta)) as u64;
            let time_delta = if TIME_WIDTH == 0 {
                unzigzag(header.constant_time_delta)
            } else {
                unzigzag(chunk_uint::<TIME_WIDTH>(
                    time_chunks
                        .next()
                        .ok_or(ContextUpdateCodecError::Truncated)?,
                ))
            };
            nanos = nanos
                .checked_add(time_delta)
                .ok_or(ContextUpdateCodecError::InvalidVarInt)?;
        }
        visitor.context_update(
            sequence,
            scope_at(
                &header.scopes,
                chunk_uint::<SCOPE_WIDTH>(
                    scope_chunks
                        .next()
                        .ok_or(ContextUpdateCodecError::Truncated)?,
                ),
            )?,
            kind_at(
                kind_bytes
                    .next()
                    .copied()
                    .ok_or(ContextUpdateCodecError::Truncated)?,
            )?,
            optional_string_at(
                &header.strings,
                chunk_uint::<SUBJECT_WIDTH>(
                    subject_chunks
                        .next()
                        .ok_or(ContextUpdateCodecError::Truncated)?,
                ),
            )?,
            optional_worker_at(
                &header.workers,
                chunk_uint::<WORKER_WIDTH>(
                    worker_chunks
                        .next()
                        .ok_or(ContextUpdateCodecError::Truncated)?,
                ),
            )?,
            CompactTimestamp(nanos),
        );
    }
    Ok(())
}

pub fn scan_context_update_journal<V: ContextUpdateJournalVisitor>(
    bytes: &[u8],
    visitor: &mut V,
) -> Result<(), ContextUpdateCodecError> {
    let (mut reader, header) = read_header(bytes)?;
    let mut columns = read_columns(&mut reader, &header)?;

    macro_rules! scan_fixed {
        ($scope:literal, $subject:literal, $worker:literal, $sequence:literal, $time:literal) => {{
            scan_columns_fixed::<V, $scope, $subject, $worker, $sequence, $time>(
                &header,
                &mut columns,
                visitor,
            )?;
            if reader.remaining() != 0 {
                return Err(ContextUpdateCodecError::TrailingBytes(reader.remaining()));
            }
            return Ok(());
        }};
    }
    match (
        header.scope_width,
        header.subject_width,
        header.worker_width,
        header.sequence_width,
        header.time_width,
    ) {
        (1, 1, 1, 0, 0) => scan_fixed!(1, 1, 1, 0, 0),
        (1, 2, 1, 0, 0) => scan_fixed!(1, 2, 1, 0, 0),
        (1, 1, 2, 0, 0) => scan_fixed!(1, 1, 2, 0, 0),
        (1, 2, 2, 0, 0) => scan_fixed!(1, 2, 2, 0, 0),
        (1, 2, 1, 1, 0) => scan_fixed!(1, 2, 1, 1, 0),
        (1, 2, 1, 0, 1) => scan_fixed!(1, 2, 1, 0, 1),
        _ => {}
    }

    let mut sequence = header.first_sequence;
    let mut nanos = header.first_time;
    for index in 0..header.update_count {
        if index != 0 {
            let sequence_delta = if header.sequence_width == 0 {
                unzigzag(header.constant_sequence_delta)
            } else {
                unzigzag(columns.sequences.fixed_uint(header.sequence_width)?)
            };
            sequence = ((sequence as i64).wrapping_add(sequence_delta)) as u64;
            let time_delta = if header.time_width == 0 {
                unzigzag(header.constant_time_delta)
            } else {
                unzigzag(columns.times.fixed_uint(header.time_width)?)
            };
            nanos = nanos
                .checked_add(time_delta)
                .ok_or(ContextUpdateCodecError::InvalidVarInt)?;
        }
        let scope = scope_at(
            &header.scopes,
            columns.scopes.fixed_uint(header.scope_width)?,
        )?;
        let subject = optional_string_at(
            &header.strings,
            columns.subjects.fixed_uint(header.subject_width)?,
        )?;
        let worker = optional_worker_at(
            &header.workers,
            columns.workers.fixed_uint(header.worker_width)?,
        )?;
        visitor.context_update(
            sequence,
            scope,
            kind_at(columns.kinds.byte()?)?,
            subject,
            worker,
            CompactTimestamp(nanos),
        );
    }
    if reader.remaining() != 0 {
        return Err(ContextUpdateCodecError::TrailingBytes(reader.remaining()));
    }
    Ok(())
}

pub fn decode_context_update_journal(
    bytes: &[u8],
) -> Result<Vec<ContextUpdate>, ContextUpdateCodecError> {
    let mut reader = Reader::new(bytes);
    if reader.bytes(MAGIC.len())? != MAGIC {
        return Err(ContextUpdateCodecError::InvalidMagic);
    }
    let version = reader.byte()?;
    if version != VERSION {
        return Err(ContextUpdateCodecError::UnsupportedVersion(version));
    }
    let strings = read_owned_string_table(&mut reader)?;
    let workers = read_worker_table(&mut reader)?;
    let scopes = read_scope_table(&mut reader)?;
    let update_count = reader.count()?;
    let scope_width = reader.byte()?;
    let subject_width = reader.byte()?;
    let worker_width = reader.byte()?;
    let sequence_width = reader.byte()?;
    let time_width = reader.byte()?;
    for width in [scope_width, subject_width, worker_width] {
        if !matches!(width, 1 | 2 | 4 | 8) {
            return Err(ContextUpdateCodecError::InvalidVarInt);
        }
    }
    for width in [sequence_width, time_width] {
        if !matches!(width, 0 | 1 | 2 | 4 | 8) {
            return Err(ContextUpdateCodecError::InvalidVarInt);
        }
    }
    let mut sequence = reader.uvarint()?;
    let constant_sequence_delta = if sequence_width == 0 {
        reader.uvarint()?
    } else {
        0
    };
    let mut nanos = reader.svarint()?;
    let constant_time_delta = if time_width == 0 {
        reader.uvarint()?
    } else {
        0
    };
    let column_len = |width: u8| {
        update_count
            .checked_mul(usize::from(width))
            .ok_or(ContextUpdateCodecError::InvalidVarInt)
    };
    let delta_len = |width: u8| {
        update_count
            .saturating_sub(1)
            .checked_mul(usize::from(width))
            .ok_or(ContextUpdateCodecError::InvalidVarInt)
    };
    let mut scope_reader = Reader::new(reader.bytes(column_len(scope_width)?)?);
    let mut subject_reader = Reader::new(reader.bytes(column_len(subject_width)?)?);
    let mut worker_reader = Reader::new(reader.bytes(column_len(worker_width)?)?);
    let mut kind_reader = Reader::new(reader.bytes(update_count)?);
    let mut sequence_reader = Reader::new(reader.bytes(delta_len(sequence_width)?)?);
    let mut time_reader = Reader::new(reader.bytes(delta_len(time_width)?)?);
    let mut updates = Vec::new();
    updates
        .try_reserve(update_count)
        .map_err(|_| ContextUpdateCodecError::AllocationFailed)?;
    for index in 0..update_count {
        if index != 0 {
            let sequence_delta = if sequence_width == 0 {
                unzigzag(constant_sequence_delta)
            } else {
                unzigzag(sequence_reader.fixed_uint(sequence_width)?)
            };
            sequence = ((sequence as i64).wrapping_add(sequence_delta)) as u64;
            let time_delta = if time_width == 0 {
                unzigzag(constant_time_delta)
            } else {
                unzigzag(time_reader.fixed_uint(time_width)?)
            };
            nanos = nanos
                .checked_add(time_delta)
                .ok_or(ContextUpdateCodecError::InvalidVarInt)?;
        }
        let scope = scopes
            .get(
                usize::try_from(scope_reader.fixed_uint(scope_width)?)
                    .map_err(|_| ContextUpdateCodecError::InvalidVarInt)?,
            )
            .copied()
            .ok_or(ContextUpdateCodecError::InvalidVarInt)?;
        let encoded_subject = subject_reader.fixed_uint(subject_width)?;
        let subject = if encoded_subject == 0 {
            None
        } else {
            Some(
                strings
                    .get(
                        usize::try_from(encoded_subject - 1)
                            .map_err(|_| ContextUpdateCodecError::InvalidVarInt)?,
                    )
                    .cloned()
                    .ok_or(ContextUpdateCodecError::InvalidVarInt)?,
            )
        };
        let encoded_worker = worker_reader.fixed_uint(worker_width)?;
        let worker = if encoded_worker == 0 {
            None
        } else {
            Some(
                workers
                    .get(
                        usize::try_from(encoded_worker - 1)
                            .map_err(|_| ContextUpdateCodecError::InvalidVarInt)?,
                    )
                    .copied()
                    .ok_or(ContextUpdateCodecError::InvalidVarInt)?,
            )
        };
        updates.push(ContextUpdate {
            sequence,
            scope,
            kind: kind_at(kind_reader.byte()?)?,
            subject,
            worker,
            updated_at: DateTime::from_timestamp_nanos(nanos),
        });
    }
    if reader.remaining() != 0 {
        return Err(ContextUpdateCodecError::TrailingBytes(reader.remaining()));
    }
    Ok(updates)
}

pub fn encode_context_update_journal_lz4(
    updates: &[ContextUpdate],
) -> Result<Vec<u8>, ContextUpdateCodecError> {
    Ok(lz4_flex::compress_prepend_size(
        &encode_context_update_journal(updates)?,
    ))
}

pub fn decode_context_update_journal_lz4_with_limit(
    bytes: &[u8],
    maximum_uncompressed_bytes: usize,
) -> Result<Vec<u8>, ContextUpdateCodecError> {
    if bytes.len() < 4 {
        return Err(ContextUpdateCodecError::InvalidCompression);
    }
    let uncompressed_bytes = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    if uncompressed_bytes > maximum_uncompressed_bytes {
        return Err(ContextUpdateCodecError::CompressedUpdatesTooLarge {
            uncompressed_bytes,
            maximum_bytes: maximum_uncompressed_bytes,
        });
    }
    lz4_flex::decompress_size_prepended(bytes)
        .map_err(|_| ContextUpdateCodecError::InvalidCompression)
}

pub fn decode_context_update_journal_lz4(
    bytes: &[u8],
) -> Result<Vec<ContextUpdate>, ContextUpdateCodecError> {
    let raw = decode_context_update_journal_lz4_with_limit(
        bytes,
        MAX_COMPRESSED_CONTEXT_UPDATE_EXPANSION,
    )?;
    decode_context_update_journal(&raw)
}

pub fn scan_context_update_journal_lz4<V: ContextUpdateJournalVisitor>(
    bytes: &[u8],
    visitor: &mut V,
) -> Result<(), ContextUpdateCodecError> {
    let raw = decode_context_update_journal_lz4_with_limit(
        bytes,
        MAX_COMPRESSED_CONTEXT_UPDATE_EXPANSION,
    )?;
    scan_context_update_journal(&raw, visitor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{OrchestrationRunId, ProjectId};

    fn time() -> DateTime<Utc> {
        DateTime::from_timestamp(1_786_000_000, 123_456_789).unwrap()
    }

    fn sample_updates() -> Vec<ContextUpdate> {
        (0..16)
            .map(|index| ContextUpdate {
                sequence: index as u64 + 1,
                scope: if index % 3 == 0 {
                    ContextScope::Project(ProjectId::from_u128(2))
                } else {
                    ContextScope::Run(OrchestrationRunId::from_u128(1))
                },
                kind: match index % 5 {
                    0 => ContextUpdateKind::RunCreated,
                    1 => ContextUpdateKind::Brief,
                    2 => ContextUpdateKind::Entry,
                    3 => ContextUpdateKind::Handoff,
                    _ => ContextUpdateKind::Ownership,
                },
                subject: (index % 2 == 0).then(|| Arc::from(format!("subject/{}", index % 4))),
                worker: (index % 3 != 0).then(|| WorkerId::from_u128(index as u128 + 1)),
                updated_at: time(),
            })
            .collect()
    }

    #[test]
    fn update_journal_round_trips() {
        let updates = sample_updates();
        let encoded = encode_context_update_journal(&updates).unwrap();
        assert_eq!(decode_context_update_journal(&encoded).unwrap(), updates);
    }

    #[test]
    fn lz4_update_journal_round_trips_and_enforces_limit() {
        let updates = sample_updates();
        let raw = encode_context_update_journal(&updates).unwrap();
        let compressed = encode_context_update_journal_lz4(&updates).unwrap();
        assert_eq!(
            decode_context_update_journal_lz4(&compressed).unwrap(),
            updates
        );
        assert!(matches!(
            decode_context_update_journal_lz4_with_limit(&compressed, raw.len() - 1),
            Err(ContextUpdateCodecError::CompressedUpdatesTooLarge { .. })
        ));
    }

    #[test]
    fn scan_visits_every_update() {
        struct Visitor {
            count: usize,
            sequences: u64,
        }
        impl ContextUpdateJournalVisitor for Visitor {
            fn context_update(
                &mut self,
                sequence: u64,
                _scope: ContextScope,
                _kind: ContextUpdateKind,
                _subject: Option<&str>,
                _worker: Option<WorkerId>,
                _updated_at: CompactTimestamp,
            ) {
                self.count += 1;
                self.sequences += sequence;
            }
        }
        let updates = sample_updates();
        let compressed = encode_context_update_journal_lz4(&updates).unwrap();
        let mut visitor = Visitor {
            count: 0,
            sequences: 0,
        };
        scan_context_update_journal_lz4(&compressed, &mut visitor).unwrap();
        assert_eq!(visitor.count, updates.len());
        assert_eq!(visitor.sequences, 136);
    }

    #[test]
    fn nonmonotonic_sequences_and_timestamps_round_trip() {
        let base = time();
        let updates = vec![
            ContextUpdate {
                sequence: 10,
                scope: ContextScope::Run(OrchestrationRunId::from_u128(1)),
                kind: ContextUpdateKind::Entry,
                subject: Some(Arc::from("a")),
                worker: None,
                updated_at: base,
            },
            ContextUpdate {
                sequence: 4,
                scope: ContextScope::Run(OrchestrationRunId::from_u128(1)),
                kind: ContextUpdateKind::Entry,
                subject: Some(Arc::from("a")),
                worker: None,
                updated_at: base - chrono::Duration::milliseconds(2),
            },
        ];
        let encoded = encode_context_update_journal(&updates).unwrap();
        assert_eq!(decode_context_update_journal(&encoded).unwrap(), updates);
    }

    #[test]
    fn invalid_worker_reference_is_rejected() {
        let updates = vec![ContextUpdate {
            sequence: 1,
            scope: ContextScope::Run(OrchestrationRunId::from_u128(1)),
            kind: ContextUpdateKind::Entry,
            subject: None,
            worker: Some(WorkerId::from_u128(1)),
            updated_at: time(),
        }];
        let mut encoded = encode_context_update_journal(&updates).unwrap();
        let worker_column = encoded.len() - 2;
        encoded[worker_column] = 2;
        assert!(matches!(
            decode_context_update_journal(&encoded),
            Err(ContextUpdateCodecError::InvalidVarInt)
        ));
    }

    #[test]
    fn corrupt_and_trailing_bytes_are_rejected() {
        let encoded = encode_context_update_journal(&sample_updates()).unwrap();
        assert!(matches!(
            decode_context_update_journal(&encoded[..encoded.len() - 1]),
            Err(ContextUpdateCodecError::Truncated)
        ));
        let mut trailing = encoded;
        trailing.push(0);
        assert!(matches!(
            decode_context_update_journal(&trailing),
            Err(ContextUpdateCodecError::TrailingBytes(1))
        ));
    }
}
