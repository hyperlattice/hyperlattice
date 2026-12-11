//! Shared binary primitives for the orchestration codecs.
//!
//! Integer widths, varints, and fixed-width reads return [`BinaryError`] for
//! malformed input. Callers map that into their own codec error.

use chrono::{DateTime, Utc};
use hashbrown::HashMap;

pub(crate) const MAX_VARINT_BYTES: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinaryError {
    Truncated,
    InvalidVarInt,
    InvalidBool(u8),
    InvalidUtf8,
    InvalidWidth,
}

pub(crate) fn write_uvarint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub(crate) fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

pub(crate) fn unzigzag(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

pub(crate) fn write_svarint(out: &mut Vec<u8>, value: i64) {
    write_uvarint(out, zigzag(value));
}

pub(crate) fn integer_width(maximum: u64) -> u8 {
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

pub(crate) fn write_fixed_uint(
    out: &mut Vec<u8>,
    value: u64,
    width: u8,
) -> Result<(), BinaryError> {
    match width {
        1 => out.push(value as u8),
        2 => out.extend_from_slice(&(value as u16).to_le_bytes()),
        4 => out.extend_from_slice(&(value as u32).to_le_bytes()),
        8 => out.extend_from_slice(&value.to_le_bytes()),
        _ => return Err(BinaryError::InvalidWidth),
    }
    Ok(())
}

pub(crate) fn write_bool(out: &mut Vec<u8>, value: bool) {
    out.push(u8::from(value));
}

pub(crate) fn write_uuid(out: &mut Vec<u8>, uuid: uuid::Uuid) {
    out.extend_from_slice(uuid.as_bytes());
}

pub(crate) fn uncompressed_len(bytes: &[u8]) -> Result<usize, BinaryError> {
    let prefix = bytes.get(..4).ok_or(BinaryError::Truncated)?;
    Ok(u32::from_le_bytes(read_array(prefix)?) as usize)
}

pub(crate) fn read_array<const N: usize>(bytes: &[u8]) -> Result<[u8; N], BinaryError> {
    <[u8; N]>::try_from(bytes).map_err(|_| BinaryError::Truncated)
}

#[derive(Default)]
pub(crate) struct Interner<'a> {
    indices: HashMap<&'a str, u32>,
    pub(crate) values: Vec<&'a str>,
}

impl<'a> Interner<'a> {
    pub(crate) fn intern(&mut self, value: &'a str) {
        if self.indices.contains_key(value) {
            return;
        }
        let index = self.values.len() as u32;
        self.values.push(value);
        self.indices.insert(value, index);
    }

    pub(crate) fn get(&self, value: &str) -> u32 {
        self.indices[value]
    }
}

pub(crate) struct Reader<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) position: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.bytes.len() - self.position
    }

    #[inline(always)]
    pub(crate) fn byte(&mut self) -> Result<u8, BinaryError> {
        let byte = *self
            .bytes
            .get(self.position)
            .ok_or(BinaryError::Truncated)?;
        self.position += 1;
        Ok(byte)
    }

    #[inline(always)]
    pub(crate) fn bytes(&mut self, len: usize) -> Result<&'a [u8], BinaryError> {
        if self.remaining() < len {
            return Err(BinaryError::Truncated);
        }
        let start = self.position;
        self.position += len;
        Ok(&self.bytes[start..start + len])
    }

    #[inline(always)]
    pub(crate) fn fixed_uint(&mut self, width: u8) -> Result<u64, BinaryError> {
        match width {
            1 => Ok(u64::from(self.byte()?)),
            2 => Ok(u64::from(u16::from_le_bytes(read_array(self.bytes(2)?)?))),
            4 => Ok(u64::from(u32::from_le_bytes(read_array(self.bytes(4)?)?))),
            8 => Ok(u64::from_le_bytes(read_array(self.bytes(8)?)?)),
            _ => Err(BinaryError::InvalidVarInt),
        }
    }

    #[inline(always)]
    pub(crate) fn fixed_uint_const<const WIDTH: u8>(&mut self) -> Result<u64, BinaryError> {
        match WIDTH {
            1 => Ok(u64::from(self.byte()?)),
            2 => Ok(u64::from(u16::from_le_bytes(read_array(self.bytes(2)?)?))),
            4 => Ok(u64::from(u32::from_le_bytes(read_array(self.bytes(4)?)?))),
            8 => Ok(u64::from_le_bytes(read_array(self.bytes(8)?)?)),
            _ => Err(BinaryError::InvalidVarInt),
        }
    }

    pub(crate) fn uvarint(&mut self) -> Result<u64, BinaryError> {
        let first = self.byte()?;
        if first < 0x80 {
            return Ok(u64::from(first));
        }
        let mut value = u64::from(first & 0x7f);
        for shift in (7..MAX_VARINT_BYTES * 7).step_by(7) {
            let byte = self.byte()?;
            let low = u64::from(byte & 0x7f);
            if shift == 63 && low > 1 {
                return Err(BinaryError::InvalidVarInt);
            }
            value |= low << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(BinaryError::InvalidVarInt)
    }

    pub(crate) fn svarint(&mut self) -> Result<i64, BinaryError> {
        Ok(unzigzag(self.uvarint()?))
    }

    pub(crate) fn bool(&mut self) -> Result<bool, BinaryError> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            value => Err(BinaryError::InvalidBool(value)),
        }
    }

    pub(crate) fn uuid(&mut self) -> Result<uuid::Uuid, BinaryError> {
        Ok(uuid::Uuid::from_bytes(read_array(self.bytes(16)?)?))
    }

    #[inline(always)]
    pub(crate) fn time_nanos(&mut self, previous: &mut i64, width: u8) -> Result<i64, BinaryError> {
        let delta = unzigzag(self.fixed_uint(width)?);
        let nanos = previous
            .checked_add(delta)
            .ok_or(BinaryError::InvalidVarInt)?;
        *previous = nanos;
        Ok(nanos)
    }

    pub(crate) fn time(
        &mut self,
        previous: &mut i64,
        width: u8,
    ) -> Result<DateTime<Utc>, BinaryError> {
        Ok(DateTime::from_timestamp_nanos(
            self.time_nanos(previous, width)?,
        ))
    }

    pub(crate) fn str_bytes(&mut self) -> Result<&'a str, BinaryError> {
        let len = usize::try_from(self.uvarint()?).map_err(|_| BinaryError::InvalidVarInt)?;
        std::str::from_utf8(self.bytes(len)?).map_err(|_| BinaryError::InvalidUtf8)
    }

    pub(crate) fn count(&mut self) -> Result<usize, BinaryError> {
        let count = usize::try_from(self.uvarint()?).map_err(|_| BinaryError::InvalidVarInt)?;
        if count > self.remaining() {
            return Err(BinaryError::Truncated);
        }
        Ok(count)
    }
}

pub(crate) const DELTA_COLUMN: u8 = 0x80;

pub(crate) fn modular_delta(previous: u64, current: u64, modulus: u64) -> i64 {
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

pub(crate) struct ReferenceColumn {
    pub(crate) width_byte: u8,
    pub(crate) first: u64,
    pub(crate) base: u64,
    pub(crate) modulus: u64,
    pub(crate) constant_delta: u64,
    pub(crate) deltas: Vec<u64>,
}

pub(crate) fn analyze_reference_column(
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

pub(crate) fn write_reference_header(out: &mut Vec<u8>, column: &ReferenceColumn) {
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

pub(crate) fn write_reference_column(
    out: &mut Vec<u8>,
    entry_count: usize,
    reference_at: &impl Fn(usize) -> u64,
    column: &ReferenceColumn,
) -> Result<(), BinaryError> {
    let width = column.width_byte & !DELTA_COLUMN;
    if column.width_byte & DELTA_COLUMN != 0 {
        if width != 0 {
            for delta in &column.deltas {
                write_fixed_uint(out, *delta, width)?;
            }
        }
    } else {
        for index in 0..entry_count {
            write_fixed_uint(out, reference_at(index), width)?;
        }
    }
    Ok(())
}

pub(crate) fn split_reference_width(width_byte: u8) -> Result<(bool, u8), BinaryError> {
    let delta = width_byte & DELTA_COLUMN != 0;
    let width = width_byte & !DELTA_COLUMN;
    if !matches!(width, 0 | 1 | 2 | 4 | 8) || (!delta && width == 0) {
        return Err(BinaryError::InvalidVarInt);
    }
    Ok((delta, width))
}

pub(crate) fn read_reference_header(
    reader: &mut Reader<'_>,
    width_byte: u8,
) -> Result<(u64, u64, u64, u64), BinaryError> {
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

pub(crate) fn validate_reference_header(
    first: u64,
    base: u64,
    modulus: u64,
    maximum_inclusive: u64,
) -> Result<(), BinaryError> {
    let Some(end) = modulus
        .checked_sub(1)
        .and_then(|offset| base.checked_add(offset))
    else {
        return Err(BinaryError::InvalidVarInt);
    };
    if end > maximum_inclusive
        || first < base
        || first.checked_sub(base).ok_or(BinaryError::InvalidVarInt)? >= modulus
    {
        return Err(BinaryError::InvalidVarInt);
    }
    Ok(())
}

pub(crate) fn advance_reference(
    current: &mut u64,
    reader: &mut Reader<'_>,
    width_byte: u8,
    constant_delta: u64,
    base: u64,
    modulus: u64,
) -> Result<(), BinaryError> {
    let width = width_byte & !DELTA_COLUMN;
    let delta = if width == 0 {
        unzigzag(constant_delta)
    } else {
        unzigzag(reader.fixed_uint(width)?)
    };
    if modulus == 0 {
        return Err(BinaryError::InvalidVarInt);
    }
    let normalized = i128::from(*current - base);
    *current = ((normalized + i128::from(delta)).rem_euclid(i128::from(modulus)) + i128::from(base))
        as u64;
    Ok(())
}

pub(crate) fn reference_column_len(
    entry_count: usize,
    width_byte: u8,
) -> Result<usize, BinaryError> {
    let (delta, width) = split_reference_width(width_byte)?;
    let rows = if delta {
        entry_count.saturating_sub(1)
    } else {
        entry_count
    };
    rows.checked_mul(usize::from(width))
        .ok_or(BinaryError::InvalidVarInt)
}

pub(crate) fn positive_modular_step(delta: i64, modulus: u64) -> u64 {
    (i128::from(delta).rem_euclid(i128::from(modulus))) as u64
}

pub(crate) fn advance_positive_reference(current: &mut u64, base: u64, modulus: u64, step: u64) {
    let mut next = *current - base + step;
    if next >= modulus {
        next -= modulus;
    }
    *current = base + next;
}

#[inline(always)]
pub(crate) fn chunk_uint<const WIDTH: u8>(chunk: &[u8]) -> Result<u64, BinaryError> {
    match WIDTH {
        1 => chunk
            .first()
            .copied()
            .map(u64::from)
            .ok_or(BinaryError::Truncated),
        2 => Ok(u64::from(u16::from_le_bytes(read_array(chunk)?))),
        4 => Ok(u64::from(u32::from_le_bytes(read_array(chunk)?))),
        8 => Ok(u64::from_le_bytes(read_array(chunk)?)),
        _ => Err(BinaryError::InvalidWidth),
    }
}

#[inline(always)]
pub(crate) fn chunk_index<const WIDTH: u8>(chunk: &[u8]) -> Result<usize, BinaryError> {
    let value = chunk_uint::<WIDTH>(chunk)?;
    if WIDTH <= 4 {
        Ok(value as usize)
    } else {
        usize::try_from(value).map_err(|_| BinaryError::InvalidVarInt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_integer_width_is_an_error() {
        let mut out = Vec::new();
        assert_eq!(
            write_fixed_uint(&mut out, 1, 3).unwrap_err(),
            BinaryError::InvalidWidth
        );
        assert!(out.is_empty());
        let mut reader = Reader::new(&[0xff]);
        assert_eq!(
            reader.fixed_uint(3).unwrap_err(),
            BinaryError::InvalidVarInt
        );
    }

    #[test]
    fn short_slices_do_not_panic() {
        let mut reader = Reader::new(&[0x01]);
        assert_eq!(reader.fixed_uint(2).unwrap_err(), BinaryError::Truncated);
        let mut reader = Reader::new(&[]);
        assert_eq!(reader.uuid().unwrap_err(), BinaryError::Truncated);
        assert_eq!(
            uncompressed_len(&[1, 2, 3]).unwrap_err(),
            BinaryError::Truncated
        );
    }
}
