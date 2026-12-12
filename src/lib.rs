// restash: an embeddable key-value store built as a log-structured merge tree.
//
//   write ──► write-ahead log ──► memtable ──(full)──► sorted table on disk
//   read  ──► memtable ──► newest table ──► ... ──► oldest table
//
// Tables are immutable. Compaction merges neighbouring tables and drops overwritten
// and deleted keys.

mod checksum;
mod db;
mod error;
mod format;
mod manifest;
mod merge;
mod table;
mod wal;

pub use db::{Batch, Db, Options, Scan, Stats};
pub use error::{Error, Result};
