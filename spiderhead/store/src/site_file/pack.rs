//! Rows of one table as compressed chunks, column by column.
//!
//! Values that stand under each other in a column resemble each other, so a chunk
//! compresses far better than the rows it holds. Every value keeps its SQLite type.

use rusqlite::types::{Value, ValueRef};
use sha2::{Digest, Sha256};

use crate::error::StoreError;

/// A chunk is closed at this many rows…
const CHUNK_ROWS: usize = 2_000;
/// …or at this many bytes before compression.
const CHUNK_BYTES: usize = 4 << 20;
const LEVEL: i32 = 9;

pub(super) fn damaged(what: &str) -> StoreError {
    StoreError::Invalid(format!("site file is damaged: {what}"))
}

/// Collects rows and hands out finished chunks.
pub(super) struct Packer {
    columns: Vec<Vec<u8>>,
    rows: usize,
    digest: Sha256,
}

/// Compressed rows with their number.
pub(super) struct Chunk {
    pub rows: usize,
    pub data: Vec<u8>,
}

impl Packer {
    pub fn new(columns: usize) -> Self {
        Self {
            columns: vec![Vec::new(); columns],
            rows: 0,
            digest: Sha256::new(),
        }
    }

    /// Add one row; a full chunk comes back.
    pub fn row(&mut self, row: &rusqlite::Row<'_>) -> Result<Option<Chunk>, StoreError> {
        for (index, column) in self.columns.iter_mut().enumerate() {
            let start = column.len();
            encode(column, row.get_ref(index)?);
            self.digest.update(&column[start..]);
        }
        self.rows += 1;
        let bytes: usize = self.columns.iter().map(Vec::len).sum();
        if self.rows >= CHUNK_ROWS || bytes >= CHUNK_BYTES {
            return self.close().map(Some);
        }
        Ok(None)
    }

    fn close(&mut self) -> Result<Chunk, StoreError> {
        let mut plain = Vec::new();
        for column in &mut self.columns {
            number(&mut plain, column.len() as u64);
            plain.append(column);
        }
        Ok(Chunk {
            rows: std::mem::take(&mut self.rows),
            data: zstd::encode_all(plain.as_slice(), LEVEL)?,
        })
    }

    /// The last chunk, when rows are left, and the digest of all rows.
    pub fn finish(mut self) -> Result<(Option<Chunk>, String), StoreError> {
        let rest = (self.rows > 0).then(|| self.close()).transpose()?;
        Ok((rest, format!("{:x}", self.digest.finalize())))
    }
}

/// Give every row of a chunk to `each`, adding it to `digest` the way [`Packer`] does.
pub(super) fn unpack(
    data: &[u8],
    rows: usize,
    columns: usize,
    digest: &mut Sha256,
    mut each: impl FnMut(&[Value]) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    let plain = zstd::decode_all(data)?;
    let mut rest = plain.as_slice();
    let mut parts = Vec::with_capacity(columns);
    for _ in 0..columns {
        let length = read_number(&mut rest)? as usize;
        let (column, tail) = rest
            .split_at_checked(length)
            .ok_or_else(|| damaged("a column is cut short"))?;
        parts.push(column);
        rest = tail;
    }
    let mut row = Vec::with_capacity(columns);
    for _ in 0..rows {
        row.clear();
        for column in &mut parts {
            let before = *column;
            row.push(decode(column)?);
            digest.update(&before[..before.len() - column.len()]);
        }
        each(&row)?;
    }
    Ok(())
}

fn encode(out: &mut Vec<u8>, value: ValueRef<'_>) {
    match value {
        ValueRef::Null => out.push(0),
        ValueRef::Integer(n) => {
            out.push(1);
            number(out, ((n << 1) ^ (n >> 63)) as u64);
        }
        ValueRef::Real(x) => {
            out.push(2);
            out.extend(x.to_bits().to_le_bytes());
        }
        ValueRef::Text(text) => {
            out.push(3);
            number(out, text.len() as u64);
            out.extend(text);
        }
        ValueRef::Blob(bytes) => {
            out.push(4);
            number(out, bytes.len() as u64);
            out.extend(bytes);
        }
    }
}

fn decode(from: &mut &[u8]) -> Result<Value, StoreError> {
    let mut take = |length: usize| -> Result<&[u8], StoreError> {
        let (head, tail) = from
            .split_at_checked(length)
            .ok_or_else(|| damaged("a value is cut short"))?;
        *from = tail;
        Ok(head)
    };
    Ok(match take(1)?[0] {
        0 => Value::Null,
        1 => {
            let n = read_number(from)?;
            Value::Integer((n >> 1) as i64 ^ -((n & 1) as i64))
        }
        2 => {
            let bits = take(8)?.try_into().map_err(|_| damaged("a number"))?;
            Value::Real(f64::from_bits(u64::from_le_bytes(bits)))
        }
        kind @ (3 | 4) => {
            let length = read_number(from)? as usize;
            let (bytes, tail) = from
                .split_at_checked(length)
                .ok_or_else(|| damaged("a text is cut short"))?;
            *from = tail;
            if kind == 4 {
                Value::Blob(bytes.to_vec())
            } else {
                Value::Text(
                    String::from_utf8(bytes.to_vec())
                        .map_err(|_| damaged("a text is not UTF-8"))?,
                )
            }
        }
        _ => return Err(damaged("an unknown kind of value")),
    })
}

/// Seven bits per byte, lowest first.
pub(super) fn number(out: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

pub(super) fn read_number(from: &mut &[u8]) -> Result<u64, StoreError> {
    let mut n = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, tail) = from
            .split_first()
            .ok_or_else(|| damaged("a number is cut short"))?;
        *from = tail;
        n |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(n);
        }
    }
    Err(damaged("a number is too long"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_back() {
        for n in [0, 1, 127, 128, 300, u64::from(u32::MAX), u64::MAX] {
            let mut bytes = Vec::new();
            number(&mut bytes, n);
            assert_eq!(read_number(&mut bytes.as_slice()).unwrap(), n);
        }
    }
}
