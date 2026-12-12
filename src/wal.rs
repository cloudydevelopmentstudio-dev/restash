// Write-ahead log. One frame per batch:
//   [payload len u32][crc of len u32][crc of payload u32][payload = records]
// The length has its own checksum so a flipped bit in it cannot pass for a torn write
// and silently discard every later frame.

use crate::checksum::crc32;
use crate::error::{Error, Result};
use crate::format::{Entry, Reader};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const HEADER: usize = 12;

pub struct Wal {
    file: File,
    sync: bool,
}

impl Wal {
    // Opens the log and returns every record of every complete batch.
    // A half-written last frame (power cut mid-append) is cut off; damage anywhere else is an error.
    pub fn open(path: &Path, sync: bool) -> Result<(Wal, Vec<Entry>)> {
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        let (entries, good) = replay(&data)?;
        if good < data.len() {
            file.set_len(good as u64)?;
            file.sync_all()?;
        }
        file.seek(SeekFrom::Start(good as u64))?;
        Ok((Wal { file, sync }, entries))
    }

    // Appends one batch. Either all of it is recovered later or none of it.
    pub fn append(&mut self, payload: &[u8]) -> Result<()> {
        let len = (payload.len() as u32).to_le_bytes();
        let mut frame = Vec::with_capacity(HEADER + payload.len());
        frame.extend_from_slice(&len);
        frame.extend_from_slice(&crc32(&len).to_le_bytes());
        frame.extend_from_slice(&crc32(payload).to_le_bytes());
        frame.extend_from_slice(payload);
        self.file.write_all(&frame)?;
        if self.sync {
            self.file.sync_data()?;
        }
        Ok(())
    }

    // Called once the memtable is safely stored in a table.
    pub fn reset(&mut self) -> Result<()> {
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.sync_all()?;
        Ok(())
    }
}

// Returns the records and the offset where the last good frame ends.
fn replay(data: &[u8]) -> Result<(Vec<Entry>, usize)> {
    let mut entries = Vec::new();
    let mut at = 0;
    while data.len() - at >= HEADER {
        let word = |o: usize| u32::from_le_bytes(data[at + o..at + o + 4].try_into().expect("4 bytes"));
        if crc32(&data[at..at + 4]) != word(4) {
            // a file system may leave zeros after a crash; anything else is damage
            if data[at..].iter().all(|&b| b == 0) {
                break;
            }
            return Err(Error::Corrupt(format!("log header damaged at byte {at}")));
        }
        let len = word(0) as usize;
        let end = match (at + HEADER).checked_add(len) {
            Some(end) if end <= data.len() => end,
            _ => break, // torn: the payload never made it to disk
        };
        let payload = &data[at + HEADER..end];
        if crc32(payload) != word(8) {
            if end == data.len() {
                break;
            }
            return Err(Error::Corrupt(format!("log payload damaged at byte {at}")));
        }
        let mut reader = Reader::new(payload);
        while !reader.is_empty() {
            entries.push(reader.entry()?);
        }
        at = end;
    }
    Ok((entries, at))
}
