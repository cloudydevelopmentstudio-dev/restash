// Command line front end: restash <dir> <command>.

use restash::{Db, Options};
use std::time::Instant;

const USAGE: &str = "usage: restash <dir> put <key> <value> | get <key> | del <key> | scan [start] [end] | compact | stats | bench [n]";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("restash: {e}");
        std::process::exit(1);
    }
}

fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let [dir, command @ ..] = words.as_slice() else { return Err(USAGE.into()) };
    let options = Options { sync_writes: command.first() != Some(&"bench"), ..Options::default() };
    let mut db = Db::open(dir, options)?;
    match command {
        ["put", k, v] => db.put(k.as_bytes(), v.as_bytes())?,
        ["get", k] => match db.get(k.as_bytes())? {
            Some(v) => println!("{}", String::from_utf8_lossy(&v)),
            None => return Err("key not found".into()),
        },
        ["del", k] => db.delete(k.as_bytes())?,
        ["scan", range @ ..] => {
            let start = range.first().copied().unwrap_or("");
            let end = range.get(1).copied().unwrap_or("");
            for item in db.scan(start.as_bytes(), end.as_bytes()) {
                let (k, v) = item?;
                println!("{}\t{}", String::from_utf8_lossy(&k), String::from_utf8_lossy(&v));
            }
        }
        ["compact"] => db.compact()?,
        ["stats"] => println!("{:?}", db.stats()),
        ["bench", rest @ ..] => bench(&mut db, rest.first().map_or(Ok(200_000), |n| n.parse())?)?,
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

// Sequential writes then random reads, without fsync so the engine is what gets measured.
fn bench(db: &mut Db, n: u64) -> restash::Result<()> {
    let value = [b'x'; 100];
    let t = Instant::now();
    for i in 0..n {
        db.put(format!("key{i:012}").as_bytes(), &value)?;
    }
    println!("writes: {:.0}/s", n as f64 / t.elapsed().as_secs_f64());
    let t = Instant::now();
    let mut x = 0x2545_f491_4f6c_dd1du64;
    for _ in 0..n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        assert!(db.get(format!("key{:012}", x % n).as_bytes())?.is_some());
    }
    println!("reads:  {:.0}/s", n as f64 / t.elapsed().as_secs_f64());
    println!("{:?}", db.stats());
    Ok(())
}
