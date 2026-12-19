//! Run with `cargo run --locked --release --example filter_timing`.
//! Synthetic CPU time for the built-in filter only, with no network or renderer.
use velocity_browser::privacy::{filter::FilterSet, netrules::Kind};
fn main() {
    use std::{hint::black_box, time::Instant};
    let set = FilterSet::builtin();
    let hosts = [
        "shop.example.com",
        "images.example.com",
        "cdn.example.net",
        "doubleclick.net",
    ];
    let urls = hosts.map(|h| format!("https://{h}/product/12345/photo.webp"));
    let mut times = Vec::with_capacity(7);
    for _ in 0..7 {
        let now = Instant::now();
        let mut blocked = 0;
        for i in 0..500000 {
            blocked += set.should_block_url(
                black_box(&urls[i % 4]),
                black_box(hosts[i % 4]),
                "https://shop.example.com/product/",
                black_box(hosts[0]),
                Kind::Image,
            ) as u32;
        }
        times.push(now.elapsed().as_micros());
        assert_eq!(blocked, 125000);
    }
    times.sort();
    println!("500k requests (us) {:?} median {}", times, times[3]);
}
