use crate::ids::{OrchestrationRunId, ProjectId, WorkerId};
use crate::orchestration::{
    ContextEntry, HandoffRecord, OwnershipRecord, RunBrief, SharedContext, SharedText,
    VerificationStatus, WorkerLabel,
};
use crate::orchestration_codec::CompactTimestamp;
use chrono::{DateTime, Utc};
use hashbrown::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

const MAGIC: &[u8; 4] = b"HLSC";
const VERSION: u8 = 2;
const MAX_VARINT_BYTES: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextCodecError {
    InvalidMagic,
    UnsupportedVersion(u8),
    Truncated,
    InvalidVarInt,
    InvalidUtf8,
    InvalidBool(u8),
    InvalidEnum(u8),
    InvalidPath,
    InvalidCompression,
    CompressedContextTooLarge {
        uncompressed_bytes: usize,
        maximum_bytes: usize,
    },
    AllocationFailed,
    TrailingBytes(usize),
    TimestampOutOfRange,
}

impl fmt::Display for ContextCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => write!(f, "invalid shared context codec magic"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported shared context codec version {version}")
            }
            Self::Truncated => write!(f, "truncated shared context"),
            Self::InvalidVarInt => write!(f, "invalid variable-length integer"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 in shared context"),
            Self::InvalidBool(value) => write!(f, "invalid boolean value {value}"),
            Self::InvalidEnum(value) => write!(f, "invalid verification status value {value}"),
            Self::InvalidPath => write!(f, "shared context path is not valid UTF-8"),
            Self::InvalidCompression => write!(f, "invalid LZ4-compressed shared context"),
            Self::CompressedContextTooLarge {
                uncompressed_bytes,
                maximum_bytes,
            } => write!(
                f,
                "compressed shared context expands to {uncompressed_bytes} bytes, above the {maximum_bytes} byte limit"
            ),
            Self::AllocationFailed => write!(f, "unable to allocate shared context tables"),
            Self::TrailingBytes(count) => write!(f, "{count} trailing bytes after shared context"),
            Self::TimestampOutOfRange => {
                write!(
                    f,
                    "timestamp is outside the shared context nanosecond range"
                )
            }
        }
    }
}

impl std::error::Error for ContextCodecError {}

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

fn timestamp_nanos(at: DateTime<Utc>) -> Result<i64, ContextCodecError> {
    at.timestamp_nanos_opt()
        .ok_or(ContextCodecError::TimestampOutOfRange)
}

fn write_bool(out: &mut Vec<u8>, value: bool) {
    out.push(u8::from(value));
}

fn path_str(path: &std::path::Path) -> Result<&str, ContextCodecError> {
    path.to_str().ok_or(ContextCodecError::InvalidPath)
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

fn split_reference_width(width_byte: u8) -> Result<(bool, u8), ContextCodecError> {
    let delta = width_byte & DELTA_COLUMN != 0;
    let width = width_byte & !DELTA_COLUMN;
    if !matches!(width, 0 | 1 | 2 | 4 | 8) || (!delta && width == 0) {
        return Err(ContextCodecError::InvalidVarInt);
    }
    Ok((delta, width))
}

fn read_reference_header(
    reader: &mut Reader<'_>,
    width_byte: u8,
) -> Result<(u64, u64, u64, u64), ContextCodecError> {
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

fn validate_reference_header(
    first: u64,
    base: u64,
    modulus: u64,
    maximum_inclusive: u64,
) -> Result<(), ContextCodecError> {
    let Some(end) = modulus
        .checked_sub(1)
        .and_then(|offset| base.checked_add(offset))
    else {
        return Err(ContextCodecError::InvalidVarInt);
    };
    if end > maximum_inclusive
        || first < base
        || first
            .checked_sub(base)
            .ok_or(ContextCodecError::InvalidVarInt)?
            >= modulus
    {
        return Err(ContextCodecError::InvalidVarInt);
    }
    Ok(())
}

fn advance_reference(
    current: &mut u64,
    reader: &mut Reader<'_>,
    width_byte: u8,
    constant_delta: u64,
    base: u64,
    modulus: u64,
) -> Result<(), ContextCodecError> {
    let width = width_byte & !DELTA_COLUMN;
    let delta = if width == 0 {
        unzigzag(constant_delta)
    } else {
        unzigzag(reader.fixed_uint(width)?)
    };
    if modulus == 0 {
        return Err(ContextCodecError::InvalidVarInt);
    }
    let normalized = i128::from(*current - base);
    *current = ((normalized + i128::from(delta)).rem_euclid(i128::from(modulus)) + i128::from(base))
        as u64;
    Ok(())
}

fn reference_column_len(entry_count: usize, width_byte: u8) -> Result<usize, ContextCodecError> {
    let (delta, width) = split_reference_width(width_byte)?;
    let rows = if delta {
        entry_count.saturating_sub(1)
    } else {
        entry_count
    };
    rows.checked_mul(usize::from(width))
        .ok_or(ContextCodecError::InvalidVarInt)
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

    fn write_ref(&self, out: &mut Vec<u8>, value: &str) {
        write_uvarint(out, u64::from(self.indices[value]));
    }
}

fn intern_optional<'a>(interner: &mut Interner<'a>, value: &'a Option<SharedText>) {
    if let Some(value) = value {
        interner.intern(value);
    }
}

fn collect_strings<'a>(
    context: &'a SharedContext,
) -> Result<(Interner<'a>, Vec<WorkerId>), ContextCodecError> {
    let mut interner = Interner::default();
    let mut workers = Vec::<WorkerId>::new();
    let mut worker_indices = HashMap::<WorkerId, u32>::new();
    let mut intern_worker = |worker: WorkerId, workers: &mut Vec<WorkerId>| {
        if !worker_indices.contains_key(&worker) {
            worker_indices.insert(worker, workers.len() as u32);
            workers.push(worker);
        }
    };

    if let Some(brief) = &context.brief {
        interner.intern(&brief.goal);
        for value in &brief.constraints {
            interner.intern(value);
        }
        for value in &brief.verification_commands {
            interner.intern(value);
        }
    }
    for record in &context.ownership {
        intern_worker(record.worker, &mut workers);
        interner.intern(&record.label.0);
        interner.intern(path_str(&record.worktree)?);
        intern_optional(&mut interner, &record.branch);
        for glob in &record.globs {
            interner.intern(glob);
        }
    }
    for record in &context.handoffs {
        intern_worker(record.worker, &mut workers);
        interner.intern(&record.summary);
        for path in &record.changed_files {
            interner.intern(path_str(path)?);
        }
        intern_optional(&mut interner, &record.branch);
        for question in &record.open_questions {
            interner.intern(question);
        }
    }
    for entry in &context.entries {
        if let Some(worker) = entry.author_worker {
            intern_worker(worker, &mut workers);
        }
    }
    for entry in &context.entries {
        interner.intern(&entry.key);
    }
    for entry in &context.entries {
        interner.intern(&entry.value);
    }
    Ok((interner, workers))
}

fn write_string_table(out: &mut Vec<u8>, interner: &Interner<'_>) {
    write_uvarint(out, interner.values.len() as u64);
    for value in &interner.values {
        write_uvarint(out, value.len() as u64);
        out.extend_from_slice(value.as_bytes());
    }
}

fn write_worker_table(out: &mut Vec<u8>, workers: &[WorkerId]) {
    write_uvarint(out, workers.len() as u64);
    for worker in workers {
        out.extend_from_slice(worker.0.as_bytes());
    }
}

fn write_time(out: &mut Vec<u8>, at: DateTime<Utc>) -> Result<(), ContextCodecError> {
    write_svarint(out, timestamp_nanos(at)?);
    Ok(())
}

fn write_optional_time(
    out: &mut Vec<u8>,
    at: Option<DateTime<Utc>>,
) -> Result<(), ContextCodecError> {
    write_bool(out, at.is_some());
    if let Some(at) = at {
        write_time(out, at)?;
    }
    Ok(())
}

pub fn encode_shared_context(context: &SharedContext) -> Result<Vec<u8>, ContextCodecError> {
    let (interner, workers) = collect_strings(context)?;
    let mut worker_indices = HashMap::new();
    for (index, worker) in workers.iter().enumerate() {
        worker_indices.insert(*worker, index as u64);
    }

    let mut out = Vec::with_capacity(256 + interner.values.len() * 8);
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    let mut flags = 0u8;
    flags |= u8::from(context.run.is_some());
    flags |= u8::from(context.project.is_some()) << 1;
    flags |= u8::from(context.brief.is_some()) << 2;
    out.push(flags);
    if let Some(run) = context.run {
        out.extend_from_slice(run.0.as_bytes());
    }
    if let Some(project) = context.project {
        out.extend_from_slice(project.0.as_bytes());
    }

    write_string_table(&mut out, &interner);
    write_worker_table(&mut out, &workers);

    if let Some(brief) = &context.brief {
        interner.write_ref(&mut out, &brief.goal);
        write_uvarint(&mut out, brief.constraints.len() as u64);
        for value in &brief.constraints {
            interner.write_ref(&mut out, value);
        }
        write_uvarint(&mut out, brief.verification_commands.len() as u64);
        for value in &brief.verification_commands {
            interner.write_ref(&mut out, value);
        }
        write_optional_time(&mut out, brief.updated_at)?;
    }

    write_uvarint(&mut out, context.ownership.len() as u64);
    for record in &context.ownership {
        write_uvarint(&mut out, worker_indices[&record.worker]);
        interner.write_ref(&mut out, &record.label.0);
        interner.write_ref(&mut out, path_str(&record.worktree)?);
        write_bool(&mut out, record.branch.is_some());
        if let Some(branch) = &record.branch {
            interner.write_ref(&mut out, branch);
        }
        write_uvarint(&mut out, record.globs.len() as u64);
        for glob in &record.globs {
            interner.write_ref(&mut out, glob);
        }
    }

    write_uvarint(&mut out, context.handoffs.len() as u64);
    for record in &context.handoffs {
        write_uvarint(&mut out, worker_indices[&record.worker]);
        interner.write_ref(&mut out, &record.summary);
        write_uvarint(&mut out, record.changed_files.len() as u64);
        for path in &record.changed_files {
            interner.write_ref(&mut out, path_str(path)?);
        }
        write_bool(&mut out, record.branch.is_some());
        if let Some(branch) = &record.branch {
            interner.write_ref(&mut out, branch);
        }
        out.push(match record.verification_status {
            VerificationStatus::Unknown => 0,
            VerificationStatus::Ok => 1,
            VerificationStatus::Blocked => 2,
            VerificationStatus::Failed => 3,
        });
        write_uvarint(&mut out, record.open_questions.len() as u64);
        for question in &record.open_questions {
            interner.write_ref(&mut out, question);
        }
        write_time(&mut out, record.updated_at)?;
    }

    write_uvarint(&mut out, context.entries.len() as u64);
    let string_width = integer_width(interner.values.len().saturating_sub(1) as u64);
    let worker_width = integer_width(workers.len() as u64);
    let first_version = context
        .entries
        .first()
        .map(|entry| entry.version)
        .unwrap_or(0);
    let mut version_deltas = Vec::with_capacity(context.entries.len().saturating_sub(1));
    let mut maximum_version_delta = 0u64;
    for pair in context.entries.windows(2) {
        let delta = zigzag(pair[1].version.wrapping_sub(pair[0].version) as i64);
        maximum_version_delta = maximum_version_delta.max(delta);
        version_deltas.push(delta);
    }
    let constant_version_delta = if !version_deltas.is_empty()
        && version_deltas
            .iter()
            .all(|delta| *delta == version_deltas[0])
    {
        Some(version_deltas[0])
    } else {
        None
    };
    let version_width = constant_version_delta
        .map(|_| 0)
        .unwrap_or_else(|| integer_width(maximum_version_delta));
    let first_time = context
        .entries
        .first()
        .map(|entry| timestamp_nanos(entry.updated_at))
        .transpose()?
        .unwrap_or(0);
    let mut time_deltas = Vec::with_capacity(context.entries.len().saturating_sub(1));
    let mut maximum_time_delta = 0u64;
    for pair in context.entries.windows(2) {
        let delta = zigzag(
            timestamp_nanos(pair[1].updated_at)?
                .checked_sub(timestamp_nanos(pair[0].updated_at)?)
                .ok_or(ContextCodecError::TimestampOutOfRange)?,
        );
        maximum_time_delta = maximum_time_delta.max(delta);
        time_deltas.push(delta);
    }
    let constant_time_delta =
        if !time_deltas.is_empty() && time_deltas.iter().all(|delta| *delta == time_deltas[0]) {
            Some(time_deltas[0])
        } else {
            None
        };
    let time_width = constant_time_delta
        .map(|_| 0)
        .unwrap_or_else(|| integer_width(maximum_time_delta));
    let key_reference_at =
        |index: usize| u64::from(interner.indices[context.entries[index].key.as_ref()]);
    let value_reference_at =
        |index: usize| u64::from(interner.indices[context.entries[index].value.as_ref()]);
    let key_column =
        analyze_reference_column(context.entries.len(), &key_reference_at, string_width);
    let value_column =
        analyze_reference_column(context.entries.len(), &value_reference_at, string_width);
    out.push(key_column.width_byte);
    out.push(value_column.width_byte);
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
    write_reference_header(&mut out, &key_column);
    write_reference_header(&mut out, &value_column);
    write_reference_column(
        &mut out,
        context.entries.len(),
        &key_reference_at,
        &key_column,
    );
    write_reference_column(
        &mut out,
        context.entries.len(),
        &value_reference_at,
        &value_column,
    );
    for entry in &context.entries {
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

    fn byte(&mut self) -> Result<u8, ContextCodecError> {
        let byte = *self
            .bytes
            .get(self.position)
            .ok_or(ContextCodecError::Truncated)?;
        self.position += 1;
        Ok(byte)
    }

    fn bytes(&mut self, len: usize) -> Result<&'a [u8], ContextCodecError> {
        if self.remaining() < len {
            return Err(ContextCodecError::Truncated);
        }
        let start = self.position;
        self.position += len;
        Ok(&self.bytes[start..start + len])
    }

    fn fixed_uint(&mut self, width: u8) -> Result<u64, ContextCodecError> {
        match width {
            1 => Ok(u64::from(self.byte()?)),
            2 => Ok(u64::from(u16::from_le_bytes(
                self.bytes(2)?.try_into().unwrap(),
            ))),
            4 => Ok(u64::from(u32::from_le_bytes(
                self.bytes(4)?.try_into().unwrap(),
            ))),
            8 => Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap())),
            _ => Err(ContextCodecError::InvalidVarInt),
        }
    }

    fn uvarint(&mut self) -> Result<u64, ContextCodecError> {
        let first = self.byte()?;
        if first < 0x80 {
            return Ok(u64::from(first));
        }
        let mut value = u64::from(first & 0x7f);
        for shift in (7..MAX_VARINT_BYTES * 7).step_by(7) {
            let byte = self.byte()?;
            let low = u64::from(byte & 0x7f);
            if shift == 63 && low > 1 {
                return Err(ContextCodecError::InvalidVarInt);
            }
            value |= low << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(ContextCodecError::InvalidVarInt)
    }

    fn count(&mut self) -> Result<usize, ContextCodecError> {
        let count =
            usize::try_from(self.uvarint()?).map_err(|_| ContextCodecError::InvalidVarInt)?;
        if count > self.remaining() {
            return Err(ContextCodecError::Truncated);
        }
        Ok(count)
    }

    fn bool(&mut self) -> Result<bool, ContextCodecError> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            value => Err(ContextCodecError::InvalidBool(value)),
        }
    }

    fn uuid(&mut self) -> Result<uuid::Uuid, ContextCodecError> {
        Ok(uuid::Uuid::from_bytes(self.bytes(16)?.try_into().unwrap()))
    }

    fn svarint(&mut self) -> Result<i64, ContextCodecError> {
        Ok(unzigzag(self.uvarint()?))
    }

    fn time(&mut self) -> Result<DateTime<Utc>, ContextCodecError> {
        Ok(DateTime::from_timestamp_nanos(self.svarint()?))
    }

    fn optional_time(&mut self) -> Result<Option<DateTime<Utc>>, ContextCodecError> {
        if self.bool()? {
            self.time().map(Some)
        } else {
            Ok(None)
        }
    }
}

fn read_string_table(reader: &mut Reader<'_>) -> Result<Vec<SharedText>, ContextCodecError> {
    let count = reader.count()?;
    let mut strings = Vec::new();
    strings
        .try_reserve(count)
        .map_err(|_| ContextCodecError::AllocationFailed)?;
    for _ in 0..count {
        let len =
            usize::try_from(reader.uvarint()?).map_err(|_| ContextCodecError::InvalidVarInt)?;
        let text =
            std::str::from_utf8(reader.bytes(len)?).map_err(|_| ContextCodecError::InvalidUtf8)?;
        strings.push(Arc::from(text));
    }
    Ok(strings)
}

fn read_worker_table(reader: &mut Reader<'_>) -> Result<Vec<WorkerId>, ContextCodecError> {
    let count = usize::try_from(reader.uvarint()?).map_err(|_| ContextCodecError::InvalidVarInt)?;
    if count > reader.remaining() / 16 {
        return Err(ContextCodecError::Truncated);
    }
    let mut workers = Vec::new();
    workers
        .try_reserve(count)
        .map_err(|_| ContextCodecError::AllocationFailed)?;
    for _ in 0..count {
        workers.push(WorkerId(reader.uuid()?));
    }
    Ok(workers)
}

fn string_ref(
    strings: &[SharedText],
    reader: &mut Reader<'_>,
) -> Result<SharedText, ContextCodecError> {
    let index = usize::try_from(reader.uvarint()?).map_err(|_| ContextCodecError::InvalidVarInt)?;
    strings
        .get(index)
        .cloned()
        .ok_or(ContextCodecError::InvalidVarInt)
}

fn worker_ref(
    workers: &[WorkerId],
    reader: &mut Reader<'_>,
) -> Result<WorkerId, ContextCodecError> {
    let index = usize::try_from(reader.uvarint()?).map_err(|_| ContextCodecError::InvalidVarInt)?;
    workers
        .get(index)
        .copied()
        .ok_or(ContextCodecError::InvalidVarInt)
}

fn string_vec(
    strings: &[SharedText],
    reader: &mut Reader<'_>,
) -> Result<Vec<SharedText>, ContextCodecError> {
    let count = reader.count()?;
    let mut values = Vec::new();
    values
        .try_reserve(count)
        .map_err(|_| ContextCodecError::AllocationFailed)?;
    for _ in 0..count {
        values.push(string_ref(strings, reader)?);
    }
    Ok(values)
}

pub fn decode_shared_context(bytes: &[u8]) -> Result<SharedContext, ContextCodecError> {
    let mut reader = Reader::new(bytes);
    if reader.bytes(MAGIC.len())? != MAGIC {
        return Err(ContextCodecError::InvalidMagic);
    }
    let version = reader.byte()?;
    if version != VERSION {
        return Err(ContextCodecError::UnsupportedVersion(version));
    }
    let flags = reader.byte()?;
    if flags & !0b111 != 0 {
        return Err(ContextCodecError::InvalidVarInt);
    }
    let run = if flags & 1 != 0 {
        Some(OrchestrationRunId(reader.uuid()?))
    } else {
        None
    };
    let project = if flags & 2 != 0 {
        Some(ProjectId(reader.uuid()?))
    } else {
        None
    };
    let strings = read_string_table(&mut reader)?;
    let workers = read_worker_table(&mut reader)?;

    let brief = if flags & 4 != 0 {
        Some(RunBrief {
            goal: string_ref(&strings, &mut reader)?,
            constraints: string_vec(&strings, &mut reader)?,
            verification_commands: string_vec(&strings, &mut reader)?,
            updated_at: reader.optional_time()?,
        })
    } else {
        None
    };

    let ownership_count = reader.count()?;
    let mut ownership = Vec::new();
    ownership
        .try_reserve(ownership_count)
        .map_err(|_| ContextCodecError::AllocationFailed)?;
    for _ in 0..ownership_count {
        ownership.push(OwnershipRecord {
            worker: worker_ref(&workers, &mut reader)?,
            label: WorkerLabel(string_ref(&strings, &mut reader)?),
            worktree: PathBuf::from(string_ref(&strings, &mut reader)?.as_ref()),
            branch: if reader.bool()? {
                Some(string_ref(&strings, &mut reader)?)
            } else {
                None
            },
            globs: string_vec(&strings, &mut reader)?,
        });
    }

    let handoff_count = reader.count()?;
    let mut handoffs = Vec::new();
    handoffs
        .try_reserve(handoff_count)
        .map_err(|_| ContextCodecError::AllocationFailed)?;
    for _ in 0..handoff_count {
        let worker = worker_ref(&workers, &mut reader)?;
        let summary = string_ref(&strings, &mut reader)?;
        let file_count = reader.count()?;
        let mut changed_files = Vec::new();
        changed_files
            .try_reserve(file_count)
            .map_err(|_| ContextCodecError::AllocationFailed)?;
        for _ in 0..file_count {
            changed_files.push(PathBuf::from(string_ref(&strings, &mut reader)?.as_ref()));
        }
        let branch = if reader.bool()? {
            Some(string_ref(&strings, &mut reader)?)
        } else {
            None
        };
        let verification_status = match reader.byte()? {
            0 => VerificationStatus::Unknown,
            1 => VerificationStatus::Ok,
            2 => VerificationStatus::Blocked,
            3 => VerificationStatus::Failed,
            value => return Err(ContextCodecError::InvalidEnum(value)),
        };
        handoffs.push(HandoffRecord {
            worker,
            summary,
            changed_files,
            branch,
            verification_status,
            open_questions: string_vec(&strings, &mut reader)?,
            updated_at: reader.time()?,
        });
    }

    let entry_count = reader.count()?;
    let key_width = reader.byte()?;
    let value_width = reader.byte()?;
    let worker_width = reader.byte()?;
    let version_width = reader.byte()?;
    let time_width = reader.byte()?;
    split_reference_width(key_width)?;
    split_reference_width(value_width)?;
    if !matches!(worker_width, 1 | 2 | 4 | 8) {
        return Err(ContextCodecError::InvalidVarInt);
    }
    for width in [version_width, time_width] {
        if !matches!(width, 0 | 1 | 2 | 4 | 8) {
            return Err(ContextCodecError::InvalidVarInt);
        }
    }
    let mut previous_version = reader.uvarint()?;
    let constant_version_delta = if version_width == 0 {
        reader.uvarint()?
    } else {
        0
    };
    let mut previous_time = reader.svarint()?;
    let constant_time_delta = if time_width == 0 {
        reader.uvarint()?
    } else {
        0
    };
    let (first_key, key_base, key_modulus, constant_key_delta) =
        read_reference_header(&mut reader, key_width)?;
    let (first_value, value_base, value_modulus, constant_value_delta) =
        read_reference_header(&mut reader, value_width)?;
    if (key_width & DELTA_COLUMN != 0 || value_width & DELTA_COLUMN != 0) && strings.is_empty() {
        return Err(ContextCodecError::InvalidVarInt);
    }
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
    let column_len = |width: u8| {
        entry_count
            .checked_mul(usize::from(width))
            .ok_or(ContextCodecError::InvalidVarInt)
    };
    let mut key_reader = Reader::new(reader.bytes(reference_column_len(entry_count, key_width)?)?);
    let mut value_reader =
        Reader::new(reader.bytes(reference_column_len(entry_count, value_width)?)?);
    let mut worker_reader = Reader::new(reader.bytes(column_len(worker_width)?)?);
    let delta_len = |width: u8| {
        entry_count
            .saturating_sub(1)
            .checked_mul(usize::from(width))
            .ok_or(ContextCodecError::InvalidVarInt)
    };
    let mut version_reader = Reader::new(reader.bytes(delta_len(version_width)?)?);
    let mut time_reader = Reader::new(reader.bytes(delta_len(time_width)?)?);

    let mut entries = Vec::new();
    entries
        .try_reserve(entry_count)
        .map_err(|_| ContextCodecError::AllocationFailed)?;
    let mut nanos = previous_time;
    let mut key_reference = first_key;
    let mut value_reference = first_value;
    for index in 0..entry_count {
        let key_index_raw = if key_width & DELTA_COLUMN != 0 {
            if index != 0 {
                advance_reference(
                    &mut key_reference,
                    &mut key_reader,
                    key_width,
                    constant_key_delta,
                    key_base,
                    key_modulus,
                )?;
            }
            key_reference
        } else {
            key_reader.fixed_uint(key_width)?
        };
        let value_index_raw = if value_width & DELTA_COLUMN != 0 {
            if index != 0 {
                advance_reference(
                    &mut value_reference,
                    &mut value_reader,
                    value_width,
                    constant_value_delta,
                    value_base,
                    value_modulus,
                )?;
            }
            value_reference
        } else {
            value_reader.fixed_uint(value_width)?
        };
        let key_index =
            usize::try_from(key_index_raw).map_err(|_| ContextCodecError::InvalidVarInt)?;
        let value_index =
            usize::try_from(value_index_raw).map_err(|_| ContextCodecError::InvalidVarInt)?;
        let encoded_worker = worker_reader.fixed_uint(worker_width)?;
        let author_worker = if encoded_worker == 0 {
            None
        } else {
            Some(
                workers
                    .get(
                        usize::try_from(encoded_worker - 1)
                            .map_err(|_| ContextCodecError::InvalidVarInt)?,
                    )
                    .copied()
                    .ok_or(ContextCodecError::InvalidVarInt)?,
            )
        };
        if index != 0 {
            let delta = if time_width == 0 {
                unzigzag(constant_time_delta)
            } else {
                unzigzag(time_reader.fixed_uint(time_width)?)
            };
            nanos = previous_time
                .checked_add(delta)
                .ok_or(ContextCodecError::InvalidVarInt)?;
            previous_time = nanos;
            let delta = if version_width == 0 {
                unzigzag(constant_version_delta)
            } else {
                unzigzag(version_reader.fixed_uint(version_width)?)
            };
            previous_version = ((previous_version as i64).wrapping_add(delta)) as u64;
        }
        entries.push(ContextEntry {
            key: strings
                .get(key_index)
                .cloned()
                .ok_or(ContextCodecError::InvalidVarInt)?,
            value: strings
                .get(value_index)
                .cloned()
                .ok_or(ContextCodecError::InvalidVarInt)?,
            author_worker,
            version: previous_version,
            updated_at: DateTime::from_timestamp_nanos(nanos),
        });
    }

    if reader.remaining() != 0 {
        return Err(ContextCodecError::TrailingBytes(reader.remaining()));
    }
    Ok(SharedContext {
        run,
        project,
        brief,
        ownership,
        handoffs,
        entries,
    })
}

pub trait ContextEntryVisitor {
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

pub trait SharedContextVisitor: ContextEntryVisitor {
    fn run(&mut self, _run: OrchestrationRunId) {}
    fn project(&mut self, _project: ProjectId) {}
    fn brief_goal(&mut self, _goal: &str) {}
    fn brief_constraint(&mut self, _constraint: &str) {}
    fn brief_verification_command(&mut self, _command: &str) {}
    fn brief_updated_at(&mut self, _at: DateTime<Utc>) {}
    fn ownership_record(
        &mut self,
        _worker: WorkerId,
        _label: &str,
        _worktree: &str,
        _branch: Option<&str>,
    ) {
    }
    fn ownership_glob(&mut self, _worker: WorkerId, _glob: &str) {}
    fn handoff_changed_file(&mut self, _worker: WorkerId, _path: &str) {}
    fn handoff_open_question(&mut self, _worker: WorkerId, _question: &str) {}
    fn handoff_record(
        &mut self,
        _worker: WorkerId,
        _summary: &str,
        _branch: Option<&str>,
        _verification_status: VerificationStatus,
        _updated_at: DateTime<Utc>,
    ) {
    }
}

fn borrowed_string_at<'a>(strings: &[&'a str], index: usize) -> Result<&'a str, ContextCodecError> {
    strings
        .get(index)
        .copied()
        .ok_or(ContextCodecError::InvalidVarInt)
}

fn borrowed_worker_at(workers: &[WorkerId], index: usize) -> Result<WorkerId, ContextCodecError> {
    workers
        .get(index)
        .copied()
        .ok_or(ContextCodecError::InvalidVarInt)
}

fn visit_string_vec<V: SharedContextVisitor>(
    strings: &[&str],
    reader: &mut Reader<'_>,
    visitor: &mut V,
    mut visit: impl FnMut(&mut V, &str),
) -> Result<(), ContextCodecError> {
    let count = reader.count()?;
    for _ in 0..count {
        visit(
            visitor,
            borrowed_string_at(strings, read_index(reader, strings.len())?)?,
        );
    }
    Ok(())
}

fn scan_shared_context_metadata_raw<'a, V: SharedContextVisitor>(
    bytes: &'a [u8],
    visitor: &mut V,
) -> Result<(usize, Vec<&'a str>, Vec<WorkerId>), ContextCodecError> {
    let mut reader = Reader::new(bytes);
    if reader.bytes(MAGIC.len())? != MAGIC {
        return Err(ContextCodecError::InvalidMagic);
    }
    let version = reader.byte()?;
    if version != VERSION {
        return Err(ContextCodecError::UnsupportedVersion(version));
    }
    let flags = reader.byte()?;
    if flags & !0b111 != 0 {
        return Err(ContextCodecError::InvalidVarInt);
    }
    if flags & 1 != 0 {
        visitor.run(OrchestrationRunId(reader.uuid()?));
    }
    if flags & 2 != 0 {
        visitor.project(ProjectId(reader.uuid()?));
    }
    let strings = read_borrowed_string_table(&mut reader)?;
    let workers = read_worker_table(&mut reader)?;

    if flags & 4 != 0 {
        visitor.brief_goal(borrowed_string_at(
            &strings,
            read_index(&mut reader, strings.len())?,
        )?);
        visit_string_vec(&strings, &mut reader, visitor, |visitor, value| {
            visitor.brief_constraint(value);
        })?;
        visit_string_vec(&strings, &mut reader, visitor, |visitor, value| {
            visitor.brief_verification_command(value);
        })?;
        if let Some(at) = reader.optional_time()? {
            visitor.brief_updated_at(at);
        }
    }

    let ownership_count = reader.count()?;
    for _ in 0..ownership_count {
        let worker = borrowed_worker_at(&workers, read_index(&mut reader, workers.len())?)?;
        let label = borrowed_string_at(&strings, read_index(&mut reader, strings.len())?)?;
        let worktree = borrowed_string_at(&strings, read_index(&mut reader, strings.len())?)?;
        let branch = if reader.bool()? {
            Some(borrowed_string_at(
                &strings,
                read_index(&mut reader, strings.len())?,
            )?)
        } else {
            None
        };
        visitor.ownership_record(worker, label, worktree, branch);
        let glob_count = reader.count()?;
        for _ in 0..glob_count {
            visitor.ownership_glob(
                worker,
                borrowed_string_at(&strings, read_index(&mut reader, strings.len())?)?,
            );
        }
    }

    let handoff_count = reader.count()?;
    for _ in 0..handoff_count {
        let worker = borrowed_worker_at(&workers, read_index(&mut reader, workers.len())?)?;
        let summary = borrowed_string_at(&strings, read_index(&mut reader, strings.len())?)?;
        let file_count = reader.count()?;
        for _ in 0..file_count {
            visitor.handoff_changed_file(
                worker,
                borrowed_string_at(&strings, read_index(&mut reader, strings.len())?)?,
            );
        }
        let branch = if reader.bool()? {
            Some(borrowed_string_at(
                &strings,
                read_index(&mut reader, strings.len())?,
            )?)
        } else {
            None
        };
        let verification_status = match reader.byte()? {
            0 => VerificationStatus::Unknown,
            1 => VerificationStatus::Ok,
            2 => VerificationStatus::Blocked,
            3 => VerificationStatus::Failed,
            value => return Err(ContextCodecError::InvalidEnum(value)),
        };
        let question_count = reader.count()?;
        for _ in 0..question_count {
            visitor.handoff_open_question(
                worker,
                borrowed_string_at(&strings, read_index(&mut reader, strings.len())?)?,
            );
        }
        visitor.handoff_record(worker, summary, branch, verification_status, reader.time()?);
    }
    Ok((reader.position, strings, workers))
}

pub fn scan_shared_context_metadata<V: SharedContextVisitor>(
    bytes: &[u8],
    visitor: &mut V,
) -> Result<(), ContextCodecError> {
    scan_shared_context_metadata_raw(bytes, visitor).map(|_| ())
}

pub fn scan_shared_context<V: SharedContextVisitor>(
    bytes: &[u8],
    visitor: &mut V,
) -> Result<(), ContextCodecError> {
    let (position, strings, workers) = scan_shared_context_metadata_raw(bytes, visitor)?;
    let mut reader = Reader::new(&bytes[position..]);
    scan_shared_context_entry_section(&mut reader, &strings, &workers, visitor)
}

fn read_borrowed_string_table<'a>(
    reader: &mut Reader<'a>,
) -> Result<Vec<&'a str>, ContextCodecError> {
    let count = reader.count()?;
    let mut strings = Vec::new();
    strings
        .try_reserve(count)
        .map_err(|_| ContextCodecError::AllocationFailed)?;
    for _ in 0..count {
        let len =
            usize::try_from(reader.uvarint()?).map_err(|_| ContextCodecError::InvalidVarInt)?;
        strings.push(
            std::str::from_utf8(reader.bytes(len)?).map_err(|_| ContextCodecError::InvalidUtf8)?,
        );
    }
    Ok(strings)
}

fn read_index(reader: &mut Reader<'_>, len: usize) -> Result<usize, ContextCodecError> {
    let index = usize::try_from(reader.uvarint()?).map_err(|_| ContextCodecError::InvalidVarInt)?;
    if index >= len {
        return Err(ContextCodecError::InvalidVarInt);
    }
    Ok(index)
}

fn skip_string_vec(strings: &[&str], reader: &mut Reader<'_>) -> Result<(), ContextCodecError> {
    let count = reader.count()?;
    for _ in 0..count {
        read_index(reader, strings.len())?;
    }
    Ok(())
}

fn skip_before_entries(
    reader: &mut Reader<'_>,
    strings: &[&str],
    workers: &[WorkerId],
    flags: u8,
) -> Result<(), ContextCodecError> {
    if flags & 4 != 0 {
        read_index(reader, strings.len())?;
        skip_string_vec(strings, reader)?;
        skip_string_vec(strings, reader)?;
        reader.optional_time()?;
    }

    let ownership_count = reader.count()?;
    for _ in 0..ownership_count {
        read_index(reader, workers.len())?;
        read_index(reader, strings.len())?;
        read_index(reader, strings.len())?;
        if reader.bool()? {
            read_index(reader, strings.len())?;
        }
        skip_string_vec(strings, reader)?;
    }

    let handoff_count = reader.count()?;
    for _ in 0..handoff_count {
        read_index(reader, workers.len())?;
        read_index(reader, strings.len())?;
        let file_count = reader.count()?;
        for _ in 0..file_count {
            read_index(reader, strings.len())?;
        }
        if reader.bool()? {
            read_index(reader, strings.len())?;
        }
        match reader.byte()? {
            0..=3 => {}
            value => return Err(ContextCodecError::InvalidEnum(value)),
        }
        skip_string_vec(strings, reader)?;
        reader.time()?;
    }
    Ok(())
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
fn chunk_index<const WIDTH: u8>(chunk: &[u8]) -> Result<usize, ContextCodecError> {
    let value = chunk_uint::<WIDTH>(chunk);
    if WIDTH <= 4 {
        Ok(value as usize)
    } else {
        usize::try_from(value).map_err(|_| ContextCodecError::InvalidVarInt)
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_entry_columns_fixed<
    V: ContextEntryVisitor,
    const KEY_WIDTH: u8,
    const VALUE_WIDTH: u8,
    const WORKER_WIDTH: u8,
    const VERSION_WIDTH: u8,
    const TIME_WIDTH: u8,
>(
    entry_count: usize,
    key_reader: &mut Reader<'_>,
    value_reader: &mut Reader<'_>,
    worker_reader: &mut Reader<'_>,
    version_reader: &mut Reader<'_>,
    time_reader: &mut Reader<'_>,
    strings: &[&str],
    workers: &[WorkerId],
    first_version: u64,
    first_time: i64,
    constant_version_delta: u64,
    constant_time_delta: u64,
    visitor: &mut V,
) -> Result<(), ContextCodecError> {
    let mut previous_version = first_version;
    let mut previous_time = first_time;
    let mut key_chunks = key_reader.bytes.chunks_exact(usize::from(KEY_WIDTH));
    let mut value_chunks = value_reader.bytes.chunks_exact(usize::from(VALUE_WIDTH));
    let mut worker_chunks = worker_reader.bytes.chunks_exact(usize::from(WORKER_WIDTH));
    let empty: &[u8] = &[];
    let mut version_chunks = if VERSION_WIDTH == 0 {
        empty.chunks_exact(1)
    } else {
        version_reader
            .bytes
            .chunks_exact(usize::from(VERSION_WIDTH))
    };
    let mut time_chunks = if TIME_WIDTH == 0 {
        empty.chunks_exact(1)
    } else {
        time_reader.bytes.chunks_exact(usize::from(TIME_WIDTH))
    };
    let mut nanos = previous_time;
    for index in 0..entry_count {
        let key_index =
            chunk_index::<KEY_WIDTH>(key_chunks.next().ok_or(ContextCodecError::Truncated)?)?;
        let value_index =
            chunk_index::<VALUE_WIDTH>(value_chunks.next().ok_or(ContextCodecError::Truncated)?)?;
        let encoded_worker =
            chunk_uint::<WORKER_WIDTH>(worker_chunks.next().ok_or(ContextCodecError::Truncated)?);
        let author_worker = if encoded_worker == 0 {
            None
        } else {
            Some(
                workers
                    .get(
                        usize::try_from(encoded_worker - 1)
                            .map_err(|_| ContextCodecError::InvalidVarInt)?,
                    )
                    .copied()
                    .ok_or(ContextCodecError::InvalidVarInt)?,
            )
        };
        if index != 0 {
            let version_delta = if VERSION_WIDTH == 0 {
                unzigzag(constant_version_delta)
            } else {
                unzigzag(chunk_uint::<VERSION_WIDTH>(
                    version_chunks.next().ok_or(ContextCodecError::Truncated)?,
                ))
            };
            previous_version = ((previous_version as i64).wrapping_add(version_delta)) as u64;
            let time_delta = if TIME_WIDTH == 0 {
                unzigzag(constant_time_delta)
            } else {
                unzigzag(chunk_uint::<TIME_WIDTH>(
                    time_chunks.next().ok_or(ContextCodecError::Truncated)?,
                ))
            };
            nanos = previous_time
                .checked_add(time_delta)
                .ok_or(ContextCodecError::InvalidVarInt)?;
            previous_time = nanos;
        }
        visitor.context_entry(
            strings
                .get(key_index)
                .copied()
                .ok_or(ContextCodecError::InvalidVarInt)?,
            strings
                .get(value_index)
                .copied()
                .ok_or(ContextCodecError::InvalidVarInt)?,
            author_worker,
            previous_version,
            CompactTimestamp(nanos),
        );
    }
    Ok(())
}

pub fn scan_shared_context_entries<V: ContextEntryVisitor>(
    bytes: &[u8],
    visitor: &mut V,
) -> Result<(), ContextCodecError> {
    let mut reader = Reader::new(bytes);
    if reader.bytes(MAGIC.len())? != MAGIC {
        return Err(ContextCodecError::InvalidMagic);
    }
    let version = reader.byte()?;
    if version != VERSION {
        return Err(ContextCodecError::UnsupportedVersion(version));
    }
    let flags = reader.byte()?;
    if flags & !0b111 != 0 {
        return Err(ContextCodecError::InvalidVarInt);
    }
    if flags & 1 != 0 {
        reader.uuid()?;
    }
    if flags & 2 != 0 {
        reader.uuid()?;
    }
    let strings = read_borrowed_string_table(&mut reader)?;
    let workers = read_worker_table(&mut reader)?;
    skip_before_entries(&mut reader, &strings, &workers, flags)?;
    scan_shared_context_entry_section(&mut reader, &strings, &workers, visitor)
}

#[allow(clippy::too_many_arguments)]
fn scan_constant_reference_entries<'a, V: ContextEntryVisitor, const WORKER_WIDTH: u8>(
    entry_count: usize,
    worker_reader: &mut Reader<'a>,
    strings: &[&'a str],
    workers: &[WorkerId],
    first_key: u64,
    key_base: u64,
    key_modulus: u64,
    constant_key_delta: u64,
    first_value: u64,
    value_base: u64,
    value_modulus: u64,
    constant_value_delta: u64,
    first_version: u64,
    first_time: i64,
    constant_version_delta: u64,
    constant_time_delta: u64,
    visitor: &mut V,
) -> Result<(), ContextCodecError> {
    let key_step = positive_modular_step(unzigzag(constant_key_delta), key_modulus);
    let value_step = positive_modular_step(unzigzag(constant_value_delta), value_modulus);
    let version_delta = unzigzag(constant_version_delta);
    let time_delta = unzigzag(constant_time_delta);
    let mut key_index = first_key;
    let mut value_index = first_value;
    let mut version = first_version;
    let mut nanos = first_time;
    for index in 0..entry_count {
        if index != 0 {
            advance_positive_reference(&mut key_index, key_base, key_modulus, key_step);
            advance_positive_reference(&mut value_index, value_base, value_modulus, value_step);
            version = ((version as i64).wrapping_add(version_delta)) as u64;
            nanos = nanos
                .checked_add(time_delta)
                .ok_or(ContextCodecError::InvalidVarInt)?;
        }
        let encoded_worker = worker_reader.fixed_uint(WORKER_WIDTH)?;
        let author_worker = if encoded_worker == 0 {
            None
        } else {
            Some(
                workers
                    .get(
                        usize::try_from(encoded_worker - 1)
                            .map_err(|_| ContextCodecError::InvalidVarInt)?,
                    )
                    .copied()
                    .ok_or(ContextCodecError::InvalidVarInt)?,
            )
        };
        visitor.context_entry(
            strings
                .get(usize::try_from(key_index).map_err(|_| ContextCodecError::InvalidVarInt)?)
                .copied()
                .ok_or(ContextCodecError::InvalidVarInt)?,
            strings
                .get(usize::try_from(value_index).map_err(|_| ContextCodecError::InvalidVarInt)?)
                .copied()
                .ok_or(ContextCodecError::InvalidVarInt)?,
            author_worker,
            version,
            CompactTimestamp(nanos),
        );
    }
    Ok(())
}

fn scan_shared_context_entry_section<'a, V: ContextEntryVisitor>(
    reader: &mut Reader<'a>,
    strings: &[&'a str],
    workers: &[WorkerId],
    visitor: &mut V,
) -> Result<(), ContextCodecError> {
    let entry_count = reader.count()?;
    let key_width = reader.byte()?;
    let value_width = reader.byte()?;
    let worker_width = reader.byte()?;
    let version_width = reader.byte()?;
    let time_width = reader.byte()?;
    split_reference_width(key_width)?;
    split_reference_width(value_width)?;
    if !matches!(worker_width, 1 | 2 | 4 | 8) {
        return Err(ContextCodecError::InvalidVarInt);
    }
    for width in [version_width, time_width] {
        if !matches!(width, 0 | 1 | 2 | 4 | 8) {
            return Err(ContextCodecError::InvalidVarInt);
        }
    }
    let mut previous_version = reader.uvarint()?;
    let constant_version_delta = if version_width == 0 {
        reader.uvarint()?
    } else {
        0
    };
    let mut previous_time = reader.svarint()?;
    let constant_time_delta = if time_width == 0 {
        reader.uvarint()?
    } else {
        0
    };
    let (first_key, key_base, key_modulus, constant_key_delta) =
        read_reference_header(reader, key_width)?;
    let (first_value, value_base, value_modulus, constant_value_delta) =
        read_reference_header(reader, value_width)?;
    if (key_width & DELTA_COLUMN != 0 || value_width & DELTA_COLUMN != 0) && strings.is_empty() {
        return Err(ContextCodecError::InvalidVarInt);
    }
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
    let column_len = |width: u8| {
        entry_count
            .checked_mul(usize::from(width))
            .ok_or(ContextCodecError::InvalidVarInt)
    };
    let mut key_reader = Reader::new(reader.bytes(reference_column_len(entry_count, key_width)?)?);
    let mut value_reader =
        Reader::new(reader.bytes(reference_column_len(entry_count, value_width)?)?);
    let mut worker_reader = Reader::new(reader.bytes(column_len(worker_width)?)?);
    let delta_len = |width: u8| {
        entry_count
            .saturating_sub(1)
            .checked_mul(usize::from(width))
            .ok_or(ContextCodecError::InvalidVarInt)
    };
    let mut version_reader = Reader::new(reader.bytes(delta_len(version_width)?)?);
    let mut time_reader = Reader::new(reader.bytes(delta_len(time_width)?)?);

    macro_rules! scan_fixed {
        ($key:literal, $value:literal, $worker:literal, $version:literal, $time:literal) => {{
            scan_entry_columns_fixed::<V, $key, $value, $worker, $version, $time>(
                entry_count,
                &mut key_reader,
                &mut value_reader,
                &mut worker_reader,
                &mut version_reader,
                &mut time_reader,
                &strings,
                &workers,
                previous_version,
                previous_time,
                constant_version_delta,
                constant_time_delta,
                visitor,
            )?;
            if reader.remaining() != 0 {
                return Err(ContextCodecError::TrailingBytes(reader.remaining()));
            }
            return Ok(());
        }};
    }
    match (
        key_width,
        value_width,
        worker_width,
        version_width,
        time_width,
    ) {
        (DELTA_COLUMN, DELTA_COLUMN, 1, 0, 0) => {
            scan_constant_reference_entries::<V, 1>(
                entry_count,
                &mut worker_reader,
                strings,
                workers,
                first_key,
                key_base,
                key_modulus,
                constant_key_delta,
                first_value,
                value_base,
                value_modulus,
                constant_value_delta,
                previous_version,
                previous_time,
                constant_version_delta,
                constant_time_delta,
                visitor,
            )?;
            if reader.remaining() != 0 {
                return Err(ContextCodecError::TrailingBytes(reader.remaining()));
            }
            return Ok(());
        }
        (DELTA_COLUMN, DELTA_COLUMN, 2, 0, 0) => {
            scan_constant_reference_entries::<V, 2>(
                entry_count,
                &mut worker_reader,
                strings,
                workers,
                first_key,
                key_base,
                key_modulus,
                constant_key_delta,
                first_value,
                value_base,
                value_modulus,
                constant_value_delta,
                previous_version,
                previous_time,
                constant_version_delta,
                constant_time_delta,
                visitor,
            )?;
            if reader.remaining() != 0 {
                return Err(ContextCodecError::TrailingBytes(reader.remaining()));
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

    let mut nanos = previous_time;
    let mut key_reference = first_key;
    let mut value_reference = first_value;
    for index in 0..entry_count {
        let key_index_raw = if key_width & DELTA_COLUMN != 0 {
            if index != 0 {
                advance_reference(
                    &mut key_reference,
                    &mut key_reader,
                    key_width,
                    constant_key_delta,
                    key_base,
                    key_modulus,
                )?;
            }
            key_reference
        } else {
            key_reader.fixed_uint(key_width)?
        };
        let value_index_raw = if value_width & DELTA_COLUMN != 0 {
            if index != 0 {
                advance_reference(
                    &mut value_reference,
                    &mut value_reader,
                    value_width,
                    constant_value_delta,
                    value_base,
                    value_modulus,
                )?;
            }
            value_reference
        } else {
            value_reader.fixed_uint(value_width)?
        };
        let key_index =
            usize::try_from(key_index_raw).map_err(|_| ContextCodecError::InvalidVarInt)?;
        let value_index =
            usize::try_from(value_index_raw).map_err(|_| ContextCodecError::InvalidVarInt)?;
        let encoded_worker = worker_reader.fixed_uint(worker_width)?;
        let author_worker = if encoded_worker == 0 {
            None
        } else {
            Some(
                workers
                    .get(
                        usize::try_from(encoded_worker - 1)
                            .map_err(|_| ContextCodecError::InvalidVarInt)?,
                    )
                    .copied()
                    .ok_or(ContextCodecError::InvalidVarInt)?,
            )
        };
        if index != 0 {
            let version_delta = if version_width == 0 {
                unzigzag(constant_version_delta)
            } else {
                unzigzag(version_reader.fixed_uint(version_width)?)
            };
            previous_version = ((previous_version as i64).wrapping_add(version_delta)) as u64;
            let time_delta = if time_width == 0 {
                unzigzag(constant_time_delta)
            } else {
                unzigzag(time_reader.fixed_uint(time_width)?)
            };
            nanos = previous_time
                .checked_add(time_delta)
                .ok_or(ContextCodecError::InvalidVarInt)?;
            previous_time = nanos;
        }
        visitor.context_entry(
            strings
                .get(key_index)
                .copied()
                .ok_or(ContextCodecError::InvalidVarInt)?,
            strings
                .get(value_index)
                .copied()
                .ok_or(ContextCodecError::InvalidVarInt)?,
            author_worker,
            previous_version,
            CompactTimestamp(nanos),
        );
    }
    if reader.remaining() != 0 {
        return Err(ContextCodecError::TrailingBytes(reader.remaining()));
    }
    Ok(())
}

pub fn scan_shared_context_entries_lz4<V: ContextEntryVisitor>(
    bytes: &[u8],
    visitor: &mut V,
) -> Result<(), ContextCodecError> {
    let raw = decode_shared_context_lz4_with_limit(bytes, MAX_COMPRESSED_SHARED_CONTEXT_EXPANSION)?;
    scan_shared_context_entries(&raw, visitor)
}

pub fn scan_shared_context_lz4<V: SharedContextVisitor>(
    bytes: &[u8],
    visitor: &mut V,
) -> Result<(), ContextCodecError> {
    let raw = decode_shared_context_lz4_with_limit(bytes, MAX_COMPRESSED_SHARED_CONTEXT_EXPANSION)?;
    scan_shared_context(&raw, visitor)
}

pub const MAX_COMPRESSED_SHARED_CONTEXT_EXPANSION: usize = 256 * 1024 * 1024;

pub fn encode_shared_context_lz4(context: &SharedContext) -> Result<Vec<u8>, ContextCodecError> {
    Ok(lz4_flex::block::compress_prepend_size(
        &encode_shared_context(context)?,
    ))
}

pub fn decode_shared_context_lz4_with_limit(
    bytes: &[u8],
    maximum_uncompressed_bytes: usize,
) -> Result<Vec<u8>, ContextCodecError> {
    if bytes.len() < 4 {
        return Err(ContextCodecError::InvalidCompression);
    }
    let uncompressed_bytes = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    if uncompressed_bytes > maximum_uncompressed_bytes {
        return Err(ContextCodecError::CompressedContextTooLarge {
            uncompressed_bytes,
            maximum_bytes: maximum_uncompressed_bytes,
        });
    }
    lz4_flex::block::decompress_size_prepended(bytes)
        .map_err(|_| ContextCodecError::InvalidCompression)
}

pub fn decode_shared_context_lz4(bytes: &[u8]) -> Result<SharedContext, ContextCodecError> {
    let raw = decode_shared_context_lz4_with_limit(bytes, MAX_COMPRESSED_SHARED_CONTEXT_EXPANSION)?;
    decode_shared_context(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestration::WorkerLabel;
    use std::path::PathBuf;

    fn time() -> DateTime<Utc> {
        DateTime::from_timestamp(1_786_000_000, 123_456_789).unwrap()
    }

    fn sample_context() -> SharedContext {
        let worker = WorkerId::from_u128(1);
        SharedContext {
            run: Some(OrchestrationRunId::from_u128(2)),
            project: Some(ProjectId::from_u128(3)),
            brief: Some(RunBrief {
                goal: Arc::from("ship orchestration"),
                constraints: vec![Arc::from("do not duplicate work")],
                verification_commands: vec![Arc::from("cargo test --workspace")],
                updated_at: Some(time()),
            }),
            ownership: vec![OwnershipRecord {
                worker,
                label: WorkerLabel::new("worker"),
                worktree: PathBuf::from("/tmp/worker"),
                branch: Some(Arc::from("worker/branch")),
                globs: vec![Arc::from("crates/core/**")],
            }],
            handoffs: vec![HandoffRecord {
                worker,
                summary: Arc::from("completed schema"),
                changed_files: vec![PathBuf::from("/tmp/worker/crates/core/src/lib.rs")],
                branch: Some(Arc::from("worker/branch")),
                verification_status: VerificationStatus::Ok,
                open_questions: vec![Arc::from("none")],
                updated_at: time(),
            }],
            entries: vec![ContextEntry {
                key: Arc::from("decision/schema"),
                value: Arc::from("use compact encodings"),
                author_worker: Some(worker),
                version: 7,
                updated_at: time(),
            }],
        }
    }

    #[test]
    fn shared_context_round_trips() {
        let context = sample_context();
        let encoded = encode_shared_context(&context).unwrap();
        assert_eq!(decode_shared_context(&encoded).unwrap(), context);
    }

    #[test]
    fn cyclic_entry_references_round_trip() {
        let mut context = sample_context();
        context.entries = (0..24)
            .map(|index| ContextEntry {
                key: Arc::from(format!("key/{}", index % 4)),
                value: Arc::from(format!("value/{}", index % 5)),
                author_worker: Some(WorkerId::from_u128(1)),
                version: index as u64 + 1,
                updated_at: time(),
            })
            .collect();
        let encoded = encode_shared_context(&context).unwrap();
        assert_eq!(decode_shared_context(&encoded).unwrap(), context);
    }

    #[test]
    fn lz4_shared_context_round_trips_and_enforces_limit() {
        let context = sample_context();
        let raw = encode_shared_context(&context).unwrap();
        let compressed = encode_shared_context_lz4(&context).unwrap();
        assert_eq!(decode_shared_context_lz4(&compressed).unwrap(), context);
        assert!(matches!(
            decode_shared_context_lz4_with_limit(&compressed, raw.len() - 1),
            Err(ContextCodecError::CompressedContextTooLarge { .. })
        ));
    }

    #[test]
    fn truncated_and_trailing_contexts_are_rejected() {
        let context = sample_context();
        let encoded = encode_shared_context(&context).unwrap();
        assert!(matches!(
            decode_shared_context(&encoded[..encoded.len() - 1]),
            Err(ContextCodecError::Truncated)
        ));
        let mut trailing = encoded;
        trailing.push(0);
        assert!(matches!(
            decode_shared_context(&trailing),
            Err(ContextCodecError::TrailingBytes(1))
        ));
    }

    #[test]
    fn entry_scan_visits_encoded_entries_without_materializing_context() {
        struct Visitor {
            count: usize,
            versions: u64,
        }
        impl ContextEntryVisitor for Visitor {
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

        let context = sample_context();
        let compressed = encode_shared_context_lz4(&context).unwrap();
        let mut visitor = Visitor {
            count: 0,
            versions: 0,
        };
        scan_shared_context_entries_lz4(&compressed, &mut visitor).unwrap();
        assert_eq!(visitor.count, context.entries.len());
        assert_eq!(visitor.versions, 7);
    }

    #[test]
    fn full_scan_visits_metadata_and_entries() {
        struct Visitor {
            runs: usize,
            projects: usize,
            goals: usize,
            ownership: usize,
            globs: usize,
            handoffs: usize,
            files: usize,
            entries: usize,
        }
        impl ContextEntryVisitor for Visitor {
            fn context_entry(
                &mut self,
                _key: &str,
                _value: &str,
                _author_worker: Option<WorkerId>,
                _version: u64,
                _updated_at: CompactTimestamp,
            ) {
                self.entries += 1;
            }
        }
        impl SharedContextVisitor for Visitor {
            fn run(&mut self, _run: OrchestrationRunId) {
                self.runs += 1;
            }
            fn project(&mut self, _project: ProjectId) {
                self.projects += 1;
            }
            fn brief_goal(&mut self, _goal: &str) {
                self.goals += 1;
            }
            fn ownership_record(
                &mut self,
                _worker: WorkerId,
                _label: &str,
                _worktree: &str,
                _branch: Option<&str>,
            ) {
                self.ownership += 1;
            }
            fn ownership_glob(&mut self, _worker: WorkerId, _glob: &str) {
                self.globs += 1;
            }
            fn handoff_changed_file(&mut self, _worker: WorkerId, _path: &str) {
                self.files += 1;
            }
            fn handoff_record(
                &mut self,
                _worker: WorkerId,
                _summary: &str,
                _branch: Option<&str>,
                _verification_status: VerificationStatus,
                _updated_at: DateTime<Utc>,
            ) {
                self.handoffs += 1;
            }
        }

        let compressed = encode_shared_context_lz4(&sample_context()).unwrap();
        let mut visitor = Visitor {
            runs: 0,
            projects: 0,
            goals: 0,
            ownership: 0,
            globs: 0,
            handoffs: 0,
            files: 0,
            entries: 0,
        };
        scan_shared_context_lz4(&compressed, &mut visitor).unwrap();
        assert_eq!(
            (
                visitor.runs,
                visitor.projects,
                visitor.goals,
                visitor.ownership,
                visitor.globs,
                visitor.handoffs,
                visitor.files,
                visitor.entries,
            ),
            (1, 1, 1, 1, 1, 1, 1, 1)
        );
    }
}
