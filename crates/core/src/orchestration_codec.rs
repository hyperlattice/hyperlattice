use crate::ids::{OrchestrationRunId, WorkerId};
use crate::orchestration::{
    OrchestrationEvent, OrchestrationEventKind, WorkerDescriptor, WorkerStatus,
};
use chrono::{DateTime, Utc};
use hashbrown::HashMap;
use std::fmt;
use std::sync::Arc;

const MAGIC: &[u8; 4] = b"HLOE";
const VERSION: u8 = 4;
const MAX_VARINT_BYTES: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventCodecError {
    InvalidMagic,
    UnsupportedVersion(u8),
    MixedRunIds {
        expected: OrchestrationRunId,
        found: OrchestrationRunId,
    },
    Truncated,
    InvalidVarInt,
    InvalidUtf8,
    InvalidJson,
    InvalidTag(u8),
    InvalidBool(u8),
    InvalidEnum(&'static str, u8),
    TrailingBytes(usize),
    CompressedBatchTooLarge {
        uncompressed_bytes: usize,
        maximum_bytes: usize,
    },
    InvalidCompression,
    AllocationFailed,
    TimestampOutOfRange,
}

impl fmt::Display for EventCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => write!(f, "invalid orchestration event batch magic"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported orchestration event batch version {version}")
            }
            Self::MixedRunIds { expected, found } => {
                write!(f, "event batch mixes run {expected} with run {found}")
            }
            Self::Truncated => write!(f, "truncated orchestration event batch"),
            Self::InvalidVarInt => write!(f, "invalid variable-length integer"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 in orchestration event batch"),
            Self::InvalidJson => write!(f, "invalid JSON worker descriptor in event batch"),
            Self::InvalidTag(tag) => write!(f, "invalid orchestration event tag {tag}"),
            Self::InvalidBool(value) => write!(f, "invalid boolean value {value}"),
            Self::InvalidEnum(name, value) => write!(f, "invalid {name} value {value}"),
            Self::TrailingBytes(count) => write!(f, "{count} trailing bytes after event batch"),
            Self::CompressedBatchTooLarge {
                uncompressed_bytes,
                maximum_bytes,
            } => write!(
                f,
                "compressed event batch expands to {uncompressed_bytes} bytes, above the {maximum_bytes} byte limit"
            ),
            Self::InvalidCompression => write!(f, "invalid LZ4-compressed event batch"),
            Self::AllocationFailed => {
                write!(f, "unable to allocate orchestration event batch tables")
            }
            Self::TimestampOutOfRange => write!(
                f,
                "timestamp is outside the compact event batch nanosecond range"
            ),
        }
    }
}

impl std::error::Error for EventCodecError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CompactTimestamp(pub i64);

impl CompactTimestamp {
    pub fn as_unix_nanos(self) -> i64 {
        self.0
    }

    pub fn to_datetime(self) -> DateTime<Utc> {
        DateTime::from_timestamp_nanos(self.0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CompactEvent<'a> {
    WorkerSpawned {
        worker: Box<WorkerDescriptor>,
        at: DateTime<Utc>,
    },
    WorkerStatusChanged {
        worker: WorkerId,
        status: WorkerStatus,
        at: DateTime<Utc>,
    },
    WorkerOutputDelta {
        worker: WorkerId,
        text: &'a str,
        at: DateTime<Utc>,
    },
    WorkerCompleted {
        worker: WorkerId,
        exit_code: Option<i32>,
        error: Option<&'a str>,
        at: DateTime<Utc>,
    },
    ContextUpdated {
        key: &'a str,
        author_worker: Option<WorkerId>,
        version: u64,
        at: DateTime<Utc>,
    },
}

impl CompactEvent<'_> {
    pub fn to_owned_event(&self, run: OrchestrationRunId) -> OrchestrationEvent {
        match self.clone() {
            Self::WorkerSpawned { worker, at } => {
                OrchestrationEvent::worker_spawned(run, *worker, at)
            }
            Self::WorkerStatusChanged { worker, status, at } => {
                OrchestrationEvent::worker_status_changed(run, worker, status, at)
            }
            Self::WorkerOutputDelta { worker, text, at } => {
                OrchestrationEvent::worker_output_delta(run, worker, Arc::from(text), at)
            }
            Self::WorkerCompleted {
                worker,
                exit_code,
                error,
                at,
            } => OrchestrationEvent::worker_completed_with_error(
                run,
                worker,
                exit_code,
                error.map(Arc::from),
                at,
            ),
            Self::ContextUpdated {
                key,
                author_worker,
                version,
                at,
            } => {
                OrchestrationEvent::context_updated(run, Arc::from(key), author_worker, version, at)
            }
        }
    }
}

pub trait CompactEventVisitor {
    fn worker_spawned(&mut self, _worker: &WorkerDescriptor, _at: CompactTimestamp) {}

    fn worker_status_changed(
        &mut self,
        _worker: WorkerId,
        _status: WorkerStatus,
        _at: CompactTimestamp,
    ) {
    }

    fn worker_output_delta(&mut self, _worker: WorkerId, _text: &str, _at: CompactTimestamp) {}

    fn worker_completed(
        &mut self,
        _worker: WorkerId,
        _exit_code: Option<i32>,
        _error: Option<&str>,
        _at: CompactTimestamp,
    ) {
    }

    fn context_updated(
        &mut self,
        _key: &str,
        _author_worker: Option<WorkerId>,
        _version: u64,
        _at: CompactTimestamp,
    ) {
    }
}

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

fn write_bool(out: &mut Vec<u8>, value: bool) {
    out.push(u8::from(value));
}

fn write_uuid(out: &mut Vec<u8>, uuid: uuid::Uuid) {
    out.extend_from_slice(uuid.as_bytes());
}

fn timestamp_nanos(at: DateTime<Utc>) -> Result<i64, EventCodecError> {
    at.timestamp_nanos_opt()
        .ok_or(EventCodecError::TimestampOutOfRange)
}

fn status_tag(status: WorkerStatus) -> u8 {
    match status {
        WorkerStatus::Idle => 0,
        WorkerStatus::Running => 1,
        WorkerStatus::WaitingForApproval => 2,
        WorkerStatus::WaitingForInput => 3,
        WorkerStatus::Done => 4,
        WorkerStatus::Failed => 5,
        WorkerStatus::Cancelled => 6,
    }
}

fn event_run(event: &OrchestrationEventKind) -> OrchestrationRunId {
    match event {
        OrchestrationEventKind::WorkerSpawned { run, .. }
        | OrchestrationEventKind::WorkerStatusChanged { run, .. }
        | OrchestrationEventKind::WorkerOutputDelta { run, .. }
        | OrchestrationEventKind::WorkerCompleted { run, .. }
        | OrchestrationEventKind::ContextUpdated { run, .. } => *run,
    }
}

fn event_at(event: &OrchestrationEventKind) -> DateTime<Utc> {
    match event {
        OrchestrationEventKind::WorkerSpawned { at, .. }
        | OrchestrationEventKind::WorkerStatusChanged { at, .. }
        | OrchestrationEventKind::WorkerOutputDelta { at, .. }
        | OrchestrationEventKind::WorkerCompleted { at, .. }
        | OrchestrationEventKind::ContextUpdated { at, .. } => *at,
    }
}

fn event_worker(event: &OrchestrationEventKind) -> Option<WorkerId> {
    match event {
        OrchestrationEventKind::WorkerSpawned { worker, .. } => Some(worker.id),
        OrchestrationEventKind::WorkerStatusChanged { worker, .. }
        | OrchestrationEventKind::WorkerOutputDelta { worker, .. }
        | OrchestrationEventKind::WorkerCompleted { worker, .. } => Some(*worker),
        OrchestrationEventKind::ContextUpdated { author_worker, .. } => *author_worker,
    }
}

#[derive(Default)]
struct Interner<'a> {
    indices: HashMap<&'a str, u32>,
    values: Vec<&'a str>,
}

impl<'a> Interner<'a> {
    fn intern(&mut self, value: &'a str) {
        if self.indices.contains_key(value) {
            return;
        }
        let index = self.values.len() as u32;
        self.values.push(value);
        self.indices.insert(value, index);
    }

    fn get(&self, value: &str) -> u32 {
        self.indices[value]
    }
}

fn write_symbol(out: &mut Vec<u8>, interner: &Interner<'_>, value: &str, width: u8) {
    write_fixed_uint(out, u64::from(interner.get(value)), width);
}

pub fn encode_event_batch(
    run: OrchestrationRunId,
    events: &[OrchestrationEvent],
) -> Result<Vec<u8>, EventCodecError> {
    for event in events {
        let found = event_run(event);
        if found != run {
            return Err(EventCodecError::MixedRunIds {
                expected: run,
                found,
            });
        }
    }

    let mut interner = Interner::default();
    let mut worker_indices = HashMap::new();
    let mut workers = Vec::new();
    for event in events {
        match &**event {
            OrchestrationEventKind::WorkerOutputDelta { text, .. } => interner.intern(text),
            OrchestrationEventKind::WorkerCompleted {
                error: Some(error), ..
            } => interner.intern(error),
            OrchestrationEventKind::ContextUpdated { key, .. } => interner.intern(key),
            _ => {}
        }
        if let Some(worker) = event_worker(event)
            && !worker_indices.contains_key(&worker)
        {
            worker_indices.insert(worker, workers.len() as u32);
            workers.push(worker);
        }
    }

    let symbol_width = integer_width(interner.values.len() as u64);
    let worker_width = integer_width(workers.len() as u64 + 1);
    let first_time = events
        .first()
        .map(|event| timestamp_nanos(event_at(event)))
        .transpose()?
        .unwrap_or(0);
    let mut maximum_time_delta = 0u64;
    let mut time_deltas = Vec::with_capacity(events.len());
    let mut previous = first_time;
    for event in events {
        let nanos = timestamp_nanos(event_at(event))?;
        let delta = zigzag(
            nanos
                .checked_sub(previous)
                .ok_or(EventCodecError::TimestampOutOfRange)?,
        );
        time_deltas.push(delta);
        maximum_time_delta = maximum_time_delta.max(delta);
        previous = nanos;
    }
    let time_width = integer_width(maximum_time_delta);

    let mut out = Vec::with_capacity(64 + events.len() * 8);
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    write_uuid(&mut out, run.0);

    write_uvarint(&mut out, interner.values.len() as u64);
    for value in &interner.values {
        write_uvarint(&mut out, value.len() as u64);
        out.extend_from_slice(value.as_bytes());
    }

    write_uvarint(&mut out, workers.len() as u64);
    for worker in &workers {
        write_uuid(&mut out, worker.0);
    }

    write_uvarint(&mut out, events.len() as u64);
    out.push(time_width);
    out.push(worker_width);
    out.push(symbol_width);
    write_svarint(&mut out, first_time);
    for delta in &time_deltas {
        write_fixed_uint(&mut out, *delta, time_width);
    }

    for event in events {
        match &**event {
            OrchestrationEventKind::WorkerSpawned { worker, .. } => {
                out.push(1);
                write_fixed_uint(
                    &mut out,
                    u64::from(worker_indices[&worker.id] + 1),
                    worker_width,
                );
                let json = serde_json::to_vec(worker).map_err(|_| EventCodecError::InvalidJson)?;
                write_uvarint(&mut out, json.len() as u64);
                out.extend_from_slice(&json);
            }
            OrchestrationEventKind::WorkerStatusChanged { worker, status, .. } => {
                out.push(2);
                write_fixed_uint(
                    &mut out,
                    u64::from(worker_indices[worker] + 1),
                    worker_width,
                );
                out.push(status_tag(*status));
            }
            OrchestrationEventKind::WorkerOutputDelta { worker, text, .. } => {
                out.push(3);
                write_fixed_uint(
                    &mut out,
                    u64::from(worker_indices[worker] + 1),
                    worker_width,
                );
                write_symbol(&mut out, &interner, text, symbol_width);
            }
            OrchestrationEventKind::WorkerCompleted {
                worker,
                exit_code,
                error,
                ..
            } => {
                out.push(4);
                write_fixed_uint(
                    &mut out,
                    u64::from(worker_indices[worker] + 1),
                    worker_width,
                );
                write_bool(&mut out, exit_code.is_some());
                if let Some(exit_code) = exit_code {
                    write_svarint(&mut out, i64::from(*exit_code));
                }
                write_bool(&mut out, error.is_some());
                if let Some(error) = error {
                    write_symbol(&mut out, &interner, error, symbol_width);
                }
            }
            OrchestrationEventKind::ContextUpdated {
                key,
                author_worker,
                version,
                ..
            } => {
                out.push(5);
                write_symbol(&mut out, &interner, key, symbol_width);
                write_bool(&mut out, author_worker.is_some());
                if let Some(worker) = author_worker {
                    write_fixed_uint(
                        &mut out,
                        u64::from(worker_indices[worker] + 1),
                        worker_width,
                    );
                }
                write_uvarint(&mut out, *version);
            }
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

    #[inline(always)]
    fn byte(&mut self) -> Result<u8, EventCodecError> {
        let byte = *self
            .bytes
            .get(self.position)
            .ok_or(EventCodecError::Truncated)?;
        self.position += 1;
        Ok(byte)
    }

    #[inline(always)]
    fn bytes(&mut self, len: usize) -> Result<&'a [u8], EventCodecError> {
        if self.remaining() < len {
            return Err(EventCodecError::Truncated);
        }
        let start = self.position;
        self.position += len;
        Ok(&self.bytes[start..start + len])
    }

    #[inline(always)]
    fn fixed_uint(&mut self, width: u8) -> Result<u64, EventCodecError> {
        match width {
            1 => Ok(u64::from(self.byte()?)),
            2 => Ok(u64::from(u16::from_le_bytes(
                self.bytes(2)?.try_into().unwrap(),
            ))),
            4 => Ok(u64::from(u32::from_le_bytes(
                self.bytes(4)?.try_into().unwrap(),
            ))),
            8 => Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap())),
            _ => Err(EventCodecError::InvalidVarInt),
        }
    }

    #[inline(always)]
    fn fixed_uint_const<const WIDTH: u8>(&mut self) -> Result<u64, EventCodecError> {
        match WIDTH {
            1 => Ok(u64::from(self.byte()?)),
            2 => Ok(u64::from(u16::from_le_bytes(
                self.bytes(2)?.try_into().unwrap(),
            ))),
            4 => Ok(u64::from(u32::from_le_bytes(
                self.bytes(4)?.try_into().unwrap(),
            ))),
            8 => Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap())),
            _ => Err(EventCodecError::InvalidVarInt),
        }
    }

    fn uvarint(&mut self) -> Result<u64, EventCodecError> {
        let first = self.byte()?;
        if first < 0x80 {
            return Ok(u64::from(first));
        }
        let mut value = u64::from(first & 0x7f);
        for shift in (7..MAX_VARINT_BYTES * 7).step_by(7) {
            let byte = self.byte()?;
            let low = u64::from(byte & 0x7f);
            if shift == 63 && low > 1 {
                return Err(EventCodecError::InvalidVarInt);
            }
            value |= low << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(EventCodecError::InvalidVarInt)
    }

    fn svarint(&mut self) -> Result<i64, EventCodecError> {
        Ok(unzigzag(self.uvarint()?))
    }

    fn bool(&mut self) -> Result<bool, EventCodecError> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            value => Err(EventCodecError::InvalidBool(value)),
        }
    }

    fn uuid(&mut self) -> Result<uuid::Uuid, EventCodecError> {
        let bytes = self.bytes(16)?;
        Ok(uuid::Uuid::from_bytes(bytes.try_into().unwrap()))
    }

    #[inline(always)]
    fn time_nanos(&mut self, previous: &mut i64, width: u8) -> Result<i64, EventCodecError> {
        let delta = unzigzag(self.fixed_uint(width)?);
        let nanos = previous
            .checked_add(delta)
            .ok_or(EventCodecError::InvalidVarInt)?;
        *previous = nanos;
        Ok(nanos)
    }

    fn time(&mut self, previous: &mut i64, width: u8) -> Result<DateTime<Utc>, EventCodecError> {
        Ok(DateTime::from_timestamp_nanos(
            self.time_nanos(previous, width)?,
        ))
    }

    fn str_bytes(&mut self) -> Result<&'a str, EventCodecError> {
        let len = usize::try_from(self.uvarint()?).map_err(|_| EventCodecError::InvalidVarInt)?;
        std::str::from_utf8(self.bytes(len)?).map_err(|_| EventCodecError::InvalidUtf8)
    }
}

fn status_from_tag(tag: u8) -> Result<WorkerStatus, EventCodecError> {
    match tag {
        0 => Ok(WorkerStatus::Idle),
        1 => Ok(WorkerStatus::Running),
        2 => Ok(WorkerStatus::WaitingForApproval),
        3 => Ok(WorkerStatus::WaitingForInput),
        4 => Ok(WorkerStatus::Done),
        5 => Ok(WorkerStatus::Failed),
        6 => Ok(WorkerStatus::Cancelled),
        value => Err(EventCodecError::InvalidEnum("worker status", value)),
    }
}

pub struct CompactEventIter<'a> {
    reader: Reader<'a>,
    time_reader: Reader<'a>,
    previous_time: i64,
    time_width: u8,
    worker_width: u8,
    symbol_width: u8,
    symbols: Vec<&'a str>,
    workers: Vec<WorkerId>,
    remaining_events: usize,
}

impl<'a> CompactEventIter<'a> {
    pub fn new(bytes: &'a [u8]) -> Result<(OrchestrationRunId, Self), EventCodecError> {
        let mut reader = Reader::new(bytes);
        if reader.bytes(MAGIC.len())? != MAGIC {
            return Err(EventCodecError::InvalidMagic);
        }
        let version = reader.byte()?;
        if version != VERSION {
            return Err(EventCodecError::UnsupportedVersion(version));
        }
        let run = OrchestrationRunId(reader.uuid()?);

        let symbol_count =
            usize::try_from(reader.uvarint()?).map_err(|_| EventCodecError::InvalidVarInt)?;
        if symbol_count > reader.remaining() {
            return Err(EventCodecError::Truncated);
        }
        let mut symbols = Vec::new();
        symbols
            .try_reserve(symbol_count)
            .map_err(|_| EventCodecError::AllocationFailed)?;
        for _ in 0..symbol_count {
            symbols.push(reader.str_bytes()?);
        }

        let worker_count =
            usize::try_from(reader.uvarint()?).map_err(|_| EventCodecError::InvalidVarInt)?;
        if worker_count > reader.remaining() / 16 {
            return Err(EventCodecError::Truncated);
        }
        let mut workers = Vec::new();
        workers
            .try_reserve(worker_count)
            .map_err(|_| EventCodecError::AllocationFailed)?;
        for _ in 0..worker_count {
            workers.push(WorkerId(reader.uuid()?));
        }

        let remaining_events =
            usize::try_from(reader.uvarint()?).map_err(|_| EventCodecError::InvalidVarInt)?;
        let time_width = reader.byte()?;
        let worker_width = reader.byte()?;
        let symbol_width = reader.byte()?;
        for width in [time_width, worker_width, symbol_width] {
            if !matches!(width, 1 | 2 | 4 | 8) {
                return Err(EventCodecError::InvalidVarInt);
            }
        }
        let first_time = reader.svarint()?;
        let time_bytes = remaining_events
            .checked_mul(usize::from(time_width))
            .ok_or(EventCodecError::InvalidVarInt)?;
        let time_reader = Reader::new(reader.bytes(time_bytes)?);
        Ok((
            run,
            Self {
                reader,
                time_reader,
                previous_time: first_time,
                time_width,
                worker_width,
                symbol_width,
                symbols,
                workers,
                remaining_events,
            },
        ))
    }

    #[inline(always)]
    fn symbol(&self, index: u64) -> Result<&'a str, EventCodecError> {
        self.symbols
            .get(usize::try_from(index).map_err(|_| EventCodecError::InvalidVarInt)?)
            .copied()
            .ok_or(EventCodecError::InvalidVarInt)
    }

    #[inline(always)]
    fn worker(&self, encoded_index: u64) -> Result<WorkerId, EventCodecError> {
        let index = encoded_index
            .checked_sub(1)
            .ok_or(EventCodecError::InvalidVarInt)?;
        self.workers
            .get(usize::try_from(index).map_err(|_| EventCodecError::InvalidVarInt)?)
            .copied()
            .ok_or(EventCodecError::InvalidVarInt)
    }

    #[inline(always)]
    fn read_worker(&mut self) -> Result<WorkerId, EventCodecError> {
        let width = self.worker_width;
        let index = self.reader.fixed_uint(width)?;
        self.worker(index)
    }

    #[inline(always)]
    fn read_symbol(&mut self) -> Result<&'a str, EventCodecError> {
        let width = self.symbol_width;
        let index = self.reader.fixed_uint(width)?;
        self.symbol(index)
    }

    fn read_event(&mut self) -> Result<CompactEvent<'a>, EventCodecError> {
        let tag = self.reader.byte()?;
        let at = self
            .time_reader
            .time(&mut self.previous_time, self.time_width)?;
        match tag {
            1 => {
                let _worker_index = self.read_worker()?;
                let len = usize::try_from(self.reader.uvarint()?)
                    .map_err(|_| EventCodecError::InvalidVarInt)?;
                let descriptor: WorkerDescriptor = serde_json::from_slice(self.reader.bytes(len)?)
                    .map_err(|_| EventCodecError::InvalidJson)?;
                Ok(CompactEvent::WorkerSpawned {
                    worker: Box::new(descriptor),
                    at,
                })
            }
            2 => {
                let worker = self.read_worker()?;
                let status = status_from_tag(self.reader.byte()?)?;
                Ok(CompactEvent::WorkerStatusChanged { worker, status, at })
            }
            3 => {
                let worker = self.read_worker()?;
                let text = self.read_symbol()?;
                Ok(CompactEvent::WorkerOutputDelta { worker, text, at })
            }
            4 => {
                let worker = self.read_worker()?;
                let exit_code = if self.reader.bool()? {
                    let value = self.reader.svarint()?;
                    Some(i32::try_from(value).map_err(|_| EventCodecError::InvalidVarInt)?)
                } else {
                    None
                };
                let error = if self.reader.bool()? {
                    Some(self.read_symbol()?)
                } else {
                    None
                };
                Ok(CompactEvent::WorkerCompleted {
                    worker,
                    exit_code,
                    error,
                    at,
                })
            }
            5 => {
                let key = self.read_symbol()?;
                let author_worker = if self.reader.bool()? {
                    Some(self.read_worker()?)
                } else {
                    None
                };
                let version = self.reader.uvarint()?;
                Ok(CompactEvent::ContextUpdated {
                    key,
                    author_worker,
                    version,
                    at,
                })
            }
            value => Err(EventCodecError::InvalidTag(value)),
        }
    }

    #[inline]
    fn peek_tag(&self) -> Option<u8> {
        self.reader.bytes.get(self.reader.position).copied()
    }

    #[inline]
    fn scan_output_run<V: CompactEventVisitor>(
        &mut self,
        visitor: &mut V,
    ) -> Result<(), EventCodecError> {
        while self.remaining_events > 0 && self.peek_tag() == Some(3) {
            self.remaining_events -= 1;
            let _tag = self.reader.byte()?;
            let at = CompactTimestamp(
                self.time_reader
                    .time_nanos(&mut self.previous_time, self.time_width)?,
            );
            let worker = self.read_worker()?;
            let text = self.read_symbol()?;
            visitor.worker_output_delta(worker, text, at);
        }
        Ok(())
    }

    #[inline]
    fn scan_output_run_fixed<
        V,
        const TIME_WIDTH: u8,
        const WORKER_WIDTH: u8,
        const SYMBOL_WIDTH: u8,
    >(
        &mut self,
        visitor: &mut V,
    ) -> Result<(), EventCodecError>
    where
        V: CompactEventVisitor,
    {
        while self.remaining_events > 0 && self.peek_tag() == Some(3) {
            self.remaining_events -= 1;
            let _tag = self.reader.byte()?;
            let delta = unzigzag(self.time_reader.fixed_uint_const::<TIME_WIDTH>()?);
            let nanos = self
                .previous_time
                .checked_add(delta)
                .ok_or(EventCodecError::InvalidVarInt)?;
            self.previous_time = nanos;
            let at = CompactTimestamp(nanos);
            let worker_index = self.reader.fixed_uint_const::<WORKER_WIDTH>()?;
            let worker = self.worker(worker_index)?;
            let symbol_index = self.reader.fixed_uint_const::<SYMBOL_WIDTH>()?;
            let text = self.symbol(symbol_index)?;
            visitor.worker_output_delta(worker, text, at);
        }
        Ok(())
    }

    fn scan_one<V: CompactEventVisitor>(&mut self, visitor: &mut V) -> Result<(), EventCodecError> {
        let tag = self.reader.byte()?;
        let at = CompactTimestamp(
            self.time_reader
                .time_nanos(&mut self.previous_time, self.time_width)?,
        );
        match tag {
            1 => {
                let _worker_index = self.read_worker()?;
                let len = usize::try_from(self.reader.uvarint()?)
                    .map_err(|_| EventCodecError::InvalidVarInt)?;
                let descriptor: WorkerDescriptor = serde_json::from_slice(self.reader.bytes(len)?)
                    .map_err(|_| EventCodecError::InvalidJson)?;
                visitor.worker_spawned(&descriptor, at);
            }
            2 => {
                let worker = self.read_worker()?;
                let status = status_from_tag(self.reader.byte()?)?;
                visitor.worker_status_changed(worker, status, at);
            }
            3 => {
                let worker = self.read_worker()?;
                let text = self.read_symbol()?;
                visitor.worker_output_delta(worker, text, at);
            }
            4 => {
                let worker = self.read_worker()?;
                let exit_code = if self.reader.bool()? {
                    let value = self.reader.svarint()?;
                    Some(i32::try_from(value).map_err(|_| EventCodecError::InvalidVarInt)?)
                } else {
                    None
                };
                let error = if self.reader.bool()? {
                    Some(self.read_symbol()?)
                } else {
                    None
                };
                visitor.worker_completed(worker, exit_code, error, at);
            }
            5 => {
                let key = self.read_symbol()?;
                let author_worker = if self.reader.bool()? {
                    Some(self.read_worker()?)
                } else {
                    None
                };
                let version = self.reader.uvarint()?;
                visitor.context_updated(key, author_worker, version, at);
            }
            value => return Err(EventCodecError::InvalidTag(value)),
        }
        Ok(())
    }
}

impl<'a> Iterator for CompactEventIter<'a> {
    type Item = Result<CompactEvent<'a>, EventCodecError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining_events == 0 {
            return None;
        }
        self.remaining_events -= 1;
        Some(self.read_event())
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining_events, Some(self.remaining_events))
    }
}

impl ExactSizeIterator for CompactEventIter<'_> {}

pub struct CompactEventBatch<'a> {
    pub run: OrchestrationRunId,
    pub events: Vec<CompactEvent<'a>>,
}

pub fn scan_event_batch<V: CompactEventVisitor>(
    bytes: &[u8],
    visitor: &mut V,
) -> Result<OrchestrationRunId, EventCodecError> {
    let (run, mut iter) = CompactEventIter::new(bytes)?;
    while iter.remaining_events > 0 {
        if iter.peek_tag() == Some(3) {
            match (iter.time_width, iter.worker_width, iter.symbol_width) {
                (4, 1, 2) => iter.scan_output_run_fixed::<V, 4, 1, 2>(visitor)?,
                (4, 1, 1) => iter.scan_output_run_fixed::<V, 4, 1, 1>(visitor)?,
                (2, 1, 2) => iter.scan_output_run_fixed::<V, 2, 1, 2>(visitor)?,
                (2, 1, 1) => iter.scan_output_run_fixed::<V, 2, 1, 1>(visitor)?,
                _ => iter.scan_output_run(visitor)?,
            }
        } else {
            iter.remaining_events -= 1;
            iter.scan_one(visitor)?;
        }
    }
    if iter.reader.remaining() != 0 {
        return Err(EventCodecError::TrailingBytes(iter.reader.remaining()));
    }
    Ok(run)
}

pub fn decode_event_batch(bytes: &[u8]) -> Result<CompactEventBatch<'_>, EventCodecError> {
    let (run, mut iter) = CompactEventIter::new(bytes)?;
    let events = iter.by_ref().collect::<Result<Vec<_>, _>>()?;
    if iter.reader.remaining() != 0 {
        return Err(EventCodecError::TrailingBytes(iter.reader.remaining()));
    }
    Ok(CompactEventBatch { run, events })
}

pub const MAX_COMPRESSED_EVENT_BATCH_EXPANSION: usize = 256 * 1024 * 1024;

pub fn encode_event_batch_lz4(
    run: OrchestrationRunId,
    events: &[OrchestrationEvent],
) -> Result<Vec<u8>, EventCodecError> {
    let batch = encode_event_batch(run, events)?;
    Ok(lz4_flex::block::compress_prepend_size(&batch))
}

pub fn decode_event_batch_lz4(bytes: &[u8]) -> Result<Vec<u8>, EventCodecError> {
    decode_event_batch_lz4_with_limit(bytes, MAX_COMPRESSED_EVENT_BATCH_EXPANSION)
}

pub fn decode_event_batch_lz4_with_limit(
    bytes: &[u8],
    maximum_uncompressed_bytes: usize,
) -> Result<Vec<u8>, EventCodecError> {
    if bytes.len() < 4 {
        return Err(EventCodecError::InvalidCompression);
    }
    let uncompressed_bytes = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    if uncompressed_bytes > maximum_uncompressed_bytes {
        return Err(EventCodecError::CompressedBatchTooLarge {
            uncompressed_bytes,
            maximum_bytes: maximum_uncompressed_bytes,
        });
    }
    lz4_flex::block::decompress_size_prepended(bytes)
        .map_err(|_| EventCodecError::InvalidCompression)
}

pub fn scan_event_batch_lz4<V: CompactEventVisitor>(
    bytes: &[u8],
    visitor: &mut V,
) -> Result<OrchestrationRunId, EventCodecError> {
    let batch = decode_event_batch_lz4(bytes)?;
    scan_event_batch(&batch, visitor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::SessionId;
    use crate::orchestration::{WorkerDriver, WorkerLabel, WorkerProvider};
    use std::path::PathBuf;

    fn time() -> DateTime<Utc> {
        DateTime::from_timestamp(1_786_000_000, 123_456_789).unwrap()
    }

    fn descriptor(worker: WorkerId) -> WorkerDescriptor {
        WorkerDescriptor {
            id: worker,
            label: WorkerLabel::new("implementer"),
            driver: WorkerDriver::Structured {
                provider: WorkerProvider::Hyperlattice,
                account: None,
                model: Some(Arc::from("devin")),
                effort: Some(Arc::from("high")),
                session_id: Some(SessionId::from_u128(3)),
            },
            owns: vec![Arc::from("crates/core/**")],
            worktree: Some(PathBuf::from("/tmp/worktree")),
            branch: Some(Arc::from("orchestration")),
        }
    }

    fn sample_events(run: OrchestrationRunId, worker: WorkerId) -> Vec<OrchestrationEvent> {
        vec![
            OrchestrationEvent::worker_spawned(run, descriptor(worker), time()),
            OrchestrationEvent::worker_status_changed(run, worker, WorkerStatus::Running, time()),
            OrchestrationEvent::worker_output_delta(run, worker, Arc::from("hello\n"), time()),
            OrchestrationEvent::context_updated(
                run,
                Arc::from("decision"),
                Some(worker),
                7,
                time(),
            ),
            OrchestrationEvent::worker_completed_with_error(
                run,
                worker,
                None,
                Some(Arc::from("provider authentication failed")),
                time(),
            ),
        ]
    }

    #[test]
    fn compact_batch_round_trips_every_event_kind() {
        let run = OrchestrationRunId::from_u128(1);
        let worker = WorkerId::from_u128(2);
        let events = sample_events(run, worker);
        let encoded = encode_event_batch(run, &events).unwrap();
        let decoded = decode_event_batch(&encoded).unwrap();
        assert_eq!(decoded.run, run);
        let owned = decoded
            .events
            .iter()
            .map(|event| event.to_owned_event(run))
            .collect::<Vec<_>>();
        assert_eq!(owned, events);
    }

    #[test]
    fn compact_batch_rejects_mixed_runs() {
        let run = OrchestrationRunId::from_u128(1);
        let other = OrchestrationRunId::from_u128(2);
        let worker = WorkerId::from_u128(3);
        let events = vec![OrchestrationEvent::worker_status_changed(
            other,
            worker,
            WorkerStatus::Running,
            time(),
        )];
        assert!(matches!(
            encode_event_batch(run, &events),
            Err(EventCodecError::MixedRunIds { .. })
        ));
    }

    #[test]
    fn compact_batch_rejects_truncation() {
        let run = OrchestrationRunId::from_u128(1);
        let worker = WorkerId::from_u128(2);
        let events = sample_events(run, worker);
        let encoded = encode_event_batch(run, &events).unwrap();
        assert!(matches!(
            decode_event_batch(&encoded[..encoded.len() - 1]),
            Err(EventCodecError::Truncated)
        ));
    }

    #[test]
    fn corrupt_table_counts_error_before_allocating() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(MAGIC);
        bytes.push(VERSION);
        bytes.extend_from_slice(OrchestrationRunId::from_u128(1).0.as_bytes());

        let mut oversized_symbols = bytes.clone();
        write_uvarint(&mut oversized_symbols, 1_000_000);
        assert!(matches!(
            decode_event_batch(&oversized_symbols),
            Err(EventCodecError::Truncated)
        ));

        let mut oversized_workers = bytes;
        write_uvarint(&mut oversized_workers, 0);
        write_uvarint(&mut oversized_workers, 1_000_000);
        assert!(matches!(
            decode_event_batch(&oversized_workers),
            Err(EventCodecError::Truncated)
        ));
    }

    #[test]
    fn decode_rejects_trailing_bytes() {
        let run = OrchestrationRunId::from_u128(1);
        let worker = WorkerId::from_u128(2);
        let mut encoded = encode_event_batch(run, &sample_events(run, worker)).unwrap();
        encoded.push(0);
        assert!(matches!(
            decode_event_batch(&encoded),
            Err(EventCodecError::TrailingBytes(1))
        ));
    }

    #[test]
    fn compact_batch_is_much_smaller_than_ndjson_for_repeated_events() {
        let run = OrchestrationRunId::from_u128(1);
        let worker = WorkerId::from_u128(2);
        let events = (0..1_000)
            .map(|index| {
                OrchestrationEvent::worker_output_delta(
                    run,
                    worker,
                    Arc::from(format!("line {}\n", index % 32)),
                    time(),
                )
            })
            .collect::<Vec<_>>();
        let compact = encode_event_batch(run, &events).unwrap();
        let json = events
            .iter()
            .map(|event| serde_json::to_vec(event).unwrap())
            .collect::<Vec<_>>()
            .concat();
        assert!(
            compact.len() * 4 < json.len(),
            "compact={} json={}",
            compact.len(),
            json.len()
        );
    }

    #[test]
    fn lz4_batch_round_trips_and_enforces_expansion_limit() {
        let run = OrchestrationRunId::from_u128(1);
        let worker = WorkerId::from_u128(2);
        let events = sample_events(run, worker);
        let raw = encode_event_batch(run, &events).unwrap();
        let compressed = encode_event_batch_lz4(run, &events).unwrap();
        assert_eq!(decode_event_batch_lz4(&compressed).unwrap(), raw);
        assert!(matches!(
            decode_event_batch_lz4_with_limit(&compressed, raw.len() - 1),
            Err(EventCodecError::CompressedBatchTooLarge { .. })
        ));
    }

    #[test]
    fn lz4_scan_visits_the_same_events() {
        struct CountingVisitor {
            output_bytes: usize,
            events: usize,
        }

        impl CompactEventVisitor for CountingVisitor {
            fn worker_output_delta(
                &mut self,
                _worker: WorkerId,
                text: &str,
                _at: CompactTimestamp,
            ) {
                self.output_bytes += text.len();
                self.events += 1;
            }

            fn worker_status_changed(
                &mut self,
                _worker: WorkerId,
                _status: WorkerStatus,
                _at: CompactTimestamp,
            ) {
                self.events += 1;
            }

            fn worker_completed(
                &mut self,
                _worker: WorkerId,
                _exit_code: Option<i32>,
                _error: Option<&str>,
                _at: CompactTimestamp,
            ) {
                self.events += 1;
            }

            fn context_updated(
                &mut self,
                _key: &str,
                _author_worker: Option<WorkerId>,
                _version: u64,
                _at: CompactTimestamp,
            ) {
                self.events += 1;
            }

            fn worker_spawned(&mut self, _worker: &WorkerDescriptor, _at: CompactTimestamp) {
                self.events += 1;
            }
        }

        let run = OrchestrationRunId::from_u128(1);
        let worker = WorkerId::from_u128(2);
        let events = sample_events(run, worker);
        let compressed = encode_event_batch_lz4(run, &events).unwrap();
        let mut visitor = CountingVisitor {
            output_bytes: 0,
            events: 0,
        };
        assert_eq!(
            scan_event_batch_lz4(&compressed, &mut visitor).unwrap(),
            run
        );
        assert_eq!(visitor.events, events.len());
        assert_eq!(visitor.output_bytes, "hello\n".len());
    }
}
