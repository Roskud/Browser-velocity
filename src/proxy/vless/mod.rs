//! VLESS: connecting through a server named by a `vless://` link ("VPN key").
//!
//! * [`link`] - reading the link;
//! * [`keys`] - reading a text of links, as pasted or as a subscription
//!   serves it, and [`subscription`] - fetching such a text;
//! * [`codec`] - the request and response headers of the protocol;
//! * [`conn`] - connecting through a server and carrying a stream;
//! * [`reality`] - the REALITY handshake: a TLS 1.3 client hello the server
//!   recognises, and the proof by which the server is recognised;
//! * [`vision`] - the `xtls-rprx-vision` flow: padding of the first packets
//!   and the switch to passing inner TLS records as they are.
//!
//! What is implemented is the TCP transport and the gRPC transport, with no
//! outer security, with TLS 1.3, or with REALITY, and the plain flow; Vision
//! on TCP. Links that ask for anything else are refused when they are added,
//! by name.

pub mod codec;
pub mod conn;
pub mod grpc;
pub mod h2link;
pub mod keys;
pub mod link;
pub mod outer;
pub mod reality;
pub mod subscription;
#[cfg(test)]
pub(crate) mod testkit;
pub mod vision;
pub mod xhttp;

pub use conn::connect;
pub use link::{Flow, LinkError, Security, VlessConfig};
