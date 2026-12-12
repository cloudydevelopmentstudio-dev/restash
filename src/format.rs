// Shared record encoding: [kind u8][key len u32][value len u32][key][value], little endian.

use crate::error::{Error, Result};

pub const MAX_KEY: usize = 64 * 1024;
pub const MAX_VALUE: usize = 16 * 1024 * 1024;

const PUT: u8 = 1;
const DELETE: u8 = 2;

// A value of None is a tombstone: the key was deleted and older tables must not resurface it.
pub type Entry = (Vec<u8>, Option<Vec<u8>>);

pub fn encode(out: &mut Vec<u8>, key: &[u8], value: Option<&[u8]>) {
    out.push(if value.is_some() { PUT } else { DELETE });
    out.extend_from_slice(&(key.len() as u32).to_le_bytes());
    out.extend_from_slice(&(value.map_or(0, <[u8]>::len) as u32).to_le_bytes());
    out.extend_from_slice(key);
    out.extend_from_slice(value.unwrap_or_default());
}

// Bounds-checked reader: every length that comes from disk is validated before use.
pub struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Reader { data }
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.data.len() {
            return Err(Error::Corrupt("record runs past the end of its block".into()));
        }
        let (head, tail) = self.data.split_at(n);
        self.data = tail;
        Ok(head)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().expect("4 bytes")))
    }

    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().expect("8 bytes")))
    }

    pub fn entry(&mut self) -> Result<Entry> {
        let kind = self.u8()?;
        let klen = self.u32()? as usize;
        let vlen = self.u32()? as usize;
        if klen > MAX_KEY || vlen > MAX_VALUE {
            return Err(Error::Corrupt("record length out of range".into()));
        }
        let key = self.bytes(klen)?.to_vec();
        let value = self.bytes(vlen)?.to_vec();
        match kind {
            PUT => Ok((key, Some(value))),
            DELETE => Ok((key, None)),
            other => Err(Error::Corrupt(format!("unknown record kind {other}"))),
        }
    }
}
