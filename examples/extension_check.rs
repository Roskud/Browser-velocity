//! One-off diagnostic, not part of the build: runs real .crx packages
//! fetched from the Chrome Web Store through the same parsing and
//! permission-assessment path `extensions::commands` uses, to see whether
//! Velocity's own code handles real, popular extensions' actual manifests -
//! not whether the Windows CEF engine then runs them (that needs real Windows).
//!
//!   cargo run --example extension_check -- a.crx b.crx ...

use velocity_browser::extensions::package::Package;

fn main() {
    let mut had_error = false;
    for path in std::env::args().skip(1) {
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) => {
                eprintln!("{path}: could not read: {err}");
                had_error = true;
                continue;
            }
        };
        println!("=== {path} ({} bytes) ===", bytes.len());
        match Package::from_bytes(&bytes, &["en", "ru"]) {
            Ok(package) => {
                let m = &package.manifest;
                println!(
                    "  ok: raw-name {:?} resolved {:?} v{} (manifest_version {})",
                    m.name, package.name, m.version, m.manifest_version
                );
                println!("  resolved description: {:?}", package.description);
                println!("  id: {}", package.id);
                println!(
                    "  permissions: {:?}",
                    if m.permissions.is_empty() {
                        vec!["(none)".to_string()]
                    } else {
                        m.permissions.clone()
                    }
                );
                println!("  optional_permissions: {:?}", m.optional_permissions);
                println!("  host patterns: {} entries", m.hosts.len());
                for h in m.hosts.iter().take(5) {
                    println!("    {h}");
                }
                if m.hosts.len() > 5 {
                    println!("    ... and {} more", m.hosts.len() - 5);
                }
                println!("  options_page: {:?}", m.options_page);
                println!("  has_background: {}", m.has_background);
                println!("  assessment:");
                println!("    blockers: {:?}", package.assessment.blockers);
                println!("    sites: {:?}", package.assessment.sites);
                println!(
                    "    files (local-file access): {}",
                    package.assessment.files
                );
                println!("    warnings: {:?}", package.assessment.warnings);
                println!(
                    "    other (unrecognized API perms): {:?}",
                    package.assessment.other
                );
                println!(
                    "    files in package: {} ({} bytes, {} left out)",
                    package.file_names().count(),
                    package.total_bytes,
                    package.left_out
                );
            }
            Err(err) => {
                println!("  FAILED TO PARSE: {err}");
                had_error = true;
            }
        }
    }
    if had_error {
        std::process::exit(1);
    }
}
