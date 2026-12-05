//! The system's WebAuthn authenticator, for a request the browser has
//! checked (`velocity_browser::security::webauthn`): on Windows the platform
//! API (`webauthn.dll`) - Windows Hello, security keys over USB, NFC and
//! Bluetooth, phones; elsewhere none yet.
//!
//! What reaches the system is only what the browser decided: the relying
//! party it allowed, the client data it wrote (the system signs its hash),
//! the user's details as the page gave them. The system shows its own
//! window and asks the user; this waits for it (call it off the UI thread).

use velocity_browser::security::webauthn::{Assertion, Refusal, Registration};
use velocity_browser::security::webauthn_response::{Attestation, Signature};

#[cfg(windows)]
mod windows_api;

/// The version of the system's API (Windows: 1 from Windows 10 1903 on);
/// None where there is none.
pub fn api_version() -> Option<u32> {
    #[cfg(windows)]
    {
        windows_api::api_version()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// `isUserVerifyingPlatformAuthenticatorAvailable`: Windows Hello set up.
pub fn platform_authenticator_available() -> bool {
    #[cfg(windows)]
    {
        windows_api::platform_available()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Where a ceremony's window goes, and whether it is for a private window
/// (the system keeps no record of it then, where it can).
#[derive(Debug, Clone, Copy, Default)]
pub struct Context {
    /// The browser window's handle (Windows `HWND`), for the system's
    /// window to be over it; 0 for none.
    pub window: isize,
    pub private: bool,
}

fn unsupported() -> Refusal {
    Refusal {
        name: "NotSupportedError",
        message: "This system has no WebAuthn authenticator the browser can use.".into(),
    }
}

/// `navigator.credentials.create`: a new credential, from the system.
pub fn make_credential(request: &Registration, context: Context) -> Result<Attestation, Refusal> {
    #[cfg(windows)]
    {
        windows_api::make_credential(request, context)
    }
    #[cfg(not(windows))]
    {
        let _ = (request, context);
        Err(unsupported())
    }
}

/// `navigator.credentials.get`: a signature with one of the user's
/// credentials.
pub fn get_assertion(request: &Assertion, context: Context) -> Result<Signature, Refusal> {
    #[cfg(windows)]
    {
        windows_api::get_assertion(request, context)
    }
    #[cfg(not(windows))]
    {
        let _ = (request, context);
        Err(unsupported())
    }
}

/// Cancels the ceremony running now (the page aborted it).
pub fn cancel_current() {
    #[cfg(windows)]
    windows_api::cancel_current();
}

/// The DOM exception a page gets for an error the system named.
pub fn dom_error_name(system_name: &str) -> &'static str {
    match system_name {
        "InvalidStateError" => "InvalidStateError",
        "ConstraintError" => "ConstraintError",
        "NotSupportedError" => "NotSupportedError",
        "SecurityError" => "SecurityError",
        // Cancelled, timed out, refused: the page is not told which.
        _ => "NotAllowedError",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_s_errors_become_the_page_s() {
        assert_eq!(dom_error_name("InvalidStateError"), "InvalidStateError");
        assert_eq!(dom_error_name("UnknownError"), "NotAllowedError");
        assert_eq!(dom_error_name(""), "NotAllowedError");
    }
}
