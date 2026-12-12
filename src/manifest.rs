// The manifest is the single source of truth for which tables exist. It is replaced
// atomically, so a crash leaves either the old set or the new one.

use crate::checksum::crc32;
use crate::error::{Error, Result};
use std::fs::File;
use std::io::Write;
use std::path::Path;

#[derive(Default)]
pub struct Manifest {
    pub next_id: u64,
    // oldest first
    pub tables: Vec<u64>,
}

impl Manifest {
    pub fn load(dir: &Path) -> Result<Manifest> {
        let text = match std::fs::read_to_string(dir.join("MANIFEST")) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Manifest { next_id: 1, tables: vec![] }),
            Err(e) => return Err(e.into()),
        };
        let bad = || Error::Corrupt("manifest".into());
        let (body, crc) = text.rsplit_once("crc ").ok_or_else(bad)?;
        if u32::from_str_radix(crc.trim(), 16).map_err(|_| bad())? != crc32(body.as_bytes()) {
            return Err(bad());
        }
        let mut words = body.split_whitespace();
        if words.next() != Some("restash1") || words.next() != Some("next") {
            return Err(bad());
        }
        let next_id = words.next().and_then(|w| w.parse().ok()).ok_or_else(bad)?;
        if words.next() != Some("tables") {
            return Err(bad());
        }
        let tables = words.map(|w| w.parse().map_err(|_| bad())).collect::<Result<_>>()?;
        Ok(Manifest { next_id, tables })
    }

    pub fn store(&self, dir: &Path) -> Result<()> {
        let ids: Vec<String> = self.tables.iter().map(u64::to_string).collect();
        let body = format!("restash1\nnext {}\ntables {}\n", self.next_id, ids.join(" "));
        let tmp = dir.join("MANIFEST.tmp");
        let mut file = File::create(&tmp)?;
        writeln!(file, "{body}crc {:08x}", crc32(body.as_bytes()))?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(tmp, dir.join("MANIFEST"))?;
        Ok(())
    }
}
