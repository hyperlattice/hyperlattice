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
