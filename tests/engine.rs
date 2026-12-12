// Behaviour, crash recovery, corruption and randomized tests against an in-memory model.

use restash::{Batch, Db, Error, Options};
use std::collections::BTreeMap;
use std::path::PathBuf;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let path = std::env::temp_dir().join(format!("restash-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        Dir(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn small() -> Options {
    Options { memtable_bytes: 2048, sync_writes: false, compaction_width: 3 }
}

fn collect(db: &Db) -> Vec<(Vec<u8>, Vec<u8>)> {
    db.scan(b"", b"").map(Result::unwrap).collect()
}

// xorshift: reproducible randomness without dependencies
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

#[test]
fn put_get_delete_survive_reopen() {
    let dir = Dir::new("basic");
    {
        let mut db = Db::open(&dir.0, small()).unwrap();
        db.put(b"a", b"1").unwrap();
        db.put(b"b", b"2").unwrap();
        db.delete(b"a").unwrap();
    }
    let db = Db::open(&dir.0, small()).unwrap();
    assert_eq!(db.get(b"a").unwrap(), None);
    assert_eq!(db.get(b"b").unwrap(), Some(b"2".to_vec()));
}

#[test]
fn deletes_hide_older_tables_and_compaction_removes_them() {
    let dir = Dir::new("tombstone");
    let mut db = Db::open(&dir.0, small()).unwrap();
    db.put(b"gone", b"old").unwrap();
    db.flush().unwrap();
    db.delete(b"gone").unwrap();
    db.flush().unwrap();
    assert_eq!(db.get(b"gone").unwrap(), None);
    assert!(collect(&db).is_empty());
    db.compact().unwrap();
    assert_eq!(db.stats().tables, 0);
}

#[test]
fn scan_is_ordered_bounded_and_takes_the_newest_value() {
    let dir = Dir::new("scan");
    let mut db = Db::open(&dir.0, small()).unwrap();
    for i in 0..500 {
        db.put(format!("k{i:04}").as_bytes(), b"first").unwrap();
    }
    db.put(b"k0010", b"second").unwrap();
    let got: Vec<_> = db.scan(b"k0009", b"k0012").map(Result::unwrap).collect();
    assert_eq!(got.len(), 3);
    assert_eq!(got[1], (b"k0010".to_vec(), b"second".to_vec()));
}

#[test]
fn second_process_is_refused() {
    let dir = Dir::new("lock");
    let _db = Db::open(&dir.0, small()).unwrap();
    assert!(matches!(Db::open(&dir.0, small()), Err(Error::Locked)));
}

#[test]
fn oversized_keys_are_rejected_before_touching_disk() {
    let dir = Dir::new("big");
    let mut db = Db::open(&dir.0, small()).unwrap();
    assert!(matches!(db.put(&vec![0; 70_000], b""), Err(Error::TooLarge)));
    assert!(collect(&db).is_empty());
}

// Cut the log at every possible byte: each batch must be all there or completely absent.
#[test]
fn torn_log_recovers_whole_batches_at_every_cut() {
    let dir = Dir::new("torn");
    let big = Options { memtable_bytes: usize::MAX, sync_writes: false, compaction_width: 4 };
    let mut ends = vec![0u64];
    {
        let mut db = Db::open(&dir.0, big).unwrap();
        for i in 0..6 {
            let mut batch = Batch::default();
            batch.put(format!("a{i}"), "x").put(format!("b{i}"), "y");
            db.write(batch).unwrap();
            ends.push(std::fs::metadata(dir.0.join("wal.log")).unwrap().len());
        }
    }
    let full = std::fs::read(dir.0.join("wal.log")).unwrap();
    for cut in 0..=full.len() {
        std::fs::write(dir.0.join("wal.log"), &full[..cut]).unwrap();
        let db = Db::open(&dir.0, big).unwrap();
        let batches = ends.iter().filter(|&&e| e > 0 && e <= cut as u64).count();
        assert_eq!(collect(&db).len(), batches * 2, "cut at {cut}");
    }
}

// Flip every byte of the log: recovery may drop the torn tail but must never invent or change data.
#[test]
fn damaged_log_never_returns_wrong_data() {
    let dir = Dir::new("flip");
    let big = Options { memtable_bytes: usize::MAX, sync_writes: false, compaction_width: 4 };
    {
        let mut db = Db::open(&dir.0, big).unwrap();
        for i in 0..5 {
            db.put(format!("key{i}").as_bytes(), format!("value{i}").as_bytes()).unwrap();
        }
    }
    let full = std::fs::read(dir.0.join("wal.log")).unwrap();
    for at in 0..full.len() {
        let mut bad = full.clone();
        bad[at] ^= 0x40;
        std::fs::write(dir.0.join("wal.log"), &bad).unwrap();
        match Db::open(&dir.0, big) {
            Ok(db) => {
                for (i, (k, v)) in collect(&db).into_iter().enumerate() {
                    assert_eq!(k, format!("key{i}").into_bytes(), "byte {at}");
                    assert_eq!(v, format!("value{i}").into_bytes(), "byte {at}");
                }
            }
            Err(e) => assert!(matches!(e, Error::Corrupt(_))),
        }
    }
}

#[test]
fn damaged_table_is_reported_never_misread() {
    let dir = Dir::new("sst");
    let id;
    {
        let mut db = Db::open(&dir.0, small()).unwrap();
        for i in 0..40 {
            db.put(format!("k{i:03}").as_bytes(), b"value").unwrap();
        }
        db.compact().unwrap();
        id = db.table_ids()[0];
    }
    let path = dir.0.join(format!("{id:08}.sst"));
    let good = std::fs::read(&path).unwrap();
    for at in (0..good.len()).step_by(3) {
        let mut bad = good.clone();
        bad[at] ^= 1;
        std::fs::write(&path, &bad).unwrap();
        match Db::open(&dir.0, small()) {
            Ok(db) => {
                let items: Result<Vec<_>, _> = db.scan(b"", b"").collect();
                assert!(items.is_err(), "flip at {at} went unnoticed");
            }
            Err(e) => assert!(matches!(e, Error::Corrupt(_))),
        }
    }
}

#[test]
fn leftovers_of_a_crash_are_cleaned_up() {
    let dir = Dir::new("orphan");
    {
        Db::open(&dir.0, small()).unwrap().put(b"k", b"v").unwrap();
    }
    std::fs::write(dir.0.join("00000099.sst"), b"half written").unwrap();
    std::fs::write(dir.0.join("MANIFEST.tmp"), b"junk").unwrap();
    let db = Db::open(&dir.0, small()).unwrap();
    assert!(!dir.0.join("00000099.sst").exists() && !dir.0.join("MANIFEST.tmp").exists());
    assert_eq!(db.get(b"k").unwrap(), Some(b"v".to_vec()));
}

// Random puts, deletes, batches, flushes, compactions and reopens checked against a BTreeMap.
#[test]
fn random_operations_match_a_model() {
    let total: u64 = std::env::var("FUZZ_OPS").ok().and_then(|v| v.parse().ok()).unwrap_or(30_000);
    let dir = Dir::new("model");
    let mut db = Db::open(&dir.0, small()).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut rng = Rng(0x9e37_79b9);
    for step in 0..total {
        let key = format!("k{}", rng.below(600)).into_bytes();
        match rng.below(100) {
            0..=49 => {
                let value = vec![rng.below(256) as u8; rng.below(60) as usize];
                db.put(&key, &value).unwrap();
                model.insert(key, value);
            }
            50..=69 => {
                db.delete(&key).unwrap();
                model.remove(&key);
            }
            70..=94 => assert_eq!(db.get(&key).unwrap(), model.get(&key).cloned(), "step {step}"),
            95 => {
                let mut end = key.clone();
                end.push(b'9');
                let got: Vec<_> = db.scan(&key, &end).map(Result::unwrap).collect();
                let want: Vec<_> = model.range(key..end).map(|(k, v)| (k.clone(), v.clone())).collect();
                assert_eq!(got, want, "step {step}");
            }
            96 => db.flush().unwrap(),
            97 if rng.below(10) == 0 => db.compact().unwrap(),
            98 if rng.below(5) == 0 => {
                drop(db);
                db = Db::open(&dir.0, small()).unwrap();
            }
            _ => {}
        }
    }
    let want: Vec<_> = model.into_iter().collect();
    assert_eq!(collect(&db), want);
}
