//! Speaking Hysteria 2 to a server named by a `hysteria2://` (or `hy2://`)
//! link.
//!
//! * [`link`] - the link: the server, its password, and how its certificate
//!   is checked.
//! * [`frame`] - the bytes on a QUIC stream: the request that opens a TCP
//!   connection, and the server's answer.
//! * [`client`] - the connection: QUIC, the HTTP/3 request that proves the
//!   password, and one stream per TCP connection made through the server.
//!
//! Only TCP is carried. Obfuscation and port hopping are refused when the
//! link is read, rather than connecting without them.

pub mod client;
pub mod frame;
pub mod link;

pub use client::connect;
pub use link::{Hysteria2Config, LinkError, Verification};
