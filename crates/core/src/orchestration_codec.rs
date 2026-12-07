use crate::ids::{AccountId, OrchestrationRunId, SessionId, WorkerId};
use crate::orchestration::{
    CloudProvider, OrchestrationEvent, OrchestrationEventKind, SharedText, WorkerDescriptor,
    WorkerDriver, WorkerProvider, WorkerStatus,
};
use chrono::DateTime;
use hashbrown::HashMap;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

const MAGIC_RAW: &[u8; 8] = b"HLORB001";
const MAGIC_LZ4: &[u8; 8] = b"HLORBZ01";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OrchestrationEventBatch {
    pub run: OrchestrationRunId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<OrchestrationEvent>,
}

impl OrchestrationEventBatch {
    pub fn new(run: OrchestrationRunId, events: Vec<OrchestrationEvent>) -> Self {
        Self { run, events }
    }

    pub fn compact_encode(&self) -> Result<Vec<u8>, OrchestrationCodecError> {
        encode_batch(self)
    }

    pub fn compact_decode(bytes: &[u8]) -> Result<Self, OrchestrationCodecError> {
        decode_batch(bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OrchestrationCodecError {
    MixedRun {
        expected: OrchestrationRunId,
        found: OrchestrationRunId,
    },
    TimestampOutOfRange,
    InvalidMagic,
    Truncated,
    TrailingBytes,
    VarintOverflow,
    InvalidUtf8,
    InvalidTag(u8),
    InvalidWorkerStatus(u8),
    InvalidWorkerIndex,
    InvalidDescriptorIndex,
    InvalidStringIndex,
    Malformed(&'static str),
    NonUnicodePath,
    Compression(String),
}

impl fmt::Display for OrchestrationCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MixedRun { expected, found } => {
                write!(f, "event run {found} does not match batch run {expected}")
            }
            Self::TimestampOutOfRange => {
                f.write_str("event timestamp is outside the supported range")
            }
            Self::InvalidMagic => f.write_str("not a version-1 compact orchestration batch"),
            Self::Truncated => f.write_str("compact orchestration batch is truncated"),
            Self::TrailingBytes => f.write_str("compact orchestration batch has trailing bytes"),
            Self::VarintOverflow => {
                f.write_str("compact orchestration batch contains an overflowing varint")
            }
            Self::InvalidUtf8 => f.write_str("compact orchestration batch contains invalid UTF-8"),
            Self::InvalidTag(tag) => write!(f, "unknown compact event tag {tag}"),
            Self::InvalidWorkerStatus(status) => {
                write!(f, "unknown compact worker status {status}")
            }
            Self::InvalidWorkerIndex => f.write_str("compact event references an unknown worker"),
            Self::InvalidDescriptorIndex => {
                f.write_str("compact event references an unknown worker descriptor")
            }
            Self::InvalidStringIndex => f.write_str("compact event references an unknown string"),
            Self::Malformed(message) => f.write_str(message),
            Self::NonUnicodePath => f.write_str("worker descriptor contains a non-Unicode path"),
            Self::Compression(message) => write!(f, "compact batch compression failed: {message}"),
        }
    }
}

impl std::error::Error for OrchestrationCodecError {}

#[derive(Clone, Debug)]
enum WireEvent {
    WorkerSpawned {
        worker: usize,
        descriptor: usize,
        at_delta: i64,
    },
    WorkerStatusChanged {
        worker: usize,
        status: WorkerStatus,
        at_delta: i64,
    },
    WorkerOutputDelta {
        worker: usize,
        text: usize,
        at_delta: i64,
    },
    WorkerCompleted {
        worker: usize,
        exit_code: Option<i32>,
        at_delta: i64,
    },
    ContextUpdated {
        key: usize,
        author_worker: Option<usize>,
        version: u64,
        at_delta: i64,
    },
}

fn intern_string<'a>(
    indexes: &mut HashMap<&'a str, usize>,
    strings: &mut Vec<&'a str>,
    value: &'a str,
) -> usize {
    if let Some(index) = indexes.get(value) {
        return *index;
    }
    let index = strings.len();
    strings.push(value);
    indexes.insert(value, index);
    index
}

fn encode_batch(batch: &OrchestrationEventBatch) -> Result<Vec<u8>, OrchestrationCodecError> {
    let mut worker_indexes = HashMap::new();
    let mut workers: Vec<WorkerId> = Vec::new();
    let mut string_indexes = HashMap::new();
    let mut strings: Vec<&str> = Vec::new();
    let mut descriptors: Vec<&WorkerDescriptor> = Vec::new();
    let mut wire_events = Vec::with_capacity(batch.events.len());
    let mut base_nanos = None;

    for event in &batch.events {
        let mut intern_worker = |worker: WorkerId| {
            *worker_indexes.entry(worker).or_insert_with(|| {
                workers.push(worker);
                workers.len() - 1
            })
        };
        let (run, at, wire) = match &**event {
            OrchestrationEventKind::WorkerSpawned { run, worker, at } => {
                let worker_index = intern_worker(worker.id);
                descriptors.push(worker.as_ref());
                let descriptor = descriptors.len() - 1;
                (
                    *run,
                    *at,
                    WireEvent::WorkerSpawned {
                        worker: worker_index,
                        descriptor,
                        at_delta: 0,
                    },
                )
            }
            OrchestrationEventKind::WorkerStatusChanged {
                run,
                worker,
                status,
                at,
            } => {
                let worker = intern_worker(*worker);
                (
                    *run,
                    *at,
                    WireEvent::WorkerStatusChanged {
                        worker,
                        status: *status,
                        at_delta: 0,
                    },
                )
            }
            OrchestrationEventKind::WorkerOutputDelta {
                run,
                worker,
                text,
                at,
            } => {
                let worker = intern_worker(*worker);
                let text = intern_string(&mut string_indexes, &mut strings, text.as_ref());
                (
                    *run,
                    *at,
                    WireEvent::WorkerOutputDelta {
                        worker,
                        text,
                        at_delta: 0,
                    },
                )
            }
            OrchestrationEventKind::WorkerCompleted {
                run,
                worker,
                exit_code,
                at,
            } => {
                let worker = intern_worker(*worker);
                (
                    *run,
                    *at,
                    WireEvent::WorkerCompleted {
                        worker,
                        exit_code: *exit_code,
                        at_delta: 0,
                    },
                )
            }
            OrchestrationEventKind::ContextUpdated {
                run,
                key,
                author_worker,
                version,
                at,
            } => {
                let key = intern_string(&mut string_indexes, &mut strings, key.as_ref());
                let author_worker = author_worker.map(&mut intern_worker);
                (
                    *run,
                    *at,
                    WireEvent::ContextUpdated {
                        key,
                        author_worker,
                        version: *version,
                        at_delta: 0,
                    },
                )
            }
        };

        if run != batch.run {
            return Err(OrchestrationCodecError::MixedRun {
                expected: batch.run,
                found: run,
            });
        }
        let nanos = at
            .timestamp_nanos_opt()
            .ok_or(OrchestrationCodecError::TimestampOutOfRange)?;
        let base = *base_nanos.get_or_insert(nanos);
        let at_delta = nanos
            .checked_sub(base)
            .ok_or(OrchestrationCodecError::TimestampOutOfRange)?;
        let mut wire = wire;
        match &mut wire {
            WireEvent::WorkerSpawned {
                at_delta: delta, ..
            }
            | WireEvent::WorkerStatusChanged {
                at_delta: delta, ..
            }
            | WireEvent::WorkerOutputDelta {
                at_delta: delta, ..
            }
            | WireEvent::WorkerCompleted {
                at_delta: delta, ..
            }
            | WireEvent::ContextUpdated {
                at_delta: delta, ..
            } => *delta = at_delta,
        }
        wire_events.push(wire);
    }

    let mut out = Vec::with_capacity(64 + wire_events.len() * 8);
    out.extend_from_slice(MAGIC_RAW);
    out.extend_from_slice(batch.run.0.as_bytes());
    out.extend_from_slice(&base_nanos.unwrap_or(0).to_le_bytes());
    write_uvarint(&mut out, workers.len() as u64);
    for worker in &workers {
        out.extend_from_slice(worker.0.as_bytes());
    }
    write_uvarint(&mut out, descriptors.len() as u64);
    for descriptor in descriptors {
        let bytes = encode_descriptor(descriptor)?;
        write_uvarint(&mut out, bytes.len() as u64);
        out.extend_from_slice(&bytes);
    }
    write_uvarint(&mut out, strings.len() as u64);
    for string in strings {
        write_uvarint(&mut out, string.len() as u64);
        out.extend_from_slice(string.as_bytes());
    }
    write_uvarint(&mut out, wire_events.len() as u64);
    for event in &wire_events {
        out.push(match event {
            WireEvent::WorkerSpawned { .. } => 0,
            WireEvent::WorkerStatusChanged { .. } => 1,
            WireEvent::WorkerOutputDelta { .. } => 2,
            WireEvent::WorkerCompleted { .. } => 3,
            WireEvent::ContextUpdated { .. } => 4,
        });
    }
    for event in &wire_events {
        let worker = match event {
            WireEvent::WorkerSpawned { worker, .. }
            | WireEvent::WorkerStatusChanged { worker, .. }
            | WireEvent::WorkerOutputDelta { worker, .. }
            | WireEvent::WorkerCompleted { worker, .. } => *worker,
            WireEvent::ContextUpdated { .. } => usize::MAX,
        };
        if worker != usize::MAX {
            write_uvarint(&mut out, worker as u64);
        }
    }
    let mut previous_at_delta = 0;
    for event in &wire_events {
        let at_delta = match event {
            WireEvent::WorkerSpawned { at_delta, .. }
            | WireEvent::WorkerStatusChanged { at_delta, .. }
            | WireEvent::WorkerOutputDelta { at_delta, .. }
            | WireEvent::WorkerCompleted { at_delta, .. }
            | WireEvent::ContextUpdated { at_delta, .. } => *at_delta,
        };
        write_zigzag(&mut out, at_delta - previous_at_delta);
        previous_at_delta = at_delta;
    }
    for event in wire_events {
        match event {
            WireEvent::WorkerSpawned {
                worker: _,
                descriptor,
                at_delta: _,
            } => {
                write_uvarint(&mut out, descriptor as u64);
            }
            WireEvent::WorkerStatusChanged {
                worker: _,
                status,
                at_delta: _,
            } => {
                out.push(status_to_u8(status));
            }
            WireEvent::WorkerOutputDelta {
                worker: _,
                text,
                at_delta: _,
            } => {
                write_uvarint(&mut out, text as u64);
            }
            WireEvent::WorkerCompleted {
                worker: _,
                exit_code,
                at_delta: _,
            } => match exit_code {
                Some(exit_code) => {
                    out.push(1);
                    write_zigzag(&mut out, i64::from(exit_code));
                }
                None => out.push(0),
            },
            WireEvent::ContextUpdated {
                key,
                author_worker,
                version,
                at_delta: _,
            } => {
                write_uvarint(&mut out, key as u64);
                write_uvarint(
                    &mut out,
                    author_worker.map_or(0, |worker| worker as u64 + 1),
                );
                write_uvarint(&mut out, version);
            }
        }
    }
    Ok(finish_encoded_batch(out))
}

fn finish_encoded_batch(raw: Vec<u8>) -> Vec<u8> {
    let compressed = lz4_flex::compress_prepend_size(&raw[MAGIC_RAW.len()..]);
    if compressed.len() >= raw.len() - MAGIC_RAW.len() {
        return raw;
    }
    let mut out = Vec::with_capacity(MAGIC_LZ4.len() + compressed.len());
    out.extend_from_slice(MAGIC_LZ4);
    out.extend_from_slice(&compressed);
    out
}

fn decode_batch(bytes: &[u8]) -> Result<OrchestrationEventBatch, OrchestrationCodecError> {
    if bytes.len() < MAGIC_RAW.len() {
        return Err(OrchestrationCodecError::Truncated);
    }
    let magic = &bytes[..MAGIC_RAW.len()];
    if magic == MAGIC_RAW {
        return decode_batch_body(&bytes[MAGIC_RAW.len()..]);
    }
    if magic == MAGIC_LZ4 {
        let decompressed = lz4_flex::decompress_size_prepended(&bytes[MAGIC_LZ4.len()..])
            .map_err(|error| OrchestrationCodecError::Compression(error.to_string()))?;
        return decode_batch_body(&decompressed);
    }
    Err(OrchestrationCodecError::InvalidMagic)
}

fn decode_batch_body(bytes: &[u8]) -> Result<OrchestrationEventBatch, OrchestrationCodecError> {
    let mut reader = Reader::new(bytes);
    let run = OrchestrationRunId(Uuid::from_bytes(read_uuid(&mut reader)?));
    let base_nanos = reader.read_i64()?;

    let worker_count = reader.read_uvarint()?;
    let mut workers = Vec::new();
    for _ in 0..worker_count {
        workers.push(WorkerId(Uuid::from_bytes(read_uuid(&mut reader)?)));
    }

    let descriptor_count = reader.read_uvarint()?;
    let mut descriptors = Vec::new();
    for _ in 0..descriptor_count {
        let len = reader.read_len()?;
        let bytes = reader.read_exact(len)?;
        descriptors.push(decode_descriptor(bytes)?);
    }

    let string_count = reader.read_uvarint()?;
    let mut strings: Vec<SharedText> = Vec::new();
    for _ in 0..string_count {
        let len = reader.read_len()?;
        let bytes = reader.read_exact(len)?;
        let text = std::str::from_utf8(bytes).map_err(|_| OrchestrationCodecError::InvalidUtf8)?;
        strings.push(Arc::from(text));
    }

    let event_count = reader.read_uvarint()?;
    let event_count = usize::try_from(event_count)
        .map_err(|_| OrchestrationCodecError::Malformed("event count does not fit in memory"))?;
    let kinds = reader.read_exact(event_count)?;
    let mut primary_workers = Vec::with_capacity(event_count);
    for kind in kinds {
        let worker = match kind {
            0..=3 => Some(read_worker_index(&mut reader, workers.len())?),
            4 => None,
            tag => return Err(OrchestrationCodecError::InvalidTag(*tag)),
        };
        primary_workers.push(worker);
    }
    let mut timestamps = Vec::with_capacity(event_count);
    let mut at_delta = 0i64;
    for _ in 0..event_count {
        at_delta = at_delta
            .checked_add(reader.read_zigzag()?)
            .ok_or(OrchestrationCodecError::TimestampOutOfRange)?;
        let nanos = base_nanos
            .checked_add(at_delta)
            .ok_or(OrchestrationCodecError::TimestampOutOfRange)?;
        let seconds = nanos.div_euclid(1_000_000_000);
        let subsecond_nanos = nanos.rem_euclid(1_000_000_000) as u32;
        timestamps.push(
            DateTime::from_timestamp(seconds, subsecond_nanos)
                .ok_or(OrchestrationCodecError::TimestampOutOfRange)?,
        );
    }

    let mut events = Vec::with_capacity(event_count);
    for (index, tag) in kinds.iter().enumerate() {
        let at = timestamps[index];
        let event = match tag {
            0 => {
                let worker = primary_workers[index].unwrap();
                let descriptor = reader.read_uvarint()? as usize;
                let Some(descriptor) = descriptors.get(descriptor) else {
                    return Err(OrchestrationCodecError::InvalidDescriptorIndex);
                };
                if descriptor.id != workers[worker] {
                    return Err(OrchestrationCodecError::Malformed(
                        "spawn descriptor does not match its worker",
                    ));
                }
                OrchestrationEvent::worker_spawned(run, descriptor.clone(), at)
            }
            1 => {
                let worker = primary_workers[index].unwrap();
                let status = status_from_u8(reader.read_u8()?)?;
                OrchestrationEvent::worker_status_changed(run, workers[worker], status, at)
            }
            2 => {
                let worker = primary_workers[index].unwrap();
                let text = read_string_index(&mut reader, &strings)?;
                OrchestrationEvent::worker_output_delta(run, workers[worker], text, at)
            }
            3 => {
                let worker = primary_workers[index].unwrap();
                let exit_code = match reader.read_u8()? {
                    0 => None,
                    1 => Some(i32::try_from(reader.read_zigzag()?).map_err(|_| {
                        OrchestrationCodecError::Malformed("exit code out of range")
                    })?),
                    _ => {
                        return Err(OrchestrationCodecError::Malformed(
                            "invalid exit-code presence flag",
                        ));
                    }
                };
                OrchestrationEvent::worker_completed(run, workers[worker], exit_code, at)
            }
            4 => {
                let key = read_string_index(&mut reader, &strings)?;
                let author_worker = match reader.read_uvarint()? {
                    0 => None,
                    index => {
                        let index = index as usize - 1;
                        if index >= workers.len() {
                            return Err(OrchestrationCodecError::InvalidWorkerIndex);
                        }
                        Some(workers[index])
                    }
                };
                let version = reader.read_uvarint()?;
                OrchestrationEvent::context_updated(run, key, author_worker, version, at)
            }
            tag => return Err(OrchestrationCodecError::InvalidTag(*tag)),
        };
        events.push(event);
    }
    if reader.remaining() != 0 {
        return Err(OrchestrationCodecError::TrailingBytes);
    }
    Ok(OrchestrationEventBatch { run, events })
}

fn encode_descriptor(descriptor: &WorkerDescriptor) -> Result<Vec<u8>, OrchestrationCodecError> {
    let mut out = Vec::new();
    out.extend_from_slice(descriptor.id.0.as_bytes());
    write_codec_string(&mut out, &descriptor.label.0);
    match &descriptor.driver {
        WorkerDriver::Structured {
            provider,
            account,
            model,
            effort,
            session_id,
        } => {
            out.push(0);
            out.push(worker_provider_to_u8(*provider));
            write_optional_uuid(&mut out, account.map(|id| id.0));
            write_optional_codec_string(&mut out, model.as_ref());
            write_optional_codec_string(&mut out, effort.as_ref());
            write_optional_uuid(&mut out, session_id.map(|id| id.0));
        }
        WorkerDriver::PtyMux {
            server,
            session,
            pane,
            command,
        } => {
            out.push(1);
            write_optional_codec_string(&mut out, server.as_ref());
            write_codec_string(&mut out, session);
            write_optional_codec_string(&mut out, pane.as_ref());
            write_codec_string(&mut out, command);
        }
        WorkerDriver::Cloud {
            provider,
            remote_session_id,
            remote_url,
        } => {
            out.push(2);
            out.push(match provider {
                CloudProvider::Devin => 0,
            });
            write_codec_string(&mut out, remote_session_id);
            write_optional_codec_string(&mut out, remote_url.as_ref());
        }
    }
    write_uvarint(&mut out, descriptor.owns.len() as u64);
    for owned in &descriptor.owns {
        write_codec_string(&mut out, owned);
    }
    match &descriptor.worktree {
        Some(worktree) => {
            out.push(1);
            let path = worktree
                .to_str()
                .ok_or(OrchestrationCodecError::NonUnicodePath)?;
            write_codec_string(&mut out, path);
        }
        None => out.push(0),
    }
    write_optional_codec_string(&mut out, descriptor.branch.as_ref());
    Ok(out)
}

fn decode_descriptor(bytes: &[u8]) -> Result<WorkerDescriptor, OrchestrationCodecError> {
    let mut reader = Reader::new(bytes);
    let id = WorkerId(Uuid::from_bytes(read_uuid(&mut reader)?));
    let label = crate::orchestration::WorkerLabel(read_codec_string(&mut reader)?);
    let driver = match reader.read_u8()? {
        0 => WorkerDriver::Structured {
            provider: worker_provider_from_u8(reader.read_u8()?)?,
            account: read_optional_uuid(&mut reader)?.map(AccountId),
            model: read_optional_codec_string(&mut reader)?,
            effort: read_optional_codec_string(&mut reader)?,
            session_id: read_optional_uuid(&mut reader)?.map(SessionId),
        },
        1 => WorkerDriver::PtyMux {
            server: read_optional_codec_string(&mut reader)?,
            session: read_codec_string(&mut reader)?,
            pane: read_optional_codec_string(&mut reader)?,
            command: read_codec_string(&mut reader)?,
        },
        2 => WorkerDriver::Cloud {
            provider: match reader.read_u8()? {
                0 => CloudProvider::Devin,
                _ => return Err(OrchestrationCodecError::Malformed("unknown cloud provider")),
            },
            remote_session_id: read_codec_string(&mut reader)?,
            remote_url: read_optional_codec_string(&mut reader)?,
        },
        _ => return Err(OrchestrationCodecError::Malformed("unknown worker driver")),
    };
    let owned_count = reader.read_uvarint()?;
    let mut owns = Vec::new();
    for _ in 0..owned_count {
        owns.push(read_codec_string(&mut reader)?);
    }
    let worktree = match reader.read_u8()? {
        0 => None,
        1 => Some(PathBuf::from(read_codec_string(&mut reader)?.as_ref())),
        _ => {
            return Err(OrchestrationCodecError::Malformed(
                "invalid worktree presence flag",
            ));
        }
    };
    let branch = read_optional_codec_string(&mut reader)?;
    if reader.remaining() != 0 {
        return Err(OrchestrationCodecError::TrailingBytes);
    }
    Ok(WorkerDescriptor {
        id,
        label,
        driver,
        owns,
        worktree,
        branch,
    })
}

fn write_codec_string(out: &mut Vec<u8>, value: &str) {
    write_uvarint(out, value.len() as u64);
    out.extend_from_slice(value.as_bytes());
}

fn write_optional_codec_string(out: &mut Vec<u8>, value: Option<&SharedText>) {
    match value {
        Some(value) => {
            out.push(1);
            write_codec_string(out, value);
        }
        None => out.push(0),
    }
}

fn read_codec_string(reader: &mut Reader<'_>) -> Result<SharedText, OrchestrationCodecError> {
    let len = reader.read_len()?;
    let bytes = reader.read_exact(len)?;
    let text = std::str::from_utf8(bytes).map_err(|_| OrchestrationCodecError::InvalidUtf8)?;
    Ok(Arc::from(text))
}

fn read_optional_codec_string(
    reader: &mut Reader<'_>,
) -> Result<Option<SharedText>, OrchestrationCodecError> {
    match reader.read_u8()? {
        0 => Ok(None),
        1 => Ok(Some(read_codec_string(reader)?)),
        _ => Err(OrchestrationCodecError::Malformed(
            "invalid optional string flag",
        )),
    }
}

fn write_optional_uuid(out: &mut Vec<u8>, value: Option<Uuid>) {
    match value {
        Some(uuid) => {
            out.push(1);
            out.extend_from_slice(uuid.as_bytes());
        }
        None => out.push(0),
    }
}

fn read_optional_uuid(reader: &mut Reader<'_>) -> Result<Option<Uuid>, OrchestrationCodecError> {
    match reader.read_u8()? {
        0 => Ok(None),
        1 => Ok(Some(Uuid::from_bytes(read_uuid(reader)?))),
        _ => Err(OrchestrationCodecError::Malformed(
            "invalid optional UUID flag",
        )),
    }
}

fn worker_provider_to_u8(provider: WorkerProvider) -> u8 {
    match provider {
        WorkerProvider::Codex => 0,
        WorkerProvider::Claude => 1,
        WorkerProvider::Devin => 2,
        WorkerProvider::Cursor => 3,
        WorkerProvider::Hyperlattice => 4,
    }
}

fn worker_provider_from_u8(value: u8) -> Result<WorkerProvider, OrchestrationCodecError> {
    match value {
        0 => Ok(WorkerProvider::Codex),
        1 => Ok(WorkerProvider::Claude),
        2 => Ok(WorkerProvider::Devin),
        3 => Ok(WorkerProvider::Cursor),
        4 => Ok(WorkerProvider::Hyperlattice),
        _ => Err(OrchestrationCodecError::Malformed(
            "unknown worker provider",
        )),
    }
}

fn write_uvarint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn write_zigzag(out: &mut Vec<u8>, value: i64) {
    write_uvarint(out, ((value << 1) ^ (value >> 63)) as u64);
}

fn status_to_u8(status: WorkerStatus) -> u8 {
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

fn status_from_u8(value: u8) -> Result<WorkerStatus, OrchestrationCodecError> {
    match value {
        0 => Ok(WorkerStatus::Idle),
        1 => Ok(WorkerStatus::Running),
        2 => Ok(WorkerStatus::WaitingForApproval),
        3 => Ok(WorkerStatus::WaitingForInput),
        4 => Ok(WorkerStatus::Done),
        5 => Ok(WorkerStatus::Failed),
        6 => Ok(WorkerStatus::Cancelled),
        value => Err(OrchestrationCodecError::InvalidWorkerStatus(value)),
    }
}

fn read_uuid(reader: &mut Reader<'_>) -> Result<[u8; 16], OrchestrationCodecError> {
    reader
        .read_exact(16)?
        .try_into()
        .map_err(|_| OrchestrationCodecError::Truncated)
}

fn read_worker_index(
    reader: &mut Reader<'_>,
    worker_count: usize,
) -> Result<usize, OrchestrationCodecError> {
    let index = reader.read_uvarint()? as usize;
    if index >= worker_count {
        return Err(OrchestrationCodecError::InvalidWorkerIndex);
    }
    Ok(index)
}

fn read_string_index(
    reader: &mut Reader<'_>,
    strings: &[SharedText],
) -> Result<SharedText, OrchestrationCodecError> {
    let index = reader.read_uvarint()? as usize;
    strings
        .get(index)
        .cloned()
        .ok_or(OrchestrationCodecError::InvalidStringIndex)
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.offset
    }

    fn read_exact(&mut self, len: usize) -> Result<&'a [u8], OrchestrationCodecError> {
        if self.remaining() < len {
            return Err(OrchestrationCodecError::Truncated);
        }
        let start = self.offset;
        self.offset += len;
        Ok(&self.bytes[start..self.offset])
    }

    fn read_len(&mut self) -> Result<usize, OrchestrationCodecError> {
        let len = self.read_uvarint()?;
        usize::try_from(len)
            .map_err(|_| OrchestrationCodecError::Malformed("length does not fit in memory"))
    }

    fn read_u8(&mut self) -> Result<u8, OrchestrationCodecError> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_i64(&mut self) -> Result<i64, OrchestrationCodecError> {
        Ok(i64::from_le_bytes(
            self.read_exact(8)?
                .try_into()
                .map_err(|_| OrchestrationCodecError::Truncated)?,
        ))
    }

    fn read_uvarint(&mut self) -> Result<u64, OrchestrationCodecError> {
        let mut value = 0u64;
        for index in 0..10 {
            let byte = self.read_u8()?;
            if index == 9 && byte > 1 {
                return Err(OrchestrationCodecError::VarintOverflow);
            }
            value |= u64::from(byte & 0x7f) << (index * 7);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(OrchestrationCodecError::VarintOverflow)
    }

    fn read_zigzag(&mut self) -> Result<i64, OrchestrationCodecError> {
        let value = self.read_uvarint()?;
        Ok(((value >> 1) as i64) ^ (-((value & 1) as i64)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestration::{WorkerDriver, WorkerLabel, WorkerProvider};
    use chrono::Utc;

    fn at(nanos: i64) -> DateTime<Utc> {
        DateTime::from_timestamp_nanos(1_760_000_000_000_000_000 + nanos)
    }

    fn descriptor() -> WorkerDescriptor {
        WorkerDescriptor {
            id: WorkerId::from_u128(2),
            label: WorkerLabel::new("codec-worker"),
            driver: WorkerDriver::Structured {
                provider: WorkerProvider::Hyperlattice,
                account: None,
                model: Some(Arc::from("devin")),
                effort: None,
                session_id: None,
            },
            owns: vec![Arc::from("crates/core/**")],
            worktree: None,
            branch: None,
        }
    }

    fn batch() -> OrchestrationEventBatch {
        let run = OrchestrationRunId::from_u128(1);
        let worker = WorkerId::from_u128(2);
        OrchestrationEventBatch::new(
            run,
            vec![
                OrchestrationEvent::worker_spawned(run, descriptor(), at(0)),
                OrchestrationEvent::worker_status_changed(
                    run,
                    worker,
                    WorkerStatus::Running,
                    at(25),
                ),
                OrchestrationEvent::worker_output_delta(run, worker, Arc::from("tok"), at(50)),
                OrchestrationEvent::worker_output_delta(run, worker, Arc::from("tok"), at(75)),
                OrchestrationEvent::context_updated(
                    run,
                    Arc::from("contract"),
                    Some(worker),
                    3,
                    at(100),
                ),
                OrchestrationEvent::worker_completed(run, worker, Some(0), at(125)),
            ],
        )
    }

    #[test]
    fn compact_batch_round_trips_exactly() {
        let batch = batch();
        let encoded = batch.compact_encode().unwrap();
        let decoded = OrchestrationEventBatch::compact_decode(&encoded).unwrap();
        assert_eq!(decoded, batch);
    }

    #[test]
    fn compact_batch_is_smaller_than_json_events() {
        let batch = batch();
        let encoded = batch.compact_encode().unwrap();
        let json_len: usize = batch
            .events
            .iter()
            .map(|event| serde_json::to_vec(event).unwrap().len() + 1)
            .sum();
        assert!(encoded.len() * 4 < json_len);
    }

    #[test]
    fn empty_batch_round_trips() {
        let batch = OrchestrationEventBatch::new(OrchestrationRunId::from_u128(1), Vec::new());
        let encoded = batch.compact_encode().unwrap();
        assert_eq!(
            OrchestrationEventBatch::compact_decode(&encoded).unwrap(),
            batch
        );
    }

    #[test]
    fn out_of_order_timestamps_round_trip() {
        let run = OrchestrationRunId::from_u128(1);
        let worker = WorkerId::from_u128(2);
        let batch = OrchestrationEventBatch::new(
            run,
            vec![
                OrchestrationEvent::worker_status_changed(
                    run,
                    worker,
                    WorkerStatus::Running,
                    at(100),
                ),
                OrchestrationEvent::worker_status_changed(run, worker, WorkerStatus::Done, at(25)),
            ],
        );
        let encoded = batch.compact_encode().unwrap();
        assert_eq!(
            OrchestrationEventBatch::compact_decode(&encoded).unwrap(),
            batch
        );
    }

    #[test]
    fn repetitive_large_batches_use_compressed_frames() {
        let run = OrchestrationRunId::from_u128(1);
        let worker = WorkerId::from_u128(2);
        let batch = OrchestrationEventBatch::new(
            run,
            (0..1024)
                .map(|index| {
                    OrchestrationEvent::worker_output_delta(
                        run,
                        worker,
                        Arc::from("token"),
                        at(index),
                    )
                })
                .collect(),
        );
        let encoded = batch.compact_encode().unwrap();
        assert!(encoded.starts_with(b"HLORBZ01"));
        assert_eq!(
            OrchestrationEventBatch::compact_decode(&encoded).unwrap(),
            batch
        );
    }

    #[test]
    fn mixed_runs_are_rejected() {
        let mut batch = batch();
        batch.events.push(OrchestrationEvent::worker_status_changed(
            OrchestrationRunId::from_u128(99),
            WorkerId::from_u128(2),
            WorkerStatus::Done,
            at(150),
        ));
        assert!(matches!(
            batch.compact_encode(),
            Err(OrchestrationCodecError::MixedRun { .. })
        ));
    }

    #[test]
    fn truncated_and_trailing_batches_are_rejected() {
        let encoded = batch().compact_encode().unwrap();
        assert!(OrchestrationEventBatch::compact_decode(&encoded[..encoded.len() - 1]).is_err());
        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(OrchestrationEventBatch::compact_decode(&trailing).is_err());
    }
}
