//! Reproducible, offline measurements of Rust work only. Compare like profiles.
//! cargo run --locked --example restore_timing
use std::{hint::black_box, time::Instant};
use velocity_browser::{
    history, storage,
    tabs::session::{restore_window, SessionTab, SessionWindow},
};

fn median(mut run: impl FnMut(), repetitions: usize) -> u128 {
    let mut samples = [0; 7];
    for time in &mut samples {
        let start = Instant::now();
        for _ in 0..repetitions {
            run();
        }
        *time = start.elapsed().as_nanos() / repetitions as u128;
    }
    samples.sort_unstable();
    samples[3]
}

fn main() {
    for size in [1, 10, 20, 50, 100] {
        let window = SessionWindow {
            tabs: (0..size)
                .map(|i| SessionTab {
                    url: format!("https://s{}.example.com/docs/page/{i}?q=abc", i % 10),
                    title: format!("Document {i}"),
                    context: "default".into(),
                    pinned: i % 10 == 0,
                    zoom: 1.0,
                    last_active_ms: i as i64,
                })
                .collect(),
            active: size - 1,
            placement: None,
        };
        let ns = median(
            || {
                let strip = restore_window(black_box(&window));
                assert_eq!(strip.len(), size);
                assert_eq!(strip.active().unwrap().url, window.tabs[size - 1].url);
                black_box(strip);
            },
            500 / size,
        );
        println!("{size} tabs: {ns} ns");
    }
    let db = storage::open_memory_connection(&storage::PROFILE_SCHEMA).unwrap();
    let hosts: Vec<_> = (0..1000).map(|i| format!("s{i}.example")).collect();
    for host in hosts.iter().step_by(2) {
        db.execute(
            "INSERT INTO favicons(host,data,updated_at) VALUES(?1,?2,1)",
            rusqlite::params![host, "a".repeat(1024)],
        )
        .unwrap();
    }
    let ns = median(
        || {
            let icons = history::favicons_of(&db, black_box(&hosts)).unwrap();
            assert_eq!(icons.len(), 500);
            black_box(icons);
        },
        10,
    );
    println!("1000 icon lookups: {ns} ns");
}
