//! Fetching a real extension from a store: the Chrome Web Store or
//! Microsoft Edge Add-ons.
//!
//! The other tests fetch from servers the test kit starts. This one asks
//! the stores themselves, with the browser's own downloader and the
//! addresses the browser builds - so it needs the network, and is ignored
//! unless somebody asks for it.
//!
//! ```text
//! VELOCITY_REAL_STORE=ddkjiahejlhfcafbddmgiahcphecmpfh    # an identifier, or the address of a store's page
//! VELOCITY_REAL_STORE_KIND=edge_addons                    # optional: the store of an identifier alone
//! VELOCITY_REAL_STORE_PROXY=127.0.0.1:3128                # optional: an HTTP proxy to go through
//! VELOCITY_REAL_STORE_ENGINE=157.0.4341.60                # optional: the engine version the store is told
//! cargo test --test extension_real_store -- --ignored --nocapture
//! ```
//!
//! It fetches the package the way `extensions.fetch` does - for Edge
//! Add-ons, the update check over https, then the file over https where it
//! can be had and over plain http (pinned by its checksum) where it cannot -
//! and accepts it the way that command does: the signature must prove the
//! identifier that was asked for. Nothing is installed.

use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

use velocity_browser::{
    extensions::{
        package::Package,
        webstore::{self, Store},
    },
    proxy::{
        download::Fetcher,
        model::ProxyKind,
        upstream::{TlsSettings, Upstream},
    },
};

#[tokio::test]
#[ignore = "needs the network and names a real extension; see the top of the file"]
async fn a_real_extension_is_fetched_from_a_store() {
    let asked = std::env::var("VELOCITY_REAL_STORE")
        .expect("set VELOCITY_REAL_STORE to an identifier or the address of a store's page");
    let mut reference = webstore::parse_reference(&asked)
        .unwrap_or_else(|err| panic!("{asked:?} names no extension: {err}"));
    if let Ok(kind) = std::env::var("VELOCITY_REAL_STORE_KIND") {
        reference.store = Some(
            Store::from_source(&kind)
                .unwrap_or_else(|| panic!("{kind:?} is neither chrome_web_store nor edge_addons")),
        );
    }
    let engine = std::env::var("VELOCITY_REAL_STORE_ENGINE").ok();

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
                hysteria2: None,
            })
        });
    let visited = Arc::new(Mutex::new(Vec::new()));
    let seen = visited.clone();
    let fetcher = Fetcher::new(
        move |host: &str| {
            seen.lock().unwrap().push(host.to_string());
            Ok(proxy.clone())
        },
        TlsSettings::platform().expect("the platform's certificate verification"),
    );
    let started = Instant::now();
    let fetched = webstore::fetch(&fetcher, &reference, engine.as_deref())
        .await
        .unwrap_or_else(|err| {
            panic!(
                "the store did not hand out a package: {err} ({})",
                err.code()
            )
        });
    println!(
        "{} bytes from {} in {:.1} s{}, by way of {:?}",
        fetched.bytes.len(),
        fetched.store.source(),
        started.elapsed().as_secs_f64(),
        if fetched.plain {
            " (over plain http, checked by its checksum)"
        } else {
            ""
        },
        visited.lock().unwrap()
    );

    let package = Package::from_bytes(&fetched.bytes, &["ru", "en"])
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
        "a package from a store carries a signature that proves its identifier"
    );
    assert_eq!(
        package.id, reference.id,
        "the store handed out another extension than the one asked for"
    );
}
