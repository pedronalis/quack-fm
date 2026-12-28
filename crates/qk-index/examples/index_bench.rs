//! Headless index-only benchmark. Run against a disposable database, never the live index.
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn cpu_seconds() -> f64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a valid initialized mutable `timespec` for this call.
    unsafe {
        libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time);
    }
    time.tv_sec as f64 + time.tv_nsec as f64 / 1e9
}

fn watch_count() -> usize {
    std::fs::read_dir("/proc/self/fdinfo")
        .unwrap()
        .flatten()
        .filter_map(|file| std::fs::read_to_string(file.path()).ok())
        .map(|text| text.matches("inotify wd:").count())
        .sum()
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let db = PathBuf::from(args.next().expect("database path"));
    let roots = args.map(PathBuf::from).collect();
    let observer = rusqlite::Connection::open(&db).unwrap();
    let ready_saved = observer
        .query_row("SELECT complete FROM index_state WHERE id=1", [], |r| {
            r.get::<_, bool>(0)
        })
        .unwrap_or(false);
    let expected = if ready_saved { "2" } else { "1" };
    let ready_count: usize = std::env::var("READY_COUNT")
        .unwrap_or_else(|_| expected.into())
        .parse()
        .unwrap();
    let data_version: i64 = observer
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap();
    let io_before = std::fs::read_to_string("/proc/self/io").unwrap();
    let started = Instant::now();
    let cpu_before = cpu_seconds();
    let (tx, rx) = mpsc::channel();
    let handle = qk_index::spawn_indexer(
        db.clone(),
        qk_index::IndexerOptions {
            roots,
            hidden: std::env::var("INDEX_HIDDEN").as_deref() == Ok("1"),
            tag_bits: std::sync::Arc::new(qk_core::tags::bits(&qk_core::tags::default_tags())),
            exclude: Vec::new(),
        },
        None,
        tx,
        || {},
    );
    for n in 1..=ready_count {
        loop {
            match rx
                .recv_timeout(Duration::from_secs(1800))
                .expect("indexer timed out")
            {
                qk_index::IndexEvent::Ready { total } => {
                    let version_at_ready: i64 = observer
                        .query_row("PRAGMA data_version", [], |r| r.get(0))
                        .unwrap();
                    println!(
                        "ready_{n}_data_version_delta={}",
                        version_at_ready - data_version
                    );
                    println!(
                        "ready_{n}_s={:.6}\nrows={total}",
                        started.elapsed().as_secs_f64()
                    );
                    println!(
                        "ready_{n}_cpu_s={:.6}\nready_{n}_watches={}",
                        cpu_seconds() - cpu_before,
                        watch_count()
                    );
                    let reader = qk_index::IndexReader::open(&db).unwrap();
                    let search = Instant::now();
                    let hits = reader.search("rel", 200);
                    println!(
                        "ready_{n}_search_ms={:.3}\nhits={}",
                        search.elapsed().as_secs_f64() * 1000.,
                        hits.len()
                    );
                    break;
                }
                qk_index::IndexEvent::Error(error) => panic!("{error}"),
                _ => {}
            }
        }
    }
    println!("io_before={}", io_before.replace('\n', ";"));
    println!(
        "data_version_delta={}",
        observer
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
            - data_version
    );
    println!(
        "process_io={}",
        std::fs::read_to_string("/proc/self/io")
            .unwrap()
            .replace('\n', ";")
    );
    println!(
        "process_stat={}",
        std::fs::read_to_string("/proc/self/stat").unwrap()
    );
    handle.stop();
    drop(observer);
    let connection = rusqlite::Connection::open(&db).unwrap();
    connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    println!("db_bytes={}", std::fs::metadata(&db).unwrap().len());
    // Startup trials must not evict directory metadata with an unrelated full
    // LIKE table scan between successive openings. Keep that probe opt-out.
    if std::env::var("OPEN_ONLY").as_deref() == Ok("1") {
        println!("open_only=1");
        return;
    }
    for (name, sql) in [
        ("fts", "SELECT e.path FROM entries_fts JOIN entries e ON e.id=entries_fts.rowid WHERE entries_fts MATCH '\"rel\"*' ORDER BY rank LIMIT 200"),
        ("like", "SELECT path FROM entries WHERE name LIKE '%rel%' ORDER BY mtime DESC LIMIT 200"),
    ] {
        let start = Instant::now();
        let mut stmt = connection.prepare(sql).unwrap();
        let result = stmt.query_map([], |_| Ok(())).unwrap().collect::<Result<Vec<_>, _>>();
        println!("{name}_ms={:.3}\n{name}_result={:?}", start.elapsed().as_secs_f64() * 1000., result.map(|v| v.len()));
    }
}
