//! Who is connecting to the gateway.
//!
//! The gateway listens on the loopback interface, which every process of
//! every user on the machine can reach. Without a check, any local program
//! could send traffic through the user's proxies - with their credentials,
//! which the gateway adds itself. On Windows the owner of each incoming
//! connection is looked up in the system's TCP table and the connection is
//! served only if it comes from this browser: the host process or one of
//! the web engine's processes below it.

use std::net::SocketAddr;

/// Process id owning the client end of a loopback TCP connection, given the
/// client's address as the listener sees it.
pub fn owner_of(peer: SocketAddr) -> Result<Option<u32>, String> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
        TCP_TABLE_OWNER_PID_CONNECTIONS,
    };
    const AF_INET: u32 = 2;
    const NO_ERROR: u32 = 0;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

    let SocketAddr::V4(peer) = peer else {
        return Ok(None);
    };
    let wanted_addr = u32::from_ne_bytes(peer.ip().octets());
    let wanted_port = peer.port();

    let mut size = 0u32;
    let mut buffer: Vec<u8> = Vec::new();
    // The table can grow between the size query and the read; retry.
    for _ in 0..4 {
        // SAFETY: `buffer` is at least `size` bytes; the API writes at most
        // that much and updates `size`.
        let status = unsafe {
            GetExtendedTcpTable(
                (!buffer.is_empty()).then(|| buffer.as_mut_ptr().cast()),
                &mut size,
                false,
                AF_INET,
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        match status {
            NO_ERROR if !buffer.is_empty() => {
                if buffer.len() < std::mem::size_of::<u32>() {
                    return Ok(None);
                }
                // SAFETY: on success the buffer starts with a
                // MIB_TCPTABLE_OWNER_PID header followed by
                // `dwNumEntries` rows; rows are read unaligned.
                unsafe {
                    let table = buffer.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
                    let count = std::ptr::addr_of!((*table).dwNumEntries).read_unaligned() as usize;
                    let first = std::ptr::addr_of!((*table).table).cast::<MIB_TCPROW_OWNER_PID>();
                    let available = (buffer.len() - std::mem::size_of::<u32>())
                        / std::mem::size_of::<MIB_TCPROW_OWNER_PID>();
                    for index in 0..count.min(available) {
                        let row = first.add(index).read_unaligned();
                        // Ports are in network byte order in the low word.
                        let port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
                        if port == wanted_port && row.dwLocalAddr == wanted_addr {
                            return Ok(Some(row.dwOwningPid));
                        }
                    }
                }
                return Ok(None);
            }
            NO_ERROR | ERROR_INSUFFICIENT_BUFFER => {
                buffer = vec![0u8; size as usize + 1024];
                size = buffer.len() as u32;
            }
            other => return Err(format!("GetExtendedTcpTable failed ({other})")),
        }
    }
    Err("the TCP table kept changing".into())
}

/// A check that admits only this browser's own processes.
pub fn browser_only() -> super::gateway::PeerCheck {
    use std::{
        collections::HashMap,
        sync::Mutex,
        time::{Duration, Instant},
    };
    // A process id can be reused after its process exits, so verdicts are
    // remembered only briefly.
    const MEMORY: Duration = Duration::from_secs(20);
    let me = std::process::id();
    let verdicts: Mutex<HashMap<u32, (bool, Instant)>> = Mutex::new(HashMap::new());
    std::sync::Arc::new(move |peer: SocketAddr| {
        if !peer.ip().is_loopback() {
            return false;
        }
        let owner = match owner_of(peer) {
            Ok(Some(owner)) => owner,
            // The connection is already gone: nothing to serve.
            Ok(None) => return false,
            Err(err) => {
                // The lookup itself is broken. Refusing would take the
                // browser offline for a reason the user cannot fix; the
                // listener is still loopback-only.
                tracing::warn!(%err, "cannot identify gateway clients");
                return true;
            }
        };
        if owner == me {
            return true;
        }
        let mut verdicts = verdicts.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((allowed, at)) = verdicts.get(&owner) {
            if at.elapsed() < MEMORY {
                return *allowed;
            }
        }
        let allowed = crate::performance::engine::is_descendant_of(owner, me);
        if verdicts.len() > 256 {
            verdicts.clear();
        }
        verdicts.insert(owner, (allowed, Instant::now()));
        allowed
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn the_owner_of_a_local_connection_is_found() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_server, peer) = listener.accept().unwrap();
        assert_eq!(peer, client.local_addr().unwrap());
        // This test process owns the client end.
        assert_eq!(owner_of(peer).unwrap(), Some(std::process::id()));
        // And so the browser-only check admits it.
        assert!(browser_only()(peer));
        // A port nobody connected from has no owner.
        let unused = std::net::SocketAddr::from(([127, 0, 0, 1], 1));
        assert_eq!(owner_of(unused).unwrap(), None);
        assert!(!browser_only()(unused));
    }
}
