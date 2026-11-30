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
    io::{self, BufRead, BufReader, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::Path,
    sync::Arc,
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

const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(3);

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
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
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
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(clone) => clone,
        Err(_) => return,
    });
    let mut line = String::new();
    // Bounded read: a peer cannot make us buffer without limit.
    let mut limited = (&mut reader).take(MAX_MESSAGE_BYTES as u64);
    if limited.read_line(&mut line).is_err() {
        return;
    }
    let mut stream = stream;
    let reply = match serde_json::from_str::<Envelope>(&line) {
        Ok(envelope) if constant_time_eq(&envelope.token, token) => {
            on_request(envelope.request);
            "ok\n"
        }
        Ok(_) => "denied\n",
        Err(_) => "invalid\n",
    };
    let _ = stream.write_all(reply.as_bytes());
}

use std::io::Read as _;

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
    let token = random_token()?;
    let info = InstanceInfo {
        pid: std::process::id(),
        port,
        token: token.clone(),
    };
    write_private_file(&paths.instance_file(), &serde_json::to_vec(&info)?)?;

    let on_request = Arc::new(on_request);
    thread::Builder::new()
        .name("velocity-instance".into())
        .spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    // Only loopback peers are ever served. Each connection
                    // gets its own thread: a peer that merely opens the
                    // port and then stalls (no token needed to do that)
                    // must not be able to block every other one behind it
                    // on this one accept loop for the whole read/write
                    // timeout.
                    Ok(stream)
                        if stream
                            .peer_addr()
                            .map(|a| a.ip().is_loopback())
                            .unwrap_or(false) =>
                    {
                        let token = token.clone();
                        let on_request = on_request.clone();
                        let _ = thread::Builder::new()
                            .name("velocity-instance-conn".into())
                            .spawn(move || handle_connection(stream, &token, &*on_request));
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::debug!(%err, "instance listener accept failed");
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        })?;

    Ok(Acquired::Primary(InstanceGuard {
        _lock: lock,
        instance_file: paths.instance_file(),
        port,
    }))
}

fn write_private_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // On Windows the profile directory lives under %LOCALAPPDATA%, whose ACL
    // already restricts access to the owning user.
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.flush()
}

/// Hands a request to the running instance of a profile.
pub fn forward(paths: &ProfilePaths, request: &InstanceRequest) -> io::Result<()> {
    let info: InstanceInfo = serde_json::from_slice(&fs::read(paths.instance_file())?)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, info.port));
    let mut stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut message = serde_json::to_vec(&Envelope {
        token: info.token,
        request: request.clone(),
    })?;
    message.push(b'\n');
    stream.write_all(&message)?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    if reply.trim() == "ok" {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("running instance answered '{}'", reply.trim()),
        ))
    }
}

/// Is some process currently running with this profile?
pub fn is_running(paths: &ProfilePaths) -> bool {
    let Ok(lock) = OpenOptions::new()
        .read(true)
        .write(true)
        .open(paths.lock_file())
    else {
        return false; // never started
    };
    matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock))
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
}
