//! Fetching a real extension from the Chrome Web Store.
//!
//! The other tests fetch from servers the test kit starts. This one asks
//! the store itself, with the browser's own downloader and the address the
//! browser builds - so it needs the network, and is ignored unless somebody
//! asks for it.
//!
//! ```text
//! VELOCITY_REAL_STORE=ddkjiahejlhfcafbddmgiahcphecmpfh    # an identifier, or the address of the store page
//! VELOCITY_REAL_STORE_PROXY=127.0.0.1:3128                # optional: an HTTP proxy to go through
//! VELOCITY_REAL_STORE_ENGINE=157.0.4341.60                # optional: the engine version the store is told
//! cargo test --test extension_real_store -- --ignored --nocapture
//! ```
//!
//! It fetches the package the way `extensions.fetch` does, and accepts it
//! the way that command does: the signature must prove the identifier that
//! was asked for. Nothing is installed.

use std::{sync::Arc, time::Duration};

use velocity_browser::{
    extensions::{
        package::{Package, MAX_PACKAGE_BYTES},
        webstore,
    },
    proxy::{
        download::download,
        model::ProxyKind,
        upstream::{TlsSettings, Upstream},
    },
};

#[tokio::test]
#[ignore = "needs the network and names a real extension; see the top of the file"]
async fn a_real_extension_is_fetched_from_the_store() {
    let asked = std::env::var("VELOCITY_REAL_STORE")
        .expect("set VELOCITY_REAL_STORE to an identifier or the address of a store page");
    let reference = webstore::parse_reference(&asked)
        .unwrap_or_else(|err| panic!("{asked:?} names no extension: {err}"));
    let engine = std::env::var("VELOCITY_REAL_STORE_ENGINE").ok();
    let address = webstore::package_address(&reference, engine.as_deref());
    println!("asking {address}");

    let proxy = std::env::var("VELOCITY_REAL_STORE_PROXY")
        .ok()
        .map(|proxy| {
            let (host, port) = proxy
                .rsplit_once(':')
                .unwrap_or_else(|| panic!("VELOCITY_REAL_STORE_PROXY is host:port, not {proxy:?}"));
            Arc::new(Upstream {
                id: 1,
                name: "the proxy of this test".into(),
                kind: ProxyKind::Http,
                host: host.to_string(),
                port: port.parse().expect("the port of the proxy"),
                credentials: None,
                vless: None,
            })
        });
    let visited = std::sync::Mutex::new(Vec::new());
    let route_for = |host: &str| {
        visited.lock().unwrap().push(host.to_string());
        Ok(proxy.clone())
    };
    let tls = TlsSettings::platform().expect("the platform's certificate verification");
    let started = std::time::Instant::now();
    let bytes = download(
        &address,
        &route_for,
        &tls,
        "Velocity-Browser",
        MAX_PACKAGE_BYTES as usize,
        Duration::from_secs(180),
    )
    .await
    .unwrap_or_else(|err| {
        panic!(
            "the store did not hand out a package: {err} ({})",
            err.code()
        )
    });
    println!(
        "{} bytes in {:.1} s, by way of {:?}",
        bytes.len(),
        started.elapsed().as_secs_f64(),
        visited.lock().unwrap()
    );

    let package = Package::from_bytes(&bytes, &["ru", "en"])
        .unwrap_or_else(|err| panic!("the package was not accepted: {err} ({})", err.code()));
    println!(
        "{} {} (manifest version {}), {} files",
        package.name,
        package.manifest.version,
        package.manifest.manifest_version,
        package.file_count()
    );
    assert!(
        package.verified,
        "a package from the store carries a signature that proves its identifier"
    );
    assert_eq!(
        package.id, reference.id,
        "the store handed out another extension than the one asked for"
    );
}
