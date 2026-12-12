# restash

An embeddable key-value storage engine: the part of a database that decides what is on disk and makes sure it is still there after a power cut. It is a log-structured merge tree, the design behind RocksDB, LevelDB and Cassandra, written from scratch.

Rust, standard library only.

---

## What problem it solves

Writing data to a file is easy. Writing it so that a crash in the middle never leaves a half record, a corrupted byte is reported instead of returned as if it were real, and writes stay fast as the data grows, is the hard part. restash handles that part for you.

```
write ──▶ write-ahead log ──▶ memtable ──(full)──▶ sorted table ──▶ compaction
read  ──▶ memtable ──▶ newest table ──▶ … ──▶ oldest table
```

## Features

| | |
|---|---|
| **Atomic batches** | Several writes that either all survive a crash or none of them. |
| **Crash recovery** | A torn write at the end of the log is cut off; damage anywhere else is an error, never silently skipped. |
| **Checksums everywhere** | Log headers, log payloads, data blocks, index, filter, footer and manifest. |
| **Bloom filters** | A lookup for a missing key usually reads nothing from disk. |
| **Range scans** | Ordered iteration merging memory and every table, newest value wins. |
| **Size-tiered compaction** | Neighbouring tables of similar size are merged; deleted keys are dropped only when nothing older could bring them back. |
| **Atomic manifest** | The set of live tables is replaced by rename; leftovers of a crash are cleaned on open. |
| **One process at a time** | A file lock refuses a second writer. |

## Library

```rust
let mut db = restash::Db::open("data", restash::Options::default())?;
db.put(b"user:1", b"ada")?;

let mut batch = restash::Batch::default();
batch.put("balance:1", "90").put("balance:2", "110");
db.write(batch)?;                                   // both or neither

for item in db.scan(b"user:", b"user;") {
    let (key, value) = item?;
}
```

## Command line

```bash
cargo build --release
restash data put greeting hello
restash data get greeting
restash data scan
restash data stats
restash scratch bench 500000
```

## Performance

500,000 keys with 100 byte values on a desktop, fsync off: **161,000 writes per second, 66,000 random reads per second**. With `sync_writes` on (the default) every write waits for the disk, so the disk sets the pace: group your writes in batches.

## Tested by breaking it

- **Model test:** random puts, deletes, reads, range scans, flushes, compactions and reopens compared with an in-memory map. Measured run: **3 million operations, no divergence.**
- **Torn writes:** the log is cut at every possible byte; each batch is recovered whole or not at all.
- **Bit rot:** bytes are flipped across the log and the tables; the result is the right data or a `Corrupt` error.
- **Crash leftovers, locking, size limits.**

```bash
cargo test --release
FUZZ_OPS=3000000 cargo test --release random_operations    # about a quarter of an hour
```

## File formats

| File | Content |
|---|---|
| `wal.log` | frames of `[length][crc of length][crc of payload][records]` |
| `NNNNNNNN.sst` | data blocks of about 4 KiB, bloom filter, index, 44 byte footer |
| `MANIFEST` | the live tables, with its own checksum |

## Known limits

- Single writer, synchronous: compaction runs inside the write that triggers it.
- No block cache beyond the operating system's, and no compression.
- A scan copies the matching part of the memtable when it starts.
- CRC detects accidents, not tampering.

## License

MIT, see [LICENSE](LICENSE).
