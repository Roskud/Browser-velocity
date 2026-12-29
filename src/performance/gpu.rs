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

/// The adapters the kernel's DRM lists (Linux), named from the PCI id
/// database when the system has one.
#[cfg(not(windows))]
fn read_adapters() -> Vec<Adapter> {
    let ids = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"]
        .iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();
    drm_adapters(std::path::Path::new("/sys/class/drm"), &ids)
}

/// Drivers of display devices that draw nothing themselves: a firmware
/// frame buffer, a virtual machine's plain display, the kernel's own test
/// device. With them the engine draws on the processor.
const NO_3D_DRIVERS: &[&str] = &[
    "simpledrm",
    "efifb",
    "vkms",
    "bochs-drm",
    "cirrus",
    "hyperv_drm",
    "qxl",
];

/// One adapter per DRM card under `root` (`card0`, not its connectors such
/// as `card0-HDMI-A-1`): its PCI ids, its driver, the memory amdgpu tells,
/// and whether the firmware started on it (`boot_vga`).
#[cfg_attr(windows, allow(dead_code))]
fn drm_adapters(root: &std::path::Path, pci_ids: &str) -> Vec<Adapter> {
    let read = |path: std::path::PathBuf| std::fs::read_to_string(path).ok();
    let hex = |text: Option<String>| {
        text.and_then(|text| {
            let trimmed = text.trim();
            let raw = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
                .unwrap_or(trimmed);
            u32::from_str_radix(raw, 16).ok()
        })
    };
    let mut cards: Vec<_> = std::fs::read_dir(root)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| {
                    name.strip_prefix("card")
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                })
                .collect()
        })
        .unwrap_or_default();
    cards.sort();
    let mut adapters = Vec::new();
    for card in cards {
        let device = root.join(&card).join("device");
        let (Some(vendor_id), Some(device_id)) = (
            hex(read(device.join("vendor"))),
            hex(read(device.join("device"))),
        ) else {
            continue;
        };
        let driver = std::fs::read_link(device.join("driver"))
            .ok()
            .and_then(|link| link.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let name = pci_name(pci_ids, vendor_id, device_id)
            .unwrap_or_else(|| format!("{vendor_id:04x}:{device_id:04x}"));
        let name = if driver.is_empty() {
            name
        } else {
            format!("{name} ({driver})")
        };
        let dedicated_memory = read(device.join("mem_info_vram_total"))
            .and_then(|text| text.trim().parse::<u64>().ok())
            .unwrap_or(0);
        adapters.push(Adapter {
            name,
            vendor: vendor_of(vendor_id),
            vendor_id,
            device_id,
            dedicated_memory,
            shared_memory: 0,
            software: NO_3D_DRIVERS.contains(&driver.as_str()),
            primary: read(device.join("boot_vga")).is_some_and(|text| text.trim() == "1"),
        });
    }
    // The adapter the firmware started on comes first, as Windows lists
    // the one programs get by default first.
    adapters.sort_by_key(|adapter| !adapter.primary);
    for adapter in &mut adapters {
        adapter.primary = false;
    }
    adapters
}

/// The name the PCI id database gives a device ("Intel Corporation
/// CoffeeLake-S GT2 [UHD Graphics 630]"), if it lists it.
#[cfg_attr(windows, allow(dead_code))]
fn pci_name(pci_ids: &str, vendor_id: u32, device_id: u32) -> Option<String> {
    let vendor_key = format!("{vendor_id:04x}  ");
    let device_key = format!("\t{device_id:04x}  ");
    let mut lines = pci_ids
        .lines()
        .skip_while(|line| !line.starts_with(&vendor_key));
    let vendor = lines.next()?.get(6..)?.trim().to_string();
    for line in lines {
        if !line.starts_with('\t') && !line.starts_with('#') && !line.trim().is_empty() {
            break;
        }
        if let Some(device) = line.strip_prefix(&device_key) {
            return Some(format!("{vendor} {}", device.trim()));
        }
    }
    Some(vendor)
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

    #[test]
    fn linux_lists_its_drm_cards_with_their_names() {
        let root = std::env::temp_dir().join(format!("velocity-drm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let card = |name: &str, vendor: &str, device: &str, boot: &str| {
            let dir = root.join(name).join("device");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("vendor"), format!("{vendor}\n")).unwrap();
            std::fs::write(dir.join("device"), format!("{device}\n")).unwrap();
            std::fs::write(dir.join("boot_vga"), format!("{boot}\n")).unwrap();
        };
        card("card0", "0x10de", "0x2882", "0");
        card("card1", "0x8086", "0x3e92", "1");
        // A connector of a card is no card.
        std::fs::create_dir_all(root.join("card1-HDMI-A-1")).unwrap();
        let ids = "# comment\n10de  NVIDIA Corporation\n\t2882  AD107 [GeForce RTX 4060]\n\t\t1043 8873  subsystem\n\
                   8086  Intel Corporation\n\t3e92  CoffeeLake-S GT2 [UHD Graphics 630]\n";
        let adapters = drm_adapters(&root, ids);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(adapters.len(), 2);
        // The one the firmware started on first.
        assert_eq!(
            adapters[0].name,
            "Intel Corporation CoffeeLake-S GT2 [UHD Graphics 630]"
        );
        assert_eq!(adapters[0].vendor, "intel");
        assert_eq!(
            adapters[1].name,
            "NVIDIA Corporation AD107 [GeForce RTX 4060]"
        );
        assert_eq!(
            (adapters[1].vendor_id, adapters[1].device_id),
            (0x10de, 0x2882)
        );
        assert!(adapters.iter().all(|adapter| !adapter.software));
        // Unknown to the database: the ids stand in.
        assert_eq!(pci_name(ids, 0x1af4, 0x1050), None);
        assert_eq!(
            pci_name(ids, 0x10de, 0x1234).as_deref(),
            Some("NVIDIA Corporation")
        );
    }

    #[test]
    fn drm_adapters_handles_uppercase_hex_bad_files_and_empty_mark_primary() {
        let mut empty: Vec<Adapter> = Vec::new();
        mark_primary(&mut empty);
        assert!(empty.is_empty());

        let root = std::env::temp_dir().join(format!("velocity-drm-edge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let good = root.join("card0/device");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join("vendor"), "0X1002\n").unwrap();
        std::fs::write(good.join("device"), "0X744C\n").unwrap();
        std::fs::write(good.join("mem_info_vram_total"), "1024\n").unwrap();
        let bad = root.join("card1/device");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("vendor"), "not-hex\n").unwrap();
        std::fs::write(bad.join("device"), "0x1234\n").unwrap();
        let found = drm_adapters(&root, "");
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].vendor, "amd");
        assert_eq!(found[0].dedicated_memory, 1024);
        assert_eq!(found[0].name, "1002:744c");
    }
}
