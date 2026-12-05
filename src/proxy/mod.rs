//! Velocity Proxy Manager.
//!
//! * [`model`], [`import`], [`rules`] - what a proxy and a routing rule are.
//! * [`store`] - persistence; passwords only ever in vault-protected form.
//! * [`upstream`] - speaking HTTP CONNECT, HTTPS and SOCKS5 to proxies.
//! * [`vless`] - speaking VLESS (with TLS, REALITY and Vision) to a server
//!   named by a `vless://` link.
//! * [`hysteria2`] - speaking Hysteria 2 (over QUIC) to a server named by a
//!   `hysteria2://` link.
//! * [`keys`] - reading the VPN keys a text holds, whatever their protocol.
//! * [`certs`] - the certificate checks that a link can ask for.
//! * [`router`] - which route a connection takes: rules, rotation, failover
//!   and the kill switch.
//! * [`gateway`] - the loopback proxy the browser engine is pointed at.
//! * [`system`] - the system's proxy and PAC scripts, for the gateway.
//! * [`tester`] - proxy checks.
//! * [`service`] - the facade the rest of the browser uses.

pub mod certs;
pub mod config;
pub mod device;
pub mod download;
pub mod gateway;
pub mod hysteria2;
pub mod import;
pub mod keys;
pub mod model;
pub mod pac;
pub mod peer;
pub mod router;
pub mod rules;
pub mod service;
pub mod store;
pub mod subformat;
pub mod subscriptions;
pub mod system;
pub mod tester;
#[doc(hidden)]
pub mod testkit;
pub mod upstream;
pub mod vless;

#[cfg(shell)]
pub mod commands;
