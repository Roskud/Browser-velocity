//! Servo's resources, given by the browser: Servo's own files
//! (`resources/servo`, MPL-2.0), except the pages shown for a failed load,
//! which are the browser's (`neterror`).

use std::path::PathBuf;

use servo::resources::{Resource, ResourceReaderMethods};

struct Reader;

impl ResourceReaderMethods for Reader {
    fn read(&self, resource: Resource) -> Vec<u8> {
        match resource {
            Resource::NetErrorHTML => crate::neterror::page("net"),
            Resource::BadCertHTML => crate::neterror::page("cert"),
            Resource::BluetoothBlocklist => {
                include_bytes!("../resources/servo/gatt_blocklist.txt").to_vec()
            }
            Resource::DomainList => {
                include_bytes!("../resources/servo/public_domains.txt").to_vec()
            }
            Resource::HstsPreloadList => {
                include_bytes!("../resources/servo/hsts_preload.fstmap").to_vec()
            }
            Resource::BrokenImageIcon => include_bytes!("../resources/servo/rippy.png").to_vec(),
            Resource::CrashHTML => include_bytes!("../resources/servo/crash.html").to_vec(),
            Resource::DirectoryListingHTML => {
                include_bytes!("../resources/servo/directory-listing.html").to_vec()
            }
            Resource::AboutMemoryHTML => {
                include_bytes!("../resources/servo/about-memory.html").to_vec()
            }
            Resource::DebuggerJS => include_bytes!("../resources/servo/debugger.js").to_vec(),
            Resource::JsonViewerHTML => {
                include_bytes!("../resources/servo/json-viewer.html").to_vec()
            }
        }
    }

    fn sandbox_access_files(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    fn sandbox_access_files_dirs(&self) -> Vec<PathBuf> {
        Vec::new()
    }
}

servo::submit_resource_reader!(&Reader);
