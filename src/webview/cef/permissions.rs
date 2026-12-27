//! CEF accepts a whole permission mask with one callback. A prompt must
//! describe every bit it grants. The two callback families use different bits.
use cef::{MediaAccessPermissionTypes as Media, PermissionRequestTypes as Request};

pub(super) fn media(mask: u32) -> Option<&'static str> {
    let mic = Media::DEVICE_AUDIO_CAPTURE.get_raw() as u32;
    let camera = Media::DEVICE_VIDEO_CAPTURE.get_raw() as u32;
    let desktop =
        (Media::DESKTOP_AUDIO_CAPTURE.get_raw() | Media::DESKTOP_VIDEO_CAPTURE.get_raw()) as u32;
    if mask != 0 && mask & !desktop == 0 {
        return Some("screen");
    }
    if mask & desktop != 0 && mask & !desktop == mic {
        return Some("screen_and_microphone");
    }
    devices(mask, mic, camera)
}

fn devices(mask: u32, mic: u32, camera: u32) -> Option<&'static str> {
    if mask == mic {
        Some("microphone")
    } else if mask == camera {
        Some("camera")
    } else if mask == mic | camera {
        Some("camera_and_microphone")
    } else {
        None
    }
}

const SINGLE: &[(Request, &str)] = &[
    (Request::AR_SESSION, "ar"),
    (Request::CAMERA_PAN_TILT_ZOOM, "camera_pan_tilt_zoom"),
    (
        Request::CAPTURED_SURFACE_CONTROL,
        "captured_surface_control",
    ),
    (Request::CLIPBOARD, "clipboard_read"),
    (
        Request::TOP_LEVEL_STORAGE_ACCESS,
        "top_level_storage_access",
    ),
    (Request::DISK_QUOTA, "disk_quota"),
    (Request::LOCAL_FONTS, "local_fonts"),
    (Request::GEOLOCATION, "geolocation"),
    (Request::HAND_TRACKING, "hand_tracking"),
    (Request::IDENTITY_PROVIDER, "identity_provider"),
    (Request::IDLE_DETECTION, "idle_detection"),
    (Request::MIDI_SYSEX, "midi"),
    (Request::MULTIPLE_DOWNLOADS, "automatic_downloads"),
    (Request::NOTIFICATIONS, "notifications"),
    (Request::KEYBOARD_LOCK, "keyboard_lock"),
    (Request::POINTER_LOCK, "pointer_lock"),
    (Request::PROTECTED_MEDIA_IDENTIFIER, "protected_media"),
    (Request::REGISTER_PROTOCOL_HANDLER, "registers_protocol"),
    (Request::STORAGE_ACCESS, "storage_access"),
    (Request::VR_SESSION, "vr"),
    (Request::WEB_APP_INSTALLATION, "web_app_installation"),
    (Request::WINDOW_MANAGEMENT, "window_management"),
    (Request::FILE_SYSTEM_ACCESS, "file_access"),
    (Request::LOCAL_NETWORK, "local_network"),
    (Request::LOOPBACK_NETWORK, "loopback_network"),
    (Request::SENSORS, "sensors"),
    (Request::AMBIENT_LOGIN, "ambient_login"),
];

pub(super) fn prompt(mask: u32) -> Option<&'static str> {
    let camera = Request::CAMERA_STREAM.get_raw() as u32;
    let ptz = Request::CAMERA_PAN_TILT_ZOOM.get_raw() as u32;
    if mask == (camera | ptz) {
        return Some("camera_pan_tilt_zoom");
    }
    devices(mask, Request::MIC_STREAM.get_raw() as u32, camera).or_else(|| {
        SINGLE
            .iter()
            .find_map(|(flag, name)| (mask == flag.get_raw() as u32).then_some(*name))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cef_158_permission_masks_are_not_interchangeable() {
        assert_eq!(prompt(4), Some("camera"));
        assert_eq!(media(4), Some("screen"));
        assert_eq!(prompt(16), Some("clipboard_read"));
        assert_eq!(prompt(32), Some("top_level_storage_access"));
        assert_eq!(prompt(128), Some("local_fonts"));
        assert_eq!(prompt(1 << 23), Some("window_management"));
        assert_eq!(prompt(1 << 24), Some("file_access"));
        assert_eq!(prompt(4 | 4096), Some("camera_and_microphone"));
        assert_eq!(media(3), Some("camera_and_microphone"));
        assert_eq!(media(12), Some("screen"));
    }

    #[test]
    fn composite_media_and_camera_ptz_masks_are_explicitly_mapped() {
        let ptz = Request::CAMERA_PAN_TILT_ZOOM.get_raw() as u32;
        assert_eq!(prompt(4 | ptz), Some("camera_pan_tilt_zoom"));
        assert_eq!(media(1 | 8), Some("screen_and_microphone"));
        assert_eq!(media(1 | 4 | 8), Some("screen_and_microphone"));
    }

    #[test]
    fn an_unlabelled_permission_never_inherits_a_grant() {
        for mask in [0, 1 << 31, 16 | 4, 4096 | 4 | 16] {
            assert_eq!(prompt(mask), None);
        }
        for mask in [0, 2 | 4, 1 | 2 | 8, 16, 1 << 31] {
            assert_eq!(media(mask), None);
        }
        for (flag, name) in SINGLE {
            let mask = flag.get_raw() as u32;
            assert_eq!(prompt(mask), Some(*name));
            assert_eq!(prompt(mask | (1 << 31)), None);
        }
    }

    #[test]
    fn single_permission_table_has_unique_flags_and_names() {
        let mut flags = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        for (flag, name) in SINGLE {
            let raw = flag.get_raw() as u32;
            assert_ne!(raw, 0, "{name} must have a non-zero bitmask");
            assert!(flags.insert(raw), "duplicate flag bitmask for {name}");
            assert!(names.insert(*name), "duplicate permission name {name}");
        }
    }
}
