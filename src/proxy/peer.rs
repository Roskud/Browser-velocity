//! Who is connecting to the gateway.
//!
//! The gateway listens on the loopback interface, which every process of
//! every user on the machine can reach. Without a check, any local program
//! could send traffic through the user's proxies - with their credentials,
//! which the gateway adds itself. On Windows the owner of each incoming
//! connection is looked up in the system's TCP table and the connection is
//! served only if it comes from this browser: the host process or one of
//! the web engine's processes below it.
//!
//! The check errs on the side of refusing:
//!
//! * the connection is identified by all four of its addresses and ports,
//!   not by the client's port alone (two sockets of different processes can
//!   share a local port as long as they talk to different peers);
//! * a process counts as the engine's only if every link of its parent chain
//!   up to the browser is a real one - a parent that was created *after* its
//!   supposed child is a new process that inherited the id of a dead one;
//! * verdicts are remembered per process *instance* (id and creation time),
//!   so an id that is given to another program gets no credit;
//! * if the owner cannot be determined at all, the client is not served.

#[cfg(windows)]
use std::net::SocketAddr;

/// Is `pid` a descendant (child, grandchild, ...) of `ancestor`?
///
/// `parent_of` gives the recorded parent id of a process and `created` the
/// time a process was created (any monotonic unit). The record of a parent
/// is only an id, and ids are reused; so each link is accepted only if the
/// parent existed before the child did.
pub fn descends_from(
    pid: u32,
    ancestor: u32,
    parent_of: impl Fn(u32) -> Option<u32>,
    created: impl Fn(u32) -> Option<u64>,
) -> bool {
    if pid == ancestor {
        return false;
    }
    let Some(mut child_created) = created(pid) else {
        return false;
    };
    let mut current = pid;
    // Engine processes are at most a few levels below the host.
    for _ in 0..8 {
        let Some(parent) = parent_of(current) else {
            return false;
        };
        if parent == 0 || parent == current {
            return false;
        }
        let Some(parent_created) = created(parent) else {
            return false;
        };
        if parent_created > child_created {
            // Not the process that started `current`: its id has been
            // handed to a newer one.
            return false;
        }
        if parent == ancestor {
            return true;
        }
        current = parent;
        child_created = parent_created;
    }
    false
}

/// Process id owning the client end of a loopback TCP connection, given both
/// ends as the listener sees them: `peer` is the client's address and port,
/// `local` the gateway's.
#[cfg(windows)]
pub fn owner_of(peer: SocketAddr, local: SocketAddr) -> Result<Option<u32>, String> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
        TCP_TABLE_OWNER_PID_CONNECTIONS,
    };
    const AF_INET: u32 = 2;
    const NO_ERROR: u32 = 0;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

    let (SocketAddr::V4(peer), SocketAddr::V4(local)) = (peer, local) else {
        return Ok(None);
    };
    // The table describes the connection from the client's side: its own
    // end is "local" there and the gateway's end is "remote".
    let client_addr = u32::from_ne_bytes(peer.ip().octets());
    let client_port = peer.port();
    let gateway_addr = u32::from_ne_bytes(local.ip().octets());
    let gateway_port = local.port();

    let mut buffer: Vec<u8> = {
        static POOL: std::sync::OnceLock<std::sync::Mutex<Vec<u8>>> = std::sync::OnceLock::new();
        let pool = POOL.get_or_init(|| std::sync::Mutex::new(Vec::new()));
        pool.lock()
            .map(|mut buf| std::mem::take(&mut *buf))
            .unwrap_or_default()
    };
    let mut size = buffer.len() as u32;
    let return_buffer = |mut buf: Vec<u8>| {
        static POOL: std::sync::OnceLock<std::sync::Mutex<Vec<u8>>> = std::sync::OnceLock::new();
        if buf.capacity() <= 1024 * 1024 {
            let pool = POOL.get_or_init(|| std::sync::Mutex::new(Vec::new()));
            if let Ok(mut slot) = pool.lock() {
                if slot.capacity() < buf.capacity() {
                    buf.clear();
                    *slot = buf;
                }
            }
        }
    };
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
                    return_buffer(buffer);
                    return Ok(None);
                }
                let mut owner = None;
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
                        let row_local_port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
                        let row_remote_port = u16::from_be((row.dwRemotePort & 0xFFFF) as u16);
                        if row_local_port == client_port
                            && row.dwLocalAddr == client_addr
                            && row_remote_port == gateway_port
                            && row.dwRemoteAddr == gateway_addr
                        {
                            if owner.is_some_and(|found| found != row.dwOwningPid) {
                                // Two owners for one connection cannot be
                                // told apart: nobody is identified.
                                return_buffer(buffer);
                                return Ok(None);
                            }
                            owner = Some(row.dwOwningPid);
                        }
                    }
                }
                return_buffer(buffer);
                return Ok(owner);
            }
            NO_ERROR | ERROR_INSUFFICIENT_BUFFER => {
                let needed = (size as usize).saturating_add(1024);
                buffer.resize(needed, 0);
                size = buffer.len() as u32;
            }
            other => {
                return_buffer(buffer);
                return Err(format!("GetExtendedTcpTable failed ({other})"));
            }
        }
    }
    return_buffer(buffer);
    Err("the TCP table kept changing".into())
}

/// When the process with this id was created (a FILETIME as one number), or
/// `None` if it cannot be asked - it is gone, or it is not ours to query.
#[cfg(windows)]
pub fn created_at(pid: u32) -> Option<u64> {
    use windows::Win32::{
        Foundation::{CloseHandle, FILETIME},
        System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    // SAFETY: the handle is closed before returning; the out-parameters are
    // plain structures owned by this frame.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let result = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user);
        let _ = CloseHandle(handle);
        result.ok()?;
        Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }
}

/// A check that admits only this browser's own processes.
#[cfg(windows)]
pub fn browser_only() -> super::gateway::PeerCheck {
    use std::{
        collections::HashMap,
        sync::Mutex,
        time::{Duration, Instant},
    };
    // Verdicts are kept per process instance and not for long: the parent
    // chain of a process does not change, but there is no reason to trust an
    // old answer more than a fresh one.
    const MEMORY: Duration = Duration::from_secs(60);
    const PARENTS_TTL: Duration = Duration::from_secs(2);
    type ParentsCache = Option<(Instant, Vec<(u32, u32)>)>;
    let me = std::process::id();
    let verdicts: Mutex<HashMap<(u32, u64), (bool, Instant)>> = Mutex::new(HashMap::new());
    let parents_cache: Mutex<ParentsCache> = Mutex::new(None);
    std::sync::Arc::new(move |peer: SocketAddr, local: SocketAddr| {
        if !peer.ip().is_loopback() {
            return false;
        }
        let owner = match owner_of(peer, local) {
            Ok(Some(owner)) => owner,
            // The connection is already gone: nothing to serve.
            Ok(None) => return false,
            Err(err) => {
                // Without knowing who is asking, nobody is served. (The
                // browser's pages then fail to load - visibly - rather than
                // the user's proxies being lent to whoever connects.)
                tracing::error!(%err, "cannot identify gateway clients; refusing");
                return false;
            }
        };
        if owner == me {
            return true;
        }
        let Some(instance) = created_at(owner) else {
            return false;
        };
        let key = (owner, instance);
        let mut verdicts = verdicts.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((allowed, at)) = verdicts.get(&key) {
            if at.elapsed() < MEMORY {
                return *allowed;
            }
        }
        let parents = {
            let mut cache = parents_cache.lock().unwrap_or_else(|p| p.into_inner());
            let fresh = cache
                .as_ref()
                .filter(|(at, rows)| {
                    at.elapsed() < PARENTS_TTL && rows.iter().any(|(p, _)| *p == owner)
                })
                .map(|(_, rows)| rows.clone());
            match fresh {
                Some(rows) => rows,
                None => {
                    let rows = crate::performance::engine::process_parents();
                    *cache = Some((Instant::now(), rows.clone()));
                    rows
                }
            }
        };
        let allowed = descends_from(
            owner,
            me,
            |pid| {
                parents
                    .iter()
                    .find(|(candidate, _)| *candidate == pid)
                    .map(|(_, parent)| *parent)
            },
            created_at,
        );
        if verdicts.len() > 256 {
            verdicts.clear();
        }
        verdicts.insert(key, (allowed, Instant::now()));
        allowed
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process table for the ancestry walk: (pid, parent, created).
    fn table(
        rows: &'static [(u32, u32, u64)],
    ) -> (impl Fn(u32) -> Option<u32>, impl Fn(u32) -> Option<u64>) {
        (
            move |pid| rows.iter().find(|row| row.0 == pid).map(|row| row.1),
            move |pid| rows.iter().find(|row| row.0 == pid).map(|row| row.2),
        )
    }

    #[test]
    fn engine_processes_descend_from_the_browser() {
        // browser 100 -> engine 200 -> network service 300, renderer 301.
        let (parent_of, created) = table(&[
            (1, 0, 1),
            (100, 1, 10),
            (200, 100, 20),
            (300, 200, 30),
            (301, 200, 31),
            (400, 1, 40),
        ]);
        assert!(descends_from(200, 100, &parent_of, &created));
        assert!(descends_from(300, 100, &parent_of, &created));
        assert!(descends_from(301, 100, &parent_of, &created));
        // Not a descendant of itself, and other programs are not ours.
        assert!(!descends_from(100, 100, &parent_of, &created));
        assert!(!descends_from(400, 100, &parent_of, &created));
        assert!(!descends_from(1, 100, &parent_of, &created));
        // A process nobody knows.
        assert!(!descends_from(999, 100, &parent_of, &created));
    }

    #[test]
    fn a_reused_parent_id_gives_no_credit() {
        // Some program (500) was started by a process with id 200, which has
        // exited since. Later the engine got a process with that same id.
        // 500 still records "parent 200" - but that 200 is younger than 500.
        let (parent_of, created) =
            table(&[(100, 1, 10), (200, 100, 60), (500, 200, 50), (1, 0, 1)]);
        assert!(descends_from(200, 100, &parent_of, &created));
        assert!(!descends_from(500, 100, &parent_of, &created));

        // The same one level further up: the browser's own id reused.
        let (parent_of, created) =
            table(&[(100, 1, 70), (200, 100, 20), (300, 200, 30), (1, 0, 1)]);
        assert!(!descends_from(300, 100, &parent_of, &created));
        assert!(!descends_from(200, 100, &parent_of, &created));
    }

    #[test]
    fn broken_tables_are_not_trusted() {
        // A cycle, a self-parent, the idle process as parent, a missing
        // creation time, and a chain deeper than any engine process is.
        let (parent_of, created) = table(&[(10, 11, 5), (11, 10, 5)]);
        assert!(!descends_from(10, 100, &parent_of, &created));
        let (parent_of, created) = table(&[(10, 10, 5)]);
        assert!(!descends_from(10, 100, &parent_of, &created));
        let (parent_of, created) = table(&[(10, 0, 5)]);
        assert!(!descends_from(10, 100, &parent_of, &created));
        let parent_of = |pid: u32| (pid == 10).then_some(100);
        assert!(!descends_from(10, 100, parent_of, |_| None));
        let deep = |pid: u32| (pid > 100).then(|| pid - 1);
        assert!(descends_from(105, 100, deep, |pid| Some(u64::from(pid))));
        assert!(!descends_from(120, 100, deep, |pid| Some(u64::from(pid))));
    }

    #[cfg(windows)]
    #[test]
    fn the_owner_of_a_local_connection_is_found() {
        use std::net::{TcpListener, TcpStream};
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, peer) = listener.accept().unwrap();
        let local = server.local_addr().unwrap();
        assert_eq!(peer, client.local_addr().unwrap());
        // This test process owns the client end.
        assert_eq!(owner_of(peer, local).unwrap(), Some(std::process::id()));
        // And so the browser-only check admits it.
        assert!(browser_only()(peer, local));
        // The same client port talking to another listener is another
        // connection: nobody is identified by half an address.
        let other = std::net::SocketAddr::from(([127, 0, 0, 1], 1));
        assert_eq!(owner_of(peer, other).unwrap(), None);
        assert!(!browser_only()(peer, other));
        // A port nobody connected from has no owner.
        assert_eq!(owner_of(other, local).unwrap(), None);
        assert!(!browser_only()(other, local));
    }

    #[cfg(windows)]
    #[test]
    fn creation_times_are_available_and_ordered() {
        let me = created_at(std::process::id()).expect("own creation time");
        let child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 3 127.0.0.1 > NUL"])
            .spawn()
            .expect("a child process");
        let born = created_at(child.id()).expect("the child's creation time");
        assert!(born >= me, "a child is not older than its parent");
        // The real thing: this process's child is its descendant.
        let parents = crate::performance::engine::process_parents();
        assert!(descends_from(
            child.id(),
            std::process::id(),
            |pid| parents
                .iter()
                .find(|(candidate, _)| *candidate == pid)
                .map(|(_, parent)| *parent),
            created_at,
        ));
        let mut child = child;
        let _ = child.kill();
        let _ = child.wait();
        // A process that does not exist cannot be asked.
        assert_eq!(created_at(0xFFFF_FFF0), None);
    }
}
