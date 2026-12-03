//! The graphics adapters of this computer, as Windows lists them (DXGI).
//!
//! The web engine chooses the adapter it draws with itself - WebView2 offers
//! no way to choose it, only to switch the GPU off for the whole engine
//! (`--disable-gpu`). So this is diagnostics: what there is, in the order
//! Windows offers it (the first hardware adapter is the one a program gets
//! unless the user chose otherwise in Windows' graphics settings), with no
//! claim about which one the engine actually uses.

use serde::Serialize;

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    /// What the driver calls it ("NVIDIA GeForce RTX 4060 Laptop GPU").
    pub name: String,
    /// Who makes it, as a word the page can show ("nvidia", "amd", "intel",
    /// "qualcomm", "microsoft", "other").
    pub vendor: &'static str,
    pub vendor_id: u32,
    pub device_id: u32,
    /// Memory of its own, bytes (0 for most integrated adapters).
    pub dedicated_memory: u64,
    /// System memory it may borrow, bytes.
    pub shared_memory: u64,
    /// A software renderer (Microsoft Basic Render Driver): drawing on the
    /// processor.
    pub software: bool,
    /// The first hardware adapter Windows lists: the one a program gets
    /// by default.
    pub primary: bool,
}

/// The maker of an adapter, from its PCI vendor id.
pub fn vendor_of(vendor_id: u32) -> &'static str {
    match vendor_id {
        0x10DE => "nvidia",
        // ATI's id, which AMD's graphics kept, and AMD's own.
        0x1002 | 0x1022 => "amd",
        0x8086 => "intel",
        0x5143 => "qualcomm",
        0x1414 => "microsoft",
        _ => "other",
    }
}

/// Microsoft Basic Render Driver: drawing on the processor (WARP). A virtual
/// machine without a driver for its graphics lists it first, without the
/// software flag, and then again with it.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_basic_render_driver(vendor_id: u32, device_id: u32) -> bool {
    vendor_id == 0x1414 && device_id == 0x8C
}

/// Marks the first hardware adapter as the primary one.
fn mark_primary(adapters: &mut [Adapter]) {
    if let Some(first) = adapters.iter_mut().find(|adapter| !adapter.software) {
        first.primary = true;
    }
}

/// The adapters, read once per run (they do not change while it runs,
/// short of a device being plugged in).
pub fn adapters() -> Vec<Adapter> {
    static ADAPTERS: std::sync::OnceLock<Vec<Adapter>> = std::sync::OnceLock::new();
    ADAPTERS
        .get_or_init(|| {
            let mut adapters = read_adapters();
            mark_primary(&mut adapters);
            adapters
        })
        .clone()
}

#[cfg(windows)]
fn read_adapters() -> Vec<Adapter> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    };
    let mut found = Vec::new();
    // SAFETY: plain DXGI calls; every interface is released when dropped.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return found;
        };
        // DXGI ends the list with DXGI_ERROR_NOT_FOUND; a computer with more
        // than a handful of adapters is not a real case.
        for index in 0..16 {
            let Ok(adapter) = factory.EnumAdapters1(index) else {
                break;
            };
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            let length = desc
                .Description
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(desc.Description.len());
            found.push(Adapter {
                name: String::from_utf16_lossy(&desc.Description[..length])
                    .trim()
                    .to_string(),
                vendor: vendor_of(desc.VendorId),
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                dedicated_memory: desc.DedicatedVideoMemory as u64,
                shared_memory: desc.SharedSystemMemory as u64,
                software: desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0
                    || is_basic_render_driver(desc.VendorId, desc.DeviceId),
                primary: false,
            });
        }
    }
    found
}

#[cfg(not(windows))]
fn read_adapters() -> Vec<Adapter> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(name: &str, vendor_id: u32, software: bool) -> Adapter {
        Adapter {
            name: name.into(),
            vendor: vendor_of(vendor_id),
            vendor_id,
            device_id: 1,
            dedicated_memory: 0,
            shared_memory: 0,
            software,
            primary: false,
        }
    }

    #[test]
    fn makers_are_known_by_their_pci_ids() {
        assert_eq!(vendor_of(0x10DE), "nvidia");
        assert_eq!(vendor_of(0x1002), "amd");
        assert_eq!(vendor_of(0x1022), "amd");
        assert_eq!(vendor_of(0x8086), "intel");
        assert_eq!(vendor_of(0x5143), "qualcomm");
        assert_eq!(vendor_of(0x1414), "microsoft");
        assert_eq!(vendor_of(0x1234), "other");
    }

    #[test]
    fn the_primary_adapter_is_the_first_one_that_is_hardware() {
        // As a laptop lists them: the integrated one first, then the
        // discrete one, then Windows' software renderer.
        let mut adapters = vec![
            adapter("Intel(R) UHD Graphics", 0x8086, false),
            adapter("NVIDIA GeForce RTX 4060 Laptop GPU", 0x10DE, false),
            adapter("Microsoft Basic Render Driver", 0x1414, true),
        ];
        mark_primary(&mut adapters);
        let primary: Vec<bool> = adapters.iter().map(|a| a.primary).collect();
        assert_eq!(primary, [true, false, false]);

        // A machine without a driver for its card (a virtual machine): only
        // the software renderer, and nothing is primary.
        let mut software = vec![adapter("Microsoft Basic Render Driver", 0x1414, true)];
        mark_primary(&mut software);
        assert!(!software[0].primary);
    }

    #[test]
    fn the_basic_render_driver_is_software_whatever_its_flags() {
        // As DXGI lists the adapters of a virtual machine without a graphics
        // driver (seen on the CI machines): the software renderer twice.
        assert!(is_basic_render_driver(0x1414, 0x8C));
        assert!(!is_basic_render_driver(0x1414, 0x8D));
        assert!(!is_basic_render_driver(0x10DE, 0x8C));
    }

    #[test]
    fn the_page_gets_the_words_it_shows() {
        let value = serde_json::to_value(adapter("Intel(R) Arc(TM) A770", 0x8086, false)).unwrap();
        assert_eq!(value["vendor"], "intel");
        assert_eq!(value["name"], "Intel(R) Arc(TM) A770");
        assert_eq!(value["software"], false);
    }

    #[test]
    fn reading_the_adapters_never_fails() {
        // Whatever the machine has (none here, outside Windows), the call
        // answers, and the same twice.
        assert_eq!(adapters(), adapters());
    }
}
