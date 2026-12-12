// Sorted, immutable table file:
//   data blocks | bloom filter | index | footer
// Every section carries a CRC. The index and the filter live in memory; blocks are read on demand.

use crate::checksum::crc32;
use crate::error::{Error, Result};
use crate::format::{encode, Entry, Reader};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;

const MAGIC: u64 = 0x3130_4853_4154_5352; // "RSTASH01"
const FOOTER: usize = 44;
const BLOCK_SIZE: usize = 4096;
const BLOOM_BITS_PER_KEY: usize = 10;
const BLOOM_HASHES: u64 = 7;

struct BlockRef {
    last_key: Vec<u8>,
    offset: u64,
    len: u32,
}

pub struct Table {
    pub id: u64,
    pub size: u64,
    pub count: u64,
    file: Mutex<File>,
    index: Vec<BlockRef>,
    bloom: Vec<u8>,
}

// FNV-1a with a seed: two of them drive all the bloom filter probes (double hashing).
fn fnv(key: &[u8], seed: u64) -> u64 {
    key.iter().fold(0xcbf2_9ce4_8422_2325 ^ seed, |h, &b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

fn probes(key: &[u8], bits: u64) -> impl Iterator<Item = u64> {
    let (a, b) = (fnv(key, 0), fnv(key, 0x9e37_79b9_7f4a_7c15) | 1);
    (0..BLOOM_HASHES).map(move |i| a.wrapping_add(i.wrapping_mul(b)) % bits)
}

fn write_section(out: &mut Vec<u8>, body: &[u8]) -> (u64, u32) {
    let offset = out.len() as u64;
    out.extend_from_slice(body);
    out.extend_from_slice(&crc32(body).to_le_bytes());
    (offset, body.len() as u32)
}

// Writes a table from entries already sorted by key. Returns false if there was nothing to write.
pub fn write(path: &Path, entries: impl Iterator<Item = Result<Entry>>) -> Result<bool> {
    let mut out = Vec::new();
    let mut block = Vec::new();
    let mut index = Vec::new();
    let mut keys: Vec<Vec<u8>> = Vec::new();
    let mut last_key = Vec::new();
    let flush = |out: &mut Vec<u8>, block: &mut Vec<u8>, index: &mut Vec<u8>, last: &[u8]| {
        let (offset, len) = write_section(out, block);
        index.extend_from_slice(&(last.len() as u32).to_le_bytes());
        index.extend_from_slice(last);
        index.extend_from_slice(&offset.to_le_bytes());
        index.extend_from_slice(&len.to_le_bytes());
        block.clear();
    };
    for entry in entries {
        let (key, value) = entry?;
        encode(&mut block, &key, value.as_deref());
        keys.push(key.clone());
        last_key = key;
        if block.len() >= BLOCK_SIZE {
            flush(&mut out, &mut block, &mut index, &last_key);
        }
    }
    if keys.is_empty() {
        return Ok(false);
    }
    if !block.is_empty() {
        flush(&mut out, &mut block, &mut index, &last_key);
    }

    let mut bloom = vec![0u8; (keys.len() * BLOOM_BITS_PER_KEY).div_ceil(8).max(8)];
    let bits = bloom.len() as u64 * 8;
    for key in &keys {
        for bit in probes(key, bits) {
            bloom[(bit / 8) as usize] |= 1 << (bit % 8);
        }
    }
    let (bloom_off, bloom_len) = write_section(&mut out, &bloom);
    let (index_off, index_len) = write_section(&mut out, &index);

    let mut footer = Vec::with_capacity(FOOTER);
    footer.extend_from_slice(&index_off.to_le_bytes());
    footer.extend_from_slice(&index_len.to_le_bytes());
    footer.extend_from_slice(&bloom_off.to_le_bytes());
    footer.extend_from_slice(&bloom_len.to_le_bytes());
    footer.extend_from_slice(&(keys.len() as u64).to_le_bytes());
    footer.extend_from_slice(&MAGIC.to_le_bytes());
    footer.extend_from_slice(&crc32(&footer).to_le_bytes());
    out.extend_from_slice(&footer);

    // write beside the target, sync, then rename: a crash never leaves a half table under a live name
    let tmp = path.with_extension("tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(&out)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

impl Table {
    pub fn open(path: &Path, id: u64) -> Result<Table> {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        let bad = |what: &str| Error::Corrupt(format!("table {id}: {what}"));
        if size < FOOTER as u64 {
            return Err(bad("shorter than its footer"));
        }
        let mut footer = [0u8; FOOTER];
        file.seek(SeekFrom::Start(size - FOOTER as u64))?;
        file.read_exact(&mut footer)?;
        if crc32(&footer[..FOOTER - 4]).to_le_bytes() != footer[FOOTER - 4..] {
            return Err(bad("footer checksum mismatch"));
        }
        let mut r = Reader::new(&footer);
        let (index_off, index_len) = (r.u64()?, r.u32()?);
        let (bloom_off, bloom_len) = (r.u64()?, r.u32()?);
        let count = r.u64()?;
        if r.u64()? != MAGIC {
            return Err(bad("not a restash table"));
        }
        let bloom = read_section(&mut file, bloom_off, bloom_len, size)?;
        let raw = read_section(&mut file, index_off, index_len, size)?;
        if bloom.is_empty() {
            return Err(bad("empty filter"));
        }
        let mut r = Reader::new(&raw);
        let mut index = Vec::new();
        while !r.is_empty() {
            let klen = r.u32()? as usize;
            let last_key = r.bytes(klen)?.to_vec();
            index.push(BlockRef { last_key, offset: r.u64()?, len: r.u32()? });
        }
        Ok(Table { id, size, count, file: Mutex::new(file), index, bloom })
    }

    pub fn blocks(&self) -> usize {
        self.index.len()
    }

    // First block that can contain a key >= `key`.
    pub fn seek(&self, key: &[u8]) -> usize {
        self.index.partition_point(|b| b.last_key.as_slice() < key)
    }

    pub fn block(&self, i: usize) -> Result<Vec<Entry>> {
        let b = &self.index[i];
        let mut file = self.file.lock().expect("table lock");
        let raw = read_section(&mut file, b.offset, b.len, self.size)?;
        let mut reader = Reader::new(&raw);
        let mut entries = Vec::new();
        while !reader.is_empty() {
            entries.push(reader.entry()?);
        }
        Ok(entries)
    }

    // None: not in this table. Some(None): deleted here.
    pub fn get(&self, key: &[u8]) -> Result<Option<Option<Vec<u8>>>> {
        let bits = self.bloom.len() as u64 * 8;
        if !probes(key, bits).all(|bit| self.bloom[(bit / 8) as usize] & (1 << (bit % 8)) != 0) {
            return Ok(None);
        }
        let i = self.seek(key);
        if i == self.index.len() {
            return Ok(None);
        }
        let mut block = self.block(i)?;
        Ok(block.binary_search_by(|(k, _)| k.as_slice().cmp(key)).ok().map(|at| block.swap_remove(at).1))
    }
}

fn read_section(file: &mut File, offset: u64, len: u32, size: u64) -> Result<Vec<u8>> {
    let total = len as u64 + 4;
    if offset.checked_add(total).is_none_or(|end| end > size) {
        return Err(Error::Corrupt("section points outside the file".into()));
    }
    let mut buf = vec![0u8; total as usize];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut buf)?;
    let crc = buf.split_off(len as usize);
    if crc32(&buf).to_le_bytes() != crc[..] {
        return Err(Error::Corrupt("section checksum mismatch".into()));
    }
    Ok(buf)
}
