//! Protection of stored secrets (proxy passwords).
//!
//! Secrets are never written to SQLite in plaintext. On Windows they are
//! encrypted with DPAPI (`CryptProtectData`), which binds them to the Windows
//! user account: the database file alone, copied to another machine or read
//! by another user, does not reveal them.
//!
//! On other platforms (development builds only) there is no persistent
//! protection; secrets live in memory for the session and must be re-entered
//! after a restart. That limitation is deliberate - a made-up "encryption"
//! with a key stored next to the data would only look secure.

use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex},
};

use zeroize::Zeroize;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum VaultError {
    #[error("the stored secret cannot be read on this device or by this user; enter it again")]
    Unavailable,
    #[error("the operating system refused to protect the secret: {0}")]
    Os(String),
    #[error("stored secret is damaged")]
    Corrupt,
}

/// A secret string that is wiped from memory when dropped and never printed.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(value.into())
    }

    /// The secret itself. Call sites must not log or persist the result.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// Turns secrets into opaque blobs safe to store, and back.
pub trait SecretVault: Send + Sync {
    fn protect(&self, secret: &Secret) -> Result<Vec<u8>, VaultError>;
    fn unprotect(&self, blob: &[u8]) -> Result<Secret, VaultError>;
    /// Releases the secret a blob stands for, once the blob is deleted. Only
    /// a vault that keeps secrets in memory has anything to release.
    fn forget(&self, _blob: &[u8]) {}
    /// Human-readable description for the security page.
    fn description(&self) -> &'static str;
    /// Do protected blobs survive a restart?
    fn is_persistent(&self) -> bool;
}

/// Unwraps a DPAPI blob of another program of the same Windows user (see
/// [`crate::migration`]); always `None` elsewhere.
pub fn unprotect_foreign(data: &[u8]) -> Option<Vec<u8>> {
    #[cfg(windows)]
    {
        dpapi::unprotect_foreign(data)
    }
    #[cfg(not(windows))]
    {
        let _ = data;
        None
    }
}

/// Wraps bytes with DPAPI as another program of this Windows user would
/// (the self-test plays the other browser with it).
#[cfg(windows)]
pub fn protect_foreign(data: &[u8]) -> Option<Vec<u8>> {
    dpapi::protect_foreign(data)
}

/// The vault for the current platform.
pub fn platform_vault() -> Arc<dyn SecretVault> {
    #[cfg(windows)]
    {
        Arc::new(dpapi::DpapiVault)
    }
    #[cfg(not(windows))]
    {
        Arc::new(MemoryVault::new())
    }
}

const MEMORY_MAGIC: &[u8; 4] = b"VMEM";

/// Session-only vault: blobs are references into process memory.
pub struct MemoryVault {
    /// Random per-process id so blobs from another run are recognized as
    /// unavailable rather than resolving to the wrong secret.
    run_id: Option<u64>,
    secrets: Mutex<HashMap<u64, Secret>>,
}

impl MemoryVault {
    pub fn new() -> MemoryVault {
        let mut bytes = [0u8; 8];
        let random = getrandom::fill(&mut bytes).is_ok();
        MemoryVault {
            run_id: random.then(|| u64::from_le_bytes(bytes)),
            secrets: Mutex::new(HashMap::new()),
        }
    }

    /// The handle a blob of this run stands for. Garbage, a DPAPI blob on a
    /// non-Windows build, or a blob of another run is an error.
    fn handle_of(&self, blob: &[u8]) -> Result<u64, VaultError> {
        if blob.len() != 20 || &blob[..4] != MEMORY_MAGIC {
            return Err(VaultError::Unavailable);
        }
        let run_id = u64::from_le_bytes(blob[4..12].try_into().map_err(|_| VaultError::Corrupt)?);
        let handle = u64::from_le_bytes(blob[12..20].try_into().map_err(|_| VaultError::Corrupt)?);
        if Some(run_id) != self.run_id {
            return Err(VaultError::Unavailable);
        }
        Ok(handle)
    }
}

impl Default for MemoryVault {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretVault for MemoryVault {
    fn protect(&self, secret: &Secret) -> Result<Vec<u8>, VaultError> {
        let run_id = self.run_id.ok_or(VaultError::Unavailable)?;
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).map_err(|e| VaultError::Os(e.to_string()))?;
        let handle = u64::from_le_bytes(bytes);
        let mut secrets = self.secrets.lock().map_err(|_| VaultError::Corrupt)?;
        let std::collections::hash_map::Entry::Vacant(slot) = secrets.entry(handle) else {
            return Err(VaultError::Unavailable);
        };
        slot.insert(secret.clone());
        drop(secrets);
        let mut blob = Vec::with_capacity(20);
        blob.extend_from_slice(MEMORY_MAGIC);
        blob.extend_from_slice(&run_id.to_le_bytes());
        blob.extend_from_slice(&handle.to_le_bytes());
        Ok(blob)
    }

    fn unprotect(&self, blob: &[u8]) -> Result<Secret, VaultError> {
        let handle = self.handle_of(blob)?;
        self.secrets
            .lock()
            .map_err(|_| VaultError::Corrupt)?
            .get(&handle)
            .cloned()
            .ok_or(VaultError::Unavailable)
    }

    fn forget(&self, blob: &[u8]) {
        let Ok(handle) = self.handle_of(blob) else {
            return;
        };
        if let Ok(mut secrets) = self.secrets.lock() {
            // Dropping the entry wipes its copy of the secret.
            secrets.remove(&handle);
        }
    }

    fn description(&self) -> &'static str {
        "Session memory only (development build): proxy passwords are not saved to disk"
    }

    fn is_persistent(&self) -> bool {
        false
    }
}

#[cfg(windows)]
mod dpapi {
    use super::{Secret, SecretVault, VaultError};
    use windows::{
        core::w,
        Win32::{
            Foundation::{LocalFree, HLOCAL},
            Security::Cryptography::{
                CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
            },
        },
    };
    use zeroize::Zeroize;

    const DPAPI_MAGIC: &[u8; 4] = b"VDP1";
    /// Domain separation for Velocity's DPAPI blobs. Not a secret: it keeps
    /// blobs from being interchangeable with other applications' blobs.
    const ENTROPY: &[u8] = b"Velocity Browser / proxy credentials / v1";

    pub struct DpapiVault;

    fn blob(bytes: &[u8]) -> Result<CRYPT_INTEGER_BLOB, VaultError> {
        let len = u32::try_from(bytes.len()).map_err(|_| VaultError::Corrupt)?;
        Ok(CRYPT_INTEGER_BLOB {
            cbData: len,
            pbData: bytes.as_ptr() as *mut u8,
        })
    }

    /// Copies an output blob allocated by DPAPI and frees the original.
    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        take_with_prefix(out, &[])
    }

    // Write the format marker and the protected bytes into the final
    // allocation directly, then wipe and release the DPAPI buffer.
    unsafe fn take_with_prefix(out: CRYPT_INTEGER_BLOB, prefix: &[u8]) -> Vec<u8> {
        if out.pbData.is_null() {
            return prefix.to_vec();
        }
        let slice = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let mut copy = Vec::with_capacity(prefix.len() + slice.len());
        copy.extend_from_slice(prefix);
        copy.extend_from_slice(slice);
        slice.zeroize();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        copy
    }

    /// Unwraps a DPAPI blob another program of this Windows user made, with
    /// no entropy of Velocity's: the key a browser of the Chromium family
    /// keeps its cookies under. `None` for another user's blob, or anything
    /// that is not one.
    pub fn unprotect_foreign(data: &[u8]) -> Option<Vec<u8>> {
        if data.is_empty() {
            return None;
        }
        let input = blob(data).ok()?;
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: the input blob points at a live buffer for the duration of
        // the call; the output blob is released by `take`.
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .ok()?;
            Some(take(output))
        }
    }

    /// Wraps bytes with DPAPI for this Windows user and no entropy - the way
    /// a browser of the Chromium family wraps its cookie key (the self-test
    /// makes such a key with it).
    pub fn protect_foreign(data: &[u8]) -> Option<Vec<u8>> {
        let input = blob(data).ok()?;
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: as in `unprotect_foreign`.
        unsafe {
            CryptProtectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .ok()?;
            let bytes = take(output);
            (!bytes.is_empty()).then_some(bytes)
        }
    }

    impl SecretVault for DpapiVault {
        fn protect(&self, secret: &Secret) -> Result<Vec<u8>, VaultError> {
            let input = blob(secret.expose().as_bytes())?;
            let entropy = blob(ENTROPY)?;
            let mut output = CRYPT_INTEGER_BLOB::default();
            // SAFETY: the input blobs point at live buffers for the duration
            // of the call; the output blob is released by `take`.
            unsafe {
                CryptProtectData(
                    &input,
                    w!("Velocity Browser proxy credential"),
                    Some(&entropy),
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
                .map_err(|e| VaultError::Os(e.message()))?;
                let protected = take_with_prefix(output, DPAPI_MAGIC);
                if protected.len() <= DPAPI_MAGIC.len() {
                    return Err(VaultError::Corrupt);
                }
                Ok(protected)
            }
        }

        fn unprotect(&self, data: &[u8]) -> Result<Secret, VaultError> {
            if data.len() <= 4 || &data[..4] != DPAPI_MAGIC {
                return Err(VaultError::Unavailable);
            }
            let input = blob(&data[4..])?;
            let entropy = blob(ENTROPY)?;
            let mut output = CRYPT_INTEGER_BLOB::default();
            // SAFETY: as in `protect`.
            unsafe {
                CryptUnprotectData(
                    &input,
                    None,
                    Some(&entropy),
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
                // Wrong user, wrong machine or tampered data all end up here.
                .map_err(|_| VaultError::Unavailable)?;
                let plain = take(output);
                // `from_utf8` on an error hands the original bytes back
                // inside `FromUtf8Error` instead of dropping them in place -
                // those must be wiped too, the same as the success path.
                match String::from_utf8(plain) {
                    Ok(text) => Ok(Secret::new(text)),
                    Err(err) => {
                        let mut bytes = err.into_bytes();
                        bytes.zeroize();
                        Err(VaultError::Corrupt)
                    }
                }
            }
        }

        fn description(&self) -> &'static str {
            "Windows Data Protection API (DPAPI), bound to your Windows account"
        }

        fn is_persistent(&self) -> bool {
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_never_printed() {
        let secret = Secret::new("hunter2");
        assert_eq!(format!("{secret:?}"), "Secret(***)");
        assert_eq!(format!("{secret}"), "***");
        assert_eq!(secret.expose(), "hunter2");
        #[derive(Debug)]
        #[allow(dead_code)]
        struct Holder {
            user: String,
            password: Secret,
        }
        let debug = format!(
            "{:?}",
            Holder {
                user: "u".into(),
                password: secret
            }
        );
        assert!(!debug.contains("hunter2"));
    }

    #[test]
    fn memory_vault_roundtrip() {
        let vault = MemoryVault::new();
        let blob = vault.protect(&Secret::new("pässword ✓")).unwrap();
        assert!(
            !blob.windows(4).any(|w| w == b"p\xc3\xa4s"),
            "blob must not contain the secret"
        );
        assert_eq!(vault.unprotect(&blob).unwrap().expose(), "pässword ✓");
        assert!(!vault.is_persistent());
    }

    #[test]
    fn memory_vault_rejects_foreign_blobs() {
        let a = MemoryVault::new();
        let b = MemoryVault::new();
        let blob = a.protect(&Secret::new("x")).unwrap();
        assert_eq!(b.unprotect(&blob), Err(VaultError::Unavailable));
        assert_eq!(
            a.unprotect(b"VDP1\x01\x02\x03"),
            Err(VaultError::Unavailable)
        );
        assert_eq!(a.unprotect(b""), Err(VaultError::Unavailable));
        let mut tampered = blob.clone();
        tampered[15] ^= 0xff;
        assert_eq!(a.unprotect(&tampered), Err(VaultError::Unavailable));
    }

    #[test]
    fn memory_vault_forget_releases_only_its_own_secret() {
        let vault = MemoryVault::new();
        let kept = vault.protect(&Secret::new("kept")).unwrap();
        let gone = vault.protect(&Secret::new("gone")).unwrap();
        vault.forget(&gone);
        assert_eq!(vault.unprotect(&gone), Err(VaultError::Unavailable));
        assert_eq!(vault.unprotect(&kept).unwrap().expose(), "kept");
        // Forgetting what this vault does not hold changes nothing.
        vault.forget(b"");
        vault.forget(&[0u8; 20]);
        let other = MemoryVault::new();
        let theirs = other.protect(&Secret::new("theirs")).unwrap();
        vault.forget(&theirs);
        assert_eq!(other.unprotect(&theirs).unwrap().expose(), "theirs");
        assert_eq!(vault.unprotect(&kept).unwrap().expose(), "kept");
    }

    #[test]
    fn platform_vault_roundtrip() {
        let vault = platform_vault();
        let blob = vault.protect(&Secret::new("s3cr3t")).unwrap();
        assert_eq!(vault.unprotect(&blob).unwrap().expose(), "s3cr3t");
        assert!(!blob.windows(6).any(|w| w == b"s3cr3t"));
    }

    #[test]
    fn memory_vault_rejects_truncated_and_oversized_blobs() {
        let vault = MemoryVault::new();
        let blob = vault.protect(&Secret::new("abc")).unwrap();
        assert_eq!(blob.len(), 20);
        assert_eq!(vault.unprotect(&blob[..19]), Err(VaultError::Unavailable));
        let mut oversized = blob.clone();
        oversized.push(0);
        assert_eq!(vault.unprotect(&oversized), Err(VaultError::Unavailable));
        let mut bad_magic = blob;
        bad_magic[0] = b'X';
        assert_eq!(vault.unprotect(&bad_magic), Err(VaultError::Unavailable));
    }

    #[test]
    fn secret_default_is_empty_and_zeroize_clears_buffer() {
        let mut s = Secret::default();
        assert!(s.is_empty());
        s = Secret::new("top-secret-value");
        assert!(!s.is_empty());
        s.0.zeroize();
        assert!(s.is_empty());
    }

    #[test]
    fn memory_vault_roundtrips_and_forgets_empty_secret_without_leaking() {
        let vault = MemoryVault::new();
        let empty = Secret::new("");
        assert_eq!(format!("{empty:?}"), "Secret(***)");
        assert_eq!(format!("{empty}"), "***");
        let blob = vault.protect(&empty).unwrap();
        assert_eq!(vault.unprotect(&blob).unwrap().expose(), "");
        vault.forget(&blob);
        assert_eq!(vault.unprotect(&blob), Err(VaultError::Unavailable));
    }

    #[test]
    fn memory_vault_handles_large_unicode_secret_and_dpapi_bounds() {
        let vault = MemoryVault::new();
        let big = "🔐пароль-".repeat(512);
        let blob = vault.protect(&Secret::new(big.clone())).unwrap();
        assert!(!blob.windows(4).any(|w| w == "пароль".as_bytes()));
        assert_eq!(vault.unprotect(&blob).unwrap().expose(), big);
        let other = vault.protect(&Secret::new("other")).unwrap();
        assert_ne!(blob, other);
        vault.forget(&blob);
        assert_eq!(vault.unprotect(&blob), Err(VaultError::Unavailable));
        assert_eq!(vault.unprotect(&other).unwrap().expose(), "other");

        #[cfg(windows)]
        {
            assert!(unprotect_foreign(b"").is_none());
            assert!(unprotect_foreign(b"not-a-dpapi-blob").is_none());
            let dpapi_vault = dpapi::DpapiVault;
            assert_eq!(dpapi_vault.unprotect(b""), Err(VaultError::Unavailable));
            assert_eq!(dpapi_vault.unprotect(b"VDP1"), Err(VaultError::Unavailable));
            assert_eq!(
                dpapi_vault.unprotect(b"BAD!12345"),
                Err(VaultError::Unavailable)
            );
        }
    }
}
