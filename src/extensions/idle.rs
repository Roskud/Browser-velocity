//! `chrome.idle.queryState`: whether the user has used the keyboard or the
//! mouse within `detectionIntervalInSeconds`. Where the system tells when
//! the last input was (Windows), the answer is "active" or "idle"; where it
//! does not, the call fails and says so - never a made-up "active". The
//! "locked" state is not told: the system does not say here.

/// Seconds since the user's last input, if the system says.
#[cfg(windows)]
pub fn seconds_since_input() -> Option<u64> {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info` is a LASTINPUTINFO with its size set, as the call asks.
    if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        return None;
    }
    // Both counts are the system's milliseconds in 32 bits, which wrap
    // together: their difference is right across a wrap.
    let now = unsafe { GetTickCount() };
    Some(u64::from(now.wrapping_sub(info.dwTime)) / 1000)
}

#[cfg(not(windows))]
pub fn seconds_since_input() -> Option<u64> {
    None
}

/// The state for `interval` seconds of quiet needed to be idle.
pub fn state(interval: u64) -> Result<&'static str, String> {
    let quiet =
        seconds_since_input().ok_or("This system does not tell when the user last used it.")?;
    Ok(if quiet >= interval { "idle" } else { "active" })
}

/// The interval of a call: seconds, 15 or more (Chrome's least).
pub fn interval_of(value: &serde_json::Value) -> Result<u64, String> {
    let seconds = value
        .as_u64()
        .ok_or("detectionIntervalInSeconds must be a whole number.")?;
    if !(15..=4_294_967).contains(&seconds) {
        return Err("detectionIntervalInSeconds must be at least 15 seconds.".into());
    }
    Ok(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_interval_is_at_least_fifteen_seconds() {
        assert_eq!(interval_of(&json!(60)), Ok(60));
        assert!(interval_of(&json!(14)).is_err());
        assert!(interval_of(&json!("60")).is_err());
    }

    #[test]
    #[cfg(not(windows))]
    fn without_a_system_that_tells_the_state_is_an_error() {
        assert!(state(60).is_err());
    }
}
