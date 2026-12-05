//! `webauthn.dll`: the structures are versioned, and a system reads only
//! the fields of the version it is given - so the version given is the one
//! the system's API version has (never a newer one it would refuse), and
//! only fields of that version are filled in.

use std::sync::Mutex;

use velocity_browser::security::webauthn::{
    Assertion, CredentialRef, Refusal, Registration, Verification,
};
use velocity_browser::security::webauthn_response::{Attestation, Signature};
use windows::Win32::Foundation::HWND;
use windows::Win32::Networking::WindowsWebServices::*;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::{BOOL, GUID, PCWSTR};

use crate::Context;

/// The ceremony running now, for a cancel.
static CURRENT: Mutex<Option<GUID>> = Mutex::new(None);

pub fn api_version() -> Option<u32> {
    // SAFETY: no arguments; the function only reports a number.
    let version = unsafe { WebAuthNGetApiVersionNumber() };
    (version > 0).then_some(version)
}

pub fn platform_available() -> bool {
    // SAFETY: no arguments.
    unsafe { WebAuthNIsUserVerifyingPlatformAuthenticatorAvailable() }
        .is_ok_and(|available| available.as_bool())
}

pub fn cancel_current() {
    let current = CURRENT.lock().ok().and_then(|current| *current);
    if let Some(id) = current {
        // SAFETY: the id is one the system gave for this ceremony.
        let _ = unsafe { WebAuthNCancelCurrentOperation(&id) };
    }
}

/// The options version for the system's API version (webauthn.h).
fn make_credential_version(api: u32) -> u32 {
    match api {
        0 | 1 => WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_1,
        2 => WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_3,
        3 => WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_4,
        _ => WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_5,
    }
}

fn get_assertion_version(api: u32) -> u32 {
    match api {
        0 | 1 => WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_1,
        2 => WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_4,
        3 => WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_5,
        _ => WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_6,
    }
}

/// A string as the API reads it: UTF-16, ending in 0. Kept alive by the
/// caller for as long as the pointer is used.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn verification(wanted: Verification) -> u32 {
    match wanted {
        Verification::Required => WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
        Verification::Preferred => WEBAUTHN_USER_VERIFICATION_REQUIREMENT_PREFERRED,
        Verification::Discouraged => WEBAUTHN_USER_VERIFICATION_REQUIREMENT_DISCOURAGED,
    }
}

fn transports_of(flags: u32) -> Vec<String> {
    [
        (WEBAUTHN_CTAP_TRANSPORT_USB, "usb"),
        (WEBAUTHN_CTAP_TRANSPORT_NFC, "nfc"),
        (WEBAUTHN_CTAP_TRANSPORT_BLE, "ble"),
        (WEBAUTHN_CTAP_TRANSPORT_INTERNAL, "internal"),
        (WEBAUTHN_CTAP_TRANSPORT_HYBRID, "hybrid"),
    ]
    .into_iter()
    .filter(|(flag, _)| flags & flag != 0)
    .map(|(_, name)| name.to_string())
    .collect()
}

fn attachment_of(flags: u32) -> Option<String> {
    if flags == 0 {
        None
    } else if flags & WEBAUTHN_CTAP_TRANSPORT_INTERNAL != 0 {
        Some("platform".into())
    } else {
        Some("cross-platform".into())
    }
}

/// What the system said went wrong, as the page's DOM exception.
fn refusal(error: windows::core::Error) -> Refusal {
    // SAFETY: the system names its own HRESULTs; the string is static.
    let name = unsafe { WebAuthNGetErrorName(error.code()) };
    let name = if name.is_null() {
        String::new()
    } else {
        // SAFETY: a valid, NUL-terminated string from the system.
        unsafe { name.to_string() }.unwrap_or_default()
    };
    Refusal {
        name: crate::dom_error_name(&name),
        message: format!("The authenticator did not complete the request ({name})."),
    }
}

fn window_of(context: Context) -> HWND {
    if context.window != 0 {
        HWND(context.window as *mut _)
    } else {
        // SAFETY: no arguments.
        unsafe { GetForegroundWindow() }
    }
}

/// A list of credentials as `WEBAUTHN_CREDENTIALS` points into it.
struct Credentials {
    _ids: Vec<Vec<u8>>,
    entries: Vec<WEBAUTHN_CREDENTIAL>,
}

fn credentials(list: &[CredentialRef]) -> Credentials {
    let ids: Vec<Vec<u8>> = list
        .iter()
        .map(|credential| credential.id.clone())
        .collect();
    let entries = ids
        .iter()
        .map(|id| WEBAUTHN_CREDENTIAL {
            dwVersion: WEBAUTHN_CREDENTIAL_CURRENT_VERSION,
            cbId: id.len() as u32,
            pbId: id.as_ptr() as *mut u8,
            pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
        })
        .collect();
    Credentials { _ids: ids, entries }
}

/// A fresh cancellation id for a ceremony, kept as the current one, and a
/// watch that cancels it once its time is up: the system does not keep to
/// the timeout it is given when nobody answers its window (seen on a
/// machine with no user: it waited on and on).
fn begin_ceremony(api: u32, timeout_ms: u64) -> Option<GUID> {
    if api < 2 {
        return None;
    }
    // SAFETY: no arguments.
    let id = unsafe { WebAuthNGetCancellationId() }.ok()?;
    if let Ok(mut current) = CURRENT.lock() {
        *current = Some(id);
    }
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(
            timeout_ms.saturating_add(1000),
        ));
        let still = CURRENT.lock().is_ok_and(|current| *current == Some(id));
        if still {
            // SAFETY: the id is the one the system gave for this ceremony.
            let _ = unsafe { WebAuthNCancelCurrentOperation(&id) };
        }
    });
    Some(id)
}

fn end_ceremony() {
    if let Ok(mut current) = CURRENT.lock() {
        *current = None;
    }
}

fn copy(pointer: *const u8, length: u32) -> Vec<u8> {
    if pointer.is_null() || length == 0 {
        return Vec::new();
    }
    // SAFETY: the system gave this buffer and its length.
    unsafe { std::slice::from_raw_parts(pointer, length as usize) }.to_vec()
}

pub fn make_credential(request: &Registration, context: Context) -> Result<Attestation, Refusal> {
    let api = api_version().ok_or_else(crate::unsupported)?;
    let rp_id = wide(&request.rp_id);
    let rp_name = wide(&request.rp_name);
    let rp = WEBAUTHN_RP_ENTITY_INFORMATION {
        dwVersion: WEBAUTHN_RP_ENTITY_INFORMATION_CURRENT_VERSION,
        pwszId: PCWSTR(rp_id.as_ptr()),
        pwszName: PCWSTR(rp_name.as_ptr()),
        pwszIcon: PCWSTR::null(),
    };
    let user_id = request.user_id.clone();
    let user_name = wide(&request.user_name);
    let user_display = wide(&request.user_display_name);
    let user = WEBAUTHN_USER_ENTITY_INFORMATION {
        dwVersion: WEBAUTHN_USER_ENTITY_INFORMATION_CURRENT_VERSION,
        cbId: user_id.len() as u32,
        pbId: user_id.as_ptr() as *mut u8,
        pwszName: PCWSTR(user_name.as_ptr()),
        pwszIcon: PCWSTR::null(),
        pwszDisplayName: PCWSTR(user_display.as_ptr()),
    };
    let mut parameters: Vec<WEBAUTHN_COSE_CREDENTIAL_PARAMETER> = request
        .algorithms
        .iter()
        .filter_map(|alg| i32::try_from(*alg).ok())
        .map(|alg| WEBAUTHN_COSE_CREDENTIAL_PARAMETER {
            dwVersion: WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION,
            pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
            lAlg: alg,
        })
        .collect();
    let parameter_list = WEBAUTHN_COSE_CREDENTIAL_PARAMETERS {
        cCredentialParameters: parameters.len() as u32,
        pCredentialParameters: parameters.as_mut_ptr(),
    };
    let client_data = request.client_data_json.as_bytes().to_vec();
    let client = WEBAUTHN_CLIENT_DATA {
        dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
        cbClientDataJSON: client_data.len() as u32,
        pbClientDataJSON: client_data.as_ptr() as *mut u8,
        pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
    };
    let mut exclude = credentials(&request.exclude);
    let version = make_credential_version(api);
    let mut cancel = begin_ceremony(api, request.timeout_ms);
    let mut options = WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS {
        dwVersion: version,
        dwTimeoutMilliseconds: request.timeout_ms.min(u64::from(u32::MAX)) as u32,
        // Version 1's way of naming the credentials to leave out, read by
        // every version.
        CredentialList: WEBAUTHN_CREDENTIALS {
            cCredentials: exclude.entries.len() as u32,
            pCredentials: exclude.entries.as_mut_ptr(),
        },
        dwAuthenticatorAttachment: match request.attachment.as_deref() {
            Some("platform") => WEBAUTHN_AUTHENTICATOR_ATTACHMENT_PLATFORM,
            Some("cross-platform") => WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM,
            _ => WEBAUTHN_AUTHENTICATOR_ATTACHMENT_ANY,
        },
        bRequireResidentKey: BOOL::from(request.resident_key_required),
        dwUserVerificationRequirement: verification(request.verification),
        dwAttestationConveyancePreference: match request.attestation.as_str() {
            "direct" | "enterprise" => WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_DIRECT,
            "indirect" => WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_INDIRECT,
            _ => WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_NONE,
        },
        ..Default::default()
    };
    if version >= WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_2
        && let Some(id) = cancel.as_mut()
    {
        options.pCancellationId = id;
    }
    if version >= WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_4 {
        options.bPreferResidentKey =
            BOOL::from(request.resident_key && !request.resident_key_required);
    }
    if version >= WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_5 {
        options.bBrowserInPrivateMode = BOOL::from(context.private);
    }
    // SAFETY: every pointer is to a buffer above, alive until the call
    // returns; the system frees nothing of ours.
    let made = unsafe {
        WebAuthNAuthenticatorMakeCredential(
            window_of(context),
            &rp,
            &user,
            &parameter_list,
            &client,
            Some(&options),
        )
    };
    end_ceremony();
    let made = made.map_err(refusal)?;
    // SAFETY: the system's answer, valid until freed below.
    let answer = unsafe { &*made };
    let result = Attestation {
        credential_id: copy(answer.pbCredentialId, answer.cbCredentialId),
        client_data_json: request.client_data_json.clone(),
        attestation_object: copy(answer.pbAttestationObject, answer.cbAttestationObject),
        authenticator_data: copy(answer.pbAuthenticatorData, answer.cbAuthenticatorData),
        transports: transports_of(answer.dwUsedTransport),
        attachment: attachment_of(answer.dwUsedTransport),
    };
    // SAFETY: freeing the system's answer once, after it was copied.
    unsafe { WebAuthNFreeCredentialAttestation(Some(made)) };
    if result.credential_id.is_empty() || result.attestation_object.is_empty() {
        return Err(Refusal {
            name: "NotAllowedError",
            message: "The authenticator gave no credential.".into(),
        });
    }
    Ok(result)
}

pub fn get_assertion(request: &Assertion, context: Context) -> Result<Signature, Refusal> {
    let api = api_version().ok_or_else(crate::unsupported)?;
    let rp_id = wide(&request.rp_id);
    let client_data = request.client_data_json.as_bytes().to_vec();
    let client = WEBAUTHN_CLIENT_DATA {
        dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
        cbClientDataJSON: client_data.len() as u32,
        pbClientDataJSON: client_data.as_ptr() as *mut u8,
        pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
    };
    let mut allow = credentials(&request.allow);
    let version = get_assertion_version(api);
    let mut cancel = begin_ceremony(api, request.timeout_ms);
    let mut options = WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS {
        dwVersion: version,
        dwTimeoutMilliseconds: request.timeout_ms.min(u64::from(u32::MAX)) as u32,
        // Version 1's allow list, read by every version.
        CredentialList: WEBAUTHN_CREDENTIALS {
            cCredentials: allow.entries.len() as u32,
            pCredentials: allow.entries.as_mut_ptr(),
        },
        dwAuthenticatorAttachment: WEBAUTHN_AUTHENTICATOR_ATTACHMENT_ANY,
        dwUserVerificationRequirement: verification(request.verification),
        ..Default::default()
    };
    if version >= WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_3
        && let Some(id) = cancel.as_mut()
    {
        options.pCancellationId = id;
    }
    if version >= WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_6 {
        options.bBrowserInPrivateMode = BOOL::from(context.private);
    }
    // SAFETY: as for make_credential.
    let signed = unsafe {
        WebAuthNAuthenticatorGetAssertion(
            window_of(context),
            PCWSTR(rp_id.as_ptr()),
            &client,
            Some(&options),
        )
    };
    end_ceremony();
    let signed = signed.map_err(refusal)?;
    // SAFETY: the system's answer, valid until freed below.
    let answer = unsafe { &*signed };
    let user = copy(answer.pbUserId, answer.cbUserId);
    let result = Signature {
        credential_id: copy(answer.Credential.pbId, answer.Credential.cbId),
        client_data_json: request.client_data_json.clone(),
        authenticator_data: copy(answer.pbAuthenticatorData, answer.cbAuthenticatorData),
        signature: copy(answer.pbSignature, answer.cbSignature),
        user_handle: (!user.is_empty()).then_some(user),
        attachment: attachment_of(answer.dwUsedTransport),
    };
    // SAFETY: freeing the system's answer once, after it was copied.
    unsafe { WebAuthNFreeAssertion(signed) };
    if result.signature.is_empty() {
        return Err(Refusal {
            name: "NotAllowedError",
            message: "The authenticator gave no signature.".into(),
        });
    }
    Ok(result)
}
