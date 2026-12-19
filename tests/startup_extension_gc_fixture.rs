//! An opt-in measurement of the actual extension-store GC called at startup.
//! This is an operation benchmark, not a browser or cold-disk measurement.
use std::{fs, path::Path, time::Instant};

use velocity_browser::{
    extensions::store,
    storage::{Db, PROFILE_SCHEMA},
};

fn write_files(dir: &Path, count: usize) {
    fs::create_dir_all(dir).unwrap();
    let contents = [0; 128];
    for index in 0..count {
        fs::write(dir.join(format!("file-{index}.js")), contents).unwrap();
    }
}

fn distribution(samples: &mut [f64]) -> (f64, f64, f64) {
    samples.sort_by(f64::total_cmp);
    (
        samples[0],
        samples[samples.len() / 2],
        samples[samples.len() - 1],
    )
}

#[test]
#[ignore = "opt-in filesystem operation benchmark; no Windows/CEF startup assertion"]
fn startup_extension_gc_fixture() {
    const RUNS: usize = 15;
    for (installed, stale_versions, files_per_version) in
        [(0, 0, 0), (12, 0, 0), (12, 2, 32), (12, 2, 256)]
    {
        let mut first_ms = Vec::new();
        let mut second_ms = Vec::new();
        for _ in 0..RUNS {
            let profile = tempfile::tempdir().unwrap();
            let root = store::root_of(profile.path());
            let db = Db::open(&profile.path().join("profile.db"), &PROFILE_SCHEMA).unwrap();
            let mut active = Vec::new();
            for index in 0..installed {
                let id = format!("{}{}", "a".repeat(31), char::from(b'b' + index as u8));
                let dir = "2.0-12345678";
                let home = root.join(&id);
                let current = home.join(dir);
                fs::create_dir_all(&current).unwrap();
                fs::write(current.join("manifest.json"), b"{}").unwrap();
                active.push(current.join("manifest.json"));
                for version in 0..stale_versions {
                    write_files(&home.join(format!("1.0-{version:08}")), files_per_version);
                }
                db.call(move |conn| {
                    conn.execute(
                        "INSERT INTO extensions
                        (id,name,version,directory,origin,manifest_version,
                         assessment,installed_at,updated_at)
                        VALUES (?1,?1,'2.0',?2,'folder',3,'{}',0,0)",
                        rusqlite::params![id, dir],
                    )?;
                    Ok(())
                })
                .unwrap();
            }
            // Two scans currently occur: one on the startup path and another
            // after warmup. Time the same DB call, with and without leftovers.
            for (series, expected) in [
                (&mut first_ms, installed * stale_versions),
                (&mut second_ms, 0),
            ] {
                let root = root.clone();
                let start = Instant::now();
                let removed = db
                    .call(move |conn| store::collect_garbage(conn, &root))
                    .unwrap();
                series.push(start.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(removed, expected);
                assert!(active.iter().all(|manifest| manifest.is_file()));
            }
        }
        let (first_min, first_median, first_max) = distribution(&mut first_ms);
        let (second_min, second_median, second_max) = distribution(&mut second_ms);
        println!(
            "{installed} active; {} stale dirs; {files_per_version} files/dir;             first pass {first_median:.3} [{first_min:.3}–{first_max:.3}] ms;             second pass {second_median:.3} [{second_min:.3}–{second_max:.3}] ms; n={RUNS}",
            installed * stale_versions,
        );
    }
}
