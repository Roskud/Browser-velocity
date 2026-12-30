//! Widevine CDM discovery and staging for CEF on Windows.
//!
//! Chromium's `widevine_cdm_component_installer` registers any valid versioned
//! package already present in `<root_cache_path>\WidevineCdm\<version>\` at
//! startup without requiring background network traffic. Because Velocity keeps
//! `--disable-background-networking` enabled for privacy and idle efficiency,
//! a brand-new profile has no `WidevineCdm` folder of its own.
//!
//! On Windows, Microsoft Edge (and often Chrome, Brave, Vivaldi, or Yandex
//! Browser) already ships a Google-signed `WidevineCdm` component on disk.
//! Before `cef::initialize`, this module looks for the newest compatible
//! `WidevineCdm` installed on the machine and stages it into
//! `<data_dir>\WidevineCdm\<version>\` if that profile does not already have
//! an equal or newer version.

use std::{
    fs,
    path::{Path, PathBuf},
};

/// Maximum `manifest.json` size accepted when inspecting a candidate CDM.
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

const PLATFORM_DIR: &str = "win_x64";

const CDM_BINARY: &str = "widevinecdm.dll";
const CDM_SIG: &str = "widevinecdm.dll.sig";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Candidate {
    version: [u32; 4],
    version_text: String,
    source_dir: PathBuf,
}

/// Ensures `<data_dir>\WidevineCdm\<version>\` contains a valid Widevine CDM
/// package when one is installed on this Windows machine. Failures are logged
/// and ignored so browser startup is never blocked.
pub(super) fn ensure_staged(data_dir: &Path) {
    let target_root = data_dir.join("WidevineCdm");
    let existing = newest_in_version_dir(&target_root);
    let mut best: Option<Candidate> = None;

    for root in system_search_roots() {
        let found = match root.layout {
            SearchLayout::AppVersionWidevine => newest_in_app_dir(&root.path),
            SearchLayout::ComponentVersions => newest_in_version_dir(&root.path),
        };
        if let Some(candidate) = found {
            if best
                .as_ref()
                .is_none_or(|current| candidate.version > current.version)
            {
                best = Some(candidate);
            }
        }
    }

    let Some(best) = best else {
        tracing::debug!("no installed WidevineCdm package found on this system");
        return;
    };

    if existing
        .as_ref()
        .is_some_and(|current| current.version >= best.version)
    {
        return;
    }

    match stage_candidate(&best, &target_root) {
        Ok(true) => tracing::info!(
            version = %best.version_text,
            source = %best.source_dir.display(),
            "staged Widevine CDM into CEF data directory"
        ),
        Ok(false) => {}
        Err(err) => tracing::warn!(
            version = %best.version_text,
            error = %err,
            "could not stage Widevine CDM"
        ),
    }
}

#[derive(Clone, Copy)]
enum SearchLayout {
    /// `<root>\<browser_version>\WidevineCdm` (Edge, Chrome, Brave, Vivaldi, Yandex installs).
    AppVersionWidevine,
    /// `<root>\<cdm_version>` (`User Data\WidevineCdm` component updater cache).
    ComponentVersions,
}

struct SearchRoot {
    path: PathBuf,
    layout: SearchLayout,
}

fn system_search_roots() -> Vec<SearchRoot> {
    let mut roots = Vec::new();
    let mut push = |base: Option<PathBuf>, suffix: &str, layout: SearchLayout| {
        if let Some(base) = base {
            roots.push(SearchRoot {
                path: base.join(suffix),
                layout,
            });
        }
    };

    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let pf86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let roaming = std::env::var_os("APPDATA").map(PathBuf::from);

    // System-installed browsers (Edge is pre-installed on Windows 10/11).
    for base in [pf86.clone(), pf.clone(), local.clone()] {
        push(
            base.clone(),
            r"Microsoft\Edge\Application",
            SearchLayout::AppVersionWidevine,
        );
        push(
            base.clone(),
            r"Microsoft\Edge Beta\Application",
            SearchLayout::AppVersionWidevine,
        );
        push(
            base.clone(),
            r"Google\Chrome\Application",
            SearchLayout::AppVersionWidevine,
        );
        push(
            base.clone(),
            r"Google\Chrome Beta\Application",
            SearchLayout::AppVersionWidevine,
        );
        push(
            base.clone(),
            r"BraveSoftware\Brave-Browser\Application",
            SearchLayout::AppVersionWidevine,
        );
        push(
            base,
            r"Vivaldi\Application",
            SearchLayout::AppVersionWidevine,
        );
    }
    for suffix in [
        r"Yandex\YandexBrowser\Application",
        r"Programs\Opera",
        r"Programs\Opera GX",
    ] {
        push(local.clone(), suffix, SearchLayout::AppVersionWidevine);
    }

    // Component-updated Widevine caches in user data folders.
    for suffix in [
        r"Microsoft\Edge\User Data\WidevineCdm",
        r"Microsoft\Edge Beta\User Data\WidevineCdm",
        r"Google\Chrome\User Data\WidevineCdm",
        r"Google\Chrome Beta\User Data\WidevineCdm",
        r"BraveSoftware\Brave-Browser\User Data\WidevineCdm",
        r"Vivaldi\User Data\WidevineCdm",
        r"Yandex\YandexBrowser\User Data\WidevineCdm",
    ] {
        push(local.clone(), suffix, SearchLayout::ComponentVersions);
    }
    for suffix in [
        r"Opera Software\Opera Stable\WidevineCdm",
        r"Opera Software\Opera GX Stable\WidevineCdm",
    ] {
        push(roaming.clone(), suffix, SearchLayout::ComponentVersions);
    }

    roots
}

fn newest_in_app_dir(app_dir: &Path) -> Option<Candidate> {
    let entries = fs::read_dir(app_dir).ok()?;
    let mut best: Option<Candidate> = None;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let widevine_dir = entry.path().join("WidevineCdm");
        if let Some(candidate) = inspect_package(&widevine_dir) {
            if best
                .as_ref()
                .is_none_or(|current| candidate.version > current.version)
            {
                best = Some(candidate);
            }
        }
    }
    best
}

fn newest_in_version_dir(versions_dir: &Path) -> Option<Candidate> {
    let entries = fs::read_dir(versions_dir).ok()?;
    let mut best: Option<Candidate> = None;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        if let Some(candidate) = inspect_package(&path) {
            if best
                .as_ref()
                .is_none_or(|current| candidate.version > current.version)
            {
                best = Some(candidate);
            }
        }
    }
    best
}

fn parse_version(text: &str) -> Option<[u32; 4]> {
    if text.is_empty() {
        return None;
    }
    let mut out = [0u32; 4];
    let mut count = 0usize;
    for part in text.split('.') {
        if count >= 4 || part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        out[count] = part.parse::<u32>().ok()?;
        count += 1;
    }
    (count > 0).then_some(out)
}

fn read_manifest_bounded(path: &Path, max_bytes: u64) -> Option<String> {
    use std::io::Read;
    let file = fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > max_bytes {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if !u64::try_from(bytes.len()).is_ok_and(|len| len > 0 && len <= max_bytes) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn is_regular_nonempty(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file() && meta.len() > 0)
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
}

fn remove_real_dir(path: &Path) {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir()) {
        let _ = fs::remove_dir_all(path);
    }
}

fn inspect_package(dir: &Path) -> Option<Candidate> {
    let manifest_path = dir.join("manifest.json");
    let meta = fs::symlink_metadata(&manifest_path).ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    let binary_path = dir
        .join("_platform_specific")
        .join(PLATFORM_DIR)
        .join(CDM_BINARY);
    if !is_regular_nonempty(&binary_path) {
        return None;
    }
    let sig_path = dir
        .join("_platform_specific")
        .join(PLATFORM_DIR)
        .join(CDM_SIG);
    if !is_regular_nonempty(&sig_path) {
        return None;
    }

    let manifest_text = read_manifest_bounded(&manifest_path, MAX_MANIFEST_BYTES)?;
    let manifest: serde_json::Value = serde_json::from_str(&manifest_text).ok()?;
    if manifest.get("name").and_then(serde_json::Value::as_str) != Some("WidevineCdm") {
        return None;
    }
    let version_text = manifest
        .get("version")
        .and_then(serde_json::Value::as_str)?
        .trim();
    let version = parse_version(version_text)?;
    let interface_versions = manifest
        .get("x-cdm-interface-versions")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if !valid_host_versions(interface_versions) {
        return None;
    }
    if let Some(host_versions) = manifest
        .get("x-cdm-host-versions")
        .and_then(serde_json::Value::as_str)
    {
        if !valid_host_versions(host_versions) {
            return None;
        }
    }

    Some(Candidate {
        version,
        version_text: version_text.to_string(),
        source_dir: dir.to_path_buf(),
    })
}

fn valid_host_versions(text: &str) -> bool {
    let mut saw_any = false;
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_digit())
            || !part.parse::<u32>().is_ok_and(|v| v > 0)
        {
            return false;
        }
        saw_any = true;
    }
    saw_any
}

fn stage_candidate(candidate: &Candidate, target_root: &Path) -> std::io::Result<bool> {
    if let Ok(meta) = fs::symlink_metadata(target_root) {
        if !meta.file_type().is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "WidevineCdm target root is not a real directory",
            ));
        }
    }
    let final_dir = target_root.join(&candidate.version_text);
    if inspect_package(&final_dir).is_some() {
        return Ok(false);
    }
    fs::create_dir_all(target_root)?;

    let staging_dir = target_root.join(format!(
        ".staging-{}-{}",
        std::process::id(),
        candidate.version_text
    ));
    remove_real_dir(&staging_dir);
    let copy_result = copy_package_files(&candidate.source_dir, &staging_dir);
    if let Err(err) = copy_result {
        remove_real_dir(&staging_dir);
        return Err(err);
    }

    match fs::rename(&staging_dir, &final_dir) {
        Ok(()) => Ok(true),
        Err(err) => {
            remove_real_dir(&staging_dir);
            if inspect_package(&final_dir).is_some() {
                Ok(false)
            } else {
                Err(err)
            }
        }
    }
}

fn copy_package_files(source_dir: &Path, dest_dir: &Path) -> std::io::Result<()> {
    let dest_platform = dest_dir.join("_platform_specific").join(PLATFORM_DIR);
    fs::create_dir_all(&dest_platform)?;

    fs::copy(
        source_dir.join("manifest.json"),
        dest_dir.join("manifest.json"),
    )?;

    let src_platform = source_dir.join("_platform_specific").join(PLATFORM_DIR);
    fs::copy(
        src_platform.join(CDM_BINARY),
        dest_platform.join(CDM_BINARY),
    )?;

    fs::copy(src_platform.join(CDM_SIG), dest_platform.join(CDM_SIG))?;

    let src_license = source_dir.join("LICENSE");
    if is_regular_file(&src_license) {
        fs::copy(src_license, dest_dir.join("LICENSE"))?;
    }

    let src_verified = source_dir.join("_metadata").join("verified_contents.json");
    if is_regular_file(&src_verified) {
        let dest_meta = dest_dir.join("_metadata");
        fs::create_dir_all(&dest_meta)?;
        fs::copy(src_verified, dest_meta.join("verified_contents.json"))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fake_package(dir: &Path, version: &str, with_sig: bool) {
        let platform = dir.join("_platform_specific").join(PLATFORM_DIR);
        fs::create_dir_all(&platform).unwrap();
        let manifest = serde_json::json!({
            "manifest_version": 2,
            "name": "WidevineCdm",
            "version": version,
            "x-cdm-module-versions": "4",
            "x-cdm-interface-versions": "10",
            "x-cdm-host-versions": "10,11",
            "x-cdm-codecs": "vp8,vp09,avc1,av01"
        });
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(platform.join(CDM_BINARY), b"fake-cdm-binary").unwrap();
        if with_sig {
            fs::write(platform.join(CDM_SIG), b"fake-cdm-sig").unwrap();
        }
        fs::write(dir.join("LICENSE"), b"license").unwrap();
    }

    #[test]
    fn parse_version_orders_numerically_and_rejects_paths() {
        assert_eq!(parse_version("4.10.3112.1"), Some([4, 10, 3112, 1]));
        assert!(parse_version("4.10.3112.1").unwrap() > parse_version("4.10.900.0").unwrap());
        assert_eq!(parse_version("4.10"), Some([4, 10, 0, 0]));
        for bad in [
            "",
            ".4.10",
            "4.10.",
            "4.10.3112.1.5",
            "../4.10.0.0",
            "4.10..1",
            "4.10.beta",
            "4294967296.0.0.0",
        ] {
            assert_eq!(parse_version(bad), None, "{bad}");
        }
    }

    #[test]
    fn valid_host_versions_rejects_signs_zero_and_trailing_commas() {
        assert!(valid_host_versions("10"));
        assert!(valid_host_versions("10, 11, 12"));
        for bad in ["", "0", "+10", "-1", "10,", "10,abc", "10,,11"] {
            assert!(!valid_host_versions(bad), "{bad:?}");
        }
    }

    #[test]
    fn inspect_package_requires_exact_name_and_bounded_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let pkg = temp.path().join("pkg");
        write_fake_package(&pkg, "4.10.3112.1", true);
        let manifest_path = pkg.join("manifest.json");
        let original: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();

        let mut missing_name = original.clone();
        missing_name.as_object_mut().unwrap().remove("name");
        fs::write(&manifest_path, missing_name.to_string()).unwrap();
        assert!(inspect_package(&pkg).is_none());

        let mut wrong_name = original.clone();
        wrong_name["name"] = serde_json::json!("OtherCdm");
        fs::write(&manifest_path, wrong_name.to_string()).unwrap();
        assert!(inspect_package(&pkg).is_none());

        let mut missing_iface = original;
        missing_iface["x-cdm-interface-versions"] = serde_json::json!("   ");
        fs::write(&manifest_path, missing_iface.to_string()).unwrap();
        assert!(inspect_package(&pkg).is_none());

        fs::write(&manifest_path, vec![b' '; MAX_MANIFEST_BYTES as usize + 1]).unwrap();
        assert!(inspect_package(&pkg).is_none());
    }

    #[test]
    fn stage_candidate_cleans_up_if_signature_disappears_mid_copy() {
        let temp = tempfile::tempdir().unwrap();
        let src = temp.path().join("src");
        write_fake_package(&src, "4.10.3112.1", true);
        let candidate = inspect_package(&src).unwrap();
        fs::remove_file(
            src.join("_platform_specific")
                .join(PLATFORM_DIR)
                .join(CDM_SIG),
        )
        .unwrap();
        let target_root = temp.path().join("target");
        assert!(stage_candidate(&candidate, &target_root).is_err());
        assert!(!target_root.join("4.10.3112.1").exists());
        assert!(!target_root
            .join(format!(".staging-{}-4.10.3112.1", std::process::id()))
            .exists());
    }

    #[test]
    fn stages_newest_valid_widevine_into_data_dir_and_is_idempotent() {
        let temp = tempfile::tempdir().unwrap();
        let app_dir = temp.path().join("Edge").join("Application");
        // Package without signature must be ignored.
        write_fake_package(
            &app_dir.join("158.0.0.1").join("WidevineCdm"),
            "4.10.2800.0",
            false,
        );
        assert!(inspect_package(&app_dir.join("158.0.0.1").join("WidevineCdm")).is_none());
        // Valid signed package.
        write_fake_package(
            &app_dir.join("159.0.0.1").join("WidevineCdm"),
            "4.10.3112.1",
            true,
        );
        // Malformed x-cdm-host-versions must be rejected.
        let bad_host = app_dir.join("161.0.0.1").join("WidevineCdm");
        write_fake_package(&bad_host, "4.10.3200.0", true);
        let mut manifest: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(bad_host.join("manifest.json")).unwrap())
                .unwrap();
        manifest["x-cdm-host-versions"] = serde_json::json!("10,abc");
        fs::write(bad_host.join("manifest.json"), manifest.to_string()).unwrap();
        assert!(inspect_package(&bad_host).is_none());
        // Incomplete package without binary must be ignored.
        let broken = app_dir.join("160.0.0.1").join("WidevineCdm");
        fs::create_dir_all(&broken).unwrap();
        fs::write(
            broken.join("manifest.json"),
            r#"{"name":"WidevineCdm","version":"4.10.9999.0","x-cdm-interface-versions":"10"}"#,
        )
        .unwrap();

        let best = newest_in_app_dir(&app_dir).expect("finds newest valid package");
        assert_eq!(best.version_text, "4.10.3112.1");

        let target_root = temp.path().join("Profile").join("WidevineCdm");
        assert!(stage_candidate(&best, &target_root).unwrap());
        let staged = target_root.join("4.10.3112.1");
        assert!(staged.join("manifest.json").is_file());
        assert!(staged
            .join("_platform_specific")
            .join(PLATFORM_DIR)
            .join(CDM_BINARY)
            .is_file());
        assert!(staged
            .join("_platform_specific")
            .join(PLATFORM_DIR)
            .join(CDM_SIG)
            .is_file());
        assert!(staged.join("LICENSE").is_file());

        // Second call sees the already-staged package and does nothing.
        assert!(!stage_candidate(&best, &target_root).unwrap());
        assert_eq!(
            newest_in_version_dir(&target_root).unwrap().version_text,
            "4.10.3112.1"
        );
    }

    #[test]
    fn inspect_package_rejects_malformed_interface_versions_and_read_is_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let pkg = temp.path().join("pkg");
        write_fake_package(&pkg, "4.10.3112.1", true);
        let manifest_path = pkg.join("manifest.json");
        let original: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();

        for bad in ["", "0", "+10", "10,abc"] {
            let mut m = original.clone();
            m["x-cdm-interface-versions"] = serde_json::json!(bad);
            fs::write(&manifest_path, m.to_string()).unwrap();
            assert!(
                inspect_package(&pkg).is_none(),
                "expected reject for {bad:?}"
            );
        }

        let file = temp.path().join("small.json");
        fs::write(&file, b"{}").unwrap();
        assert_eq!(read_manifest_bounded(&file, 2).as_deref(), Some("{}"));
        assert_eq!(read_manifest_bounded(&file, 1), None);
        let empty = temp.path().join("empty.json");
        fs::write(&empty, b"").unwrap();
        assert_eq!(read_manifest_bounded(&empty, 16), None);
    }

    #[cfg(unix)]
    #[test]
    fn inspect_and_stage_refuse_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real");
        write_fake_package(&real, "4.10.3112.1", true);
        let pkg = temp.path().join("pkg");
        write_fake_package(&pkg, "4.10.3112.1", true);
        let bin = pkg
            .join("_platform_specific")
            .join(PLATFORM_DIR)
            .join(CDM_BINARY);
        fs::remove_file(&bin).unwrap();
        std::os::unix::fs::symlink(
            real.join("_platform_specific")
                .join(PLATFORM_DIR)
                .join(CDM_BINARY),
            &bin,
        )
        .unwrap();
        assert!(inspect_package(&pkg).is_none());

        let candidate = inspect_package(&real).unwrap();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let linked_root = temp.path().join("WidevineCdm");
        std::os::unix::fs::symlink(&outside, &linked_root).unwrap();
        assert!(stage_candidate(&candidate, &linked_root).is_err());
    }
}
