//! VLESS: connecting through a server named by a `vless://` link ("VPN key").
//!
//! * [`link`] - reading the link;
//! * [`subscription`] - fetching a text of keys from a subscription address
//!   (reading the keys is [`crate::proxy::keys`]);
//! * [`codec`] - the request and response headers of the protocol;
//! * [`conn`] - connecting through a server and carrying a stream;
//! * [`reality`] - the REALITY handshake: a TLS 1.3 client hello the server
//!   recognises, and the proof by which the server is recognised;
//! * [`vision`] - the `xtls-rprx-vision` flow: padding of the first packets
//!   and the switch to passing inner TLS records as they are.
//!
//! What is implemented is the TCP, gRPC, XHTTP (stream-one), WebSocket and
//! HTTPUpgrade transports, with no
//! outer security, with TLS 1.3, or with REALITY, and the plain flow; Vision
//! on TCP. Links that ask for anything else are refused when they are added,
//! by name.

pub mod codec;
pub mod conn;
pub mod grpc;
pub mod h2link;
pub mod link;
pub mod outer;
pub mod reality;
pub mod subscription;
#[cfg(test)]
pub(crate) mod testkit;
pub mod vision;
pub mod ws;
pub mod xhttp;

pub use conn::connect;
pub use link::{Flow, LinkError, Security, VlessConfig};
