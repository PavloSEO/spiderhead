//! Rows that are written once and read in order, kept in a temporary file when many.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::sync::Mutex;

use serde_json::Value;

/// Rows kept in memory; a longer list goes to a file.
const IN_MEMORY: usize = 20_000;
/// Bytes read from the file at once.
const CHUNK: usize = 1 << 20;

/// A list of JSON rows that takes no memory once it is long.
#[derive(Debug)]
pub enum FiledRows {
    /// A short list.
    Memory(Vec<Value>),
    /// One JSON text per line.
    File(Mutex<File>),
}

impl FiledRows {
    /// Keep `rows`; when the disk refuses, in memory.
    pub fn new(rows: Vec<Value>) -> Self {
        if rows.len() <= IN_MEMORY {
            return Self::Memory(rows);
        }
        match write(&rows) {
            Ok(file) => Self::File(Mutex::new(file)),
            Err(_) => Self::Memory(rows),
        }
    }

    /// The rows from the first.
    ///
    /// # Panics
    /// The iterator panics when the temporary file cannot be read: a report that
    /// silently misses rows would be worse.
    pub fn iter(&self) -> Box<dyn Iterator<Item = Value> + '_> {
        match self {
            Self::Memory(rows) => Box::new(rows.iter().cloned()),
            Self::File(file) => {
                let (mut at, mut text, mut start) = (0u64, Vec::new(), 0);
                Box::new(std::iter::from_fn(move || loop {
                    if let Some(length) = text[start..].iter().position(|byte| *byte == b'\n') {
                        let row = serde_json::from_slice(&text[start..start + length]);
                        start += length + 1;
                        return Some(row.expect("a filed row is valid JSON"));
                    }
                    text.drain(..start);
                    start = 0;
                    let mut file = file.lock().unwrap_or_else(|p| p.into_inner());
                    let read = file
                        .seek(SeekFrom::Start(at))
                        .and_then(|_| {
                            Read::by_ref(&mut *file)
                                .take(CHUNK as u64)
                                .read_to_end(&mut text)
                        })
                        .expect("temporary file of the audit rows is readable");
                    if read == 0 {
                        return None;
                    }
                    at += read as u64;
                }))
            }
        }
    }
}

fn write(rows: &[Value]) -> std::io::Result<File> {
    let mut out = BufWriter::new(tempfile::tempfile()?);
    for row in rows {
        serde_json::to_writer(&mut out, row)?;
        out.write_all(b"\n")?;
    }
    out.into_inner().map_err(|error| error.into_error())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_long_list_reads_back_as_it_was() {
        let rows: Vec<Value> = (0..IN_MEMORY + 1)
            .map(|n| json!({"n": n, "text": format!("line\n{n}"), "long": "é".repeat(n % 200)}))
            .collect();
        let filed = FiledRows::new(rows.clone());
        assert!(matches!(filed, FiledRows::File(_)));
        for _ in 0..2 {
            assert!(filed.iter().eq(rows.iter().cloned()));
        }
    }
}
