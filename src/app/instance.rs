//! One running instance per profile.
//!
//! The first process to start with a profile takes an exclusive OS lock on
//! `instance.lock` (released automatically if the process dies) and listens
//! on a loopback port for requests from later launches ("open this URL",
//! "new window"). Its port and a random token are written to `instance.json`,
//! which sits in the per-user profile directory; a second launch reads the
//! file, hands its request over and exits.
//!
//! The token keeps other local users and unrelated local software from
//! driving the browser through that port.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use super::paths::ProfilePaths;

/// What a later launch asks the running instance to do.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct InstanceRequest {
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default)]
    pub new_window: bool,
    #[serde(default)]
    pub private: bool,
}

#[derive(Serialize, Deserialize)]
struct InstanceInfo {
    pid: u32,
    port: u16,
    token: String,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    token: String,
    request: InstanceRequest,
}

#[derive(Serialize)]
struct EnvelopeRef<'a> {
    token: &'a str,
    request: &'a InstanceRequest,
}

const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_INSTANCE_FILE_BYTES: u64 = 4 * 1024;
const MAX_REPLY_BYTES: u64 = 1024;
const MAX_CONCURRENT_CONNS: usize = 16;
const IO_TIMEOUT: Duration = Duration::from_secs(3);

fn try_acquire_conn_slot(counter: &Arc<AtomicUsize>, limit: usize) -> Option<ConnSlot> {
    let mut current = counter.load(Ordering::Acquire);
    loop {
        if current >= limit {
            return None;
        }
        match counter.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(ConnSlot(counter.clone())),
            Err(observed) => current = observed,
        }
    }
}

struct ConnSlot(Arc<AtomicUsize>);

impl Drop for ConnSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Held by the primary instance for its whole lifetime.
pub struct InstanceGuard {
    _lock: File,
    instance_file: std::path::PathBuf,
    port: u16,
}

impl InstanceGuard {
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.instance_file);
    }
}

pub enum Acquired {
    /// This process owns the profile.
    Primary(InstanceGuard),
    /// Another process owns the profile.
    AlreadyRunning,
}

fn random_token() -> io::Result<String> {
    let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::fill(bytes.as_mut()).map_err(|e| io::Error::other(e.to_string()))?;
    use std::fmt::Write as _;
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes.iter() {
        let _ = write!(token, "{byte:02x}");
    }
    Ok(token)
}

/// Compares two strings without an early exit on the first difference.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn handle_connection(
    stream: TcpStream,
    token: &str,
    on_request: &(dyn Fn(InstanceRequest) + Send),
) {
    let mut stream = stream;
    if stream.set_write_timeout(Some(IO_TIMEOUT)).is_err() {
        return;
    }
    // A trickle of bytes must not renew a connection slot indefinitely.
    let deadline = std::time::Instant::now() + IO_TIMEOUT;
    let mut line = zeroize::Zeroizing::new(Vec::new());
    let mut chunk = zeroize::Zeroizing::new([0u8; 2048]);
    loop {
        let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) else {
            return;
        };
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return;
        }
        let n = match stream.read(chunk.as_mut()) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        let end = chunk[..n].iter().position(|&b| b == b'\n');
        let used = end.map_or(n, |i| i + 1);
        if used > MAX_MESSAGE_BYTES.saturating_sub(line.len()) {
            return;
        }
        line.extend_from_slice(&chunk[..used]);
        if end.is_some() {
            break;
        }
    }
    let reply = match serde_json::from_slice::<Envelope>(&line) {
        Ok(envelope) if constant_time_eq(&envelope.token, token) => {
            on_request(envelope.request);
            "ok\n"
        }
        Ok(_) => "denied\n",
        Err(_) => "invalid\n",
    };
    let _ = stream.write_all(reply.as_bytes());
}

/// Tries to become the primary instance of a profile. On success, starts a
/// background thread that delivers requests from later launches to
/// `on_request`.
pub fn acquire(
    paths: &ProfilePaths,
    on_request: impl Fn(InstanceRequest) + Send + Sync + 'static,
) -> io::Result<Acquired> {
    fs::create_dir_all(paths.dir())?;
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(paths.lock_file())?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(Acquired::AlreadyRunning),
        Err(fs::TryLockError::Error(err)) => return Err(err),
    }

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    let port = listener.local_addr()?.port();
    let info = InstanceInfo {
        pid: std::process::id(),
        port,
        token: random_token()?,
    };
    let instance_file = paths.instance_file();
    write_private_file(&instance_file, &serde_json::to_vec(&info)?)?;

    let token: Arc<str> = info.token.into();
    let on_request = Arc::new(on_request);
    let active_conns = Arc::new(AtomicUsize::new(0));
    let spawned = thread::Builder::new()
        .name("velocity-instance".into())
        .spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    // Only loopback peers are ever served. Each connection
                    // gets its own thread (capped at MAX_CONCURRENT_CONNS): a
                    // peer that merely opens the port and then stalls (no
                    // token needed to do that) must not be able to block
                    // every other one behind it on this one accept loop, nor
                    // exhaust OS threads by opening unbounded connections.
                    Ok(stream)
                        if stream
                            .peer_addr()
                            .map(|a| a.ip().is_loopback())
                            .unwrap_or(false) =>
                    {
                        let Some(slot) = try_acquire_conn_slot(&active_conns, MAX_CONCURRENT_CONNS)
                        else {
                            tracing::debug!(
                                "dropping instance connection: concurrency cap reached"
                            );
                            continue;
                        };
                        let token = token.clone();
                        let on_request = on_request.clone();
                        let _ = thread::Builder::new()
                            .name("velocity-instance-conn".into())
                            .spawn(move || {
                                let _slot = slot;
                                handle_connection(stream, &token, &*on_request);
                            });
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::debug!(%err, "instance listener accept failed");
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        });
    if let Err(err) = spawned {
        let _ = fs::remove_file(&instance_file);
        return Err(err);
    }

    Ok(Acquired::Primary(InstanceGuard {
        _lock: lock,
        instance_file,
        port,
    }))
}

fn write_private_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(format!(".{}.tmp", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp_name);
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // On Windows the profile directory lives under %LOCALAPPDATA%, whose ACL
    // already restricts access to the owning user. Write to a sibling temp
    // file, flush to disk, and rename atomically so a concurrent launch never
    // reads a truncated `instance.json`.
    let written = (|| -> io::Result<()> {
        let mut file = options.open(&tmp)?;
        file.write_all(contents)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

fn read_instance_info(path: &Path) -> io::Result<InstanceInfo> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "instance file is not a regular file",
        ));
    }
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_INSTANCE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INSTANCE_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "instance file is too large",
        ));
    }
    let info: InstanceInfo = serde_json::from_slice(&bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if info.port == 0 || info.token.is_empty() || info.token.len() > 256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "instance file contains invalid endpoint metadata",
        ));
    }
    Ok(info)
}

/// Hands a request to the running instance of a profile.
pub fn forward(paths: &ProfilePaths, request: &InstanceRequest) -> io::Result<()> {
    let info = read_instance_info(&paths.instance_file())?;
    let mut message = serde_json::to_vec(&EnvelopeRef {
        token: &info.token,
        request,
    })?;
    message.push(b'\n');
    if message.len() > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "instance request is too large",
        ));
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, info.port));
    let mut stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.write_all(&message)?;
    let mut reply = String::new();
    BufReader::new(stream)
        .take(MAX_REPLY_BYTES)
        .read_line(&mut reply)?;
    if reply.trim() == "ok" {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("running instance answered '{}'", reply.trim()),
        ))
    }
}

/// Treat an inaccessible lock as busy. Only a missing lock or an
/// exclusive lock acquired here proves the profile is not in use.
pub fn is_running(paths: &ProfilePaths) -> bool {
    let path = paths.lock_file();
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return true,
        Err(err) => return err.kind() != std::io::ErrorKind::NotFound,
    }
    match OpenOptions::new().read(true).write(true).open(path) {
        Ok(lock) => lock.try_lock().is_err(),
        Err(err) => err.kind() != std::io::ErrorKind::NotFound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::paths::AppPaths;
    use std::{sync::mpsc, time::Instant};

    fn profile(dir: &Path) -> ProfilePaths {
        AppPaths::at(dir).profile("default").unwrap()
    }

    #[test]
    fn second_launch_forwards_to_first() {
        let dir = tempfile::tempdir().unwrap();
        let paths = profile(dir.path());
        assert!(!is_running(&paths));
        let (tx, rx) = mpsc::channel();
        let guard = match acquire(&paths, move |request| {
            let _ = tx.send(request);
        })
        .unwrap()
        {
            Acquired::Primary(guard) => guard,
            Acquired::AlreadyRunning => panic!("first launch must be primary"),
        };
        assert!(is_running(&paths));
        assert!(matches!(
            acquire(&paths, |_| {}).unwrap(),
            Acquired::AlreadyRunning
        ));

        let request = InstanceRequest {
            urls: vec!["https://example.com/".into()],
            new_window: true,
            private: false,
        };
        forward(&paths, &request).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), request);

        drop(guard);
        assert!(!is_running(&paths));
        assert!(!paths.instance_file().exists());
        // After the primary is gone a new launch becomes primary again.
        assert!(matches!(
            acquire(&paths, |_| {}).unwrap(),
            Acquired::Primary(_)
        ));
    }

    #[test]
    fn wrong_token_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let paths = profile(dir.path());
        let (tx, rx) = mpsc::channel();
        let guard = match acquire(&paths, move |request| {
            let _ = tx.send(request);
        })
        .unwrap()
        {
            Acquired::Primary(guard) => guard,
            _ => unreachable!(),
        };
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, guard.port()));
        for payload in [
            r#"{"token":"wrong","request":{"urls":["https://evil.example/"]}}"#.to_string(),
            "not json at all".to_string(),
            String::new(),
            "x".repeat(MAX_MESSAGE_BYTES * 2),
        ] {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let _ = stream.write_all(payload.as_bytes());
            let _ = stream.write_all(b"\n");
            let mut reply = String::new();
            let _ = BufReader::new(stream).read_line(&mut reply);
            assert_ne!(reply.trim(), "ok");
        }
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn a_stalled_connection_does_not_block_a_concurrent_one() {
        let dir = tempfile::tempdir().unwrap();
        let paths = profile(dir.path());
        let (tx, rx) = mpsc::channel();
        let guard = match acquire(&paths, move |request| {
            let _ = tx.send(request);
        })
        .unwrap()
        {
            Acquired::Primary(guard) => guard,
            Acquired::AlreadyRunning => panic!("first launch must be primary"),
        };

        // A peer that opens the port and never sends a byte - no token
        // needed to do even that much - must not be able to stall every
        // other connection behind it on the one accept loop.
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, guard.port()));
        let _stalling = TcpStream::connect(addr).unwrap();

        let request = InstanceRequest {
            urls: vec!["https://example.com/".into()],
            new_window: true,
            private: false,
        };
        let started = Instant::now();
        forward(&paths, &request).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "forward() waited {:?} behind a stalled peer",
            started.elapsed()
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), request);
    }

    #[test]
    fn profiles_do_not_block_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let a = AppPaths::at(dir.path()).profile("a").unwrap();
        let b = AppPaths::at(dir.path()).profile("b").unwrap();
        let _ga = acquire(&a, |_| {}).unwrap();
        assert!(matches!(acquire(&b, |_| {}).unwrap(), Acquired::Primary(_)));
    }

    #[test]
    fn constant_time_compare() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
        assert!(constant_time_eq("", ""));
    }

    #[test]
    fn forward_bounds_oversized_reply_and_atomic_write_leaves_no_tmp() {
        let dir = tempfile::tempdir().unwrap();
        let paths = profile(dir.path());
        fs::create_dir_all(paths.dir()).unwrap();
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let port = listener.local_addr().unwrap().port();
        let info = InstanceInfo {
            pid: std::process::id(),
            port,
            token: "tok".into(),
        };
        write_private_file(&paths.instance_file(), &serde_json::to_vec(&info).unwrap()).unwrap();
        assert!(paths.instance_file().is_file());
        let leftovers: Vec<_> = fs::read_dir(paths.dir())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
            let _ = stream.write_all(&vec![b'x'; 64 * 1024]);
        });
        let err = forward(&paths, &InstanceRequest::default()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        server.join().unwrap();
    }

    #[test]
    fn read_instance_info_rejects_oversized_file_and_slot_cap_is_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("instance.json");
        fs::write(&file, vec![b' '; (MAX_INSTANCE_FILE_BYTES + 16) as usize]).unwrap();
        assert_eq!(
            read_instance_info(&file)
                .err()
                .expect("oversized file should fail")
                .kind(),
            io::ErrorKind::InvalidData
        );
        for bad in [
            r#"{"pid":1,"port":0,"token":"abc"}"#.to_string(),
            r#"{"pid":1,"port":8080,"token":""}"#.to_string(),
            format!(r#"{{"pid":1,"port":8080,"token":"{}"}}"#, "a".repeat(257)),
        ] {
            fs::write(&file, bad).unwrap();
            assert_eq!(
                read_instance_info(&file)
                    .err()
                    .expect("invalid endpoint metadata should fail")
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }

        let counter = Arc::new(AtomicUsize::new(0));
        let s1 = try_acquire_conn_slot(&counter, 2).unwrap();
        let s2 = try_acquire_conn_slot(&counter, 2).unwrap();
        assert!(try_acquire_conn_slot(&counter, 2).is_none());
        drop(s1);
        assert!(try_acquire_conn_slot(&counter, 2).is_some());
        drop(s2);
        assert_eq!(counter.load(Ordering::Acquire), 0);
    }

    #[test]
    fn handle_connection_accepts_split_request_and_drops_oversized_line() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let delivered = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = delivered.clone();
        let handler = thread::spawn(move || {
            for _ in 0..3 {
                let (stream, _) = listener.accept().unwrap();
                let sink = sink.clone();
                handle_connection(stream, "secret-token", &move |req| {
                    sink.lock().unwrap().push(req);
                });
            }
        });

        // 1. Valid request split across two TCP writes.
        let mut ok_client = TcpStream::connect(addr).unwrap();
        let payload = br#"{"token":"secret-token","request":{"urls":["https://example.com"],"new_window":true,"private":false}}"#;
        let (head, tail) = payload.split_at(24);
        ok_client.write_all(head).unwrap();
        thread::sleep(Duration::from_millis(20));
        ok_client.write_all(tail).unwrap();
        ok_client.write_all(b"\n").unwrap();
        let mut reply = String::new();
        BufReader::new(ok_client).read_line(&mut reply).unwrap();
        assert_eq!(reply, "ok\n");

        // 2. Wrong token gets denied.
        let mut bad_client = TcpStream::connect(addr).unwrap();
        bad_client
            .write_all(
                br#"{"token":"wrong","request":{"urls":[],"new_window":false,"private":false}}"#,
            )
            .unwrap();
        bad_client.write_all(b"\n").unwrap();
        reply.clear();
        BufReader::new(bad_client).read_line(&mut reply).unwrap();
        assert_eq!(reply, "denied\n");

        // 3. Oversized line without newline is dropped without panicking.
        let mut big_client = TcpStream::connect(addr).unwrap();
        let _ = big_client.write_all(&vec![b'a'; MAX_MESSAGE_BYTES + 4096]);
        drop(big_client);

        handler.join().unwrap();
        let items = delivered.lock().unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].new_window);
        assert_eq!(items[0].urls, ["https://example.com"]);
    }
}
