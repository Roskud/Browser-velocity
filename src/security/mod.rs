//! Security policy that the rest of the browser enforces: who may call which
//! IPC command, where tabs may navigate, which external applications may be
//! launched, and how stored secrets are protected.

pub mod attribution;
pub mod ipc;
pub mod url_policy;
pub mod vault;
pub mod webauthn;
pub mod webauthn_response;

pub use ipc::{is_allowed, principal_for, Principal, ViewKind};
pub use url_policy::{
    decide_external, decide_navigation, ExternalDecision, NavContext, NavDecision,
};
pub use vault::{platform_vault, Secret, SecretVault, VaultError};
