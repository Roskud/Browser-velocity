//! Offline microbenchmarks using only generated data and a temporary directory.
//! cargo run --locked --example startup_caches
use std::{fs, hint::black_box, time::Instant};
use velocity_browser::{extensions::store, history, storage};

fn median<T>(mut work: impl FnMut() -> T) -> u128 {
    let mut samples = [0; 9];
    for sample in &mut samples {
        let start = Instant::now();
        for _ in 0..5 {
            black_box(work());
        }
        *sample = start.elapsed().as_micros() / 5;
    }
    samples.sort_unstable();
    samples[4]
}

fn main() {
    let db = storage::open_memory_connection(&storage::PROFILE_SCHEMA).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for n in 0..32 {
        let id = format!(
            "{}{}{}",
            "a".repeat(30),
            char::from(b'a' + n / 16),
            char::from(b'a' + n % 16)
        );
        let folder = root.join(&id).join("1.0-bench");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("manifest.json"), b"{}").unwrap();
        db.execute(
            "INSERT INTO extensions(id,name,version,directory,origin,manifest_version,
              assessment,icon,installed_at,updated_at) VALUES(?1,?1,'1.0','1.0-bench','folder',3,?2,?3,1,1)",
            rusqlite::params![id, r#"{"sites":["https://example.org"]}"#, "x".repeat(65536)],
        ).unwrap();
    }
    let ext = median(|| {
        let result = store::installed_and_wanted(&db, root).unwrap();
        assert_eq!((result.0.len(), result.1.len()), (32, 32));
        result
    });
    println!("32 extensions: {ext} us");
    let icon = "a".repeat(8192);
    for n in 0..4000 {
        db.execute(
            "INSERT INTO favicons(host,data,updated_at) VALUES (?1,?2,?3)",
            rusqlite::params![format!("s{n:04}.test"), icon, (n * 1879) % 4000],
        )
        .unwrap();
    }
    let query = |sql: &str| {
        let mut stmt = db.prepare(sql).unwrap();
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    };
    let old = "SELECT host, data FROM favicons ORDER BY updated_at DESC LIMIT 400";
    let current = || history::startup_favicons(&db).unwrap();
    assert_eq!(query(old), current());
    println!("400 cached icons, original: {} us", median(|| query(old)));
    println!("400 cached icons, current: {} us", median(current));
}
