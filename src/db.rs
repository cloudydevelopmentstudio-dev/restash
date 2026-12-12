// The database: ties the log, the memtable, the tables and compaction together.

use crate::error::{Error, Result};
use crate::format::{encode, Entry, MAX_KEY, MAX_VALUE};
use crate::manifest::Manifest;
use crate::merge::{Merge, Source};
use crate::table::{self, Table};
use crate::wal::Wal;
use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub struct Options {
    // memtable size in bytes that triggers a flush to disk
    pub memtable_bytes: usize,
    // fsync the log after every write: durable across power loss, much slower
    pub sync_writes: bool,
    // how many similar-sized tables accumulate before they are merged
    pub compaction_width: usize,
}

impl Default for Options {
    fn default() -> Self {
        Options { memtable_bytes: 4 * 1024 * 1024, sync_writes: true, compaction_width: 4 }
    }
}

// A group of writes applied atomically: after a crash all of them exist or none.
#[derive(Default)]
pub struct Batch {
    ops: Vec<Entry>,
}

impl Batch {
    pub fn put(&mut self, key: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> &mut Self {
        self.ops.push((key.into(), Some(value.into())));
        self
    }

    pub fn delete(&mut self, key: impl Into<Vec<u8>>) -> &mut Self {
        self.ops.push((key.into(), None));
        self
    }
}

#[derive(Debug)]
pub struct Stats {
    pub memtable_keys: usize,
    pub tables: usize,
    pub table_entries: u64,
    pub disk_bytes: u64,
}

pub struct Db {
    dir: PathBuf,
    options: Options,
    wal: Wal,
    mem: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    mem_bytes: usize,
    manifest: Manifest,
    // same order as the manifest: oldest first
    tables: Vec<Arc<Table>>,
    // set when a write failed half way: the only safe move is to reopen and replay
    poisoned: bool,
    _lock: File,
}

fn table_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id:08}.sst"))
}

impl Db {
    pub fn open(dir: impl AsRef<Path>, options: Options) -> Result<Db> {
        let dir = dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir)?;
        let lock = OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("LOCK"))?;
        lock.try_lock().map_err(|_| Error::Locked)?;

        let manifest = Manifest::load(&dir)?;
        // files a crash left behind: unfinished writes and tables nobody references
        for file in std::fs::read_dir(&dir)? {
            let path = file?.path();
            let ext = path.extension().and_then(|e| e.to_str());
            let orphan = ext == Some("sst")
                && path.file_stem().and_then(|s| s.to_str()?.parse().ok()).is_some_and(|id: u64| !manifest.tables.contains(&id));
            if ext == Some("tmp") || orphan {
                std::fs::remove_file(path)?;
            }
        }
        let tables = manifest.tables.iter().map(|&id| Table::open(&table_path(&dir, id), id).map(Arc::new)).collect::<Result<_>>()?;
        let (wal, entries) = Wal::open(&dir.join("wal.log"), options.sync_writes)?;
        let mut db = Db { dir, options, wal, mem: BTreeMap::new(), mem_bytes: 0, manifest, tables, poisoned: false, _lock: lock };
        for (key, value) in entries {
            db.remember(key, value);
        }
        Ok(db)
    }

    fn remember(&mut self, key: Vec<u8>, value: Option<Vec<u8>>) {
        // counts every write, including overwrites, so the log cannot grow without bound
        self.mem_bytes += key.len() + value.as_ref().map_or(0, Vec::len) + 32;
        self.mem.insert(key, value);
    }

    pub fn write(&mut self, batch: Batch) -> Result<()> {
        if self.poisoned {
            return Err(Error::Corrupt("an earlier write failed; reopen the database".into()));
        }
        if batch.ops.iter().any(|(k, v)| k.len() > MAX_KEY || v.as_ref().is_some_and(|v| v.len() > MAX_VALUE)) {
            return Err(Error::TooLarge);
        }
        let mut payload = Vec::new();
        for (key, value) in &batch.ops {
            encode(&mut payload, key, value.as_deref());
        }
        if payload.len() > u32::MAX as usize {
            return Err(Error::TooLarge);
        }
        if let Err(e) = self.wal.append(&payload) {
            self.poisoned = true;
            return Err(e);
        }
        for (key, value) in batch.ops {
            self.remember(key, value);
        }
        if self.mem_bytes >= self.options.memtable_bytes {
            self.flush()?;
            self.auto_compact()?;
        }
        Ok(())
    }

    pub fn put(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        let mut batch = Batch::default();
        batch.put(key, value);
        self.write(batch)
    }

    pub fn delete(&mut self, key: &[u8]) -> Result<()> {
        let mut batch = Batch::default();
        batch.delete(key);
        self.write(batch)
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        if let Some(value) = self.mem.get(key) {
            return Ok(value.clone());
        }
        for table in self.tables.iter().rev() {
            if let Some(value) = table.get(key)? {
                return Ok(value);
            }
        }
        Ok(None)
    }

    // Keys in [start, end) in order. An empty `end` means no upper bound.
    pub fn scan(&self, start: &[u8], end: &[u8]) -> Scan {
        let in_range = |k: &[u8]| end.is_empty() || k < end;
        let memory: VecDeque<Entry> = self
            .mem
            .range(start.to_vec()..)
            .take_while(|(k, _)| in_range(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut sources = vec![Source::Memory(memory)];
        sources.extend(self.tables.iter().rev().map(|t| Source::disk(t.clone(), start)));
        Scan { merge: Merge::new(sources, start.to_vec()), end: end.to_vec(), done: false }
    }

    // Persists the memtable as a new table. Order matters: table, then manifest, then log.
    pub fn flush(&mut self) -> Result<()> {
        if self.mem.is_empty() {
            return Ok(());
        }
        let id = self.manifest.next_id;
        let path = table_path(&self.dir, id);
        table::write(&path, self.mem.iter().map(|(k, v)| Ok((k.clone(), v.clone()))))?;
        let table = Arc::new(Table::open(&path, id)?);
        self.manifest.next_id += 1;
        self.manifest.tables.push(id);
        if let Err(e) = self.manifest.store(&self.dir) {
            self.poisoned = true;
            return Err(e);
        }
        self.tables.push(table);
        self.wal.reset()?;
        self.mem.clear();
        self.mem_bytes = 0;
        Ok(())
    }

    // Size-tiered policy: walk from the newest table and take neighbours of comparable size.
    fn auto_compact(&mut self) -> Result<()> {
        loop {
            let mut total = 0u64;
            let mut width = 0;
            for table in self.tables.iter().rev() {
                if width > 0 && table.size > total * 2 {
                    break;
                }
                total += table.size;
                width += 1;
            }
            if width < self.options.compaction_width.max(2) {
                return Ok(());
            }
            self.merge_newest(width)?;
        }
    }

    // Merges everything into one table.
    pub fn compact(&mut self) -> Result<()> {
        self.flush()?;
        if !self.tables.is_empty() {
            self.merge_newest(self.tables.len())?;
        }
        Ok(())
    }

    fn merge_newest(&mut self, width: usize) -> Result<()> {
        let keep = self.tables.len() - width;
        // a tombstone may only be dropped when nothing older could still hold the key
        let drop_tombstones = keep == 0;
        let sources = self.tables[keep..].iter().rev().map(|t| Source::disk(t.clone(), b"")).collect();
        let entries = Merge::new(sources, Vec::new()).filter(|e| !(drop_tombstones && matches!(e, Ok((_, None)))));
        let id = self.manifest.next_id;
        let path = table_path(&self.dir, id);
        let wrote = table::write(&path, entries)?;
        let merged = if wrote { Some(Arc::new(Table::open(&path, id)?)) } else { None };

        let old: Vec<u64> = self.manifest.tables.split_off(keep);
        self.manifest.next_id += 1;
        if merged.is_some() {
            self.manifest.tables.push(id);
        }
        if let Err(e) = self.manifest.store(&self.dir) {
            self.poisoned = true;
            return Err(e);
        }
        self.tables.truncate(keep);
        self.tables.extend(merged);
        for id in old {
            // best effort: a scan may still hold the file open; the next open removes leftovers
            let _ = std::fs::remove_file(table_path(&self.dir, id));
        }
        Ok(())
    }

    pub fn stats(&self) -> Stats {
        Stats {
            memtable_keys: self.mem.len(),
            tables: self.tables.len(),
            table_entries: self.tables.iter().map(|t| t.count).sum(),
            disk_bytes: self.tables.iter().map(|t| t.size).sum(),
        }
    }

    pub fn table_ids(&self) -> Vec<u64> {
        self.tables.iter().map(|t| t.id).collect()
    }
}

// Iterator over live keys: tombstones are hidden, the upper bound is enforced.
pub struct Scan {
    merge: Merge,
    end: Vec<u8>,
    done: bool,
}

impl Iterator for Scan {
    type Item = Result<(Vec<u8>, Vec<u8>)>;

    fn next(&mut self) -> Option<Self::Item> {
        while !self.done {
            match self.merge.next()? {
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
                Ok((k, _)) if !self.end.is_empty() && k >= self.end => self.done = true,
                Ok((k, Some(v))) => return Some(Ok((k, v))),
                Ok((_, None)) => {}
            }
        }
        None
    }
}
