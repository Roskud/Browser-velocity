//! Reading a real extension package.
//!
//! The other tests read packages made by the test kit, which shares the
//! reader's understanding of the format. This one reads a package made by
//! somebody else - a `.crx` from an extension store, or a ZIP archive - and
//! so needs one: it is ignored unless somebody points it at a file.
//!
//! ```text
//! VELOCITY_REAL_PACKAGE=/path/to/extension.crx
//! VELOCITY_REAL_PACKAGE_ID=ddkjiahejlhfcafbddmgiahcphecmpfh    # optional: the identifier the store gives it
//! cargo test --test extension_real_package -- --ignored --nocapture
//! ```
//!
//! It verifies the signature, compares the identifier, prints what the
//! extension asks for, and unpacks it into a temporary directory.

use velocity_browser::extensions::{
    manifest::Manifest,
    package::{Package, MAX_PACKAGE_BYTES},
};

#[test]
#[ignore = "needs a real extension package; see the top of the file"]
fn a_real_package_is_read() {
    let path = std::env::var("VELOCITY_REAL_PACKAGE")
        .expect("set VELOCITY_REAL_PACKAGE to a .crx or .zip file");
    let bytes = velocity_browser::extensions::package::read_limited(
        std::path::Path::new(&path),
        MAX_PACKAGE_BYTES,
    )
    .unwrap_or_else(|err| panic!("cannot read {path}: {err}"));
    let package = Package::from_bytes(&bytes, &["ru", "en"])
        .unwrap_or_else(|err| panic!("the package was not accepted: {err} ({})", err.code()));
    println!(
        "identifier: {} (proven by the signature: {})",
        package.id, package.verified
    );
    println!("name: {}", package.name);
    println!("description: {}", package.description);
    println!(
        "version {}, manifest version {}",
        package.manifest.version, package.manifest.manifest_version
    );
    println!(
        "{} files, {} bytes unpacked, {} left out",
        package.file_count(),
        package.total_bytes,
        package.left_out
    );
    println!(
        "options page: {:?}; popup: {:?}",
        package.manifest.options_page, package.manifest.popup_page
    );
    println!(
        "icon: {:?}",
        package
            .icon
            .as_ref()
            .map(|(kind, image)| (*kind, image.len()))
    );
    println!(
        "{}",
        serde_json::to_string_pretty(&package.assessment).unwrap()
    );
    if let Ok(expected) = std::env::var("VELOCITY_REAL_PACKAGE_ID") {
        assert_eq!(
            package.id, expected,
            "the identifier is not the one expected"
        );
        assert!(package.verified);
    }
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("extension");
    package.write_to(&target).unwrap();
    let written = Manifest::parse(&std::fs::read(target.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(written.version, package.manifest.version);
    assert!(written.key.is_some());
    // The store's own bookkeeping is not unpacked: the engine refuses an
    // unpacked extension that has it.
    assert!(!target.join("_metadata").exists());
}
